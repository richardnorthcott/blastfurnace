// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What is known about each watched server, and what is worth telling.
//!
//! Nothing here asks the network: a poll's outcome goes into [`Book::absorb`]
//! and notices come out, so the rules can be tested on their own.

use crate::api::Fault;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

/// A day of answers, in five-minute steps.
pub const SLOT_MS: i64 = 5 * 60_000;
pub const SLOTS: usize = 288;
/// How many polls in a row must fail before a server counts as down. One
/// lost answer is usually the network between here and there.
pub const DOWN_AFTER: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Server {
    pub id: String,
    /// The server's own name, as it last gave it.
    pub name: String,
    pub url: String,
    /// No notifications from this one.
    #[serde(default)]
    pub muted: bool,
    /// The thread the message test writes in, once there is one.
    #[serde(default)]
    pub test_post: Option<String>,
    /// Alerts already told: key to rank.
    #[serde(default)]
    pub told: BTreeMap<String, u8>,
    #[serde(default)]
    pub slots: Vec<Slot>,
    #[serde(default)]
    pub report: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Slot {
    pub at: i64,
    pub ok: u32,
    pub bad: u32,
    /// Total answer time of the good ones.
    pub ms: u64,
}

/// What was last heard; not kept between runs.
#[derive(Debug, Clone, Default)]
pub struct Live {
    pub doc: Option<Value>,
    pub history: Option<Value>,
    pub history_at: i64,
    /// Version, restart and updates (`admin.upkeep`), where offered.
    pub upkeep: Option<Value>,
    /// What the server says it can do.
    pub features: Value,
    /// The teams it hosts (`hosting`).
    pub teams: Option<Value>,
    pub ok_at: Option<i64>,
    pub ms: Option<u64>,
    pub fault: Option<Fault>,
    pub fails: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Notice {
    pub server: String,
    pub title: String,
    pub body: String,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Book {
    pub servers: Vec<Server>,
    #[serde(skip)]
    pub live: HashMap<String, Live>,
}

fn rank(level: &str) -> u8 {
    match level {
        "critical" => 2,
        "warn" => 1,
        _ => 0,
    }
}

fn origin(url: &str) -> String {
    url::Url::parse(url).map_or(String::new(), |u| u.origin().ascii_serialization())
}

/// What makes two alerts the same one. Their words carry counts and times
/// that change every minute, so only the parts that name a thing count.
fn alert_key(a: &Value) -> String {
    let code = a["code"].as_str().unwrap_or("unknown");
    let msg = a["message"].as_str().unwrap_or("");
    if code.starts_with("queue_") {
        let queue = msg.split(':').next().unwrap_or("");
        return format!("{code}/{queue}");
    }
    if code.starts_with("certificate_") || code == "federation_failing" {
        let thing = msg
            .split(" expires in ")
            .next()
            .unwrap_or("")
            .trim_end_matches('.');
        return format!("{code}/{thing}");
    }
    code.to_string()
}

const DOWN: &str = "pyrometer/down";
const KEY: &str = "pyrometer/key";
const TEAM: &str = "pyrometer/team/";

impl Book {
    pub fn server(&self, id: &str) -> Option<&Server> {
        self.servers.iter().find(|s| s.id == id)
    }
    pub fn server_mut(&mut self, id: &str) -> Option<&mut Server> {
        self.servers.iter_mut().find(|s| s.id == id)
    }

    /// Takes in one poll. Returns what to notify, unless it is muted.
    pub fn absorb(
        &mut self,
        id: &str,
        now: i64,
        outcome: Result<(Value, u64), Fault>,
    ) -> Vec<Notice> {
        let Some(s) = self.servers.iter_mut().find(|s| s.id == id) else {
            return vec![]; // removed while it was being asked
        };
        let live = self.live.entry(id.to_string()).or_default();
        let mut out = vec![];
        let mut say = |title: String, body: String| {
            out.push(Notice {
                server: id.to_string(),
                title,
                body,
            })
        };

        let at = now - now.rem_euclid(SLOT_MS);
        if s.slots.last().is_none_or(|x| x.at != at) {
            s.slots.push(Slot {
                at,
                ok: 0,
                bad: 0,
                ms: 0,
            });
        }
        s.slots.retain(|x| x.at > now - SLOT_MS * SLOTS as i64);

        match outcome {
            Ok((mut doc, ms)) => {
                if let Some(slot) = s.slots.last_mut() {
                    slot.ok += 1;
                    slot.ms += ms;
                }
                if let Some(n) = doc["server"]["name"].as_str().filter(|n| !n.is_empty()) {
                    s.name = n.chars().take(80).collect();
                }
                if doc["history"].is_object() {
                    live.history = Some(doc["history"].take());
                    live.history_at = now;
                }
                if s.told.remove(DOWN).is_some() {
                    say(format!("{} is back", s.name), "It answers again.".into());
                }
                s.told.remove(KEY);
                // Teams have an answer of their own.
                let mut now_on = s.told.clone();
                now_on.retain(|k, _| k.starts_with(TEAM));
                for a in doc["alerts"].as_array().into_iter().flatten() {
                    let level = a["level"].as_str().unwrap_or("");
                    let r = rank(level);
                    if r == 0 {
                        continue;
                    }
                    let k = alert_key(a);
                    if r > s.told.get(&k).copied().unwrap_or(0)
                        && r > now_on.get(&k).copied().unwrap_or(0)
                    {
                        let body = a["message"].as_str().unwrap_or("").to_string();
                        say(
                            format!(
                                "{}: {}",
                                s.name,
                                if r == 2 {
                                    "critical"
                                } else {
                                    "needs attention"
                                }
                            ),
                            body,
                        );
                    }
                    let e = now_on.entry(k).or_insert(0);
                    *e = r.max(*e);
                }
                s.told = now_on;
                live.doc = Some(doc);
                live.ok_at = Some(now);
                live.ms = Some(ms);
                live.fault = None;
                live.fails = 0;
            }
            Err(f) => {
                if let Some(slot) = s.slots.last_mut() {
                    // A refused key is still an answer.
                    match f {
                        Fault::Refused(_) => slot.ok += 1,
                        _ => slot.bad += 1,
                    }
                }
                live.fails += 1;
                match &f {
                    Fault::Refused(_) => {
                        live.fails = 0;
                        s.told.remove(DOWN);
                        if s.told.insert(KEY.into(), 1).is_none() {
                            say(
                                format!("{}: the admin key stopped working", s.name),
                                "It ended or was revoked. Give Pyrometer a new one.".into(),
                            );
                        }
                    }
                    _ if live.fails >= DOWN_AFTER && s.told.insert(DOWN.into(), 2).is_none() => {
                        say(format!("{} is down", s.name), f.to_string());
                    }
                    _ => {}
                }
                live.fault = Some(f);
            }
        }
        if s.muted {
            out.clear();
        }
        out
    }

    /// Takes in the teams a server hosts. The main server's own health is
    /// in its dashboard, and a team watched with a key of its own speaks
    /// for itself.
    pub fn absorb_teams(&mut self, id: &str, answer: Value) -> Vec<Notice> {
        let watched: Vec<String> = self.servers.iter().map(|s| origin(&s.url)).collect();
        let Some(s) = self.servers.iter_mut().find(|s| s.id == id) else {
            return vec![];
        };
        let mut out = vec![];
        let mut now_on = s.told.clone();
        now_on.retain(|k, _| !k.starts_with(TEAM));
        for t in answer["teams"].as_array().into_iter().flatten() {
            let url = origin(t["url"].as_str().unwrap_or(""));
            if t["main"] == true || watched.contains(&url) {
                continue;
            }
            let backup = &t["backup"];
            let name = t["name"].as_str().unwrap_or("A team");
            let why = |v: &Value, or: &str| v.as_str().unwrap_or(or).to_string();
            let trouble = [
                (t["state"] == "failed").then(|| {
                    (
                        "failed",
                        2,
                        format!("{name} isn't running"),
                        why(&t["reason"], "It couldn't start."),
                    )
                }),
                (t["state"] == "running" && t["health"] == "critical").then(|| {
                    (
                        "health",
                        2,
                        format!("{name}: critical"),
                        "Its own dashboard says why.".into(),
                    )
                }),
                (t["state"] == "running" && t["health"] == "warn").then(|| {
                    (
                        "health",
                        1,
                        format!("{name}: needs attention"),
                        "Its own dashboard says why.".into(),
                    )
                }),
                (backup["ok"] == false && backup["running"] != true).then(|| {
                    (
                        "backup",
                        1,
                        format!("{name}: the backup failed"),
                        why(&backup["error"], "The server gave no reason."),
                    )
                }),
            ];
            for (what, r, title, body) in trouble.into_iter().flatten() {
                let k = format!("{TEAM}{}/{what}", t["id"].as_str().unwrap_or(""));
                if r > s.told.get(&k).copied().unwrap_or(0) {
                    out.push(Notice {
                        server: id.to_string(),
                        title: format!("{title} (on {})", s.name),
                        body,
                    });
                }
                now_on.insert(k, r);
            }
        }
        s.told = now_on;
        if s.muted {
            out.clear();
        }
        self.live.entry(id.to_string()).or_default().teams = Some(answer);
        out
    }

    /// `ok`, `warn`, `critical`, `down`, `key`, or `unknown` before the
    /// first answer.
    pub fn state(&self, id: &str) -> &'static str {
        let Some(l) = self.live.get(id) else {
            return "unknown";
        };
        match &l.fault {
            Some(Fault::Refused(_)) => return "key",
            Some(_) if l.fails >= DOWN_AFTER || l.doc.is_none() => return "down",
            _ => {}
        }
        match l.doc.as_ref().and_then(|d| d["state"].as_str()) {
            Some("ok") => "ok",
            Some("warn") => "warn",
            Some("critical") => "critical",
            _ => "unknown",
        }
    }

    /// Everything the window draws. Never the keys: this type has none.
    pub fn view(&self) -> Value {
        json!(self
            .servers
            .iter()
            .map(|s| {
                let l = self.live.get(&s.id).cloned().unwrap_or_default();
                let (ok, bad) = s
                    .slots
                    .iter()
                    .fold((0, 0), |(o, b), x| (o + x.ok, b + x.bad));
                json!({
                    "id": s.id, "name": s.name, "url": s.url, "muted": s.muted,
                    "state": self.state(&s.id),
                    "doc": l.doc, "history": l.history, "upkeep": l.upkeep, "teams": l.teams,
                    "limits": !l.features[crate::api::AREAS].is_null(),
                    "ok_at": l.ok_at, "ms": l.ms,
                    "fault": l.fault.map(|f| f.to_string()),
                    "slots": s.slots, "slot_ms": SLOT_MS,
                    "answered": if ok + bad == 0 { Value::Null } else { json!(f64::from(ok) / f64::from(ok + bad)) },
                    "report": s.report,
                })
            })
            .collect::<Vec<_>>())
    }
}

/// When every server went quiet in the same round, the trouble is more
/// likely here than at each of them: one notice instead of many.
pub fn merge_outage(notices: Vec<Notice>, watched: usize, down: usize) -> Vec<Notice> {
    let is_down = |n: &Notice| n.title.ends_with(" is down");
    let newly = notices.iter().filter(|n| is_down(n)).count();
    if watched < 2 || down < watched || newly < 2 {
        return notices;
    }
    let mut out: Vec<Notice> = notices.into_iter().filter(|n| !is_down(n)).collect();
    out.push(Notice {
        server: String::new(),
        title: "None of your servers can be reached".into(),
        body: "This computer may be offline.".into(),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> Book {
        Book {
            servers: vec![Server {
                id: "a".into(),
                name: "Forge".into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }
    fn doc(alerts: Value) -> Result<(Value, u64), Fault> {
        Ok((
            json!({"state": "warn", "server": {"name": "Forge"}, "alerts": alerts}),
            12,
        ))
    }
    fn gone() -> Result<(Value, u64), Fault> {
        Err(Fault::Unreachable("connection refused".into()))
    }

    #[test]
    fn an_alert_is_told_once_however_its_numbers_change() {
        let mut b = book();
        let a = |m: &str, l: &str| doc(json!([{"code": "queue_stuck", "level": l, "message": m}]));
        assert_eq!(
            b.absorb(
                "a",
                1,
                a("Email: something has waited 16 minutes to go out.", "warn")
            )
            .len(),
            1
        );
        assert_eq!(
            b.absorb(
                "a",
                2,
                a("Email: something has waited 17 minutes to go out.", "warn")
            )
            .len(),
            0
        );
        // Another queue is another alert; the same one getting worse is told.
        assert_eq!(b.absorb("a", 3, doc(json!([
            {"code": "queue_stuck", "level": "critical", "message": "Email: something has waited 2 hours to go out."},
            {"code": "queue_stuck", "level": "warn", "message": "Federation: something has waited 15 minutes to go out."}]))).len(), 2);
        // Gone and back again is news.
        assert_eq!(
            b.absorb(
                "a",
                4,
                doc(json!([{"code": "all_well", "level": "ok", "message": "All well."}]))
            )
            .len(),
            0
        );
        assert_eq!(
            b.absorb(
                "a",
                5,
                a("Email: something has waited 16 minutes to go out.", "warn")
            )
            .len(),
            1
        );
    }

    #[test]
    fn a_certificates_countdown_is_one_alert() {
        let k = |m: &str| alert_key(&json!({"code": "certificate_expiring", "message": m}));
        assert_eq!(
            k("The certificate a2.pem expires in 9 days."),
            k("The certificate a2.pem expires in 1 day.")
        );
        assert_ne!(
            k("The certificate a2.pem expires in 9 days."),
            k("The certificate a3.pem expires in 9 days.")
        );
    }

    #[test]
    fn one_lost_answer_is_not_an_outage() {
        let mut b = book();
        b.absorb("a", 1, doc(json!([])));
        assert!(b.absorb("a", 2, gone()).is_empty());
        assert_eq!(b.state("a"), "warn");
        assert_eq!(b.absorb("a", 3, gone())[0].title, "Forge is down");
        assert_eq!(b.state("a"), "down");
        assert!(b.absorb("a", 4, gone()).is_empty());
        assert_eq!(b.absorb("a", 5, doc(json!([])))[0].title, "Forge is back");
    }

    #[test]
    fn a_teams_trouble_is_told_once() {
        let mut b = book();
        b.servers.push(Server {
            id: "own".into(),
            url: "https://own.example/".into(),
            ..Default::default()
        });
        let t = |id: &str, state: &str, health: &str, ok: bool| {
            json!({"id": id, "name": id, "url": format!("https://{id}.example"), "main": id == "main",
                "state": state, "reason": "Its database can't be opened.", "health": health, "backup": {"ok": ok}})
        };
        let hear = |b: &mut Book, l: Value| b.absorb_teams("a", json!({ "teams": l }));

        // The main server and a team watched by itself aren't told twice.
        let quiet = json!([
            t("main", "running", "critical", true),
            t("own", "failed", "ok", true)
        ]);
        assert!(hear(&mut b, quiet).is_empty());

        let n = hear(&mut b, json!([t("red", "failed", "ok", false)]));
        assert_eq!(n[0].title, "red isn't running (on Forge)");
        assert_eq!(n[0].body, "Its database can't be opened.");
        assert_eq!(n.len(), 2);
        // The server's own alerts, between two answers, don't forget it.
        b.absorb("a", 1, doc(json!([])));
        assert!(hear(&mut b, json!([t("red", "failed", "ok", false)])).is_empty());
        // Well again, a paused team is no trouble, and worse is news.
        assert!(hear(&mut b, json!([t("red", "paused", "critical", true)])).is_empty());
        assert_eq!(
            hear(&mut b, json!([t("red", "running", "warn", true)])).len(),
            1
        );
        assert_eq!(
            hear(&mut b, json!([t("red", "running", "critical", true)])).len(),
            1
        );
        assert_eq!(b.view()[0]["teams"]["teams"][0]["id"], "red");
    }

    #[test]
    fn a_refused_key_is_not_an_outage() {
        let mut b = book();
        let no = || Err(Fault::Refused("unauthorized".into()));
        assert_eq!(b.absorb("a", 1, no()).len(), 1);
        assert!(b.absorb("a", 2, no()).is_empty());
        assert_eq!(b.state("a"), "key");
        assert_eq!(b.view()[0]["answered"], 1.0);
    }

    #[test]
    fn muted_servers_are_quiet_and_a_day_is_kept() {
        let mut b = book();
        b.servers[0].muted = true;
        for i in 0..2000 {
            assert!(b.absorb("a", i * SLOT_MS, gone()).is_empty());
        }
        assert_eq!(b.servers[0].slots.len(), SLOTS);
        assert_eq!(b.view()[0]["answered"], 0.0);
    }

    #[test]
    fn a_shared_outage_is_one_notice() {
        let n = |t: &str| Notice {
            server: "x".into(),
            title: t.into(),
            body: String::new(),
        };
        let two = vec![n("A is down"), n("B is down")];
        assert_eq!(merge_outage(two.clone(), 2, 2).len(), 1);
        assert_eq!(merge_outage(two, 3, 2).len(), 2);
        assert_eq!(merge_outage(vec![n("A is down")], 1, 1).len(), 1);
    }

    #[test]
    fn what_is_told_survives_a_restart() {
        let mut b = book();
        let a = || {
            doc(
                json!([{"code": "disk_low", "level": "warn", "message": "Only 4 GB of disk is free."}]),
            )
        };
        assert_eq!(b.absorb("a", 1, a()).len(), 1);
        let mut b: Book = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert!(b.absorb("a", 2, a()).is_empty());
    }
}
