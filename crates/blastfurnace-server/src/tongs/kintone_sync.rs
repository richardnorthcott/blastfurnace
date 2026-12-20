// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Following a Kintone app: what a sync reads and in what order, kept far
//! under Kintone's 10,000 requests per app and day.
//!
//! Each sync (every 5 minutes, 288 a day) asks for the records changed
//! since the last one, 500 at a time (one request when nothing much
//! changed); comments of those, one request each, at most 50 a sync with the
//! rest queued; comments of 4 records that didn't change, in turn, as
//! Kintone's docs don't say whether a comment counts as a change; and
//! whether 500 of the records here still exist (Kintone has no list of
//! deleted ones). The app's form and process are read again every hour (4).
//! That is about 1,800 a day when nothing changes. [`pace`] slows down from
//! two thirds of [`BUDGET`] and stops at it until Kintone's day turns (0:00 UTC,
//! 9:00 in Japan).
//!
//! What's under way (a long page run, comments still to read) is kept in the
//! connection's `meta.kintone`, so a stop or restart goes on from there.

use super::kintone::{self, FieldMap, Form, Place, Reader};
use super::{
    apply, bring_comments, can_manage, config_of, lock_of, pm, AddReq, Api, Comment, Conn, Item,
    Limited, Tool, COMMENT_READS, FIRST,
};
use crate::forge::{clip, Ctx};
use crate::{blocking, db, Shared};
use anyhow::{anyhow, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, Card, CardField, Op, PostState, TaskStatus};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

/// Requests a connection makes in one of Kintone's days, at most. The
/// company's other integrations share the app's 10,000.
pub(super) const BUDGET: u32 = 3_000;
const DAY: i64 = 86_400_000;
/// How often the app's form and process are read again.
const FORM_EVERY: i64 = 3_600_000;
/// Between syncs once two thirds of the budget are used.
const SLOW_EVERY: i64 = 20 * 60_000;
/// Unchanged records whose comments one sync looks at.
const TURNS: usize = 4;
/// Posts written at a time.
const CHUNK: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Pace {
    Full,
    /// Only what changed, every 20 minutes.
    Slow,
    /// Nothing until then (ms).
    Rest(i64),
}

/// How hard a connection may work after `used` requests today.
pub(super) fn pace(used: u32, now: i64) -> Pace {
    if used >= BUDGET {
        Pace::Rest((now.div_euclid(DAY) + 1) * DAY)
    } else if used >= BUDGET / 3 * 2 {
        Pace::Slow
    } else {
        Pace::Full
    }
}

fn used(meta: &Value, now: i64) -> u32 {
    let c = &meta["calls"];
    if c["day"].as_i64() == Some(now.div_euclid(DAY)) {
        c["n"].as_u64().unwrap_or(0) as u32
    } else {
        0
    }
}

/// Adds the requests `a` made to the connection's count for today.
pub(super) fn spent(srv: &Shared, id: &str, a: &Api) {
    let n = a.calls.swap(0, Ordering::Relaxed);
    if a.tool != Tool::Kintone || n == 0 {
        return;
    }
    let now = now_ms();
    let _ = srv.with_store(|s| {
        let meta: Option<String> = s
            .conn()
            .query_row("SELECT meta FROM srv_tongs WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(meta) = meta else { return Ok(()) };
        let before = used(&serde_json::from_str(&meta).unwrap_or_default(), now);
        let calls = json!({"day": now.div_euclid(DAY), "n": before + n});
        s.conn().execute(
            "UPDATE srv_tongs SET meta = json_set(meta, '$.calls', json(?2)) WHERE id = ?1",
            params![id, calls.to_string()],
        )?;
        Ok(())
    });
}

/// Whether the poll leaves a connection alone this time, to save requests.
pub(super) fn waiting(srv: &Shared, id: &str) -> bool {
    let row: Result<Option<(String, String, Option<i64>)>> = srv.with_store(|s| {
        Ok(s.conn()
            .query_row(
                "SELECT tool, meta, last_sync FROM srv_tongs WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    });
    let Ok(Some((tool, meta, last))) = row else {
        return false;
    };
    if tool != Tool::Kintone.id() {
        return false;
    }
    let now = now_ms();
    match pace(
        used(&serde_json::from_str(&meta).unwrap_or_default(), now),
        now,
    ) {
        Pace::Full => false,
        Pace::Slow => last.is_some_and(|t| now - t < SLOW_EVERY),
        Pace::Rest(_) => true,
    }
}

// MARK: connecting

/// The app a request names, and its form; nothing is kept.
pub(crate) async fn open(req: &AddReq) -> Result<(Api, Form)> {
    let (tool, cfg, sec) = config_of(req)?;
    let place = Place::parse(
        req.site.as_deref().unwrap_or(""),
        req.project.as_deref().unwrap_or(""),
    )?;
    let a = Api::new(tool, cfg, sec, place.project())?;
    let form = kintone::read_form(&a).await?;
    Ok((a, form))
}

/// Puts the form and the mapping into the config a connection keeps.
pub(super) fn settle(
    a: &mut Api,
    form: &Form,
    fields: Option<&FieldMap>,
    status_map: &HashMap<String, String>,
) -> Result<()> {
    form.check_status_map(status_map)?;
    a.cfg["fields"] = json!(form.check_map(fields)?);
    a.cfg["status_map"] = json!(form.status_map(status_map));
    a.cfg["form"] = json!(form);
    Ok(())
}

/// Who could read records brought into a space: its people, and its agents.
pub(crate) fn readers(s: &Store, space: &str) -> Result<(i64, i64)> {
    Ok(s.conn().query_row(
        "SELECT count(*) FILTER (WHERE a.agent = 0), count(*) FILTER (WHERE a.agent != 0 AND a.handle != 'furnace')
         FROM members m JOIN accounts a ON a.id = m.account WHERE m.space = ?1",
        [space],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

/// An app as `tool_projects` answers it, with what choosing a mapping takes.
pub(super) fn row(
    srv: &Shared,
    space: &str,
    a: &Api,
    form: &Form,
    now: Option<(&Value, &Value)>,
) -> Result<Value> {
    let ((people, agents), open) = srv.with_store(|s| {
        let open = s
            .conn()
            .prepare("SELECT 1 FROM spaces WHERE id = ?1 AND kind = 'open'")?
            .exists([space])?;
        Ok((readers(s, space)?, open))
    })?;
    let mut v = json!({
        "id": a.project,
        "name": form.name,
        "fields": form.fields.iter().map(kintone::Field::json).collect::<Vec<_>>(),
        "statuses": form.states.iter().map(|s| &s.name).collect::<Vec<_>>(),
        "suggested": form.suggest(),
        "status_map": form.status_map(&HashMap::new()),
        "readers": people,
        "agents": agents,
        "open": open,
        "warnings": form.left_out(),
    });
    if let Some((fields, statuses)) = now {
        v["mapping"] = fields.clone();
        v["status_map"] = statuses.clone();
    }
    Ok(v)
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateReq {
    #[serde(default)]
    pub name: Option<String>,
    /// A new API token for the same app.
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub fields: Option<FieldMap>,
    #[serde(default)]
    pub status_map: Option<HashMap<String, String>>,
}

/// Changes a connection's name, token or mapping. Posts that are here are
/// written again with a new mapping by the next sync, which starts at once.
pub(super) async fn update(srv: &Shared, actor: &str, id: &str, req: &UpdateReq) -> Result<Value> {
    srv.with_store(|s| {
        let space: String = s
            .conn()
            .query_row("SELECT space FROM srv_tongs WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?
            .context("no such tool connection")?;
        ensure!(
            can_manage(s, &space, actor)?,
            "forbidden: space admins change project tools"
        );
        Ok(())
    })?;
    let lock = lock_of(id);
    let guard = lock.lock().await;
    let mut c = super::load(srv, id)?;
    ensure!(
        c.api.tool == Tool::Kintone,
        "invalid: only Kintone connections can be changed; connect the others again"
    );
    if let Some(t) = req
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        ensure!(t.len() < 4096, "invalid: Kintone needs a token");
        c.api.sec["token"] = json!(t);
    }
    let form = kintone::read_form(&c.api).await;
    spent(srv, id, &c.api);
    let form = form?;
    let before = (c.api.cfg["fields"].clone(), c.api.cfg["status_map"].clone());
    let fields = req.fields.clone().or_else(|| kintone::saved_map(&c.api));
    // Statuses the app no longer has are left behind.
    let mut statuses: HashMap<String, String> =
        serde_json::from_value(before.1.clone()).unwrap_or_default();
    statuses.retain(|k, _| form.states.iter().any(|s| s.name == *k));
    statuses.extend(req.status_map.clone().unwrap_or_default());
    settle(&mut c.api, &form, fields.as_ref(), &statuses)?;
    let now = (c.api.cfg["fields"].clone(), c.api.cfg["status_map"].clone());
    let remap = before != now;
    let mut st = State::of(&c.meta);
    st.again |= remap;
    let (cfg, sec) = (c.api.cfg.to_string(), c.api.sec.to_string());
    let name = req.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_tongs SET config = ?2, secret = ?3, name = coalesce(?4, name),
               meta = json_set(meta, '$.kintone', json(?5)) WHERE id = ?1",
            params![
                id,
                cfg,
                sec,
                name.map(|n| clip(n, 80)),
                serde_json::to_string(&st)?
            ],
        )?;
        db::audit(s, actor, "tool_changed", id)
    })?;
    let v = row(srv, &c.space, &c.api, &form, Some((&now.0, &now.1)))?;
    drop(guard);
    if remap {
        let (srv, id) = (srv.clone(), id.to_string());
        tokio::spawn(async move {
            if let Err(e) = super::sync(&srv, &id).await {
                super::record_error(&srv, &id, &e);
            }
        });
    }
    Ok(v)
}

// MARK: syncing

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// When the form was last read.
    form_at: i64,
    /// Changed records being read: since when, after which id, from when the
    /// next ones count.
    page: Option<(i64, u64, i64)>,
    /// Every record that is here is to be written again, after this id.
    again: bool,
    again_after: u64,
    /// Records whose comments are still to be read.
    unread: Vec<String>,
    /// The last one looked at in turn for comments, and for being there.
    turn: String,
    checked: String,
}

impl State {
    fn of(meta: &Value) -> State {
        serde_json::from_value(meta["kintone"].clone()).unwrap_or_default()
    }
}

/// Text from Kintone through the secret firewall.
pub(super) fn clean(s: &Store, it: &mut Item) {
    let fix = |t: &mut String| *t = crate::guard::inbound(s, t);
    fix(&mut it.title);
    fix(&mut it.body);
    it.labels.iter_mut().for_each(fix);
    for r in it.record.iter_mut() {
        r.facts.iter_mut().for_each(|f| fix(&mut f.1));
    }
    for f in it.pm.iter_mut().flat_map(|p| p.fields.iter_mut()) {
        if let Value::String(v) = &mut f.value {
            fix(v);
        }
    }
    clean_comments(s, it.comments.iter_mut().flatten());
}

fn clean_comments<'a>(s: &Store, list: impl Iterator<Item = &'a mut Comment>) {
    for c in list {
        c.body = crate::guard::inbound(s, &c.body);
    }
}

/// The revision a record had when we last read it.
pub(super) fn revision(srv: &Shared, id: &str, item: &str) -> Result<Option<String>> {
    srv.with_store(|s| {
        Ok(s.conn()
            .query_row(
                "SELECT sha FROM srv_forge_links WHERE hook = ?1 AND kind = 'tg_item' AND key = ?2",
                [id, item],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    })
}

/// Reads one record again and brings its post up to date.
pub(super) async fn refresh(srv: &Shared, id: &str, c: &Conn, item: &str) {
    if let Ok(it) = kintone::item(&c.api, item).await {
        let _ = apply(srv, id, c, vec![it], vec![], vec![], false).await;
    }
}

/// One sync. What was done is kept even when it fails halfway.
pub(super) async fn run(srv: &Shared, id: &str, mut c: Conn) -> Result<usize> {
    let now = now_ms();
    let before = used(&c.meta, now);
    let pace = pace(before, now);
    if let Pace::Rest(until) = pace {
        return Err(anyhow!("slow down: {}", resting(until)));
    }
    let mut w = Work {
        srv,
        id,
        st: State::of(&c.meta),
        n: 0,
        trouble: None,
        before,
    };
    let r = w.steps(&mut c, pace == Pace::Full).await;
    let (st, n, mut trouble) = (w.st.clone(), w.n, w.trouble.take());
    if w.left(&c) == 0 {
        if let Pace::Rest(until) = self::pace(BUDGET, now_ms()) {
            trouble = trouble.or(Some(resting(until)));
        }
    }
    spent(srv, id, &c.api);
    let ok = r.is_ok();
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_tongs SET cursor = ?2, meta = json_set(meta, '$.kintone', json(?3)),
               last_sync = CASE WHEN ?4 THEN ?5 ELSE last_sync END,
               error = CASE WHEN ?4 THEN ?6 ELSE error END WHERE id = ?1",
            params![
                id,
                c.cursor,
                serde_json::to_string(&st)?,
                ok,
                now_ms(),
                trouble.map(|t| clip(&t, 300))
            ],
        )?;
        Ok(())
    })?;
    r.map(|()| n)
}

fn resting(until: i64) -> String {
    format!(
        "this connection used its {BUDGET} requests for Kintone's day, to leave the rest of the app's 10,000 to others; it goes on at {}",
        blastfurnace_proto::time::minute_utc(until).unwrap_or_default()
    )
}

struct Work<'a> {
    srv: &'a Shared,
    id: &'a str,
    st: State,
    /// Events applied.
    n: usize,
    trouble: Option<String>,
    /// Requests used today before this sync.
    before: u32,
}

impl Work<'_> {
    fn left(&self, c: &Conn) -> u32 {
        BUDGET.saturating_sub(self.before + c.api.calls.load(Ordering::Relaxed))
    }

    fn say(&mut self, t: impl Into<String>) {
        self.trouble.get_or_insert(t.into());
    }

    async fn steps(&mut self, c: &mut Conn, full: bool) -> Result<()> {
        let started = now_ms();
        self.form(c).await?;
        let r = Reader::of(&c.api).await?;
        let first = c.cursor.is_none() && self.st.page.is_none();
        if first {
            self.take_over(c, &r)?;
            let rows = kintone::latest(&c.api, &r.form).await?;
            let items: Vec<Item> = rows.iter().take(FIRST).map(|v| r.item(v, true)).collect();
            self.write(c, items, true).await?;
            c.cursor = Some(started);
            // It is all new; the rest can wait for the next sync.
            return self.comments(c, full, true).await;
        }
        while self.st.again && self.left(c) > 0 {
            let (rows, next) = kintone::records(&c.api, "", self.st.again_after, 1).await?;
            let mut items: Vec<Item> = rows.iter().map(|v| r.item(v, true)).collect();
            let here = self.here(&items)?;
            items.retain(|i| here.contains(&i.id));
            self.write(c, items, false).await?;
            self.st.again = next.is_some();
            self.st.again_after = next.unwrap_or(0);
        }
        // A little overlap, for clocks and slow writes on Kintone's side.
        let (since, mut after, from) =
            self.st
                .page
                .unwrap_or((c.cursor.unwrap_or(started) - 3 * 60_000, 0, started));
        let cond = kintone::changed(&r.form, since)?;
        while self.left(c) > 0 {
            let (rows, next) = kintone::records(&c.api, &cond, after, 1).await?;
            let items = rows.iter().map(|v| r.item(v, true)).collect();
            self.write(c, items, false).await?;
            match next {
                Some(n) => {
                    after = n;
                    self.st.page = Some((since, after, from));
                }
                None => {
                    self.st.page = None;
                    c.cursor = Some(from);
                    break;
                }
            }
        }
        self.comments(c, full, false).await?;
        if full && self.left(c) > 0 {
            self.gone(c).await?;
        }
        Ok(())
    }

    /// Reads the app's form and process again, when it's time.
    async fn form(&mut self, c: &mut Conn) -> Result<()> {
        if c.api.cfg["form"].is_object() && now_ms() - self.st.form_at < FORM_EVERY {
            return Ok(());
        }
        let form = kintone::read_form(&c.api).await?;
        self.st.form_at = now_ms();
        let map = kintone::saved_map(&c.api);
        if form.check_map(map.as_ref()).is_err() {
            self.say("a field this connection uses is gone from the Kintone app; choose the fields again");
        }
        let v = json!(form);
        if c.api.cfg["form"] != v {
            c.api.cfg["form"] = v.clone();
            let given = serde_json::from_value(c.api.cfg["status_map"].clone()).unwrap_or_default();
            c.api.cfg["status_map"] = json!(form.status_map(&given));
            let cfg = c.api.cfg.to_string();
            self.srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_tongs SET config = ?2, project_name = ?3 WHERE id = ?1",
                    params![self.id, cfg, clip(&form.name, 200)],
                )?;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Custom fields an import of a CSV file made are known by the fields'
    /// names, as the file has no codes: go on with those.
    fn take_over(&self, c: &Conn, r: &Reader) -> Result<()> {
        let hook = pm::import_hook(Tool::Kintone, "", &c.space);
        let scope = r.place.scope();
        self.srv.with_store(|s| {
            let cx = Ctx {
                store: s,
                bot: &self.srv.bot,
                hook: self.id,
                space: &c.space,
                applied: vec![],
                woke: 0,
            };
            for f in r.form.fields.iter().filter(|f| f.label != f.code) {
                let Some(ty) = f.kept_as() else { continue };
                let made: Option<String> = cx
                    .store
                    .conn()
                    .query_row(
                        "SELECT l.post FROM srv_forge_links l JOIN field_defs d ON d.id = l.post AND d.type = ?3
                         WHERE l.hook = ?1 AND l.kind = 'tg_field' AND l.key = ?2",
                        params![hook, format!("{scope}:{}", f.label), ty.name()],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(id) = made {
                    cx.set_link("tg_field", &format!("{scope}:{}", f.code), &id, None)?;
                }
            }
            Ok(())
        })
    }

    /// Which of these items have a post through this connection.
    fn here(&self, items: &[Item]) -> Result<HashSet<String>> {
        self.srv.with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT 1 FROM srv_forge_links WHERE hook = ?1 AND kind = 'tg_item' AND key = ?2",
            )?;
            let mut out = HashSet::new();
            for i in items {
                if q.exists([self.id, i.id.as_str()])? {
                    out.insert(i.id.clone());
                }
            }
            Ok(out)
        })
    }

    /// Brings posts up to date, and queues their comments. A record that
    /// can't be written doesn't hold up the others.
    async fn write(&mut self, c: &Conn, items: Vec<Item>, first: bool) -> Result<()> {
        for chunk in items.chunks(CHUNK) {
            match apply(self.srv, self.id, c, chunk.to_vec(), vec![], vec![], first).await {
                Ok((n, t)) => {
                    self.n += n;
                    if let Some(t) = t {
                        self.say(t);
                    }
                }
                Err(_) => {
                    for it in chunk {
                        let one = vec![it.clone()];
                        match apply(self.srv, self.id, c, one, vec![], vec![], first).await {
                            Ok((n, _)) => self.n += n,
                            // Without the reason, which can quote the record.
                            Err(_) => self.say(format!(
                                "record {} couldn't be written here",
                                it.key.as_deref().unwrap_or("?")
                            )),
                        }
                    }
                }
            }
            let here = self.here(chunk)?;
            for it in chunk.iter().filter(|i| here.contains(&i.id)) {
                if !self.st.unread.contains(&it.id) {
                    self.st.unread.push(it.id.clone());
                }
            }
        }
        Ok(())
    }

    /// Reads comments: of changed records first, then a few others in turn.
    async fn comments(&mut self, c: &Conn, full: bool, first: bool) -> Result<()> {
        let mut list: Vec<(String, bool)> = vec![];
        let n = self.st.unread.len().min(COMMENT_READS);
        list.extend(self.st.unread[..n].iter().map(|i| (i.clone(), true)));
        if full && !first {
            for k in self.turn()? {
                if !list.iter().any(|l| l.0 == k) {
                    list.push((k, false));
                }
            }
        }
        for (item, queued) in list {
            if self.left(c) == 0 {
                break;
            }
            let read = match self.known(&item)? {
                Some((post, last)) => kintone::comments_after(&c.api, &item, last)
                    .await
                    .map(|(l, _)| Some((post, l))),
                None => Ok(None),
            };
            match read {
                Ok(Some((post, list))) if !list.is_empty() => self.bring(c, post, list).await?,
                Ok(_) => {}
                Err(e) if e.is::<Limited>() => return Err(e),
                Err(e) => {
                    let gone = e.to_string().starts_with("not found");
                    if !gone {
                        // Comments turned off in the app, most likely: ask
                        // no more this time.
                        self.say(format!("comments: {e:#}"));
                        self.st.unread.clear();
                        break;
                    }
                }
            }
            if queued {
                self.st.unread.retain(|i| *i != item);
            }
        }
        Ok(())
    }

    /// The post of a record and the number of its newest comment here.
    fn known(&self, item: &str) -> Result<Option<(String, u64)>> {
        self.srv.with_store(|s| {
            let post: Option<String> = s
                .conn()
                .query_row(
                    "SELECT l.post FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0
                     WHERE l.hook = ?1 AND l.kind = 'tg_item' AND l.key = ?2",
                    [self.id, item],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(post) = post else { return Ok(None) };
            let last: i64 = s.conn().query_row(
                "SELECT coalesce(max(CAST(substr(key, length(?2) + 2) AS INTEGER)), 0) FROM srv_forge_links
                 WHERE hook = ?1 AND kind = 'tg_comment' AND key > ?2 || '#' AND key < ?2 || '$' AND sha IS NULL",
                // Not our own (`sent`): others may have come just before it.
                [self.id, item],
                |r| r.get(0),
            )?;
            Ok(Some((post, last.max(0) as u64)))
        })
    }

    async fn bring(&mut self, c: &Conn, post: String, mut list: Vec<Comment>) -> Result<()> {
        let (srv, id, space) = (self.srv.clone(), self.id.to_string(), c.space.clone());
        self.n += blocking(move || {
            srv.with_store(|s| {
                clean_comments(s, list.iter_mut());
                let mut cx = Ctx {
                    store: s,
                    bot: &srv.bot,
                    hook: &id,
                    space: &space,
                    applied: vec![],
                    woke: 0,
                };
                bring_comments(&mut cx, Tool::Kintone, &post, list.iter())?;
                let n = cx.applied.len();
                if n > 0 {
                    srv.notify();
                }
                Ok(n)
            })
        })
        .await
        .map_err(|_| anyhow!("a comment couldn't be written here"))?;
        Ok(())
    }

    /// Open records to look at for comments although they didn't change:
    /// half of the 30 busiest here, half of all, each in turn.
    fn turn(&mut self) -> Result<Vec<String>> {
        let half = TURNS / 2;
        let (id, after) = (self.id, self.st.turn.clone());
        let every = now_ms() / (5 * 60_000);
        let out = self.srv.with_store(|s| {
            let open = "FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0 AND p.state = 'open'
                        WHERE l.hook = ?1 AND l.kind = 'tg_item'";
            let busy: Vec<String> = s
                .conn()
                .prepare(&format!(
                    "SELECT l.key {open} ORDER BY p.activity_at DESC, l.key LIMIT 30"
                ))?
                .query_map([id], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let next: Vec<String> = s
                .conn()
                .prepare(&format!("SELECT l.key {open} AND l.key > ?2 ORDER BY l.key LIMIT ?3"))?
                .query_map(params![id, after, half as i64], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            Ok((busy, next))
        })?;
        let (busy, next) = out;
        // Back to the first when the end is reached.
        self.st.turn = if next.len() < half {
            String::new()
        } else {
            next.last().cloned().unwrap_or_default()
        };
        let mut list = next;
        if !busy.is_empty() {
            let at = (every as usize * half) % busy.len();
            list.extend(
                busy.iter()
                    .cycle()
                    .skip(at)
                    .take(half.min(busy.len()))
                    .cloned(),
            );
        }
        let mut seen = HashSet::new();
        list.retain(|k| seen.insert(k.clone()));
        Ok(list)
    }

    /// Looks for deleted records among the next 500 that are here.
    async fn gone(&mut self, c: &Conn) -> Result<()> {
        let after = self.st.checked.clone();
        let keys: Vec<String> = self.srv.with_store(|s| {
            Ok(s.conn()
                .prepare(
                    "SELECT key FROM srv_forge_links WHERE hook = ?1 AND kind = 'tg_item' AND key > ?2
                     ORDER BY key LIMIT ?3",
                )?
                .query_map(params![self.id, after, kintone::PAGE as i64], |r| r.get(0))?
                .collect::<Result<_, _>>()?)
        })?;
        self.st.checked = if keys.len() < kintone::PAGE {
            String::new()
        } else {
            keys.last().cloned().unwrap_or_default()
        };
        let ids: Vec<u64> = keys
            .iter()
            .filter_map(|k| kintone::record_of(k).ok())
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let there = kintone::still_there(&c.api, &ids).await?;
        let gone: Vec<String> = keys
            .into_iter()
            .filter(|k| kintone::record_of(k).is_ok_and(|n| !there.contains(&n)))
            .collect();
        if gone.is_empty() {
            return Ok(());
        }
        let (srv, id, space) = (self.srv.clone(), self.id.to_string(), c.space.clone());
        self.n += blocking(move || {
            srv.with_store(|s| {
                let mut cx = Ctx {
                    store: s,
                    bot: &srv.bot,
                    hook: &id,
                    space: &space,
                    applied: vec![],
                    woke: 0,
                };
                for k in &gone {
                    deleted(&mut cx, k)?;
                }
                let n = cx.applied.len();
                srv.notify();
                Ok(n)
            })
        })
        .await
        .map_err(|_| anyhow!("a deleted record's post couldn't be closed"))?;
        Ok(())
    }
}

/// A record that is gone from Kintone: its post says so and is resolved, its
/// task is cancelled, and neither is followed any more. What people wrote
/// here stays; deleting the post is for them to decide.
fn deleted(cx: &mut Ctx, key: &str) -> Result<()> {
    if let Some(post) = cx.link("tg_item", key)? {
        let card: Option<String> =
            cx.store
                .conn()
                .query_row("SELECT card FROM posts WHERE id = ?1", [&post], |r| {
                    r.get(0)
                })?;
        if let Some(mut card) = card.and_then(|c| serde_json::from_str::<Card>(&c).ok()) {
            let now = "Deleted in Kintone".to_string();
            match card.fields.iter_mut().find(|f| f.label == "Status") {
                Some(f) => f.value = now,
                None => card.fields.insert(
                    0,
                    CardField {
                        label: "Status".into(),
                        value: now,
                    },
                ),
            }
            card.fields.truncate(20);
            card.actions.clear();
            cx.apply(Op::PostEdit {
                post: post.clone(),
                title: None,
                body: None,
                card: Some(card),
            })?;
        }
        cx.note(&post, "The record was deleted in Kintone.".into())?;
        cx.state(&post, PostState::Resolved)?;
        cancel_task(cx, key, &post)?;
    }
    cx.store.conn().execute(
        "DELETE FROM srv_forge_links WHERE hook = ?1 AND kind = 'tg_item' AND key = ?2",
        [cx.hook, key],
    )?;
    Ok(())
}

fn cancel_task(cx: &mut Ctx, key: &str, post: &str) -> Result<()> {
    type Row = (String, String, Option<String>, Option<i64>, i64, String);
    let t: Option<Row> = cx
        .store
        .conn()
        .query_row(
            "SELECT t.id, t.title, t.owner, t.due, t.priority, t.labels FROM srv_forge_links l
             JOIN tasks t ON t.id = l.post AND t.status IN ('todo', 'doing')
             WHERE l.hook = ?1 AND l.kind = 'tg_task' AND l.key = ?2",
            [cx.hook, key],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((task, title, owner, due, priority, labels)) = t else {
        return Ok(());
    };
    let full = pm::can_define(cx.store, cx.space, &cx.bot.account)?;
    cx.apply(Op::TaskSet {
        task,
        post: post.to_string(),
        comment: None,
        title,
        owner,
        due,
        status: TaskStatus::Cancelled,
        priority: priority.clamp(0, 3) as u8,
        labels: serde_json::from_str(&labels).unwrap_or_default(),
        start: None,
        milestone: None,
        depends_on: None,
        clear: if full {
            vec!["status_id".into()]
        } else {
            vec![]
        },
        estimate_minutes: None,
        work: Default::default(),
    })
}

/// A connection's app for an import: the API with its token, its space, and
/// the mapping it has.
pub(crate) fn connected(srv: &Shared, id: &str) -> Result<(String, Api)> {
    let c = super::load(srv, id)?;
    ensure!(
        c.api.tool == Tool::Kintone,
        "invalid: that connection is to {}, not Kintone",
        c.api.tool.name()
    );
    Ok((c.space, c.api))
}

/// The form a connection to the app keeps, for a file that has only names.
pub(crate) fn known_form(s: &Store, place: &Place) -> Result<Option<Form>> {
    let cfg: Option<String> = s
        .conn()
        .query_row(
            "SELECT config FROM srv_tongs WHERE tool = 'kintone' AND project = ?1
               AND json_extract(config, '$.host') = ?2 LIMIT 1",
            [place.project(), place.host.clone()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(cfg
        .and_then(|c| serde_json::from_str::<Value>(&c).ok())
        .and_then(|c| serde_json::from_value(c["form"].clone()).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slows_down_then_rests_until_kintones_day_turns() {
        // 2026-12-17 23:30 UTC is 8:30 in Japan, half an hour before.
        let now = 1_797_550_200_000;
        assert_eq!(pace(0, now), Pace::Full);
        assert_eq!(pace(BUDGET / 3 * 2, now), Pace::Slow);
        assert_eq!(pace(BUDGET, now), Pace::Rest(now + 30 * 60_000));
        let meta = json!({"calls": {"day": now.div_euclid(DAY), "n": 2_900}});
        assert_eq!(used(&meta, now), 2_900);
        assert_eq!(used(&meta, now + 30 * 60_000), 0, "a new day");
        // A quiet day never slows down, and the busiest leaves two thirds of
        // Kintone's limit to others.
        let quiet = 288 * (1 + TURNS as u32 + 1) + 24 * 4;
        assert!(quiet < BUDGET / 3 * 2, "{quiet}");
        assert!(BUDGET * 3 < 10_000);
    }
}
