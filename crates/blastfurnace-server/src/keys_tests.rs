// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

fn folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let (data, away) = (t.path().join("data"), t.path().join("away"));
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&away).unwrap();
    (t, data, away)
}

fn at(p: &Path) -> Place {
    Place::File(p.to_path_buf())
}

#[test]
fn places_read_back_as_written() {
    for t in [
        "data",
        "env",
        "file:/run/secrets/db_key",
        "keychain",
        "keychain:/Library/Keychains/System.keychain",
        "systemd:blastfurnace-db-key",
        "aws-kms:arn:aws:kms:eu-west-1:1:key/a-b@/etc/blastfurnace/db.key.wrapped",
        "gcp-kms:projects/p/locations/l/keyRings/r/cryptoKeys/k@/etc/wrapped",
        "azure-kms:https://v.vault.azure.net/keys/k/1@/etc/wrapped",
    ] {
        assert_eq!(Place::parse(t).unwrap().to_string(), t);
    }
    assert_eq!(
        Place::parse("systemd").unwrap().to_string(),
        "systemd:blastfurnace-db-key"
    );
    for t in [
        "",
        "file",
        "file:relative",
        "data:x",
        "systemd:../x",
        "aws-kms:k",
        "aws-kms:--x@/y",
        "vault:x",
        "gcp-kms:k@relative",
    ] {
        assert!(Place::parse(t).is_err(), "{t}");
    }
}

#[test]
fn keys_in_any_usual_form() {
    use base64::Engine;
    let k = new_key();
    let hexed = format!("{}\n", hex::encode(&k[..]));
    let b64 = base64::engine::general_purpose::STANDARD.encode(&k[..]);
    for v in [&k[..], hexed.as_bytes(), b64.as_bytes()] {
        assert!(from_text(v).unwrap() == k);
    }
    assert!(from_text(b"short").is_err());
    assert!(from_text(&[]).is_err());
}

#[test]
fn a_new_server_makes_a_key_and_an_old_one_never_does() {
    let (_t, data, away) = folders();
    drop(open(&data, None).unwrap());
    assert!(data.join("db.key").exists());
    assert_eq!(described(&data, &Place::Data)["beside_database"], true);
    // The key gone, the data there: say so, make nothing.
    std::fs::rename(data.join("db.key"), away.join("k")).unwrap();
    assert!(open(&data, None).is_err());
    assert!(!data.join("db.key").exists());
    // From where it is now.
    let p = at(&away.join("k"));
    drop(open(&data, Some(&p.to_string())).unwrap());
    assert_eq!(described(&data, &p)["beside_database"], false);
    // A link out of the way is still in the folder it points to.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&data, away.join("link")).unwrap();
        assert!(at(&away.join("link/db.key")).inside(&data, &data));
    }
}

#[cfg(unix)]
#[test]
fn a_key_others_can_read_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let (_t, data, away) = folders();
    let p = away.join("k");
    write(For::Server(&data), &at(&p), &new_key()).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    let e = read(For::Server(&data), &at(&p)).unwrap_err().to_string();
    assert!(e.contains("chmod 600"), "{e}");
}

#[test]
fn moving_a_key() {
    let (_t, data, away) = folders();
    let s = open(&data, None).unwrap();
    crate::db::migrate(&s).unwrap();
    s.meta_set("here", "yes").unwrap();
    drop(s);
    let first = read(For::Server(&data), &Place::Data).unwrap();

    // Another key is never replaced.
    let taken = at(&away.join("taken"));
    write(For::Server(&data), &taken, &new_key()).unwrap();
    assert!(move_key(&data, None, &taken, false).is_err());
    assert!(data.join("db.key").exists());

    let one = at(&away.join("one"));
    let m = move_key(&data, None, &one, false).unwrap();
    assert_eq!((m.from, m.new_key), (Place::Data, false));
    assert!(!data.join("db.key").exists());
    // Found without being told.
    assert_eq!(place(&data, None).unwrap(), one);
    let s = open(&data, None).unwrap();
    assert_eq!(s.meta_get("here").unwrap().as_deref(), Some("yes"));

    // A new key only while nothing else has the database.
    let two = at(&away.join("two"));
    s.meta_set("in", "use").unwrap();
    let e = move_key(&data, None, &two, true).err().unwrap().to_string();
    assert!(e.contains("stop the server"), "{e}");
    drop(s);
    std::fs::remove_file(away.join("two")).unwrap();
    move_key(&data, None, &two, true).unwrap();
    assert!(Store::open(&data.join(DB), &first).is_err());
    let s = open(&data, None).unwrap();
    assert_eq!(s.meta_get("here").unwrap().as_deref(), Some("yes"));
    assert!(crate::db::verify_audit(&s).unwrap() >= 2);
}

#[test]
fn a_move_cut_short_still_opens() {
    let (_t, data, away) = folders();
    drop(open(&data, None).unwrap());
    let next = at(&away.join("next"));
    let k = new_key();
    write(For::Server(&data), &next, &k).unwrap();
    set_note(&data, NEXT, &next).unwrap();
    // Stopped before the database changed: the old key opens it.
    let s = open(&data, None).unwrap();
    // And after: the new one does, and is noted.
    s.rekey(&k).unwrap();
    drop(s);
    drop(open(&data, None).unwrap());
    assert_eq!(place(&data, None).unwrap(), next);
    assert!(!data.join(NEXT).exists());
}

/// The real Keychain tool, on a keychain made for the test.
/// `cargo test -p blastfurnace-server --lib keychain -- --ignored`
#[cfg(target_os = "macos")]
#[test]
#[ignore = "makes and removes a keychain file"]
fn a_key_in_a_keychain() {
    let (_t, data, away) = folders();
    let chain = away.join("test \"one\".keychain-db");
    let name = chain.display().to_string();
    run(
        SECURITY,
        &["create-keychain", "-p", "for a test", &name],
        b"",
    )
    .unwrap();
    let p = Place::Keychain(Some(chain));
    let (k, b) = (new_key(), new_key());
    let put = write(For::Server(&data), &p, &k).and_then(|_| write(For::Backup, &p, &b));
    let got = (read(For::Server(&data), &p), read(For::Backup, &p));
    let again = write(For::Server(&data), &p, &new_key());
    run(SECURITY, &["delete-keychain", &name], b"").unwrap();
    put.unwrap();
    assert!(got.0.unwrap() == k && got.1.unwrap() == b);
    assert!(again.is_err(), "another key was replaced");
}

#[cfg(unix)]
#[test]
fn a_programs_output_and_its_errors() {
    assert_eq!(&run("/bin/cat", &[], b"hello").unwrap()[..], b"hello");
    let e = run("/bin/sh", &["-c", "echo why >&2; exit 3"], b"").unwrap_err();
    assert!(e.to_string().contains("why"), "{e}");
    assert!(run("/no/such/program", &[], b"").is_err());
}
