// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A day's timing, what goes into a draft and what goes out by itself, with
//! the clock moved by hand. Through the API: `tests_daily_reports.rs` in
//! `blastfurnace-client`.

use super::*;
use blastfurnace_proto::{keys::DeviceKey, Event, Role, SpaceKind, TaskStatus};

struct Person {
    id: String,
    key: DeviceKey,
}

struct Team {
    srv: Shared,
    _dir: tempfile::TempDir,
    aiko: Person,
    ken: Person,
    scout: Person,
    space: String,
    /// The zone in which it's about noon now, whenever the test runs.
    zone: String,
    ask: i64,
    due: i64,
}

fn someone(s: &Store, handle: &str, agent: bool) -> Person {
    let a = db::create_account(s, handle, handle, None, handle == "aiko", agent).unwrap();
    let key = DeviceKey::generate();
    db::register_device(s, &a.id, &key.public().to_b64(), "test").unwrap();
    Person { id: a.id, key }
}

fn noon_zone() -> String {
    let hour = now_ms().rem_euclid(DAY) / 3_600_000;
    // Etc names count the other way round: Etc/GMT-9 is nine hours ahead.
    match 12 - hour {
        0 => "UTC".into(),
        n if n > 0 => format!("Etc/GMT-{n}"),
        n => format!("Etc/GMT+{}", -n),
    }
}

impl Team {
    fn new() -> Team {
        let dir = tempfile::tempdir().unwrap();
        let srv = crate::anchor::tests::server(dir.path());
        let zone = noon_zone();
        let space = new_id("s");
        let (aiko, ken, scout) = srv
            .with_store(|s| {
                Ok((
                    someone(s, "aiko", false),
                    someone(s, "ken", false),
                    someone(s, "scout", true),
                ))
            })
            .unwrap();
        let t = Team {
            srv,
            _dir: dir,
            aiko,
            ken,
            scout,
            space: space.clone(),
            zone: zone.clone(),
            ask: 0,
            due: 0,
        };
        t.make_space(&space, SpaceKind::Closed);
        let bot = t.srv.bot.account.clone();
        t.by(
            &t.aiko,
            &space,
            Op::MemberSet {
                account: bot,
                role: Role::Agent,
            },
        );
        t.by(
            &t.aiko,
            &space,
            Op::MemberSet {
                account: t.scout.id.clone(),
                role: Role::Agent,
            },
        );
        t.set(json!({"on": true}));
        // Saved this morning, so today counts.
        t.sql("UPDATE srv_daily_settings SET saved_at = 1");
        let d = t
            .srv
            .with_store(|s| settings(s, &space)?.0.day(now_ms()))
            .unwrap();
        Team {
            ask: d.ask,
            due: d.due,
            ..t
        }
    }

    fn make_space(&self, id: &str, kind: SpaceKind) {
        self.by(
            &self.aiko,
            id,
            Op::SpaceCreate {
                name: "Ops".into(),
                topic: String::new(),
                space_kind: kind,
                project: false,
                e2ee: false,
            },
        );
        self.by(
            &self.aiko,
            id,
            Op::MemberSet {
                account: self.ken.id.clone(),
                role: Role::Member,
            },
        );
    }

    fn by(&self, p: &Person, space: &str, op: Op) {
        let ev = Event::new(space, &p.id, &p.key.public().id(), op).sign(&p.key);
        self.srv
            .with_store(|s| s.host_apply(&ev).map(|_| ()))
            .unwrap();
    }

    fn sql(&self, q: &str) {
        self.srv
            .with_store(|s| Ok(s.conn().execute_batch(q)?))
            .unwrap();
    }

    fn try_set(&self, mut b: Value) -> Result<Value> {
        b["space"] = json!(self.space);
        b["time_zone"] = json!(self.zone);
        b["days"] = json!(DAYS);
        self.srv
            .with_store(|s| set(&self.srv, s, &self.aiko.id, serde_json::from_value(b)?))
    }

    fn set(&self, b: Value) {
        self.try_set(b).unwrap();
    }

    fn me(&self, p: &Person, mut b: Value) -> Result<Value> {
        b["space"] = json!(self.space);
        self.srv
            .with_store(|s| set_me(&self.srv, s, &p.id, serde_json::from_value(b)?))
    }

    fn post(&self, p: &Person, space: &str, title: &str) -> String {
        let post = new_id("p");
        self.by(
            p,
            space,
            Op::PostCreate {
                post: post.clone(),
                title: title.into(),
                body: "words".into(),
                post_type: PostType::Discussion,
                no_bump: false,
                card: None,
            },
        );
        post
    }

    fn task(&self, p: &Person, post: &str, title: &str, owner: &Person, status: TaskStatus) {
        self.by(
            p,
            &self.space,
            serde_json::from_value(json!({
                "kind": "task_set", "task": format!("t_{}", title.replace(' ', "").to_lowercase()), "post": post,
                "title": title, "owner": owner.id, "status": status,
            }))
            .unwrap(),
        );
    }

    async fn at(&self, now: i64) {
        run_once(&self.srv, now).await.unwrap();
    }

    fn view(&self, p: &Person) -> Value {
        self.srv
            .with_store(|s| view(&self.srv, s, &p.id, &self.space))
            .unwrap()
    }

    fn draft(&self, p: &Person) -> Value {
        self.srv
            .with_store(|s| draft_view(&self.srv, s, &p.id, &self.space))
            .unwrap()
    }

    /// The live replies on the day's post: author, words, card.
    fn replies(&self) -> Vec<(String, String, String)> {
        self.srv
            .with_store(|s| {
                let v = s
                    .conn()
                    .prepare(
                        "SELECT c.author, c.body, coalesce(c.card, '') FROM comments c
                         JOIN srv_daily_days d ON d.post = c.post WHERE c.deleted = 0 ORDER BY c.seq",
                    )?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(v)
            })
            .unwrap()
    }

    fn reply(&self, p: &Person, body: &str, card: bool) {
        let post = self.view(p)["today"]["post"].as_str().unwrap().to_string();
        self.by(
            p,
            &self.space,
            Op::CommentCreate {
                comment: new_id("c"),
                post,
                parent: None,
                body: body.into(),
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: card.then(|| Card {
                    kind: CARD.into(),
                    title: "Daily report".into(),
                    fields: vec![],
                    actions: vec![],
                }),
            },
        );
    }

    fn reminders(&self) -> Vec<String> {
        self.srv
            .with_store(|s| {
                let v = s
                    .conn()
                    .prepare("SELECT account FROM srv_nudges WHERE why LIKE 'Your daily report%' ORDER BY at")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(v)
            })
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_day_is_asked_once_drafted_and_reminded_privately() {
    let t = Team::new();
    let post = t.post(&t.aiko, &t.space, "Login");
    t.task(&t.aiko, &post, "Fix login", &t.ken, TaskStatus::Done);
    t.at(t.ask - 60_000).await;
    assert!(t.view(&t.ken)["today"].is_null());
    t.at(t.ask).await;
    t.at(t.ask + 30_000).await;
    let v = t.view(&t.aiko);
    assert_eq!(v["today"]["people"].as_array().unwrap().len(), 2, "{v}");
    let days: i64 = t
        .srv
        .with_store(|s| {
            Ok(s.conn()
                .query_row("SELECT count(*) FROM srv_daily_days", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(days, 1);

    // Ken's task counts for Ken, whoever ticked it, and isn't Aiko's work.
    let d = t.draft(&t.ken);
    assert!(
        d["draft"]
            .as_str()
            .unwrap()
            .contains("Finished the task [Fix login]"),
        "{d}"
    );
    assert_eq!(d["by_ai"], false);
    // Ken's own AI may word it, unless the space's label is against that.
    assert!(
        d["own_ai"]["prompt"]
            .as_str()
            .unwrap()
            .contains("Fix login"),
        "{d}"
    );
    for label in ["local_only", "not_allowed"] {
        t.srv
            .with_store(|s| s.meta_set(&format!("space_ai:{}", t.space), label))
            .unwrap();
        assert!(t.draft(&t.ken)["own_ai"].is_null(), "{label}");
    }
    // A member sees who sent, not who hasn't; the admin sees both.
    assert_eq!(
        t.view(&t.ken)["today"]["people"].as_array().unwrap().len(),
        1
    );

    // Nothing goes out for someone who reads theirs first; both are told
    // once, in private.
    t.at(t.due).await;
    t.at(t.due + 60_000).await;
    assert!(t.replies().is_empty());
    let told = t.reminders();
    assert_eq!(told.len(), 2, "{told:?}");

    t.reply(&t.ken, "Fixed the login.", false);
    let v = t.view(&t.aiko);
    let ken = v["today"]["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["person"]["handle"] == "ken")
        .unwrap()
        .clone();
    assert_eq!(
        (&ken["state"], &ken["how"]),
        (&json!("sent"), &json!("person")),
        "{v}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn one_goes_out_by_itself_only_when_its_person_chose_that() {
    let t = Team::new();
    let post = t.post(&t.ken, &t.space, "Rollout plan");
    t.task(&t.ken, &post, "Write plan", &t.ken, TaskStatus::Doing);
    t.me(&t.ken, json!({"automatic": true})).unwrap();
    t.at(t.ask).await;
    // A word to a colleague isn't Ken's report.
    t.reply(&t.ken, "Nice work, all", false);
    assert_eq!(t.view(&t.ken)["today"]["mine"]["state"], "waiting");
    t.at(t.due).await;
    let r = t.replies();
    let sent: Vec<_> = r.iter().filter(|x| x.0 == t.srv.bot.account).collect();
    assert_eq!(sent.len(), 1, "{r:?}");
    assert!(
        sent[0].1.starts_with("@ken") && sent[0].1.contains("Rollout plan"),
        "{r:?}"
    );
    assert!(
        sent[0].2.contains("sent by itself as this person chose"),
        "{r:?}"
    );
    assert_eq!(t.view(&t.ken)["today"]["mine"]["how"], "automatic");

    // Only Ken can take it back, and it isn't sent again.
    assert!(t
        .srv
        .with_store(|s| withdraw(&t.srv, s, &t.aiko.id, &t.space, None))
        .is_err());
    t.srv
        .with_store(|s| withdraw(&t.srv, s, &t.ken.id, &t.space, None))
        .unwrap();
    t.at(t.due + 60_000).await;
    assert!(t.replies().iter().all(|x| x.0 != t.srv.bot.account));
    t.reply(&t.ken, "My own words", true);
    assert_eq!(t.view(&t.ken)["today"]["mine"]["how"], "person");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_of_their_own_replaces_the_one_sent_for_them() {
    let t = Team::new();
    t.post(&t.ken, &t.space, "Rollout plan");
    t.me(&t.ken, json!({"automatic": true})).unwrap();
    t.at(t.ask).await;
    t.at(t.due).await;
    assert_eq!(t.replies().len(), 1);
    t.reply(&t.ken, "My own words", true);
    t.at(t.due + 60_000).await;
    let r = t.replies();
    assert!(r.len() == 1 && r[0].0 == t.ken.id, "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_can_forbid_it_and_an_empty_day_isnt_sent() {
    let t = Team::new();
    // Nothing recorded for Ken: he is told, and nothing is made up.
    t.me(&t.ken, json!({"automatic": true})).unwrap();
    t.at(t.ask).await;
    t.at(t.due).await;
    assert!(t.replies().is_empty());
    assert!(t.reminders().contains(&t.ken.id));

    let t = Team::new();
    t.post(&t.ken, &t.space, "Rollout plan");
    t.me(&t.ken, json!({"automatic": true})).unwrap();
    t.at(t.ask).await;
    t.set(json!({"automatic": false}));
    t.at(t.due).await;
    assert!(t.replies().is_empty());
    assert!(t.me(&t.ken, json!({"automatic": true})).is_err());
    assert_eq!(t.view(&t.ken)["me"]["automatic"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn other_spaces_go_in_only_when_their_person_adds_them() {
    let t = Team::new();
    let (other, dm) = (new_id("s"), new_id("s"));
    t.make_space(&other, SpaceKind::Closed);
    t.make_space(&dm, SpaceKind::Dm);
    t.post(&t.ken, &other, "Secret merger");
    t.post(&t.ken, &dm, "Between us");
    t.at(t.ask).await;
    assert!(!t.draft(&t.ken).to_string().contains("Secret merger"));
    assert!(t.me(&t.ken, json!({"include": [dm]})).is_err());
    t.me(&t.ken, json!({"include": [other]})).unwrap();
    draft(&t.srv, &t.space, &day_of(&t), &t.ken.id, t.ask)
        .await
        .unwrap();
    let d = t.draft(&t.ken).to_string();
    assert!(
        d.contains("Secret merger") && !d.contains("Between us"),
        "{d}"
    );
    // Out of it again once Ken has left that space.
    t.by(
        &t.aiko,
        &other,
        Op::MemberRemove {
            account: t.ken.id.clone(),
        },
    );
    draft(&t.srv, &t.space, &day_of(&t), &t.ken.id, t.ask)
        .await
        .unwrap();
    assert!(!t.draft(&t.ken).to_string().contains("Secret merger"));
}

fn day_of(t: &Team) -> String {
    t.view(&t.ken)["today"]["day"].as_str().unwrap().into()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_and_the_post_made_for_it_are_one_line() {
    let t = Team::new();
    let post = t.post(&t.ken, &t.space, "Order valves");
    t.task(&t.ken, &post, "Order valves", &t.ken, TaskStatus::Todo);
    let plan = t.post(&t.ken, &t.space, "Pump plan");
    t.task(&t.ken, &plan, "Draw the pump", &t.ken, TaskStatus::Done);
    t.at(t.ask).await;
    let d = t.draft(&t.ken);
    let titles: Vec<&str> = d["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["title"].as_str())
        .collect();
    assert_eq!(
        titles,
        ["Draw the pump", "Order valves", "Pump plan"],
        "{d}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_work_counts_for_who_it_was_done_for() {
    let t = Team::new();
    let post = t.post(&t.aiko, &t.space, "Nightly build");
    let run = |by: &Person, id: &str, state: &str, summary: &str| {
        t.by(
            by,
            &t.space,
            serde_json::from_value(json!({
                "kind": "run_set", "run": id, "post": post, "agent": t.scout.id, "state": state, "summary": summary,
            }))
            .unwrap(),
        );
    };
    run(&t.ken, "r_1", "queued", "");
    run(&t.scout, "r_1", "running", "");
    run(&t.scout, "r_1", "done", "Build is green again");
    t.at(t.ask).await;
    let d = t.draft(&t.ken);
    let f = d["facts"].as_array().unwrap();
    assert!(
        f.iter().any(|f| f["kind"] == "agent"
            && f["agent"] == "scout"
            && f["said"] == "Build is green again"),
        "{d}"
    );
    assert!(!t.draft(&t.aiko).to_string().contains("green again"));
}

/// Limits Ken to support desks, as a server admin does.
fn only_support(t: &Team) {
    t.srv
        .with_store(|s| areas::limit_new(s, &t.ken.id, &["support".into()], &t.aiko.id))
        .unwrap();
    // Takes them out of the other spaces.
    areas::settle(&t.srv).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limited_account_is_asked_nothing_outside_its_areas() {
    let t = Team::new();
    t.post(&t.ken, &t.space, "Secret merger");
    t.me(&t.ken, json!({"automatic": true})).unwrap();
    t.at(t.ask).await;
    let day = day_of(&t);
    draft(&t.srv, &t.space, &day, &t.ken.id, t.ask)
        .await
        .unwrap();
    only_support(&t);
    // Neither sent for them, nor a word about it, though it was asked.
    t.at(t.due).await;
    assert!(t.replies().is_empty());
    assert!(!t.reminders().contains(&t.ken.id));
    t.srv
        .with_store(|s| {
            let (srv, me, sp) = (&t.srv, &t.ken.id, &t.space);
            assert!(view(srv, s, me, sp).is_err());
            assert!(draft_view(srv, s, me, sp).is_err());
            assert!(none_today(srv, s, me, sp, true).is_err());
            assert!(withdraw(srv, s, me, sp, None).is_err());
            assert_eq!(open_for(srv, s, me)?, json!([]));
            Ok(())
        })
        .unwrap();
    assert!(t.me(&t.ken, json!({"away_until": ""})).is_err());
    assert!(t.try_set(json!({"who": ["ken"]})).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limited_accounts_report_forgets_what_it_no_longer_reaches() {
    let t = Team::new();
    t.sql(&format!(
        "INSERT INTO srv_desks(space, slug, config, email_secret) VALUES ('{}', 'help', '{{}}', 'x')",
        t.space
    ));
    let other = new_id("s");
    t.make_space(&other, SpaceKind::Closed);
    t.post(&t.ken, &other, "Secret merger");
    t.post(&t.ken, &t.space, "Refund answered");
    t.me(&t.ken, json!({"automatic": true, "include": [other]}))
        .unwrap();
    t.at(t.ask).await;
    let day = day_of(&t);
    draft(&t.srv, &t.space, &day, &t.ken.id, t.ask)
        .await
        .unwrap();
    assert!(t.draft(&t.ken).to_string().contains("Secret merger"));

    only_support(&t);
    // The draft from before the limit isn't shown again, or sent.
    let d = t.draft(&t.ken);
    assert!(!d.to_string().contains("Secret merger"), "{d}");
    assert_eq!(d["ready"], false, "{d}");
    let v = t.view(&t.ken);
    assert_eq!(v["me"]["include"], json!([]), "{v}");
    assert_eq!(v["basecamp"], Value::Null, "{v}");
    assert!(t.me(&t.ken, json!({"include": [other]})).is_err());
    t.at(t.due).await;
    let r = t.replies();
    assert!(
        r.len() == 1 && r[0].1.contains("Refund answered") && !r[0].1.contains("merger"),
        "{r:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limit_set_while_a_draft_is_worded_keeps_it_back() {
    let t = Team::new();
    let other = new_id("s");
    t.make_space(&other, SpaceKind::Closed);
    t.post(&t.ken, &other, "Secret merger");
    t.me(&t.ken, json!({"automatic": true, "include": [other]}))
        .unwrap();
    t.at(t.ask).await;
    let day = day_of(&t);
    draft(&t.srv, &t.space, &day, &t.ken.id, t.due)
        .await
        .unwrap();
    // Out of the other space between the wording and the sending.
    t.by(
        &t.aiko,
        &other,
        Op::MemberRemove {
            account: t.ken.id.clone(),
        },
    );
    t.srv
        .with_store(|s| {
            let (_, post, _, _) = latest(s, &t.space)?.unwrap();
            send_for(&t.srv, s, &t.space, &day, &post, &t.ken.id)
        })
        .unwrap();
    assert!(t.replies().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn away_tools_down_and_a_late_start_ask_nothing() {
    let t = Team::new();
    let day = t
        .srv
        .with_store(|s| settings(s, &t.space)?.0.day(now_ms()))
        .unwrap()
        .date;
    t.me(&t.ken, json!({"away_until": day})).unwrap();
    t.sql(r#"INSERT INTO meta(k, v) VALUES ('tools_down', '{"on": true, "rev": 1}')"#);
    let down = t.srv.with_store(|s| Ok(s.tools_up().is_err())).unwrap();
    assert!(down, "the test stops nothing");
    t.at(t.ask).await;
    assert!(t.view(&t.aiko)["today"].is_null());
    t.sql("DELETE FROM meta WHERE k = 'tools_down'");
    // Turned on after today's time: tomorrow is the first day.
    t.sql(&format!(
        "UPDATE srv_daily_settings SET saved_at = {}",
        t.ask + 1
    ));
    t.at(t.ask + 60_000).await;
    assert!(t.view(&t.aiko)["today"].is_null());
    t.sql("UPDATE srv_daily_settings SET saved_at = 1");
    t.at(t.ask + 60_000).await;
    let v = t.view(&t.aiko);
    assert_eq!(v["today"]["people"].as_array().unwrap().len(), 1, "{v}");
}

#[test]
fn settings_that_cant_work_are_refused() {
    let t = Team::new();
    for b in [
        json!({"ask_at": "18:00", "due_at": "17:00"}),
        json!({"ask_at": "5pm"}),
        json!({"questions": ["1", "2", "3", "4", "5", "6"]}),
        json!({"who": ["scout"]}),
        json!({"who": ["nobody"]}),
        json!({"language": "ja\n"}),
    ] {
        assert!(t.try_set(b.clone()).is_err(), "{b}");
    }
    // Who may set it up, and a member may not.
    let r = t.srv.with_store(|s| {
        set(
            &t.srv,
            s,
            &t.ken.id,
            serde_json::from_value(json!({"space": t.space, "on": false}))?,
        )
    });
    assert!(r.is_err());
    // Over a change of the clocks the time stays the local one.
    let st = Settings {
        on: true,
        time_zone: "America/New_York".into(),
        ..Settings::default()
    };
    let at = |iso: &str| {
        let now = iso.parse::<jiff::Timestamp>().unwrap().as_millisecond();
        jiff::Timestamp::from_millisecond(st.day(now).unwrap().ask)
            .unwrap()
            .to_string()
    };
    assert_eq!(at("2026-03-06T12:00:00Z"), "2026-03-06T22:00:00Z");
    assert_eq!(at("2026-03-09T12:00:00Z"), "2026-03-09T21:00:00Z");
}

// MARK: Basecamp

/// Basecamp's sign-in and check-ins, stood in for. Keeps the answers, and
/// who wrote what.
#[derive(Clone, Default)]
struct Basecamp {
    answers: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    did: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl Basecamp {
    async fn serve(&self) -> String {
        let bc = self.clone();
        let app = Router::new().fallback(
            move |m: axum::http::Method, u: axum::http::Uri, h: HeaderMap, b: String| {
                let bc = bc.clone();
                async move {
                    let (status, v) = bc.answer(m.as_str(), &u, &h, &b);
                    (axum::http::StatusCode::from_u16(status).unwrap(), Json(v))
                }
            },
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        base
    }

    fn answer(&self, m: &str, u: &axum::http::Uri, h: &HeaderMap, b: &str) -> (u16, Value) {
        let q = u.query().unwrap_or("");
        if u.path() == "/authorization/token" {
            assert!(
                q.contains("client_secret=shh") && q.contains("code=ken"),
                "{q}"
            );
            return (
                200,
                json!({"access_token": "bt-ken", "refresh_token": "r", "expires_in": 1209600}),
            );
        }
        let (who, name) = match h.get("authorization").and_then(|v| v.to_str().ok()) {
            Some("Bearer bt-space") => (1, "Mia"),
            Some("Bearer bt-ken") => (5, "Ken T"),
            _ => return (401, json!({})),
        };
        let mut all = self.answers.lock().unwrap();
        let body: Value = serde_json::from_str(b).unwrap_or(Value::Null);
        let content = body["question_answer"]["content"].clone();
        let question = json!({"id": 42, "title": "What did you work on today?", "app_url": "https://3.basecamp.com/99/q/42",
            "bucket": {"id": 7, "name": "Studio"}, "paused": false, "schedule": {"days": [1, 2], "hour": 17, "minute": 0}});
        match (m, u.path()) {
            ("GET", "/99/my/profile.json") => (200, json!({"id": who, "name": name})),
            ("GET", "/99/projects.json") => (
                200,
                json!([{"id": 7, "dock": [{"id": 8, "name": "questionnaire", "enabled": true}]}]),
            ),
            ("GET", "/99/questionnaires/8/questions.json") => (200, json!([question])),
            ("GET", "/99/questions/42.json") => (200, question),
            ("GET", "/99/questions/42/answers.json") => {
                assert!(q.contains("date="), "{q}");
                let only = q
                    .split('&')
                    .find_map(|p| p.strip_prefix("creator_id="))
                    .map(str::to_string);
                let v: Vec<&Value> = all
                    .iter()
                    .filter(|a| {
                        a["status"] == "active"
                            && only
                                .as_ref()
                                .is_none_or(|o| a["creator"]["id"].as_u64() == o.parse().ok())
                    })
                    .collect();
                (200, json!(v))
            }
            ("POST", "/99/questions/42/answers.json") => {
                let id = 100 + all.len();
                self.did.lock().unwrap().push(format!("{name} answers"));
                let a = json!({"id": id, "status": "active", "content": content, "group_on": body["question_answer"]["group_on"],
                    "creator": {"id": who, "name": name}, "updated_at": "1", "app_url": format!("https://3.basecamp.com/99/a/{id}")});
                all.push(a.clone());
                (201, a)
            }
            ("PUT", p) => {
                let id = p
                    .split('/')
                    .find_map(|x| {
                        x.trim_end_matches(".json")
                            .parse::<u64>()
                            .ok()
                            .filter(|n| *n >= 100)
                    })
                    .unwrap();
                let Some(a) = all.iter_mut().find(|a| a["id"] == id) else {
                    return (404, json!({}));
                };
                assert_eq!(a["creator"]["id"], who, "somebody else's answer");
                if p.ends_with("/status/trashed.json") {
                    a["status"] = json!("trashed");
                    self.did.lock().unwrap().push(format!("{name} takes back"));
                } else {
                    a["content"] = content;
                    self.did.lock().unwrap().push(format!("{name} changes"));
                }
                (200, a.clone())
            }
            _ => (404, json!({})),
        }
    }

    /// Someone answers in Basecamp itself.
    fn write(&self, id: u64, who: u64, name: &str, text: &str, day: &str, at: &str) {
        let mut all = self.answers.lock().unwrap();
        all.retain(|a| a["id"] != id);
        all.push(json!({"id": id, "status": "active", "content": format!("<div>{text}</div>"), "group_on": day,
            "creator": {"id": who, "name": name}, "updated_at": at, "app_url": format!("https://3.basecamp.com/99/a/{id}")}));
    }

    fn shown(&self) -> Vec<String> {
        self.answers
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a["status"] == "active")
            .map(|a| a["content"].as_str().unwrap().to_string())
            .collect()
    }

    fn did(&self) -> Vec<String> {
        std::mem::take(&mut *self.did.lock().unwrap())
    }
}

impl Team {
    async fn tie(&self) -> Basecamp {
        let bc = Basecamp::default();
        let base = bc.serve().await;
        self.srv
            .with_store(|s| {
                s.conn().execute(
                    "INSERT INTO srv_basecamp(id, space, name, config, secret, api, status, created_by, created_at)
                     VALUES ('bc_1', ?1, 'Basecamp', ?2, ?3, ?4, 'connected', ?5, 1)",
                    params![
                        self.space,
                        json!({"client_id": "app", "launchpad": base}).to_string(),
                        json!({"client_secret": "shh", "access_token": "bt-space"}).to_string(),
                        format!("{base}/99"),
                        self.aiko.id
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        let q = basecamp::questions(&self.srv, &self.space).await.unwrap();
        assert_eq!(q[0]["project"], "Studio", "{q}");
        let b = |who: &str| {
            let b = serde_json::from_value(json!({"space": self.space, "question": "42"})).unwrap();
            let (srv, who) = (self.srv.clone(), who.to_string());
            async move { basecamp::choose(&srv, &who, b).await }
        };
        assert!(b(&self.ken.id).await.is_err(), "only admins");
        let v = b(&self.aiko.id).await.unwrap();
        assert_eq!(v["basecamp"]["question"]["id"], "42", "{v}");
        bc
    }

    fn enter(&self, p: &Person, code: Option<&str>) -> Result<Value> {
        self.srv
            .with_store(|s| basecamp::sign_in(&self.srv, s, &p.id, &self.space, code))
    }

    async fn ken_signs_in(&self) {
        let v = self.enter(&self.ken, None).unwrap();
        let state = v["sign_in"]
            .as_str()
            .unwrap()
            .split("state=")
            .nth(1)
            .unwrap()
            .to_string();
        let id = state.split('.').next().unwrap().to_string();
        assert!(basecamp::finish(&self.srv, &id, "dbp_x.wrong", "ken")
            .await
            .is_err());
        let page = basecamp::finish(&self.srv, &id, &state, "ken")
            .await
            .unwrap();
        let code: String = page
            .split("Blastfurnace: ")
            .nth(1)
            .unwrap()
            .chars()
            .take(7)
            .collect();
        // Not signed in until the code is typed, by the one who started.
        assert_eq!(self.view(&self.ken)["basecamp"]["me"]["connected"], false);
        assert!(self.enter(&self.aiko, Some(&code)).is_err());
        self.enter(&self.ken, Some(&code)).unwrap();
        assert_eq!(self.view(&self.ken)["basecamp"]["me"]["name"], "Ken T");
    }

    fn state_of(&self, handle: &str) -> (String, String) {
        let v = self.view(&self.aiko);
        let p = v["today"]["people"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["person"]["handle"] == handle)
            .unwrap()
            .clone();
        (
            p["state"].as_str().unwrap_or("").into(),
            p["how"].as_str().unwrap_or("").into(),
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_is_its_persons_own_answer_in_basecamp() {
    let t = Team::new();
    let bc = t.tie().await;
    t.at(t.ask).await;
    t.reply(&t.aiko, "Mended the roof.", true);
    t.at(t.ask + 30_000).await;
    // Aiko hasn't signed in: nothing goes out in anyone else's name.
    assert!(bc.did().is_empty());

    t.ken_signs_in().await;
    t.reply(&t.ken, "- Fixed [Login](blastfurnace://post/p_1)", true);
    t.at(t.ask + 60_000).await;
    t.at(t.ask + 90_000).await;
    assert_eq!(bc.did(), ["Ken T answers"]);
    assert_eq!(bc.shown(), ["<ul><li>Fixed Login</li></ul>"]);
    // It doesn't come back as a second one.
    t.at(t.ask + 10 * 60_000).await;
    assert_eq!(t.replies().len(), 2);

    // Changed here, changed there; taken back here, gone there.
    let c = t.view(&t.ken)["today"]["mine"]["comment"]
        .as_str()
        .unwrap()
        .to_string();
    t.by(
        &t.ken,
        &t.space,
        Op::CommentEdit {
            comment: c.clone(),
            body: "Fixed it all.".into(),
        },
    );
    t.at(t.ask + 11 * 60_000).await;
    assert_eq!(bc.shown(), ["<div>Fixed it all.</div>"]);
    t.by(&t.ken, &t.space, Op::Delete { target: c });
    t.at(t.ask + 12 * 60_000).await;
    assert!(bc.shown().is_empty());
    assert_eq!(bc.did(), ["Ken T changes", "Ken T takes back"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limited_accounts_reports_stay_out_of_basecamp() {
    let t = Team::new();
    t.sql(&format!(
        "INSERT INTO srv_desks(space, slug, config, email_secret) VALUES ('{}', 'help', '{{}}', 'x')",
        t.space
    ));
    let bc = t.tie().await;
    t.at(t.ask).await;
    t.ken_signs_in().await;
    only_support(&t);
    t.reply(&t.ken, "Answered a refund.", true);
    t.at(t.ask + 60_000).await;
    assert!(bc.did().is_empty());
    // Lifted again, their sign-in works as before.
    t.sql("DELETE FROM srv_access");
    t.at(t.ask + 90_000).await;
    assert_eq!(bc.did(), ["Ken T answers"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_in_basecamp_is_the_report_of_who_signed_in() {
    let t = Team::new();
    let bc = t.tie().await;
    t.me(&t.ken, json!({"automatic": true})).unwrap();
    let post = t.post(&t.ken, &t.space, "Login");
    t.task(&t.ken, &post, "Fix login", &t.ken, TaskStatus::Done);
    t.at(t.ask).await;
    let day = day_of(&t);
    bc.write(100, 5, "Ken T", "Did it, @aiko", &day, "1");
    bc.write(101, 9, "aiko", "Not her", &day, "1");
    t.at(t.ask + 6 * 60_000).await;
    // A name that looks right makes nobody anyone.
    assert_eq!(t.state_of("aiko").0, "waiting");
    assert_eq!(t.state_of("ken").0, "waiting");
    let r = t.replies();
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(r.iter().all(|x| x.0 == t.srv.bot.account));
    assert!(r[0].1.starts_with("**Ken T** on Basecamp:"), "{r:?}");
    assert!(blastfurnace_proto::text::mentions(&r[0].1).is_empty());

    t.ken_signs_in().await;
    t.at(t.ask + 7 * 60_000).await;
    assert_eq!(t.state_of("ken"), ("sent".into(), "basecamp".into()));
    // So none goes out for them, here or there.
    t.at(t.due).await;
    t.at(t.due + 60_000).await;
    assert_eq!(t.replies().len(), 2);
    assert_eq!(t.reminders().len(), 1);
    assert!(bc.did().is_empty());

    // Changed there, changed here; deleted there, gone here.
    bc.write(100, 5, "Ken T", "Did more", &day, "2");
    t.at(t.due + 10 * 60_000).await;
    assert!(t.replies().iter().any(|r| r.1.contains("Did more")));
    bc.answers.lock().unwrap().retain(|a| a["id"] != 100);
    t.at(t.due + 20 * 60_000).await;
    assert_eq!(t.replies().len(), 1);
    assert_eq!(t.state_of("ken").0, "waiting");
}

#[tokio::test(flavor = "multi_thread")]
async fn one_who_answered_in_both_keeps_both_and_untying_forgets_the_sign_ins() {
    let t = Team::new();
    let bc = t.tie().await;
    t.ken_signs_in().await;
    t.at(t.ask).await;
    let day = day_of(&t);
    bc.write(100, 5, "Ken T", "Wrote it there", &day, "1");
    t.reply(&t.ken, "And here.", true);
    t.at(t.ask + 30_000).await;
    assert!(bc.did().is_empty(), "their own answer stands");
    assert_eq!(bc.shown(), ["<div>Wrote it there</div>"]);

    let off = serde_json::from_value(json!({"space": t.space})).unwrap();
    let v = basecamp::choose(&t.srv, &t.aiko.id, off).await.unwrap();
    assert!(v["basecamp"]["question"].is_null());
    let left: i64 = t
        .srv
        .with_store(|s| {
            Ok(s.conn()
                .query_row("SELECT count(*) FROM srv_daily_basecamp_people", [], |r| {
                    r.get(0)
                })?)
        })
        .unwrap();
    assert_eq!(left, 0);
}
