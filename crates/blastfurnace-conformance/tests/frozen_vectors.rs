// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Test vectors frozen from released builds (`docs/spec/vectors-X.Y.Z.json`)
//! must keep checking with today's code: a change that stops old events,
//! keys, signatures or anchors verifying fails here. They are never
//! regenerated or edited; a release adds its own copy.

#[test]
fn frozen_vectors_from_released_builds_still_check() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec");
    let mut n = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if !(name.starts_with("vectors-") && name.ends_with(".json")) {
            continue;
        }
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let count = blastfurnace_conformance::vectors::verify(&v)
            .unwrap_or_else(|e| panic!("{name} no longer checks: {e:#}"));
        println!("{name}: {count:?}");
        n += 1;
    }
    assert!(n >= 1, "no frozen vectors in {}", dir.display());
}
