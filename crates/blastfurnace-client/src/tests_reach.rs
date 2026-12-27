// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Ways to the server (feature `reach`): what is made for a Tailscale
//! network, and a device going on by whichever way works.

use crate::tests::{client, err, ok};
use crate::tests_onboarding::server;
use blastfurnace_server::reach::Tailnet;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const TS: &str = "https://forge.tail1234.ts.net:8640";

fn on(url: &str) -> Tailnet {
    Tailnet {
        url: Some(url.into()),
        state: "on".into(),
        detail: String::new(),
    }
}

fn why(v: &Value, part: &str) {
    assert!(v["error"].as_str().unwrap_or("").contains(part), "{v}");
}

#[test]
fn links_codes_and_connectors_for_a_tailnet() {
    let sv = server();
    let aiko = sv.admin();
    // Not on one yet: said plainly, with what to do for an admin.
    sv.srv.set_tailnet(Tailnet {
        url: None,
        state: "no_certificates".into(),
        detail: "HTTPS certificates are off".into(),
    });
    let v = ok(&aiko, json!({"action": "reach"}));
    assert_eq!(v["tailscale"]["on"], false);
    assert!(v["tailscale"]["fix"].as_str().unwrap().contains("DNS page"));
    assert_eq!(v["ways"].as_array().unwrap().len(), 1);
    for a in ["pair_start", "connector_url", "invite_link"] {
        why(
            &err(&aiko, json!({"action": a, "via": "tailscale"})),
            "isn't on a Tailscale network",
        );
    }

    sv.srv.set_tailnet(on(TS));
    let v = ok(&aiko, json!({"action": "reach"}));
    assert_eq!(v["ways"][1]["url"], TS, "{v}");
    assert_eq!(v["now"]["via"], "public");
    let l = ok(&aiko, json!({"action": "invite_link", "via": "tailscale"}));
    assert!(l["link"].as_str().unwrap().starts_with(TS), "{l}");
    assert_eq!(l["needs"], "tailscale");
    let l = ok(&aiko, json!({"action": "invite_link", "via": "public"}));
    assert!(l["link"].as_str().unwrap().starts_with(&sv.url));
    assert!(l["needs"].is_null());
    let c = ok(
        &aiko,
        json!({"action": "connector_url", "via": "tailscale"}),
    );
    assert_eq!(c["url"], format!("{TS}/mcp"));
    // This client is on the server's own machine: a code for that address
    // would be no use to a phone.
    let p = ok(&aiko, json!({"action": "pair_start"}));
    assert!(
        p["url"].as_str().unwrap().contains("forge.tail1234.ts.net"),
        "{p}"
    );
    assert_eq!(p["needs"], "tailscale");
    why(
        &err(&aiko, json!({"action": "reach_use", "via": "tailscale"})),
        "check that Tailscale is connected",
    );
    assert_eq!(ok(&aiko, json!({"action": "reach"}))["use"], "auto");
}

/// A stand-in for another address: passes connections on while `up`.
fn door(to: &str, up: Arc<AtomicBool>) -> String {
    let to = to.trim_start_matches("http://").to_string();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for a in l.incoming().flatten() {
            if !up.load(Ordering::SeqCst) {
                continue;
            }
            let b = std::net::TcpStream::connect(&to).unwrap();
            for (mut x, mut y, up) in [
                (a.try_clone().unwrap(), b.try_clone().unwrap(), up.clone()),
                (b, a, up.clone()),
            ] {
                std::thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = x.read(&mut buf) {
                        if n == 0 || !up.load(Ordering::SeqCst) || y.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    let _ = x.shutdown(std::net::Shutdown::Both);
                    let _ = y.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    url
}

#[test]
fn a_device_goes_on_by_the_way_that_works() {
    let sv = server();
    let aiko = sv.admin();
    let up = Arc::new(AtomicBool::new(true));
    let door = door(&sv.url, up.clone());
    sv.srv.set_tailnet(on(&door));
    let code = ok(&aiko, json!({"action": "invite"}))["code"].clone();
    let dir = tempfile::tempdir().unwrap();
    let ken = client(&dir, "ken");
    // Ken joins over the tailnet.
    ok(
        &ken,
        json!({"action": "register", "server": door, "handle": "ken", "name": "Ken", "password": "correct horse battery", "invite": code}),
    );
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(
        ok(&ken, json!({"action": "reach"}))["now"]["via"],
        "tailscale"
    );
    // Off the tailnet, the public address takes over by itself.
    up.store(false, Ordering::SeqCst);
    ok(&ken, json!({"action": "sync"}));
    let v = ok(&ken, json!({"action": "reach"}));
    assert_eq!(v["now"]["via"], "public", "{v}");
    assert_eq!(ken.session().unwrap().unwrap().server, door);

    // Kept to the tailnet, it doesn't.
    up.store(true, Ordering::SeqCst);
    let v = ok(&ken, json!({"action": "reach_use", "via": "tailscale"}));
    assert_eq!(
        (&v["use"], &v["now"]["via"]),
        (&json!("tailscale"), &json!("tailscale"))
    );
    up.store(false, Ordering::SeqCst);
    err(&ken, json!({"action": "sync"}));
    assert_eq!(ken.way(&door), door);

    // Another server at the other address isn't taken for this one.
    let other = server();
    let mut ways: Value =
        serde_json::from_str(&ken.with_store(|s| s.meta_get("reach")).unwrap().unwrap()).unwrap();
    ways["use"] = Value::Null;
    for w in ways["ways"].as_array_mut().unwrap() {
        if w["via"] == "public" {
            w["url"] = json!(other.url);
        }
    }
    ken.with_store(|s| s.meta_set("reach", &ways.to_string()))
        .unwrap();
    err(&ken, json!({"action": "sync"}));
    assert_eq!(ken.way(&door), door);
}
