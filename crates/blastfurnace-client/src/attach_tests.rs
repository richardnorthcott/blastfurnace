// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: files uploaded in pieces, attached to a post and a comment,
//! read by members (whole and in ranges) and no one else, kept encrypted,
//! and gone with their post; incomplete uploads and unattached files
//! expire; hash mismatches and oversized files are refused.

use crate::tests::{client, err, ok};
use crate::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// A server with its own data folder; answers its address, the server and
/// the folder.
fn start() -> (String, blastfurnace_server::Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "test".into(),
            open_registration: true,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: Some(dir.path().join("data")),
            signpost: false,
            signpost_keys: vec![],
        },
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    crate::tests::note_setup(&srv, &format!("http://{addr}"));
    let s2 = srv.clone();
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(s2, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), srv, dir)
}

fn register(c: &Client, url: &str, handle: &str) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": "correct horse battery"}),
    );
}

/// Bytes that don't repeat, so a window of them is a fair probe.
fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> String {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p.to_string_lossy().to_string()
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|r| {
            r.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect()
        })
        .unwrap_or_default()
}

fn sha(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn files_go_up_in_pieces_and_only_members_read_them_until_the_post_goes() {
    let (url, srv, sd) = start();
    let blobs = sd.path().join("data/attachments/blobs");
    let uploads = sd.path().join("data/attachments/uploads");
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let mia = client(&dir, "mia");
    register(&aiko, &url, "aiko");
    register(&ken, &url, "ken");
    register(&mia, &url, "mia");
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "launch", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));

    // A binary file of three pieces (900 KiB each).
    let big = noise(2_300_000, 7);
    let big_path = write(dir.path(), "render.bin", &big);
    let up = ok(
        &aiko,
        json!({"action": "file_upload", "local_file": big_path}),
    );
    let file = up["file"].clone();
    assert_eq!(file["size"], big.len() as u64, "{up}");
    assert_eq!(file["sha256"], sha(&big));
    assert_eq!(file["name"], "render.bin");
    assert_eq!(file["mime"], "application/octet-stream");
    assert!(file["id"].as_str().unwrap().starts_with("f_"));
    // Kept encrypted: no stretch of the file is on the disk as it is.
    let on_disk = files_in(&blobs);
    assert_eq!(on_disk.len(), 1, "{on_disk:?}");
    let raw = std::fs::read(&on_disk[0]).unwrap();
    assert!(raw.len() > big.len());
    for at in [0, 100_000, 1_000_000, 2_299_900] {
        assert!(!contains(&raw, &big[at..at + 64]), "plaintext at {at}");
    }
    assert!(!on_disk[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .contains(&sha(&big)));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(&blobs).unwrap().permissions().mode();
        assert_eq!(m & 0o077, 0, "the blob folder is owner-only");
    }
    assert!(files_in(&uploads).is_empty(), "the upload is cleared");

    // The same content again is a new file sharing the blob.
    let again = ok(
        &aiko,
        json!({"action": "file_upload", "local_file": big_path}),
    )["file"]
        .clone();
    assert_ne!(again["id"], file["id"]);
    assert_eq!(files_in(&blobs).len(), 1);

    // On a post, and a text file on Ken's comment.
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Renders", "body": "Here", "files": [file]}),
    );
    let post_id = post["post"].as_str().unwrap().to_string();
    assert_eq!(post["files"][0]["file"]["id"], file["id"], "{post}");
    let notes = b"Line one\nLine two\n".to_vec();
    let notes_path = write(dir.path(), "notes.txt", &notes);
    ok(&ken, json!({"action": "sync"}));
    let com = ok(
        &ken,
        json!({"action": "comment", "post": post_id, "body": "Notes", "files": [notes_path]}),
    );
    let comment_id = com["comment"].as_str().unwrap().to_string();
    let notes_file = com["files"][0]["file"].clone();
    assert_eq!(notes_file["mime"], "text/plain", "{com}");
    assert_eq!(files_in(&blobs).len(), 2);

    // Ken can't attach to Aiko's post, nor attach her file he can't read.
    let e = err(
        &ken,
        json!({"action": "attach", "target": post_id, "file": notes_file}),
    );
    assert!(e["error"].as_str().unwrap().contains("author"), "{e}");
    let e = err(
        &ken,
        json!({"action": "attach", "target": comment_id, "file": again}),
    );
    assert!(e["error"].as_str().unwrap().contains("no such file"), "{e}");

    // Both replicas list them.
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post_id}));
    let att = tree["attachments"].as_array().unwrap();
    assert_eq!(att.len(), 2, "{tree}");
    assert_eq!(att[0]["target"], post_id.as_str());
    assert_eq!(att[1]["target"], comment_id.as_str());
    assert_eq!(att[1]["post"], post_id.as_str());
    let listed = ok(&ken, json!({"action": "attachments", "space": space}));
    assert_eq!(listed["files"].as_array().unwrap().len(), 2, "{listed}");

    // A member reads it whole, and in a range across a chunk boundary.
    let out = tempfile::tempdir().unwrap();
    let got = ok(
        &ken,
        json!({"action": "file_download", "file": file["id"], "to": out.path().to_string_lossy()}),
    );
    assert_eq!(got["verified"], true, "{got}");
    assert_eq!(std::fs::read(got["path"].as_str().unwrap()).unwrap(), big);
    assert!(got["path"].as_str().unwrap().ends_with("render.bin"));
    let part = out.path().join("part.bin");
    let got = ok(
        &ken,
        json!({"action": "file_download", "file": file["id"], "to": part.to_string_lossy(), "range": "bytes=65500-65599"}),
    );
    assert_eq!(
        got["range"],
        format!("bytes 65500-65599/{}", big.len()),
        "{got}"
    );
    assert_eq!(std::fs::read(&part).unwrap(), &big[65500..65600]);
    let text = ok(
        &aiko,
        json!({"action": "file_download", "file": notes_file["id"], "text": true}),
    );
    assert_eq!(text["text"], "Line one\nLine two\n", "{text}");
    assert_eq!(text["untrusted"], true);

    // Raw: download headers keep it a download.
    let token = ken.session().unwrap().unwrap().token;
    let http = crate::tests::http();
    let r = http
        .get(format!(
            "{url}/v1/files/{}",
            notes_file["id"].as_str().unwrap()
        ))
        .bearer_auth(&token)
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    let h = r.headers();
    assert_eq!(h["content-type"], "text/plain");
    assert!(h["content-disposition"]
        .to_str()
        .unwrap()
        .starts_with("attachment; filename=\"notes.txt\""));
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert!(h["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("sandbox"));
    let r = http
        .get(format!(
            "{url}/v1/files/{}",
            notes_file["id"].as_str().unwrap()
        ))
        .bearer_auth(&token)
        .header("range", "bytes=500-")
        .send()
        .unwrap();
    assert_eq!(r.status(), 416);

    // Someone outside the space can't.
    ok(&mia, json!({"action": "sync"}));
    let e = err(
        &mia,
        json!({"action": "file_download", "file": file["id"], "to": out.path().join("m").to_string_lossy()}),
    );
    assert!(e["error"].as_str().unwrap().contains("not found"), "{e}");
    err(
        &mia,
        json!({"action": "file_info", "file": notes_file["id"]}),
    );
    let mine = ok(&mia, json!({"action": "attachments"}));
    assert!(mine["files"].as_array().unwrap().is_empty(), "{mine}");

    // A wrong hash is refused, and the upload goes.
    let atoken = aiko.session().unwrap().unwrap().token;
    let r: Value = http
        .post(format!("{url}/v1/files/uploads"))
        .bearer_auth(&atoken)
        .body(b"hello".to_vec())
        .send()
        .unwrap()
        .json()
        .unwrap();
    let id = r["upload"].as_str().unwrap().to_string();
    let r = http
        .post(format!("{url}/v1/files/uploads/{id}/finish"))
        .bearer_auth(&atoken)
        .json(&json!({"sha256": sha(b"hellp"), "name": "h.txt"}))
        .send()
        .unwrap();
    assert_eq!(r.status(), 400);
    let body: Value = r.json().unwrap();
    assert!(
        body["error"].as_str().unwrap().contains("SHA-256"),
        "{body}"
    );
    assert!(files_in(&uploads).is_empty());
    // A web page posing as a picture is refused too.
    let page = write(dir.path(), "cat.png", b"<svg onload=alert(1)></svg>");
    let e = err(
        &aiko,
        json!({"action": "file_upload", "local_file": page, "mime": "image/png"}),
    );
    assert!(e["error"].as_str().unwrap().contains("SVG"), "{e}");

    // Deleting the post ends access, and its files go.
    ok(&aiko, json!({"action": "delete", "target": post_id}));
    ok(&ken, json!({"action": "sync"}));
    let e = err(
        &ken,
        json!({"action": "file_download", "file": file["id"], "to": out.path().join("x").to_string_lossy()}),
    );
    assert!(e["error"].as_str().unwrap().contains("not found"), "{e}");
    err(
        &ken,
        json!({"action": "file_info", "file": notes_file["id"]}),
    );
    let tree = ok(&ken, json!({"action": "tree", "post": post_id}));
    assert!(tree["attachments"].as_array().unwrap().is_empty(), "{tree}");
    let now = blastfurnace_proto::now_ms();
    blastfurnace_server::attachments::sweep(&srv, now).unwrap();
    // Only the unattached copy's blob is left.
    assert_eq!(files_in(&blobs).len(), 1);
    ok(&aiko, json!({"action": "file_info", "file": again["id"]}));

    // An incomplete upload and the unattached file expire after a day.
    http.post(format!("{url}/v1/files/uploads"))
        .bearer_auth(&atoken)
        .body(b"half".to_vec())
        .send()
        .unwrap();
    assert_eq!(files_in(&uploads).len(), 1);
    blastfurnace_server::attachments::sweep(
        &srv,
        now + blastfurnace_server::attachments::TTL + 60_000,
    )
    .unwrap();
    assert!(files_in(&uploads).is_empty());
    assert!(files_in(&blobs).is_empty());
    err(&aiko, json!({"action": "file_info", "file": again["id"]}));

    // Over the server's limit is refused.
    ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"upload_limit_mb": 1, "file_limit_mb": 1}}),
    );
    let huge = write(dir.path(), "huge.bin", &noise(1_500_000, 9));
    let e = err(&aiko, json!({"action": "file_upload", "local_file": huge}));
    assert!(e["error"].as_str().unwrap().contains("too big"), "{e}");
    assert!(files_in(&uploads).is_empty());
}

#[test]
fn a_file_becomes_a_library_item() {
    let (url, _srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko");
    register(&ken, &url, "ken");
    let p = write(dir.path(), "manual.pdf", b"%PDF-1.7\n%...\n");
    let r = ok(
        &aiko,
        json!({"action": "library_file", "local_file": p, "path": "Manuals/Press.md"}),
    );
    assert_eq!(r["file"]["mime"], "application/pdf", "{r}");
    // Anyone on the server reads the Manuals shelf, so Ken reads the file.
    let info = ok(
        &ken,
        json!({"action": "file_info", "file": r["file"]["id"]}),
    );
    assert_eq!(info["library"], json!(["Manuals/Press.md"]), "{info}");
    let doc = ok(
        &ken,
        json!({"action": "library_read", "path": "Manuals/Press.md"}),
    );
    assert!(doc.to_string().contains("blastfurnace-file:f_"), "{doc}");
}

#[test]
fn the_cli_style_upload_attaches_to_a_post() {
    let (url, _srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko");
    let space = ok(&aiko, json!({"action": "create_space", "name": "s"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "T"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let p = write(dir.path(), "a.png", &{
        let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        v.extend(32u32.to_be_bytes());
        v.extend(16u32.to_be_bytes());
        v.extend([0u8; 20]);
        v
    });
    let r = ok(
        &aiko,
        json!({"action": "file_upload", "local_file": p, "post": post}),
    );
    assert_eq!(r["file"]["width"], 32, "{r}");
    assert_eq!(r["file"]["height"], 16);
    assert!(r["attached"]["event"].is_string());
    ok(&aiko, json!({"action": "sync"}));
    let listed = ok(&aiko, json!({"action": "attachments", "post": post}));
    assert_eq!(listed["files"][0]["file"]["mime"], "image/png", "{listed}");
    // Taking it off.
    ok(
        &aiko,
        json!({"action": "attach", "target": post, "file": r["file"], "off": true}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let listed = ok(&aiko, json!({"action": "attachments", "post": post}));
    assert!(listed["files"].as_array().unwrap().is_empty(), "{listed}");
}
