// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use blastfurnace_proto::keys::DeviceKey;

struct Setup {
    _t: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    key_at: Place,
    key: Key,
}

/// A server with a post, a log, an attachment and a connector's library.
fn setup() -> Setup {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let data = root.join("data");
    let mut s = keys::open(&data, None).unwrap();
    crate::db::migrate(&s).unwrap();
    crate::db::audit(&s, "cli", "one", "").unwrap();
    crate::db::audit(&s, "cli", "two", "").unwrap();
    let a = crate::db::create_account(&s, "aiko", "Aiko", None, true, false).unwrap();
    let dk = DeviceKey::generate();
    let dev = crate::db::register_device(&s, &a.id, &dk.public().to_b64(), "Mac").unwrap();
    let ev = blastfurnace_proto::Event::new(
        &blastfurnace_proto::new_id("s"),
        &a.id,
        &dev,
        serde_json::from_value(json!({"type": "space_create", "name": "Studio"})).unwrap(),
    );
    s.host_apply(&ev.sign(&dk)).unwrap();
    // A blob the database knows, and one library with its own key.
    let blob = "ab".repeat(32);
    std::fs::create_dir_all(data.join("attachments/blobs")).unwrap();
    std::fs::write(data.join("attachments/blobs").join(&blob), b"sealed").unwrap();
    std::fs::create_dir_all(data.join("attachments/uploads")).unwrap();
    std::fs::write(data.join("attachments/uploads/fu_1"), b"half").unwrap();
    s.conn()
        .execute(
            "INSERT INTO srv_att_blobs(name, size, key, created_at) VALUES (?1, 6, 'k', 1)",
            [&blob],
        )
        .unwrap();
    std::fs::create_dir_all(data.join("logs/2026-12-22")).unwrap();
    std::fs::write(data.join("logs/2026-12-22/ai-1.plog"), b"sealed").unwrap();
    let lib = keys::new_key();
    s.conn()
        .execute(
            "INSERT INTO srv_connectors(id, account, client, name, device, library_key, created_at)
             VALUES ('cn_1', ?1, 'c', 'Assistant', 'd', ?2, 1)",
            [&a.id, &hex::encode(&lib[..])],
        )
        .unwrap();
    Store::open(&data.join("connectors/cn_1/library.db"), &lib)
        .unwrap()
        .meta_set("mine", "yes")
        .unwrap();
    let key_at = Place::File(root.join("safe/backup.key"));
    let key = keys::new_key();
    keys::write(For::Backup, &key_at, &key).unwrap();
    Setup {
        _t: t,
        root,
        data,
        key_at,
        key,
    }
}

#[test]
fn a_backup_is_checked_and_restored() {
    let x = setup();
    // The server goes on: its database is open meanwhile.
    let live = keys::open(&x.data, None).unwrap();
    let to = x.root.join("backups");
    let e = make(&x.data, None, &to, &x.key_at, false).err().unwrap();
    assert!(e.to_string().contains("same disk"), "{e}");
    let m = make(&x.data, None, &to, &x.key_at, true).unwrap();
    live.meta_set("after", "yes").unwrap();

    // Neither the server's key nor any key is in it.
    let own = keys::read(For::Server(&x.data), &Place::Data).unwrap();
    assert!(Store::open(&m.folder.join(keys::DB), &own).is_err());
    let mut all = vec![];
    walk(&m.folder, "", &mut all).unwrap();
    assert!(
        !all.iter()
            .any(|p| p.ends_with("db.key") || p.contains("uploads")),
        "{all:?}"
    );
    assert_eq!(all.len(), m.files + 1);

    let c = verify(&m.folder, &x.key).unwrap();
    assert_eq!((c.events, c.attachments), (1, 1));
    assert!(c.audit_entries >= 2);
    assert!(verify(&m.folder, &own)
        .unwrap_err()
        .to_string()
        .contains("another key"));
    note_checked(&live, &c).unwrap();
    assert!(status(&live).unwrap()["checked_at"].is_i64());

    // Into a new folder, under a key somewhere else.
    let there = x.root.join("again");
    let place = Place::File(x.root.join("safe/server.key"));
    assert_eq!(restore(&m.folder, &x.key, &there, &place).unwrap(), c);
    let s = keys::open(&there, None).unwrap();
    assert_eq!(s.account_by_handle("aiko").unwrap().unwrap().name, "Aiko");
    assert_eq!(s.meta_get("after").unwrap(), None);
    assert!(Store::open(&there.join(keys::DB), &x.key).is_err());
    let libs = side_databases(&s, &there).unwrap();
    assert_eq!(libs.len(), 1);
    let lib = Store::open(&there.join(&libs[0].0), &libs[0].1).unwrap();
    assert_eq!(lib.meta_get("mine").unwrap().as_deref(), Some("yes"));
    // Never over anything.
    assert!(restore(&m.folder, &x.key, &there, &place).is_err());
}

#[test]
fn a_backup_that_was_touched_is_refused() {
    let x = setup();
    let m = make(&x.data, None, &x.root.join("b"), &x.key_at, true).unwrap();
    let why = || verify(&m.folder, &x.key).unwrap_err().to_string();
    let log = m.folder.join("logs/2026-12-22/ai-1.plog");
    std::fs::write(&log, b"seeled").unwrap();
    assert!(why().contains("ai-1.plog"), "{}", why());
    std::fs::write(&log, b"sealed").unwrap();
    std::fs::write(m.folder.join("extra"), b"x").unwrap();
    assert!(why().contains("aren't on its list"), "{}", why());
    std::fs::remove_file(m.folder.join("extra")).unwrap();
    // The list changed to match.
    let list = m.folder.join(MANIFEST);
    let mut l: Manifest = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    let gone = l
        .files
        .iter()
        .position(|f| f.path.starts_with("logs/"))
        .unwrap();
    l.files.remove(gone);
    std::fs::remove_file(&log).unwrap();
    std::fs::write(&list, serde_json::to_vec(&l).unwrap()).unwrap();
    assert!(why().contains("list was changed"), "{}", why());
}

#[test]
fn the_backup_key_stays_apart() {
    let x = setup();
    let to = x.root.join("b");
    let why = |to: &Path, k: &Place| make(&x.data, None, to, k, true).err().unwrap().to_string();
    assert!(why(&to, &Place::Data).contains("key of its own"));
    assert!(why(&to, &Place::File(to.join("k"))).contains("folder"));
    assert!(why(&to, &Place::File(x.data.join("k"))).contains("folder"));
    assert!(why(&x.data.join("b"), &x.key_at).contains("inside the data folder"));
    // The server's own key, copied elsewhere, is no backup key.
    let own = keys::read(For::Server(&x.data), &Place::Data).unwrap();
    let copy = Place::File(x.root.join("safe/copy"));
    keys::write(For::Backup, &copy, &own).unwrap();
    assert!(why(&to, &copy).contains("server's own key"));
    assert!(!to.exists() || std::fs::read_dir(&to).unwrap().next().is_none());
}
