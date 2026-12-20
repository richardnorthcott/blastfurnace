// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Importing a whole Kintone app: over its API (here) or from its CSV export
//! (`kintone_csv.rs`). Records are mapped by the live connection's own
//! [`Reader`], under the same ids, so the two never bring a record twice.
//!
//! Records cost a request per 500, comments one or more per record. An app
//! has 10,000 requests a day for everyone, so an app's imports read the
//! comments of at most [`COMMENTS_A_DAY`] requests' worth of records in a
//! day; the job says how many are left and the next import goes on with
//! those. Attachments don't count and are fetched as their posts are made.

use super::model::{Bundle, Comment, Item, Person, Source, Task};
use super::{map_get, map_set, Counts, Req};
use crate::forge::clip;
use crate::tongs::kintone::{self, FileRef, Form, Place, Reader};
use crate::tongs::{kintone_sync, AddReq, Api};
use crate::Shared;
use anyhow::{Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, Op};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

/// Requests for comments all imports of one app make in a day, at most.
const COMMENTS_A_DAY: u32 = 4_000;
/// Comment reads that fail one after another before we stop asking.
const FAILS: u32 = 3;

/// Puts records, as the live connection maps them, into a bundle.
pub(super) struct Builder {
    pub b: Bundle,
    container: String,
    people: HashSet<String>,
    /// The server's upload limit, in bytes.
    limit: u64,
    too_big: usize,
}

impl Builder {
    pub fn new(r: &Reader, limit: u64) -> Builder {
        let mut b = Bundle::new(Source::Kintone);
        let container = b.container(&r.place.scope(), &r.form.name, "app");
        b.warnings = r.form.left_out();
        b.more = json!({
            "fields": r.form.fields.iter().map(kintone::Field::json).collect::<Vec<_>>(),
            "suggested": r.form.suggest(),
            "mapped": r.map,
        });
        Builder {
            b,
            container,
            people: HashSet::new(),
            limit,
            too_big: 0,
        }
    }

    /// A person by login name, which is theirs alone (names aren't).
    fn person(&mut self, (login, name): &(String, String)) -> String {
        if login.is_empty() {
            return self.b.person_named(name, None);
        }
        let id = format!("login:{login}");
        if self.people.insert(id.clone()) {
            self.b.people.push(Person {
                id: id.clone(),
                name: name.clone(),
                email: login.contains('@').then(|| login.clone()),
                handle: Some(login.split('@').next().unwrap_or(login).to_lowercase()),
            });
        }
        id
    }

    pub fn add(&mut self, it: crate::tongs::Item) {
        let rec = it.record.map(|r| *r).unwrap_or_default();
        let author = match rec.author.1.is_empty() {
            true => String::new(),
            false => self.person(&rec.author),
        };
        let assignees = rec.assignees.iter().map(|a| self.person(a)).collect();
        self.too_big += rec.files.iter().filter(|f| f.size > self.limit).count();
        self.b.items.push(Item {
            id: it.id,
            key: it.key,
            container: self.container.clone(),
            title: it.title,
            body: it.body,
            author,
            created: if rec.created > 0 {
                rec.created
            } else {
                it.updated
            },
            url: it.url,
            task: Some(Task {
                status: it.status,
                done: it.done,
                cancelled: false,
                assignees,
                due: it.due,
                priority: None,
            }),
            pm: it.pm,
            labels: it.labels,
            extra: rec.facts,
            get: rec
                .files
                .into_iter()
                .filter(|f| !f.key.is_empty())
                .collect(),
            ..Item::default()
        });
    }

    /// A comment on the item at `i`, under the live connection's id.
    pub fn comment(&mut self, i: usize, c: crate::tongs::Comment) {
        let author = self.person(&(c.login, c.author));
        self.b.items[i].comments.push(Comment {
            id: c.id,
            author,
            created: c.created,
            body: c.body,
            ..Comment::default()
        });
    }

    pub fn finish(mut self) -> Bundle {
        if self.too_big > 0 {
            self.b.warnings.push(format!(
                "{} attachments are over this server's upload limit ({} MB) and stay in Kintone; their names are in the posts. Raise the limit and import again to bring them.",
                self.too_big,
                self.limit >> 20
            ));
        }
        self.b
    }
}

/// Today's count of comment requests imports made to an app.
fn spent(s: &Store, place: &Place, add: u32) -> Result<u32> {
    let key = format!("kintone_import:{}", place.scope());
    let day = now_ms().div_euclid(86_400_000);
    let n = s
        .meta_get(&key)?
        .and_then(|v| {
            let (d, n) = v.split_once(':')?;
            (d.parse() == Ok(day)).then(|| n.parse().unwrap_or(0))
        })
        .unwrap_or(0u32)
        + add;
    if add > 0 {
        s.meta_set(&key, &format!("{day}:{n}"))?;
    }
    Ok(n)
}

/// Reads an app over the API. A preview (`all` off) leaves comments out:
/// they'd cost a request per record twice.
pub(super) async fn read(
    srv: &Shared,
    req: &Req,
    all: bool,
) -> Result<(Bundle, Option<String>, Api)> {
    let (space, api, form) = match &req.connection {
        Some(id) => {
            let (space, api) = kintone_sync::connected(srv, id)?;
            // An import's requests have their own limit, so a large one
            // doesn't stop the connection's syncs for the day.
            let form = kintone::read_form(&api).await?;
            (Some(space), api, form)
        }
        None => {
            let add = AddReq {
                tool: Source::Kintone.id().into(),
                project: req.project.clone(),
                token: req.token.clone().context(
                    "invalid: a Kintone import needs the app's API token (or connection), or its CSV export",
                )?,
                site: req.site.clone(),
                base: req.base.clone(),
                ..AddReq::default()
            };
            let (api, form) = kintone_sync::open(&add).await?;
            (None, api, form)
        }
    };
    let r = reader(Place::of(&api)?, form, req, Some(&api))?;
    let limit = srv.with_store(|s| Ok(crate::admin::upload_limit_bytes(s) as u64))?;
    let mut out = Builder::new(&r, limit);
    let mut after = 0;
    loop {
        let (rows, next) = kintone::records(&api, "", after, 1).await?;
        rows.iter().for_each(|v| out.add(r.item(v, true)));
        match next {
            Some(n) if out.b.items.len() <= super::MAX_ITEMS => after = n,
            _ => break,
        }
    }
    if all {
        comments(srv, &api, &r.place, &mut out).await?;
    } else if !out.b.items.is_empty() {
        out.b.warnings.push(
            "Comments are read when the import runs (Kintone takes a request per record for them), so they aren't counted here."
                .into(),
        );
    }
    Ok((out.finish(), space, api))
}

/// The mapping asked for, else the connection's, else a guess.
fn reader(place: Place, form: Form, req: &Req, api: Option<&Api>) -> Result<Reader> {
    let saved = api.and_then(kintone::saved_map);
    let map = form.check_map(req.mapping.fields.as_ref().or(saved.as_ref()))?;
    let mut statuses: HashMap<String, String> = api
        .and_then(|a| serde_json::from_value(a.cfg["status_map"].clone()).ok())
        .unwrap_or_default();
    statuses.extend(req.mapping.statuses.clone());
    Ok(Reader::new(place, form, map, &statuses))
}

async fn comments(srv: &Shared, api: &Api, place: &Place, out: &mut Builder) -> Result<()> {
    // Those an earlier import didn't get to come first.
    let (mut order, before): (Vec<(bool, usize)>, u32) = srv.with_store(|s| {
        let mut v = vec![];
        for (i, it) in out.b.items.iter().enumerate() {
            v.push((map_get(s, "kintone", "", "read", &it.id)?.is_some(), i));
        }
        Ok((v, spent(s, place, 0)?))
    })?;
    order.sort();
    let start = api.calls.load(Ordering::Relaxed);
    let made = || api.calls.load(Ordering::Relaxed) - start;
    let (mut left, mut again, mut fails) = (0, 0, 0);
    let mut why = String::new();
    for (was_read, i) in order {
        if before + made() >= COMMENTS_A_DAY || fails >= FAILS {
            if was_read {
                again += 1;
            } else {
                left += 1;
            }
            continue;
        }
        let id = out.b.items[i].id.clone();
        match kintone::comments_after(api, &id, 0).await {
            Ok((list, _)) => {
                fails = 0;
                out.b.items[i].comments_read = true;
                for c in list {
                    out.comment(i, c);
                }
            }
            Err(e) => {
                fails += 1;
                left += 1;
                why = format!("{e:#}");
            }
        }
    }
    let n = made();
    srv.with_store(|s| spent(s, place, n))?;
    if left > 0 {
        out.b.warnings.push(if why.is_empty() {
            format!(
                "Comments of {left} records weren't read, to stay under Kintone's daily limit; import again after 9:00 Japan time to go on with them."
            )
        } else {
            format!("Comments of {left} records weren't read: {}", clip(&why, 200))
        });
    }
    if again > 0 {
        out.b.warnings.push(format!(
            "{again} records whose comments came with an earlier import weren't asked for newer ones."
        ));
    }
    Ok(())
}

/// Reads a CSV export (or a ZIP of it and its comments). It doesn't say
/// which app it is from, so the request does: record numbers start at 1 in
/// every app.
pub(super) fn read_csv(srv: &Shared, req: &Req, files: Vec<Vec<u8>>) -> Result<Bundle> {
    let place = req
        .site
        .as_deref()
        .zip(req.project.as_deref())
        .context("invalid: a Kintone CSV doesn't say which app it is from; give site and project too (example.cybozu.com and 12, from the app's address https://example.cybozu.com/k/12/)")
        .and_then(|(s, p)| Place::parse(s, p))?;
    let (known, limit) = srv.with_store(|s| {
        Ok((
            kintone_sync::known_form(s, &place)?,
            crate::admin::upload_limit_bytes(s) as u64,
        ))
    })?;
    super::kintone_csv::read(files, place, known.as_ref(), limit, |place, form| {
        reader(place, form, req, None)
    })
}

/// Fetches and attaches a post's files that aren't there yet, one at a time
/// and not while holding the store. What can't come is counted and said.
pub(super) fn attach(
    srv: &Shared,
    api: &Api,
    it: &Item,
    job: &str,
    n: &mut Counts,
    errors: &mut Vec<String>,
) -> Result<()> {
    if it.get.is_empty() {
        return Ok(());
    }
    let (found, limit) = srv.with_store(|s| {
        Ok((
            map_get(s, "kintone", "", "item", &it.id)?,
            crate::admin::upload_limit_bytes(s) as u64,
        ))
    })?;
    let Some((space, post, _)) = found else {
        return Ok(());
    };
    let mut seen: HashMap<String, usize> = HashMap::new();
    for f in &it.get {
        let name = format!("{}#{}:{}:{}", it.id, f.field, f.name, f.size);
        let nth = seen.entry(name.clone()).or_default();
        *nth += 1;
        let old = format!("{name}:{nth}");
        if srv
            .with_store(|s| map_get(s, "kintone", "", "file", &old))?
            .is_some()
        {
            continue;
        }
        let kept = if f.size > limit {
            Ok(false)
        } else {
            keep(srv, api, f, limit, &space, &post)
        };
        match kept {
            Ok(true) => {
                n.files += 1;
                srv.with_store(|s| {
                    map_set(
                        s, "kintone", "", "file", &old, None, &space, &post, None, None, job,
                    )
                })?;
            }
            Ok(false) => n.files_skipped += 1,
            Err(_) => {
                n.files_skipped += 1;
                if errors.len() < super::MAX_ERRORS {
                    errors.push(format!(
                        "{}: an attachment couldn't be brought (Kintone didn't give it, or this server doesn't keep files of its type)",
                        it.key.as_deref().unwrap_or("?")
                    ));
                }
            }
        }
    }
    Ok(())
}

fn keep(srv: &Shared, api: &Api, f: &FileRef, limit: u64, space: &str, post: &str) -> Result<bool> {
    let got = tokio::runtime::Handle::current().block_on(kintone::download(api, &f.key, limit))?;
    let Some(bytes) = got else { return Ok(false) };
    srv.with_store(|s| {
        let bot = &srv.bot;
        let file = crate::attachments::keep_bytes(srv, s, &bot.account, &f.name, None, &bytes)?;
        super::apply(
            s,
            bot,
            space,
            Op::Attach {
                target: post.to_string(),
                file,
                on: true,
            },
        )
    })?;
    Ok(true)
}

/// Adds who could read the records to each space of a preview.
pub(super) fn say_readers(s: &Store, v: &mut Value) -> Result<()> {
    for sp in v["spaces"].as_array_mut().into_iter().flatten() {
        let t = &mut sp["target"];
        if let Some(id) = t["space"].as_str().map(str::to_string) {
            let (people, agents) = kintone_sync::readers(s, &id)?;
            t["readers"] = json!(people);
            t["agents"] = json!(agents);
        }
    }
    Ok(())
}
