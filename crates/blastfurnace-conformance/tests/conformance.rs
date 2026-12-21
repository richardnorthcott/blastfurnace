// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Runs the whole conformance suite against the reference server, and checks
//! that the spec's test vectors are still what the code makes.

use blastfurnace_conformance::{run, vectors, Options, Status};

/// A fresh server and its setup token, as an operator would read it from
/// the server's data folder.
fn start_server() -> (String, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "Conformance".into(),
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
fn reference_server_passes_the_suite() {
    let (url, _dir, token) = start_server();
    let (peer, _dir2, peer_token) = start_server();
    let mut opts = Options::new(&url);
    opts.rate_limits = true;
    // A busy machine can take longer than a real server should.
    opts.timeout = std::time::Duration::from_secs(120);
    opts.peer = Some(peer);
    opts.setup_token = Some(token);
    opts.peer_setup_token = Some(peer_token);
    let report = run(&opts);
    let text = report.to_text();
    println!("{text}");
    for c in &report.checks {
        assert!(
            matches!(c.status, Status::Pass),
            "{} ({}) did not pass: {:?} {}\n\n{text}",
            c.id,
            c.section,
            c.status,
            c.detail
        );
    }
    assert!(report.checks.len() >= 100, "{text}");
    for id in [
        "errors.json-body",
        "sync.malformed-in-batch",
        "limits.sign-in",
        "federation.unsigned",
        "federation.replicate",
        "files.upload",
        "files.attach",
        "files.download",
        "files.active-types",
        "floor.runs",
        "e2ee.unsealed",
        "e2ee.key-packages",
        "skills.not-served-before-approval",
        "hub.status",
        "weld.status",
        "t3code.status",
        "files.upload-single",
        "cards.links",
        "integrations.rest-writes",
        "space_hooks.signature",
        "mail.inbound",
        "apps.interaction",
        "community.join",
        "voice.signal",
        "voice.ice",
        "roles.deny-enforced",
        "automod.keyword",
        "polls.vote-once",
        "pins.members",
        "status.set",
        "scheduled.cancel",
        "unfurl.private",
        "receipts.default-off",
        "space_export.job",
        "federation.files",
        "federation.fork-link",
    ] {
        assert!(report.checks.iter().any(|c| c.id == id), "{id} ran");
    }
    assert!(report.passed());
    let j = report.to_json();
    assert_eq!(j["summary"]["fail"], 0);
    assert!(j["checks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["section"].as_str().is_some_and(|s| !s.is_empty())));
}

#[test]
fn spec_vectors_match_the_code() {
    let file = include_str!("../../../docs/spec/vectors.json");
    let on_disk: serde_json::Value = serde_json::from_str(file).unwrap();
    let made = vectors::generate();
    assert!(
        on_disk == made,
        "docs/spec/vectors.json is out of date: regenerate it with\n  cargo run -p blastfurnace-conformance -- --vectors > docs/spec/vectors.json"
    );
    let n = vectors::verify(&on_disk).unwrap();
    assert!(n > 10);
}

#[test]
fn vector_checks_catch_a_changed_byte() {
    let mut v = vectors::generate();
    v["events"][1]["signed"]["event"]["op"]["title"] = "Build passes on main".into();
    assert!(vectors::verify(&v).is_err());
    let mut v = vectors::generate();
    v["canonical_json"][1]["canonical"] = r#"{"":6,"B":5,"_":4,"a":3,"é":1,"aa":2}"#.into();
    assert!(vectors::verify(&v).is_err());
}
