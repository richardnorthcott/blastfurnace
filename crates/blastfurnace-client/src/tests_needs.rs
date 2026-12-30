// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What each side needs (feature `needs`): every new feature says it, an
//! action the server is too old for isn't sent, and admins hear once.

use crate::tests::{client, ok, start_server};
use crate::{error_json, needs, Client, ACTIONS};
use blastfurnace_proto::features::{self, Missing, Needs, NEEDS, NEXT};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Client actions made since 1.0.5 that work whatever the server is, each
/// with why.
const NEED_NO_SERVER: &[(&str, &str)] = &[
    (
        "doc_link",
        "names a link's service from its address, on this device alone",
    ),
    (
        "schedule_preview",
        "worked out on this device; nothing is sent",
    ),
    (
        "hosting_teams",
        "a server without the feature is one team, so the list is empty",
    ),
    (
        "jobs_here",
        "this machine's own switch: it can be read, and turned off, on any server",
    ),
];
/// Server routes made since 1.0.5 that no app calls, each with why.
const NEED_NO_APP: &[(&str, &str)] = &[];

const WHERE: &str = "crates/blastfurnace-proto/src/features.rs (NEEDS); how: docs/protocol/basics.md, \"New features say what they need\"";

fn repo(rel: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// The gate for new features: nothing added since 1.0.5 goes undeclared.
#[test]
fn every_new_feature_says_what_it_needs() {
    let base: Value = serde_json::from_str(&repo("docs/reference/baseline-1.0.5.json")).unwrap();
    let old = |k: &str| -> BTreeSet<String> {
        base[k]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    let mut wrong: Vec<String> = vec![];

    for (name, v) in crate::CLIENT_FEATURES {
        let from = base["features"][name].as_u64().unwrap_or(0) as u32;
        for v in from + 1..=*v {
            if !NEEDS.iter().any(|n| n.feature == *name && n.version == v) {
                wrong.push(format!("feature {name} version {v} isn't declared"));
            }
        }
    }
    let (actions, ops, routes) = (old("actions"), old("ops"), old("routes"));
    for (a, ..) in ACTIONS {
        if !actions.contains(*a)
            && features::of_action(a).is_none()
            && !NEED_NO_SERVER.iter().any(|(x, _)| x == a)
        {
            wrong.push(format!("action {a} belongs to no feature (or give its reason in NEED_NO_SERVER, tests_needs.rs)"));
        }
    }
    let now = op_kinds();
    assert!(now.len() >= ops.len(), "op kinds weren't found in the code");
    for o in &now {
        if !ops.contains(o) && !NEEDS.iter().any(|n| n.ops.contains(&o.as_str())) {
            wrong.push(format!("op {o} belongs to no feature"));
        }
    }
    let now = crate::generated_docs::route_paths();
    assert!(
        now.len() >= routes.len(),
        "routes weren't found in the code"
    );
    for r in &now {
        if !routes.contains(r)
            && !NEEDS.iter().any(|n| n.routes.contains(&r.as_str()))
            && !NEED_NO_APP.iter().any(|(x, _)| x == r)
        {
            wrong.push(format!("route {r} belongs to no feature (or give its reason in NEED_NO_APP, tests_needs.rs)"));
        }
    }

    // The table itself.
    let actions_now: BTreeSet<&str> = ACTIONS.iter().map(|a| a.0).collect();
    for w in NEEDS.windows(2) {
        if (w[0].feature, w[0].version) >= (w[1].feature, w[1].version) {
            wrong.push(format!("{} is out of order or twice", w[1].feature));
        }
    }
    for n in NEEDS {
        let f = n.feature;
        if !crate::CLIENT_FEATURES
            .iter()
            .any(|(x, v)| *x == f && *v >= n.version)
        {
            wrong.push(format!("{f} version {} isn't in FEATURES", n.version));
        }
        for r in [Some(n.server), n.app].into_iter().flatten() {
            if r != NEXT && features::release(r).is_none_or(|r| r <= (1, 0, 5)) {
                wrong.push(format!(
                    "{f}: {r:?} is neither NEXT nor a release after 1.0.5"
                ));
            }
        }
        if n.title.trim().is_empty() || n.title.len() > 60 || n.title == f {
            wrong.push(format!("{f}: give a title people know it by"));
        }
        if n.app.is_none() && !(n.actions.is_empty() && n.ops.is_empty()) {
            wrong.push(format!("{f} has actions or ops, so an app needs a release"));
        }
        for a in n.actions {
            if !actions_now.contains(a) || actions.contains(*a) {
                wrong.push(format!("{f}: {a} isn't a new action"));
            }
        }
        for o in n.ops {
            if !op_kinds().contains(*o) || ops.contains(*o) {
                wrong.push(format!("{f}: {o} isn't a new op"));
            }
        }
        for r in n.routes {
            if !now.contains(*r) || routes.contains(*r) {
                wrong.push(format!("{f}: {r} isn't a new route"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "declare what new features need in {WHERE}:\n- {}",
        wrong.join("\n- ")
    );
}

/// The op kinds, from `Op::name`.
fn op_kinds() -> BTreeSet<String> {
    let src = repo("crates/blastfurnace-proto/src/lib.rs");
    let at = src.find("pub fn name(&self) -> &'static str {").unwrap();
    let body = &src[at..at + src[at..].find("\n    }").unwrap()];
    body.lines()
        .filter(|l| l.contains("Op::") || l.trim().starts_with('"'))
        .filter_map(|l| l.split('"').nth(1))
        .map(str::to_string)
        .collect()
}

const FUTURE: Needs = Needs {
    feature: "reports.daily",
    version: 1,
    title: "Daily work reports",
    server: "999.1.0",
    app: Some("999.1.0"),
    can_be_off: false,
    actions: &[],
    ops: &[],
    routes: &[],
};

fn missing(feature: &str) -> Missing {
    Missing {
        feature: feature.into(),
        version: 1,
        title: None,
        release: Some("999.1.0".into()),
    }
}

#[test]
fn an_action_the_server_is_too_old_for_is_not_sent() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let a = client(&dir, "a");
    // Not signed in: the action says so itself.
    needs::check(&a, &FUTURE).unwrap();
    ok(
        &a,
        json!({"action": "register", "server": url, "handle": "solo", "password": "a long enough password"}),
    );
    let e = error_json(&needs::check(&a, &FUTURE).unwrap_err());
    assert_eq!(e["code"], "server_too_old", "{e}");
    assert_eq!(e["needs"]["feature"], "reports.daily");
    assert_eq!(e["needs"]["release"], "999.1.0");
    let words = e["error"].as_str().unwrap();
    assert!(
        words.starts_with("Daily work reports needs Blastfurnace 999.1.0 or newer"),
        "{words}"
    );
    // One it has is let through.
    needs::check(
        &a,
        &Needs {
            feature: "posts",
            ..FUTURE
        },
    )
    .unwrap();
    // Two sides of one age miss nothing, and signing in by mail, which this
    // server has no mail for, doesn't make it old.
    let c = ok(&a, json!({"action": "capabilities"}));
    assert_eq!(c["updates"], json!({"app": [], "server": []}), "{c}");
    assert!(c["server"]["features"]["signin.email"].is_null());
    // No protocol version in common says which side.
    for (msg, code) in [
        ("too old: the other side", "server_too_old"),
        ("too new: the other side", "app_too_old"),
    ] {
        assert_eq!(error_json(&anyhow::anyhow!(msg))["code"], code);
    }
}

/// The admin's messages from @furnace: (title, body).
fn from_furnace(c: &Client) -> Vec<(String, String)> {
    ok(c, json!({"action": "sync"}));
    let spaces = ok(c, json!({"action": "spaces"}));
    let mut out = vec![];
    for sp in spaces
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] == "dm")
    {
        let feed = ok(c, json!({"action": "feed", "space": sp["id"]}));
        for p in feed.as_array().unwrap() {
            let tree = ok(c, json!({"action": "tree", "post": p["id"]}));
            out.push((
                p["title"].as_str().unwrap().to_string(),
                tree["body"].as_str().unwrap().to_string(),
            ));
        }
    }
    out
}

#[test]
fn admins_hear_once_whoever_asks() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, mia) = (
        client(&dir, "aiko"),
        client(&dir, "ken"),
        client(&dir, "mia"),
    );
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken"), (&mia, "mia")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "a long enough password"}),
        );
    }
    let ask = |c: &Client, f: &[&str]| -> bool {
        let sess = c.session().unwrap().unwrap();
        let doc = c.server_info(&url).unwrap();
        let m: Vec<Missing> = f.iter().map(|f| missing(f)).collect();
        needs::send(c, &sess, &doc, &m).unwrap()
    };
    // Nothing is missing here, so a sync tells nobody anything.
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(from_furnace(&aiko), vec![]);
    // A server from before `needs` isn't asked.
    let sess = ken.session().unwrap().unwrap();
    let mut old = ken.server_info(&url).unwrap();
    old["features"].as_object_mut().unwrap().remove("needs");
    assert!(!needs::send(&ken, &sess, &old, &[missing("reports.daily")]).unwrap());
    assert_eq!(from_furnace(&aiko), vec![]);

    assert!(ask(&ken, &["reports.daily"]));
    // Ken again, Mia, and the admin's own app: no second message.
    assert!(!ask(&ken, &["reports.daily"]));
    assert!(!ask(&mia, &["reports.daily"]));
    assert!(!ask(&aiko, &["reports.daily"]));
    let got = from_furnace(&aiko);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, "This Blastfurnace server needs an update");
    assert!(
        got[0]
            .1
            .contains("Reports daily (`reports.daily`): Blastfurnace 999.1.0 or newer"),
        "{}",
        got[0].1
    );
    assert!(got[0].1.contains("@ken"), "{}", got[0].1);
    assert!(from_furnace(&ken).is_empty(), "only admins are told");

    // Something else changes that message; it doesn't send another.
    assert!(ask(&mia, &["reports.daily", "jobs.asleep"]));
    let got = from_furnace(&aiko);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].1.contains("`jobs.asleep`") && got[0].1.contains("`reports.daily`"));
    let up = ok(&aiko, json!({"action": "server_upkeep"}));
    assert_eq!(up["needs"].as_array().unwrap().len(), 2, "{up}");

    // An admin who left that conversation isn't told again either.
    let spaces = ok(&aiko, json!({"action": "spaces"}));
    let dm = spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "dm")
        .unwrap()["id"]
        .clone();
    ok(&aiko, json!({"action": "leave", "space": dm}));
    ok(&aiko, json!({"action": "sync"}));
    assert!(ask(&ken, &["third.thing"]));
    assert!(!ask(&mia, &["third.thing"]));
    assert_eq!(from_furnace(&aiko), vec![]);
}

#[test]
fn an_agent_does_not_ask_for_updates() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, bot) = (client(&dir, "aiko"), client(&dir, "bot"));
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "password": "a long enough password"}),
    );
    bot.sign_in(
        &url,
        json!({"handle": "bot", "name": "Bot", "password": "a long enough password", "agent": true}),
        true,
    )
    .unwrap();
    let sess = bot.session().unwrap().unwrap();
    let doc = bot.server_info(&url).unwrap();
    assert!(!needs::send(&bot, &sess, &doc, &[missing("reports.daily")]).unwrap());
    assert_eq!(from_furnace(&aiko), vec![]);
}
