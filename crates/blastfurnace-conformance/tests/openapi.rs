// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The server's OpenAPI description (`docs/reference/openapi.json`):
//! that it is what the code makes, that it doesn't break the previous
//! release's (`docs/reference/openapi-<version>.json`), and that the
//! reference server answers a sample of its routes as described.
//!
//! Regenerate the description with
//! `BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-conformance --test openapi`.
//! From 1.0, a breaking change fails here unless
//! `BLASTFURNACE_ALLOW_BREAKING=1` (a major version); before 1.0 it is
//! only listed, and `scripts/release.sh` stops on it unless given
//! `--allow-breaking`.

use blastfurnace_conformance::{openapi, openapi_diff, openapi_live};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn generated() -> serde_json::Value {
    openapi::generate(&root(), env!("CARGO_PKG_VERSION")).0
}

#[test]
fn openapi_json_is_current() {
    let (spec, cov) = openapi::generate(&root(), env!("CARGO_PKG_VERSION"));
    println!("{cov:#?}");
    let text = openapi::to_text(&spec);
    let file = root().join(openapi::OPENAPI_JSON);
    if std::env::var_os("BLASTFURNACE_WRITE_DOCS").is_some() {
        std::fs::write(&file, &text).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(
        on_disk == text,
        "{} is stale; regenerate it with\n  BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-conformance --test openapi",
        openapi::OPENAPI_JSON
    );
    // Every route of the server is in it, each handler found.
    assert!(cov.operations >= 400, "{cov:?}");
    assert_eq!(cov.unresolved_handlers, 0, "{cov:?}");
}

#[test]
fn openapi_doesnt_break_the_previous_release() {
    let dir = root().join("docs/reference");
    let version = env!("CARGO_PKG_VERSION");
    let Some((prev, path)) = openapi_diff::previous_release(&dir, version) else {
        println!("no earlier openapi-<version>.json to compare with");
        return;
    };
    let old: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let found = openapi_diff::breaking(&old, &generated());
    // Before 1.0 a minor version may break the API (docs/RELEASING.md):
    // the breaks are listed here and scripts/release.sh asks for
    // --allow-breaking. From 1.0 they fail every check.
    let pre_1 = version.starts_with("0.");
    if pre_1 || std::env::var_os("BLASTFURNACE_ALLOW_BREAKING").is_some() {
        println!(
            "{} breaking change(s) from {prev}, allowed:\n{}",
            found.len(),
            found.join("\n")
        );
        return;
    }
    assert!(
        found.is_empty(),
        "{} breaking change(s) from {prev} to {version}:\n  {}\n\
         Keep the old routes and fields working, or for a major version \
         set BLASTFURNACE_ALLOW_BREAKING=1 (scripts/release.sh --allow-breaking).",
        found.len(),
        found.join("\n  ")
    );
}

fn start_server() -> (String, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "OpenAPI".into(),
            open_registration: true,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: None,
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
    let token = srv
        .with_store(|s| blastfurnace_server::setup::issue_at(s, blastfurnace_proto::now_ms()))
        .unwrap();
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(srv, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), dir, token)
}

#[test]
fn reference_server_answers_as_described() {
    let (url, _dir, token) = start_server();
    let o = openapi_live::check(&url, &generated(), 80, Some(&token)).unwrap();
    println!(
        "checked:\n  {}\nunavailable:\n  {}",
        o.checked.join("\n  "),
        o.unavailable.join("\n  ")
    );
    assert!(o.problems.is_empty(), "{}", o.problems.join("\n"));
    assert!(
        o.checked.len() >= 20,
        "only {} routes checked",
        o.checked.len()
    );
}
