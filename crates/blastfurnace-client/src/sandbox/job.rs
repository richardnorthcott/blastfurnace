// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! One run's work in a sandbox, whoever provides it: what goes in
//! ([`prepare`]) and what comes out ([`collect`]).
//!
//! The sandbox needs `sh`, `git`, `tar` and `base64`, and the agent. The
//! code is in `~/work`, a git repository of its own with no remote and no
//! credential. What the agent changed is worked out against a second, plain
//! repository beside it, so the agent's own commits don't matter.

use super::{Cmd, Provider, MAX_PIECE};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine as _;
use blastfurnace_proto::skill::SkillStatement;
use std::collections::{BTreeMap, HashMap};

/// The most code (a compressed archive) that goes into a sandbox.
pub const MAX_CODE: usize = 64 * 1024 * 1024;
/// The largest patch kept.
pub const MAX_PATCH: usize = MAX_PIECE;
/// The most files, and the largest one, that are pushed to a branch.
pub const MAX_FILES: usize = 500;
const MAX_FILE: usize = 1024 * 1024;
/// The most of the agent's output that is read.
const MAX_OUTPUT: usize = 60_000;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// What a run needs inside.
#[derive(Debug, Clone, Default)]
pub struct Job {
    /// Approved skills, their signatures already checked
    /// ([`crate::skills::verified`]).
    pub skills: Vec<(SkillStatement, BTreeMap<String, String>)>,
    /// A `.tar.gz` with one folder at the top.
    pub code: Option<Vec<u8>>,
    pub prompt: String,
    /// The agent: reads the prompt on stdin, prints its answer.
    pub command: String,
    /// What the agent needs in its environment (its AI's key).
    pub env: Vec<(String, String)>,
}

/// One file the agent changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    /// The blob it replaces, as git names it. Empty for a new file.
    pub old: String,
    /// Whether the file can be executed, and whether it could before.
    pub executable: bool,
    pub was_executable: bool,
    /// `None`: deleted.
    pub content: Option<Vec<u8>>,
}

/// What came out, checked.
#[derive(Debug, Clone, Default)]
pub struct Work {
    /// What the agent printed (the end of it, when it printed a lot).
    pub output: String,
    pub errors: String,
    /// The agent changed files.
    pub changed: bool,
    /// The changes, when all of them can be pushed.
    pub changes: Vec<Change>,
    /// Why they can't be pushed.
    pub unpushable: Option<String>,
    /// The changes as a patch, when it isn't too large or unsafe.
    pub patch: Option<Vec<u8>>,
}

/// A path inside the repository that is safe to write: relative, no `..`,
/// nothing of git's own, no control characters.
pub fn safe_path(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 1000
        && !p.contains(['\\', ':'])
        && !p.chars().any(char::is_control)
        && p.split('/').all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                // `.git` in every spelling that some file system takes for it.
                && !matches!(
                    c.trim_end_matches([' ', '.']).to_ascii_lowercase().as_str(),
                    ".git" | "git~1" | ".gitmodules"
                )
        })
}

/// A file that tells the forge to run something: pushing it would run the
/// sandbox's words outside it, with the repository's own secrets.
pub fn runs_outside(p: &str) -> bool {
    let l = p.to_ascii_lowercase();
    let in_dir = |d: &str| l.starts_with(d);
    in_dir(".github/workflows/")
        || in_dir(".github/actions/")
        || in_dir(".gitea/workflows/")
        || in_dir(".forgejo/workflows/")
        || in_dir(".circleci/")
        || in_dir(".buildkite/")
        || in_dir(".woodpecker/")
        || in_dir(".woodpecker.")
        || in_dir(".gitlab-ci")
        || in_dir(".gitlab/ci/")
        || l == "jenkinsfile"
        || l == "azure-pipelines.yml"
        || l == "bitbucket-pipelines.yml"
        || l == ".drone.yml"
        || l == ".travis.yml"
}

fn dir(p: &dyn Provider) -> String {
    format!("{}/.bf-job", p.home())
}

fn ok(p: &dyn Provider, id: &str, cmd: Cmd, what: &str) -> Result<String> {
    let out = p.run(id, &cmd)?;
    ensure!(
        out.code == 0,
        "couldn't {what} in the sandbox: {}",
        out.stderr.lines().last().unwrap_or("it failed").trim()
    );
    Ok(out.stdout)
}

const SETUP: &str = r#"set -eu
umask 022
J="$HOME/.bf-job"; W="$HOME/work"; B="$HOME/.bf-base"
cd "$J"
T="$(printf '\t')"
for d in .claude/skills .agents/skills; do
  while IFS="$T" read -r m p b; do
    f="$HOME/$d/$p"
    mkdir -p "$(dirname "$f")"
    printf %s "$b" | base64 -d > "$f"
    chmod "$m" "$f"
  done < skills
done
rm -rf "$W" "$B" skills
mkdir -p "$W"
if [ -f code.0000 ]; then
  cat code.* > code.tgz
  rm -f code.0*
  tar -xzf code.tgz -C "$W" --strip-components=1
  rm -f code.tgz
fi
g() { git -c core.hooksPath=/dev/null -c user.name=Blastfurnace -c user.email=blastfurnace@localhost -c commit.gpgsign=false "$@"; }
cd "$W"
g init -q .
g add -A -f
g commit -q --allow-empty -m "As it was before the run"
export GIT_DIR="$B" GIT_WORK_TREE="$W"
g init -q
g add -A -f
g commit -q --allow-empty -m "As it was before the run"
"#;

/// Puts everything in and starts the agent; answers its handle. Safe to
/// call again after a crash: it starts from nothing.
pub fn prepare(p: &dyn Provider, id: &str, job: &Job) -> Result<String> {
    let j = dir(p);
    ok(
        p,
        id,
        Cmd::new("rm -rf \"$HOME/.bf-job\" && mkdir -p \"$HOME/.bf-job\""),
        "make a folder",
    )?;
    let mut skills = String::new();
    for (st, files) in &job.skills {
        for e in &st.files {
            let text = files.get(&e.path).context("a skill's file is missing")?;
            skills.push_str(&format!(
                "{}\t{}/{}\t{}\n",
                if e.executable { "755" } else { "644" },
                st.name,
                e.path,
                B64.encode(text)
            ));
        }
    }
    put_pieces(p, id, &format!("{j}/skills.part"), skills.as_bytes())?;
    ok(
        p,
        id,
        Cmd::new("cd \"$HOME/.bf-job\" && cat skills.part.* > skills && rm -f skills.part.*"),
        "put the skills",
    )?;
    if let Some(code) = &job.code {
        ensure!(
            code.len() <= MAX_CODE,
            "invalid: the code is larger than {} MB packed",
            MAX_CODE >> 20
        );
        put_pieces(p, id, &format!("{j}/code"), code)?;
    }
    p.put(id, &format!("{j}/prompt"), job.prompt.as_bytes())?;
    ok(
        p,
        id,
        Cmd {
            timeout_s: 300,
            ..Cmd::new(SETUP)
        },
        "unpack the code",
    )?;
    p.start(
        id,
        &Cmd {
            script: format!(
                "echo $$ > \"$HOME/.bf-job/pid\"; cd \"$HOME/work\" && {{ {}\n}} < \"$HOME/.bf-job/prompt\" > \"$HOME/.bf-job/out\" 2> \"$HOME/.bf-job/err\"",
                job.command
            ),
            env: job.env.clone(),
            ..Default::default()
        },
    )
}

const END: &str = r#"read -r pid < "$HOME/.bf-job/pid" || exit 0
case "$pid" in ''|0|1|*[!0-9]*) exit 0 ;; esac
kids() {
  if [ -r /proc/self/stat ]; then
    for s in /proc/[0-9]*/stat; do
      l="$(cat "$s" 2>/dev/null)" || continue
      p="${l%% *}"
      set -- ${l##*) }
      echo "$p $2"
    done
  else
    ps -A -o pid=,ppid=
  fi
}
end() {
  for c in $(kids | while read -r p q; do if [ "$q" = "$1" ]; then echo "$p"; fi; done); do end "$c"; done
  kill -KILL "$1" 2>/dev/null
}
end "$pid"
exit 0
"#;

/// Ends the agent and what it started, so the work can be taken out.
pub fn end(p: &dyn Provider, id: &str, handle: &str) -> Result<()> {
    let inside = p.run(id, &Cmd::new(END)).map(|_| ());
    p.kill(id, handle).and(inside)
}

/// Writes `bytes` as `path.0000`, `path.0001`, … (at least one).
fn put_pieces(p: &dyn Provider, id: &str, path: &str, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        return p.put(id, &format!("{path}.0000"), b"");
    }
    for (i, piece) in bytes.chunks(MAX_PIECE).enumerate() {
        p.put(id, &format!("{path}.{i:04}"), piece)?;
    }
    Ok(())
}

const COLLECT: &str = r#"set -eu
J="$HOME/.bf-job"; W="$HOME/work"; B="$HOME/.bf-base"
tail -c 60000 "$J/out" > "$J/out.end" 2>/dev/null || : > "$J/out.end"
tail -c 4000 "$J/err" > "$J/err.end" 2>/dev/null || : > "$J/err.end"
export GIT_DIR="$B" GIT_WORK_TREE="$W"
cd "$W"
g() { git -c core.hooksPath=/dev/null -c core.quotepath=off "$@"; }
g add -A
g diff --cached --binary --no-renames --no-ext-diff --no-textconv --no-color HEAD > "$J/patch"
g diff --cached --raw -z --no-renames --abbrev=40 HEAD > "$J/raw"
: > "$J/blobs"
left=3000000
g diff --cached --raw --no-renames --abbrev=40 HEAD | while read -r _ mode _ new _; do
  case "$mode" in 100*) ;; *) continue ;; esac
  n="$(g cat-file -s "$new")"
  left=$((left - n))
  if [ "$left" -lt 0 ]; then break; fi
  printf '%s ' "$new" >> "$J/blobs"
  g cat-file blob "$new" | base64 | tr -d '\n' >> "$J/blobs"
  printf '\n' >> "$J/blobs"
done
"#;

/// Takes the work out: what the agent printed and what it changed.
pub fn collect(p: &dyn Provider, id: &str) -> Result<Work> {
    let j = dir(p);
    let done = ok(
        p,
        id,
        Cmd {
            timeout_s: 120,
            ..Cmd::new(COLLECT)
        },
        "take the work out",
    );
    let text = |name: &str, max: usize| {
        p.get(id, &format!("{j}/{name}"), max)
            .ok()
            .flatten()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string())
            .unwrap_or_default()
    };
    let mut w = Work {
        output: text("out.end", MAX_OUTPUT + 1000),
        errors: text("err.end", 5000),
        ..Default::default()
    };
    if let Err(e) = done {
        // Something is there, for all we know: say so rather than nothing.
        w.changed = true;
        w.unpushable = Some(format!("{e:#}"));
        return Ok(w);
    }
    let Some(raw) = p.get(id, &format!("{j}/raw"), MAX_PIECE)? else {
        w.changed = true;
        w.unpushable = Some("it changed too many files".into());
        return Ok(w);
    };
    w.changed = !raw.is_empty();
    if !w.changed {
        return Ok(w);
    }
    let blobs = p
        .get(id, &format!("{j}/blobs"), MAX_PIECE + 1024 * 1024)?
        .unwrap_or_default();
    match parse(&raw, &blobs) {
        Ok(Parsed::Good(c)) => w.changes = c,
        Ok(Parsed::PatchOnly(why)) => w.unpushable = Some(why),
        Err(e) => {
            // A path out of the repository: keep none of it.
            w.unpushable = Some(format!("{e:#}"));
            return Ok(w);
        }
    }
    w.patch = p.get(id, &format!("{j}/patch"), MAX_PATCH)?;
    Ok(w)
}

enum Parsed {
    Good(Vec<Change>),
    /// Safe, and only good as a patch; why.
    PatchOnly(String),
}

/// Reads git's raw list of changes and the new files. An error when a path
/// isn't safe.
fn parse(raw: &[u8], blobs: &[u8]) -> Result<Parsed> {
    let raw = std::str::from_utf8(raw).context("a file name isn't text")?;
    let mut contents: HashMap<&str, Vec<u8>> = HashMap::new();
    for l in std::str::from_utf8(blobs).unwrap_or("").lines() {
        if let Some((sha, b)) = l.split_once(' ') {
            if let Ok(b) = B64.decode(b) {
                contents.insert(sha, b);
            }
        }
    }
    let mut out = Vec::new();
    let mut why: Option<String> = None;
    let mut parts = raw.split('\0').filter(|x| !x.is_empty());
    while let Some(head) = parts.next() {
        let path = parts.next().context("the list of changes is cut off")?;
        let f: Vec<&str> = head.trim_start_matches(':').split(' ').collect();
        ensure!(f.len() == 5, "the list of changes can't be read");
        let hex = |x: &str| x.len() == 40 && x.bytes().all(|b| b.is_ascii_hexdigit());
        ensure!(hex(f[2]) && hex(f[3]), "the list of changes can't be read");
        if !safe_path(path) {
            bail!("it changed a file with an unsafe name, so nothing was kept");
        }
        if runs_outside(path) {
            why.get_or_insert(format!(
                "it changed {path}, which the forge would run; look at the patch and push it yourself"
            ));
        }
        if !matches!(f[0], "000000" | "100644" | "100755")
            || !matches!(f[1], "000000" | "100644" | "100755")
        {
            why.get_or_insert(format!("{path} is a link, not a plain file"));
            continue;
        }
        let gone = f[1] == "000000";
        let content = match (gone, contents.get(f[3])) {
            (true, _) => None,
            (false, Some(b)) if b.len() <= MAX_FILE => Some(b.clone()),
            _ => {
                why.get_or_insert(format!("{path} is too large to push"));
                continue;
            }
        };
        out.push(Change {
            path: path.to_string(),
            old: if f[0] == "000000" {
                String::new()
            } else {
                f[2].to_string()
            },
            executable: f[1] == "100755",
            was_executable: f[0] == "100755",
            content,
        });
        if out.len() > MAX_FILES {
            why.get_or_insert(format!("it changed more than {MAX_FILES} files"));
        }
    }
    Ok(match why {
        Some(w) => Parsed::PatchOnly(w),
        None => Parsed::Good(out),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_in_the_repository() {
        for p in [
            "a.txt",
            "src/lib.rs",
            "日本語/メモ.md",
            ".gitignore",
            "a..b/c",
        ] {
            assert!(safe_path(p), "{p}");
        }
        for p in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a//b",
            "./a",
            ".git/hooks/pre-commit",
            "a/.GIT/config",
            ".git./config",
            "git~1/config",
            "a\\b",
            "c:x",
            "a\nb",
            ".gitmodules",
        ] {
            assert!(!safe_path(p), "{p}");
        }
        assert!(runs_outside(".github/workflows/x.yml") && runs_outside(".gitlab-ci.yml"));
        assert!(runs_outside(".GitHub/Workflows/x.yml") && !runs_outside("src/ci.rs"));
    }

    #[test]
    fn a_hostile_list_of_changes() {
        let z = "0".repeat(40);
        let n = "a".repeat(40);
        let entry = |mode: &str, path: &str| format!(":000000 {mode} {z} {n} A\0{path}\0");
        let blob = format!("{n} {}\n", B64.encode("hi"));
        let good = parse(entry("100644", "a.txt").as_bytes(), blob.as_bytes()).unwrap();
        assert!(matches!(good, Parsed::Good(c) if c[0].content.as_deref() == Some(&b"hi"[..])));
        assert!(parse(entry("100644", "../a.txt").as_bytes(), blob.as_bytes()).is_err());
        assert!(parse(b":100644 nonsense\0a\0", b"").is_err());
        for (mode, path) in [
            ("120000", "link"),
            ("160000", "module"),
            ("100644", ".github/workflows/x.yml"),
        ] {
            let p = parse(entry(mode, path).as_bytes(), blob.as_bytes()).unwrap();
            assert!(matches!(p, Parsed::PatchOnly(_)), "{path}");
        }
        // The content is missing (too large to hand over).
        let p = parse(entry("100644", "a.bin").as_bytes(), b"").unwrap();
        assert!(matches!(p, Parsed::PatchOnly(_)));
    }
}
