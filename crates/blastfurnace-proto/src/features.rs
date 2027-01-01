// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What each new feature needs from the app and from the server.
//!
//! [`capabilities`](crate::capabilities) says which features each side has.
//! This table adds, for every feature made or raised after 1.0.5, the first
//! release that has it on each side, so whoever is too old can be told:
//!
//! - **The app is too old:** the server lists what each feature needs from
//!   an app in its well-known document (`needs`), so an app from before the
//!   feature can still name it and say that it wants updating.
//! - **The server is too old:** the client core refuses an action before it
//!   is sent, with the code `server_too_old`, and tells the server once
//!   (`POST /v1/needs`), which tells its admins.
//!
//! A feature is declared here in the same change that adds its name to
//! `FEATURES` and `CLIENT_FEATURES`. Tests fail when a feature, a client
//! action, an op or a route that wasn't in 1.0.5 isn't in this table.

use crate::capabilities::Capabilities;
use serde::Serialize;
use serde_json::{json, Map, Value};

/// For `server` and `app`: the release being worked on. `scripts/release.sh`
/// refuses to build until each is the release's own number.
pub const NEXT: &str = "next";

/// One feature at one version. A feature raised to version 2 has a second
/// entry with what version 2 added.
#[derive(Clone, Copy, Debug)]
pub struct Needs {
    /// Its name in `FEATURES`.
    pub feature: &'static str,
    /// The feature's version this entry is about.
    pub version: u32,
    /// What people call it, in a message to them ("Daily work reports").
    pub title: &'static str,
    /// The first Blastfurnace server with it.
    pub server: &'static str,
    /// The first client core an app needs for it, or `None` when any app
    /// has all of it (it works on the server alone).
    pub app: Option<&'static str>,
    /// Whether a server that has it may still not offer it, because its host
    /// switched it off. The server then names it in `off`.
    pub can_be_off: bool,
    /// The client actions it added; the core refuses them without it.
    pub actions: &'static [&'static str],
    /// The op kinds it added.
    pub ops: &'static [&'static str],
    /// The server routes it added, as declared in the server's router.
    pub routes: &'static [&'static str],
}

/// Every feature added or raised since 1.0.5, sorted by name and version.
pub const NEEDS: &[Needs] = &[
    Needs {
        feature: "access.areas",
        version: 1,
        title: "Accounts limited to areas",
        server: "1.0.7",
        app: Some("1.0.7"),
        can_be_off: false,
        actions: &["access", "access_members", "access_set"],
        ops: &[],
        routes: &[
            "/v1/admin/access",
            "/v1/admin/members",
            "/v1/admin/members/{id}/access",
        ],
    },
    Needs {
        feature: "accounts.hidden",
        version: 1,
        title: "Hidden admin account",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &["account_hidden", "account_hide"],
        ops: &[],
        routes: &["/v1/account/hidden"],
    },
    Needs {
        feature: "ai.providers",
        version: 2,
        title: "A local AI set by its port",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &[],
        ops: &[],
        routes: &[],
    },
    Needs {
        feature: "approvals.clients",
        version: 1,
        title: "Client approvals",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &[
            "client_approval_ask",
            "client_approval_do",
            "client_approvals",
        ],
        ops: &[],
        routes: &[
            "/approve",
            "/v1/client-approvals",
            "/v1/client-approvals/{id}",
            "/v1/public/approval",
            "/v1/public/approval/file/{id}",
        ],
    },
    Needs {
        feature: "boosts",
        version: 1,
        title: "Boosts",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &["boost", "boost_remove", "boosts_received"],
        ops: &["boost_add", "boost_remove"],
        routes: &[],
    },
    Needs {
        feature: "calendar.events",
        version: 1,
        title: "Events that repeat, with people and a discussion",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &["calendar_change"],
        ops: &[],
        routes: &[],
    },
    Needs {
        feature: "daily_reports",
        version: 1,
        title: "Daily work reports",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &[
            "daily_report_draft",
            "daily_report_none",
            "daily_report_send",
            "daily_report_withdraw",
            "daily_reports",
            "daily_reports_ask",
            "daily_reports_me",
            "daily_reports_set",
        ],
        ops: &[],
        routes: &[
            "/v1/daily-reports",
            "/v1/daily-reports/ask",
            "/v1/daily-reports/draft",
            "/v1/daily-reports/me",
            "/v1/daily-reports/none",
            "/v1/daily-reports/withdraw",
        ],
    },
    Needs {
        feature: "daily_reports.basecamp",
        version: 1,
        title: "Daily work reports with Basecamp",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &[
            "daily_reports_basecamp",
            "daily_reports_basecamp_set",
            "daily_reports_basecamp_sign_in",
        ],
        ops: &[],
        routes: &[
            "/v1/daily-reports/basecamp",
            "/v1/daily-reports/basecamp/sign_in",
        ],
    },
    Needs {
        feature: "docs",
        version: 1,
        title: "Docs & Files",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        // `doc_link` reads an address on the device, whatever the server.
        actions: &[
            "doc",
            "doc_add",
            "doc_delete",
            "doc_edit",
            "doc_restore",
            "doc_version_add",
            "docs",
        ],
        ops: &["doc_set", "doc_version"],
        routes: &[],
    },
    Needs {
        feature: "gauges",
        version: 1,
        title: "Project gauges",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &[
            "gauge",
            "gauge_history",
            "gauge_move",
            "gauge_note",
            "gauge_remove",
            "gauge_set",
            "gauges",
        ],
        ops: &["gauge_move", "gauge_remove", "gauge_set"],
        routes: &[],
    },
    Needs {
        feature: "hills",
        version: 1,
        title: "Hill charts",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &[
            "hill",
            "hill_history",
            "hill_move",
            "hill_note",
            "hill_track",
            "hills",
        ],
        ops: &["hill_move", "hill_set"],
        routes: &[],
    },
    Needs {
        feature: "hosting",
        version: 1,
        title: "Several teams on one server",
        server: "1.0.7",
        app: Some("1.0.7"),
        // Only the main server runs teams; a team's own server doesn't.
        can_be_off: true,
        // `hosting_teams` asks any server, also signed out.
        actions: &[
            "hosting_do",
            "hosting_list",
            "hosting_new",
            "hosting_remove",
        ],
        ops: &[],
        routes: &[
            "/v1/admin/teams",
            "/v1/admin/teams/{id}",
            "/v1/admin/teams/{id}/remove",
            "/v1/admin/teams/{id}/{what}",
            "/v1/public/teams",
        ],
    },
    Needs {
        feature: "machines.jobs",
        version: 1,
        title: "Jobs for yourself",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &["job_add", "job_answer", "job_machines", "jobs", "jobs_take"],
        ops: &[],
        routes: &[
            "/v1/jobs",
            "/v1/jobs/machine",
            "/v1/jobs/machines",
            "/v1/jobs/{id}",
            "/v1/jobs/{id}/report",
        ],
    },
    Needs {
        feature: "mail.asks",
        version: 1,
        title: "Email through your mail app",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &["mail_ask", "mail_ask_withdraw", "mail_asks"],
        ops: &[],
        routes: &[
            "/v1/integration/mail",
            "/v1/integration/mail/{id}",
            "/v1/mail/asks",
            "/v1/mail/asks/{id}/withdraw",
        ],
    },
    Needs {
        feature: "mcp.changes",
        version: 1,
        title: "Agents that ask before changes",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &["mcp_answer", "mcp_changes"],
        ops: &[],
        routes: &["/v1/mcp-asks/{id}"],
    },
    Needs {
        feature: "needs",
        version: 1,
        title: "Update notices to admins",
        server: "1.1.0",
        app: None,
        can_be_off: false,
        // Works without the server's part too: then it says so.
        actions: &[],
        ops: &[],
        routes: &["/v1/needs"],
    },
    Needs {
        feature: "reminders",
        version: 2,
        title: "Reminders that repeat by the calendar",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &["remind_change"],
        ops: &[],
        // PUT on a route that was there before.
        routes: &[],
    },
    Needs {
        feature: "scheduled",
        version: 3,
        title: "Changing scheduled messages",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &["schedule_change"],
        ops: &[],
        routes: &[],
    },
    Needs {
        feature: "scheduled.repeat",
        version: 1,
        title: "Repeating messages",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &[
            "schedule_repeat",
            "schedule_skip",
            "schedule_pause",
            "schedule_take_over",
            "schedule_space",
            "schedule_pause_person",
            "still_here",
        ],
        ops: &[],
        routes: &[
            "/v1/app/scheduled",
            "/v1/app/scheduled/{id}",
            "/v1/scheduled/series",
            "/v1/scheduled/series/{id}",
            "/v1/scheduled/series/{id}/events",
            "/v1/scheduled/series/{id}/paused",
            "/v1/scheduled/spaces/{space}",
            "/v1/admin/scheduled/{account}/pause",
            "/v1/still-here",
        ],
    },
    Needs {
        feature: "server.hidden",
        version: 1,
        title: "Hidden servers",
        server: "1.1.0",
        // A server setting: any app that shows those has it.
        app: None,
        can_be_off: false,
        actions: &[],
        ops: &[],
        routes: &[],
    },
    Needs {
        feature: "sms.send",
        version: 2,
        title: "Texts through Vonage, Plivo, Amazon and SOLAPI, and STOP",
        server: "1.1.0",
        // The same route; apps may name a provider.
        app: None,
        can_be_off: false,
        actions: &[],
        ops: &[],
        routes: &[],
    },
    Needs {
        feature: "space_hooks.frontierstack",
        version: 1,
        title: "FrontierStack alerts as posts",
        server: "1.1.0",
        // Made with the action every app has.
        app: None,
        can_be_off: false,
        actions: &[],
        ops: &[],
        routes: &[],
    },
    Needs {
        feature: "tasks.lists",
        version: 1,
        title: "Task lists",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &[
            "task_list_remove",
            "task_list_save",
            "task_lists",
            "task_place",
        ],
        ops: &["task_list_set", "task_place"],
        routes: &[],
    },
    Needs {
        feature: "time",
        version: 2,
        title: "Timesheets for a whole team",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &["time_edit"],
        ops: &["time_add"],
        routes: &[],
    },
    Needs {
        feature: "translate",
        version: 2,
        title: "Translating before you send, by a cheaper AI",
        server: "1.1.0",
        app: Some("1.1.0"),
        can_be_off: false,
        actions: &[
            "set_translate_ai",
            "translate_ai",
            "translate_status",
            "translate_text",
        ],
        ops: &[],
        routes: &[
            "/v1/admin/translate-ai",
            "/v1/translate/status",
            "/v1/translate/text",
        ],
    },
];

/// Features of 1.0.5 and before that a host can leave off, so a server
/// without one isn't an old server.
pub const COULD_BE_OFF: &[&str] = &[
    "open_registration",
    "signin.email",
    "signpost",
    "signup.git",
];

/// The most features one request or notice names.
pub const MAX_NAMED: usize = 40;

/// A release number with three parts, or `None` (also for [`NEXT`]).
pub fn release(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.split('.');
    let mut n = || {
        let p = it.next()?;
        (p.len() <= 6 && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            .then(|| p.parse().ok())?
    };
    let out = (n()?, n()?, n()?);
    it.next().is_none().then_some(out)
}

/// Whether a name can be a feature's: lower-case words joined by `.` or `_`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_')
}

/// The entry an action belongs to, for those added since 1.0.5.
pub fn of_action(action: &str) -> Option<&'static Needs> {
    NEEDS.iter().find(|n| n.actions.contains(&action))
}

/// The well-known document's `needs`: what each new feature this server has
/// needs from an app. Apps ignore it when they have the feature.
pub fn for_apps(server: &Capabilities) -> Value {
    for_apps_in(NEEDS, server)
}

pub fn for_apps_in(table: &[Needs], server: &Capabilities) -> Value {
    let mut out = Map::new();
    // Sorted by version, so the newest one a server has stands.
    for n in table {
        let Some(app) = n.app else { continue };
        if server.has(n.feature, n.version) {
            let mut v = json!({"version": n.version, "title": n.title});
            if release(app).is_some() {
                v["app"] = json!(app);
            }
            out.insert(n.feature.into(), v);
        }
    }
    Value::Object(out)
}

/// The well-known document's `off`: features this server has but its host
/// left switched off.
pub fn off(server: &Capabilities) -> Vec<&'static str> {
    let mut out: Vec<&str> = NEEDS
        .iter()
        .filter(|n| n.can_be_off)
        .map(|n| n.feature)
        .chain(COULD_BE_OFF.iter().copied())
        .filter(|f| server.feature(f).is_none())
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Whether the server of `document` (its well-known document) is new enough
/// for `n` and only its host left it switched off. Servers up to 1.0.7
/// don't send `off`; there, the release in `software` tells.
pub fn switched_off(n: &Needs, document: &Value) -> bool {
    if let Some(off) = document["off"].as_array() {
        return off.iter().any(|f| f == n.feature);
    }
    let runs = document["software"]
        .as_str()
        .and_then(|s| release(s.rsplit('/').next()?));
    n.can_be_off && runs.is_some_and(|r| release(n.server).is_some_and(|first| r >= first))
}

/// A feature one side is too old for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Missing {
    pub feature: String,
    /// The feature's version that is needed.
    pub version: u32,
    /// What to call it, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The first release with it, when known: the client core's when the
    /// app is too old, the server's when the server is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
}

/// What the app is too old for: the server's own list, less what this
/// client has. `document` is the server's well-known document; its words
/// are checked, since any server may write them.
pub fn app_too_old_for(client: &Capabilities, document: &Value) -> Vec<Missing> {
    let mut out = vec![];
    for (name, v) in document["needs"].as_object().into_iter().flatten() {
        let version = v["version"].as_u64().and_then(|n| u32::try_from(n).ok());
        let Some(version) = version.filter(|n| *n >= 1) else {
            continue;
        };
        if !valid_name(name) || client.has(name, version) || out.len() >= MAX_NAMED {
            continue;
        }
        out.push(Missing {
            feature: name.clone(),
            version,
            title: v["title"]
                .as_str()
                .map(|t| t.chars().filter(|c| !c.is_control()).take(60).collect()),
            release: v["app"]
                .as_str()
                .filter(|r| release(r).is_some())
                .map(str::to_string),
        });
    }
    out
}

/// What the server is too old for: features this client has and the server
/// doesn't, or has at an older version. One its host switched off isn't
/// among them.
pub fn server_too_old_for(client: &Capabilities, document: &Value) -> Vec<Missing> {
    server_too_old_in(NEEDS, client, document)
}

pub fn server_too_old_in(table: &[Needs], client: &Capabilities, document: &Value) -> Vec<Missing> {
    let has = |f: &str| {
        document["features"][f]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0)
    };
    let off: Vec<&str> = document["off"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut out = vec![];
    for (name, version) in &client.features {
        if has(name) >= *version
            || COULD_BE_OFF.contains(&name.as_str())
            || off.contains(&name.as_str())
        {
            continue;
        }
        let n = table
            .iter()
            .find(|n| n.feature == name && n.version == *version);
        if n.is_some_and(|n| switched_off(n, document)) {
            continue;
        }
        out.push(Missing {
            feature: name.clone(),
            version: *version,
            title: n.map(|n| n.title.to_string()),
            release: n
                .map(|n| n.server)
                .filter(|r| release(r).is_some())
                .map(str::to_string),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn needs(
        feature: &'static str,
        version: u32,
        app: Option<&'static str>,
        off: bool,
    ) -> Needs {
        Needs {
            feature,
            version,
            title: "Daily work reports",
            server: "1.2.0",
            app,
            can_be_off: off,
            actions: &[],
            ops: &[],
            routes: &[],
        }
    }

    #[test]
    fn releases_and_names() {
        assert_eq!(release("1.10.2"), Some((1, 10, 2)));
        for bad in [
            "",
            "next",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "+1.2.3",
            "1.2.3; rm",
            "1.2.99999999",
        ] {
            assert_eq!(release(bad), None, "{bad}");
        }
        assert!(valid_name("reports.daily"));
        for bad in ["", "Reports", "a b", "a\nb", "**a**", "@everyone"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn an_app_learns_what_a_newer_server_needs() {
        let table = [
            needs("reports.daily", 1, Some("1.2.0"), false),
            needs("reports.daily", 2, Some("1.3.0"), false),
            needs("sweeping", 1, None, false),
        ];
        let server =
            Capabilities::new("s/1", [("reports.daily", 2), ("sweeping", 1), ("posts", 1)]);
        let doc = json!({"needs": for_apps_in(&table, &server)});
        // Nothing about the one that needs nothing of an app.
        assert_eq!(doc["needs"].as_object().unwrap().len(), 1);
        let old = Capabilities::new("c/1", [("posts", 1), ("reports.daily", 1)]);
        assert_eq!(
            app_too_old_for(&old, &doc),
            vec![Missing {
                feature: "reports.daily".into(),
                version: 2,
                title: Some("Daily work reports".into()),
                release: Some("1.3.0".into())
            }]
        );
        let new = Capabilities::new("c/1", [("reports.daily", 2)]);
        assert!(app_too_old_for(&new, &doc).is_empty());
        // A server from before this said nothing.
        assert!(app_too_old_for(&old, &json!({"features": {"x": 1}})).is_empty());
        // What a server writes is checked.
        let odd = json!({"needs": {"a b": {"version": 1}, "zero": {"version": 0}, "c": 3,
            "ok": {"version": 1, "title": "Hi\u{0}\nthere", "app": "1; x"}}});
        let m = app_too_old_for(&old, &odd);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].title.as_deref(), Some("Hithere"));
        assert_eq!(m[0].release, None);
    }

    #[test]
    fn a_switched_off_feature_is_not_an_old_server() {
        let table = [needs("reports.daily", 1, Some("1.2.0"), true)];
        let client = Capabilities::new(
            "c/1",
            [
                ("posts", 1),
                ("reports.daily", 1),
                ("search", 2),
                ("signin.email", 1),
            ],
        );
        let doc = json!({"features": {"posts": 1, "search": 1}});
        let m = server_too_old_in(&table, &client, &doc);
        let names: Vec<&str> = m.iter().map(|m| m.feature.as_str()).collect();
        assert_eq!(names, ["reports.daily", "search"]);
        assert_eq!(m[0].release.as_deref(), Some("1.2.0"));
        let doc = json!({"features": {"posts": 1, "search": 2}, "off": ["reports.daily"]});
        assert!(server_too_old_in(&table, &client, &doc).is_empty());
    }
    /// 1.0.7 has `hosting` and `access.areas`, and says nothing of `off`.
    #[test]
    fn a_server_from_before_off_is_told_apart_by_its_release() {
        let client = Capabilities::new("c/1", [("access.areas", 1), ("hosting", 1), ("posts", 1)]);
        let missing = |doc: Value| -> Vec<String> {
            let m = server_too_old_for(&client, &doc);
            m.into_iter().map(|m| m.feature).collect()
        };
        let had = json!({"posts": 1, "access.areas": 1});
        for v in ["1.0.7", "1.0.10", "1.1.0"] {
            let doc = json!({"software": format!("blastfurnace-server/{v}"), "features": had});
            assert_eq!(missing(doc), [""; 0], "{v}: only switched off");
        }
        // One that can't be off is missing whatever the release says.
        assert_eq!(
            missing(json!({"software": "blastfurnace-server/1.0.7", "features": {"posts": 1}})),
            ["access.areas"]
        );
        for software in [
            json!("blastfurnace-server/1.0.5"),
            json!("other"),
            json!(null),
        ] {
            assert_eq!(
                missing(json!({"software": software, "features": {"posts": 1}})),
                ["access.areas", "hosting"],
                "{software}"
            );
        }
        // One that sends `off` is taken at its word.
        assert_eq!(
            missing(json!({"software": "blastfurnace-server/1.2.0", "features": had, "off": []})),
            ["hosting"]
        );
    }
}
