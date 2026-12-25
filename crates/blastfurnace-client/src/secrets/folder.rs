// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A run's private folder, which its agent can write to as well.
//!
//! The agent may be hostile and the worker isn't isolated, so nothing here
//! goes by path: the folder is held open from before the agent starts, and
//! its files are opened in it by name, never through a link. An agent that
//! puts a link where a file is expected can't have the worker read or write
//! something elsewhere.

use anyhow::{bail, ensure, Context, Result};
use std::ffi::{CStr, CString};
use std::io::{Error, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

pub(super) struct Folder {
    at: OwnedFd,
    /// For new files: 0600, or readable by the group where the agent has an
    /// account of its own.
    mode: libc::mode_t,
}

fn name(n: &str) -> Result<CString> {
    ensure!(
        !n.is_empty() && !n.contains('/') && n != "." && n != "..",
        "a file's name, not a path"
    );
    Ok(CString::new(n)?)
}

impl Folder {
    pub fn open(dir: &Path, mode: u32) -> Result<Folder> {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)
            .with_context(|| format!("couldn't open {}", dir.display()))?;
        Ok(Folder {
            at: f.into(),
            mode: mode as libc::mode_t,
        })
    }

    fn file(&self, n: &CStr, flags: libc::c_int) -> std::io::Result<std::fs::File> {
        // SAFETY: `n` is a C string and `at` an open folder; a new
        // descriptor is owned by the File.
        unsafe {
            let fd = libc::openat(
                self.at.as_raw_fd(),
                n.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                self.mode as libc::c_uint,
            );
            if fd < 0 {
                return Err(Error::last_os_error());
            }
            Ok(std::fs::File::from_raw_fd(fd))
        }
    }

    /// The names in it.
    pub fn names(&self) -> Result<Vec<String>> {
        let f = self.file(c".", libc::O_RDONLY | libc::O_DIRECTORY)?;
        let mut out = vec![];
        // SAFETY: fdopendir takes the descriptor over and closedir closes
        // it; an entry is read before the next call.
        unsafe {
            let fd = f.into_raw_fd();
            let d = libc::fdopendir(fd);
            if d.is_null() {
                let e = Error::last_os_error();
                libc::close(fd);
                return Err(e.into());
            }
            loop {
                let e = libc::readdir(d);
                if e.is_null() || out.len() >= 1000 {
                    break;
                }
                if let Ok(n) = CStr::from_ptr((*e).d_name.as_ptr()).to_str() {
                    if n != "." && n != ".." {
                        out.push(n.to_string());
                    }
                }
            }
            libc::closedir(d);
        }
        out.sort();
        Ok(out)
    }

    /// A small text file the agent wrote.
    pub fn read(&self, n: &str, max: u64) -> Result<String> {
        // Not waiting for someone to write to a pipe.
        let f = self.file(&name(n)?, libc::O_RDONLY | libc::O_NONBLOCK)?;
        let m = f.metadata()?;
        ensure!(m.is_file() && m.nlink() == 1, "{n} isn't a plain file");
        ensure!(m.len() <= max, "{n} is too long");
        let mut b = vec![];
        f.take(max + 1).read_to_end(&mut b)?;
        ensure!(b.len() as u64 <= max, "{n} is too long");
        String::from_utf8(b).with_context(|| format!("{n} isn't text"))
    }

    /// Writes a file of ours whole, in place of whatever has its name.
    pub fn put(&self, n: &str, bytes: &[u8]) -> Result<()> {
        let to = name(n)?;
        let tmp = name(&format!(".{}.tmp", blastfurnace_proto::new_id("x")))?;
        let mut f = self.file(&tmp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
        let done = f.write_all(bytes).and_then(|()| {
            // SAFETY: an open descriptor, an open folder and C strings.
            unsafe {
                if libc::fchmod(f.as_raw_fd(), self.mode) != 0
                    || libc::renameat(
                        self.at.as_raw_fd(),
                        tmp.as_ptr(),
                        self.at.as_raw_fd(),
                        to.as_ptr(),
                    ) != 0
                {
                    return Err(Error::last_os_error());
                }
            }
            Ok(())
        });
        if let Err(e) = done {
            let _ = f.set_len(0);
            let _ = self.unlink(&tmp);
            bail!("couldn't write {n}: {e}");
        }
        Ok(())
    }

    fn unlink(&self, n: &CStr) -> std::io::Result<()> {
        // SAFETY: an open folder and a C string.
        match unsafe { libc::unlinkat(self.at.as_raw_fd(), n.as_ptr(), 0) } {
            0 => Ok(()),
            _ => match Error::last_os_error() {
                e if e.kind() == ErrorKind::NotFound => Ok(()),
                e => Err(e),
            },
        }
    }

    pub fn remove(&self, n: &str) -> Result<()> {
        Ok(self.unlink(&name(n)?)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn a_link_leads_nowhere() {
        let t = tempfile::tempdir().unwrap();
        let (dir, out) = (t.path().join("in"), t.path().join("out"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(&out, "the owner's own").unwrap();
        let f = Folder::open(&dir, 0o600).unwrap();
        // Reading through a link, a second name or a pipe.
        symlink(&out, dir.join("A.ask")).unwrap();
        assert!(f.read("A.ask", 100).is_err());
        std::fs::hard_link(&out, dir.join("B.ask")).unwrap();
        assert!(f.read("B.ask", 100).is_err());
        let pipe = CString::new(dir.join("C.ask").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        assert!(f.read("C.ask", 100).is_err());
        assert!(f.read("../out", 100).is_err());
        std::fs::write(dir.join("D.ask"), "x".repeat(101)).unwrap();
        assert!(f.read("D.ask", 100).is_err());
        // Writing over one replaces the link.
        symlink(&out, dir.join("A")).unwrap();
        f.put("A", b"value").unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "the owner's own");
        let m = std::fs::symlink_metadata(dir.join("A")).unwrap();
        assert!(m.is_file());
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        // The folder swapped for a link: still the first folder.
        std::fs::rename(&dir, t.path().join("moved")).unwrap();
        symlink(t.path(), &dir).unwrap();
        f.put("E", b"value").unwrap();
        assert!(t.path().join("moved/E").is_file() && !t.path().join("E").exists());
        assert_eq!(f.names().unwrap().len(), 6);
        f.remove("A").unwrap();
        f.remove("A").unwrap();
        assert!(!t.path().join("moved/A").exists());
    }
}
