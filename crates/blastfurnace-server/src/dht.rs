// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! This server as a node of Blastfurnace's own discovery table (blastfurnace_proto::dht).
//!
//! It answers other nodes at POST /v1/dht, keeps records near its id, and
//! publishes its own company record to the nodes closest to its company id.
//! It starts from the peers it is given (--dht-peer), the ones it has met,
//! and anyone who asks it something. The Enfour hub is just another peer.

use crate::outbound::Lan;
use crate::{Server, Shared};
use anyhow::{ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::capabilities::{negotiate, Agreement, Capabilities};
use blastfurnace_proto::dht::{self, CompanyRecord, Contact, Message, Reply, Request, Table};
use blastfurnace_proto::keys::DeviceKey;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::time::{Duration, Instant};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_dht_records(
    id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    json TEXT NOT NULL
);
-- Records filed under a company name's key (feature discovery.names).
CREATE TABLE IF NOT EXISTS srv_dht_names(
    key TEXT NOT NULL,
    id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    json TEXT NOT NULL,
    PRIMARY KEY(key, id)
);
CREATE TABLE IF NOT EXISTS srv_dht_contacts(
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    seen_at INTEGER NOT NULL
);
"#;

/// The largest answer read from another node, and the rounds of one lookup.
const MAX_REPLY: usize = 256 * 1024;
const MAX_ROUNDS: usize = 20;
/// Contacts remembered between restarts, the latest seen.
const MAX_CONTACTS: i64 = 2_000;

pub struct State {
    pub table: Table,
    limiter: HashMap<IpAddr, (Instant, u32)>,
}

impl State {
    pub fn new(me: dht::NodeId) -> Self {
        State {
            table: Table::new(me),
            limiter: HashMap::new(),
        }
    }
}

/// The company key, made on first use and kept in the (encrypted) database.
pub fn company_key(s: &Store) -> Result<DeviceKey> {
    if let Some(h) = s.meta_get("company_key")? {
        return DeviceKey::from_secret_bytes(&hex::decode(h)?);
    }
    let k = DeviceKey::generate();
    s.meta_set("company_key", &hex::encode(&k.to_secret_bytes()[..]))?;
    Ok(k)
}

pub fn company_id(s: &Store) -> Result<String> {
    Ok(dht::company_id(&company_key(s)?.public()))
}

/// This node's id: derived from the company key, so it is stable.
fn node_id(s: &Store) -> Result<String> {
    Ok(format!("n_{}", &company_id(s)?[2..]))
}

/// The nodes we heard from most recently, for the signpost.
pub fn good_contacts(s: &Store, n: usize) -> Result<Vec<String>> {
    let mut q = s
        .conn()
        .prepare("SELECT url FROM srv_dht_contacts ORDER BY seen_at DESC LIMIT ?1")?;
    let v = q
        .query_map([n as i64], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// How this node names itself to others; not at all while it is hidden
/// (`unlisted`).
pub fn me(srv: &Server, s: &Store) -> Result<Option<Contact>> {
    if srv.hidden() {
        return Ok(None);
    }
    let url = srv.config.public_url.trim_end_matches('/').to_string();
    if url.is_empty() {
        return Ok(None);
    }
    Ok(Some(Contact {
        id: node_id(s)?,
        url,
    }))
}

/// Our own record. The last one signed is kept and served again while its
/// name and servers are unchanged and it has more than half its life left;
/// only then is a fresh one signed with the next `seq`. So reading it (as
/// `GET /v1/company` does, with no sign-in) doesn't write to the database.
pub fn own_record(srv: &Server, s: &Store) -> Result<CompanyRecord> {
    let mut endpoints = vec![srv.config.public_url.trim_end_matches('/').to_string()];
    endpoints.retain(|e| !e.is_empty());
    ensure!(
        !endpoints.is_empty(),
        "set --public-url to publish this company"
    );
    let k = company_key(s)?;
    let now = blastfurnace_proto::now_ms();
    if let Some(old) = s
        .meta_get("company_record")?
        .and_then(|j| serde_json::from_str::<CompanyRecord>(&j).ok())
    {
        let fresh = old.expires_at - now > dht::RECORD_TTL_MS / 2;
        if fresh
            && old.name == srv.config.name
            && old.endpoints == endpoints
            && old.key == k.public().to_b64()
            && old.verify(now).is_ok()
        {
            return Ok(old);
        }
    }
    let seq = s
        .meta_get("company_seq")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
        + 1;
    let r = CompanyRecord::new(&k, &srv.config.name, endpoints, seq, now);
    s.meta_set("company_seq", &seq.to_string())?;
    s.meta_set("company_record", &serde_json::to_string(&r)?)?;
    Ok(r)
}

fn keep(s: &Store, r: &CompanyRecord) -> Result<bool> {
    r.verify(blastfurnace_proto::now_ms())?;
    let old: Option<i64> = s
        .conn()
        .query_row(
            "SELECT seq FROM srv_dht_records WHERE id = ?1",
            [&r.id],
            |x| x.get(0),
        )
        .ok();
    if old.is_some_and(|o| o >= r.seq) {
        return Ok(false);
    }
    let n: i64 = s
        .conn()
        .query_row("SELECT count(*) FROM srv_dht_records", [], |x| x.get(0))?;
    ensure!(n < 100_000 || old.is_some(), "this node is full");
    s.conn().execute(
        "INSERT INTO srv_dht_records(id, seq, expires_at, json) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET seq = excluded.seq, expires_at = excluded.expires_at, json = excluded.json",
        rusqlite::params![r.id, r.seq, r.expires_at, serde_json::to_string(r)?],
    )?;
    Ok(true)
}

/// Most records kept under one name: newest first, so a flood of fakes
/// under a popular name pushes out old entries, not the table.
const PER_NAME: i64 = 32;

fn keep_name(s: &Store, r: &CompanyRecord) -> Result<bool> {
    r.verify(blastfurnace_proto::now_ms())?;
    ensure!(
        !dht::normalize_name(&r.name).is_empty(),
        "a record needs a name to be filed under it"
    );
    let key = dht::name_key(&r.name);
    let n: i64 = s
        .conn()
        .query_row("SELECT count(*) FROM srv_dht_names", [], |x| x.get(0))?;
    ensure!(n < 100_000, "this node is full");
    let changed = s.conn().execute(
        "INSERT INTO srv_dht_names(key, id, seq, expires_at, json) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(key, id) DO UPDATE SET seq = excluded.seq, expires_at = excluded.expires_at, json = excluded.json
         WHERE excluded.seq > srv_dht_names.seq",
        rusqlite::params![key, r.id, r.seq, r.expires_at, serde_json::to_string(r)?],
    )?;
    s.conn().execute(
        "DELETE FROM srv_dht_names WHERE key = ?1 AND id NOT IN
           (SELECT id FROM srv_dht_names WHERE key = ?1 ORDER BY expires_at DESC LIMIT ?2)",
        rusqlite::params![key, PER_NAME],
    )?;
    Ok(changed > 0)
}

fn find_names(s: &Store, key: &str) -> Result<Vec<CompanyRecord>> {
    let mut q = s.conn().prepare(
        "SELECT json FROM srv_dht_names WHERE key = ?1 AND expires_at > ?2 ORDER BY expires_at DESC LIMIT ?3",
    )?;
    let v = q
        .query_map(
            rusqlite::params![key, blastfurnace_proto::now_ms(), PER_NAME],
            |r| r.get::<_, String>(0),
        )?
        .filter_map(|j| j.ok().and_then(|j| serde_json::from_str(&j).ok()))
        .collect();
    Ok(v)
}

fn find(s: &Store, id: &str) -> Result<Option<CompanyRecord>> {
    let j: Option<String> = s
        .conn()
        .query_row(
            "SELECT json FROM srv_dht_records WHERE id = ?1 AND expires_at > ?2",
            rusqlite::params![id, blastfurnace_proto::now_ms()],
            |x| x.get(0),
        )
        .ok();
    Ok(j.and_then(|j| serde_json::from_str(&j).ok()))
}

fn state<'a>(srv: &'a Server, s: &Store) -> Result<std::sync::MutexGuard<'a, Option<State>>> {
    let mut g = srv.dht.lock().map_err(|_| anyhow::anyhow!("dht lock"))?;
    if g.is_none() {
        let mut st = State::new(dht::key_of(&node_id(s)?)?);
        let mut q = s
            .conn()
            .prepare("SELECT id, url FROM srv_dht_contacts ORDER BY seen_at DESC LIMIT 2000")?;
        let cs: Vec<Contact> = q
            .query_map([], |r| {
                Ok(Contact {
                    id: r.get(0)?,
                    url: r.get(1)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        for c in cs {
            st.table.saw(c);
        }
        *g = Some(st);
    }
    Ok(g)
}

fn saw(srv: &Server, s: &Store, c: &Contact) -> Result<()> {
    if dht::key_of(&c.id).is_err()
        || !(c.url.starts_with("https://") || c.url.starts_with("http://"))
        || c.url.len() > 300
    {
        return Ok(());
    }
    if me(srv, s)?.is_some_and(|m| m.id == c.id) {
        return Ok(());
    }
    state(srv, s)?
        .as_mut()
        .context("no discovery table")?
        .table
        .saw(c.clone());
    s.conn().execute(
        "INSERT INTO srv_dht_contacts(id, url, seen_at) VALUES (?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET url = excluded.url, seen_at = excluded.seen_at",
        rusqlite::params![c.id, c.url, blastfurnace_proto::now_ms()],
    )?;
    Ok(())
}

/// Answers another node.
pub fn handle(srv: &Server, s: &Store, ip: IpAddr, m: Message) -> Result<Reply> {
    // To the table, a hidden server isn't there.
    ensure!(!srv.hidden(), "not found");
    {
        let mut g = state(srv, s)?;
        let st = g.as_mut().context("no discovery table")?;
        let now = Instant::now();
        st.limiter
            .retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(300));
        let e = st.limiter.entry(ip).or_insert((now, 0));
        e.1 += 1;
        ensure!(e.1 <= 600, "slow down");
    }
    if let Some(c) = &m.from {
        saw(srv, s, c)?;
    }
    let closest = |target: &str| -> Result<Vec<Contact>> {
        let t = dht::key_of(target)?;
        Ok(state(srv, s)?
            .as_ref()
            .context("no discovery table")?
            .table
            .closest(&t, dht::K))
    };
    let node = me(srv, s)?;
    Ok(match m.req {
        Request::Ping => Reply {
            node,
            ..Default::default()
        },
        Request::FindNode { target } => Reply {
            node,
            closer: closest(&target)?,
            ..Default::default()
        },
        Request::FindValue { target } => match find(s, &target)?.or_else(|| {
            (company_id(s).ok().as_deref() == Some(target.as_str()))
                .then(|| own_record(srv, s).ok())
                .flatten()
        }) {
            Some(r) => Reply {
                node,
                record: Some(r),
                ..Default::default()
            },
            None => Reply {
                node,
                closer: closest(&target)?,
                ..Default::default()
            },
        },
        Request::Store { record } => {
            keep(s, &record)?;
            Reply {
                node,
                ..Default::default()
            }
        }
        Request::FindName { target } => {
            let mut records = find_names(s, &target)?;
            if let Ok(own) = own_record(srv, s) {
                if dht::name_key(&own.name) == target && !records.iter().any(|r| r.id == own.id) {
                    records.insert(0, own);
                }
            }
            Reply {
                node,
                closer: closest(&target)?,
                record: None,
                records,
            }
        }
        Request::StoreName { record } => {
            keep_name(s, &record)?;
            Reply {
                node,
                ..Default::default()
            }
        }
    })
}

/// Read a peer's capabilities and agree on what both servers speak.
pub async fn check_peer(
    lan: &Lan,
    here: &Capabilities,
    url: &str,
) -> Result<(Capabilities, Agreement)> {
    let url = format!("{}/.well-known/blastfurnace", url.trim_end_matches('/'));
    let r = crate::outbound::client_for(&url, lan, Duration::from_secs(5))
        .await?
        .get(url)
        .send()
        .await?;
    let v: Value = serde_json::from_slice(&crate::outbound::read_capped(r, MAX_REPLY).await?)?;
    let there = Capabilities::from_json(&v)?;
    let agreed = negotiate(here, &there)?;
    Ok((there, agreed))
}

/// `lan` lets a contact a server admin named be on their own network;
/// others' addresses came from strangers.
async fn ask(lan: &Lan, to: &Contact, m: &Message) -> Result<Reply> {
    let url = format!("{}/v1/dht", to.url.trim_end_matches('/'));
    let r = crate::outbound::client_for(&url, lan, Duration::from_secs(5))
        .await?
        .post(url)
        .json(m)
        .timeout(Duration::from_secs(5))
        .send()
        .await?;
    ensure!(
        r.status().is_success(),
        "{} answered {}",
        to.url,
        r.status()
    );
    Ok(serde_json::from_slice(
        &crate::outbound::read_capped(r, MAX_REPLY).await?,
    )?)
}

/// The addresses a server admin gave: the peers, and hosts on their list.
fn known(srv: &Server, s: &Store) -> Lan {
    Lan::of(s).and(Lan::from_urls(
        [],
        srv.config.dht_peers.iter().map(String::as_str),
    ))
}

/// An iterative lookup: asks the closest nodes it knows, then the closer ones
/// they name, until no one closer turns up. Returns the closest nodes and the
/// record, if `value` and someone had it.
pub async fn lookup(
    srv: &Shared,
    target: &str,
    value: bool,
) -> Result<(Vec<Contact>, Option<CompanyRecord>)> {
    let t = dht::key_of(target)?;
    let (from, mut short, lan) = {
        let s2 = srv.clone();
        let target = target.to_string();
        tokio::task::spawn_blocking(move || {
            s2.with_store(|s| {
                Ok((
                    me(&s2, s)?,
                    state(&s2, s)?
                        .as_ref()
                        .context("no discovery table")?
                        .table
                        .closest(&dht::key_of(&target)?, dht::K),
                    known(&s2, s),
                ))
            })
        })
        .await??
    };
    let mut asked: HashSet<String> = HashSet::new();
    let mut found: Option<CompanyRecord> = None;
    let dist = |c: &Contact| {
        dht::key_of(&c.id)
            .map(|k| dht::distance(&k, &t))
            .unwrap_or([0xff; 32])
    };
    // A hostile contact can always name closer ones.
    for _ in 0..MAX_ROUNDS {
        short.sort_by_key(dist);
        short.dedup_by(|a, b| a.id == b.id);
        short.truncate(dht::K);
        let batch: Vec<Contact> = short
            .iter()
            .filter(|c| !asked.contains(&c.id))
            .take(dht::ALPHA)
            .cloned()
            .collect();
        if batch.is_empty() {
            break;
        }
        let req = Message {
            from: from.clone(),
            req: if value {
                Request::FindValue {
                    target: target.into(),
                }
            } else {
                Request::FindNode {
                    target: target.into(),
                }
            },
        };
        let replies = futures_join(batch.iter().map(|c| ask(&lan, c, &req)).collect()).await;
        for (c, r) in batch.iter().zip(replies) {
            asked.insert(c.id.clone());
            match r {
                Ok(r) => {
                    let s2 = srv.clone();
                    let c2 = c.clone();
                    let _ =
                        tokio::task::spawn_blocking(move || s2.with_store(|s| saw(&s2, s, &c2)))
                            .await;
                    if let Some(rec) = r.record {
                        if rec.id == target
                            && rec.verify(blastfurnace_proto::now_ms()).is_ok()
                            && found.as_ref().is_none_or(|f| f.seq < rec.seq)
                        {
                            found = Some(rec);
                        }
                    }
                    short.extend(r.closer.into_iter().filter(|x| dht::key_of(&x.id).is_ok()));
                }
                Err(_) => {
                    short.retain(|x| x.id != c.id);
                    let s2 = srv.clone();
                    let id = c.id.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        s2.with_store(|s| {
                            if let Some(st) = state(&s2, s)?.as_mut() {
                                st.table.forget(&id);
                            }
                            Ok(())
                        })
                    })
                    .await;
                }
            }
        }
        if found.is_some() {
            break;
        }
    }
    short.sort_by_key(dist);
    short.truncate(dht::K);
    Ok((short, found))
}

async fn futures_join<T>(fs: Vec<impl std::future::Future<Output = T>>) -> Vec<T> {
    let handles: Vec<_> = fs.into_iter().map(Box::pin).collect();
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        out.push(h.await);
    }
    out
}

/// Finds a company's record: our own, one we keep, or from the table.
pub async fn resolve(srv: &Shared, id: &str) -> Result<Option<CompanyRecord>> {
    let s2 = srv.clone();
    let id2 = id.to_string();
    let local = tokio::task::spawn_blocking(move || {
        s2.with_store(|s| {
            if company_id(s)? == id2 {
                return Ok(Some(own_record(&s2, s)?));
            }
            find(s, &id2)
        })
    })
    .await??;
    if local.is_some() {
        return Ok(local);
    }
    Ok(lookup(srv, id, true).await?.1)
}

/// Joins the table and publishes our record: at start, then every 30 minutes.
pub async fn refresh(srv: &Shared) -> Result<usize> {
    let s2 = srv.clone();
    let (me_c, peers, rec, lan) = tokio::task::spawn_blocking(move || {
        s2.with_store(|s| {
            let m = me(&s2, s)?;
            s.conn().execute(
                "DELETE FROM srv_dht_records WHERE expires_at < ?1",
                [blastfurnace_proto::now_ms()],
            )?;
            s.conn().execute(
                "DELETE FROM srv_dht_names WHERE expires_at < ?1",
                [blastfurnace_proto::now_ms()],
            )?;
            s.conn().execute(
                "DELETE FROM srv_dht_contacts WHERE id NOT IN
                   (SELECT id FROM srv_dht_contacts ORDER BY seen_at DESC LIMIT ?1)",
                [MAX_CONTACTS],
            )?;
            let rec = if m.is_some() {
                own_record(&s2, s).ok()
            } else {
                None
            };
            // Peers we were given, and any a signpost on the public DHT named.
            let mut peers = s2.config.dht_peers.clone();
            if let Some(j) = s.meta_get("signpost_peers")? {
                peers.extend(serde_json::from_str::<Vec<String>>(&j).unwrap_or_default());
            }
            peers.sort();
            peers.dedup();
            Ok((m, peers, rec, known(&s2, s)))
        })
    })
    .await??;
    let mut seen_caps = serde_json::Map::new();
    for p in &peers {
        // Another team's server may run another version: agree on what both
        // speak first, and leave out a peer this server can't talk to.
        match check_peer(&lan, &srv.capabilities, p).await {
            Ok((caps, agreed)) => {
                seen_caps.insert(
                    p.clone(),
                    serde_json::json!({ "capabilities": caps, "agreement": agreed }),
                );
            }
            Err(e) => {
                seen_caps.insert(p.clone(), serde_json::json!({ "error": e.to_string() }));
                continue;
            }
        }
        let c = Contact {
            id: String::new(),
            url: p.clone(),
        };
        if let Ok(r) = ask(
            &lan,
            &c,
            &Message {
                from: me_c.clone(),
                req: Request::Ping,
            },
        )
        .await
        {
            if let Some(n) = r.node {
                let s2 = srv.clone();
                let _ =
                    tokio::task::spawn_blocking(move || s2.with_store(|s| saw(&s2, s, &n))).await;
            }
        }
    }
    let s2 = srv.clone();
    let _ = tokio::task::spawn_blocking(move || {
        s2.with_store(|s| s.meta_set("peer_capabilities", &Value::Object(seen_caps).to_string()))
    })
    .await;
    if srv.hidden() {
        withdraw(srv, &lan).await?;
        return Ok(0);
    }
    let Some(rec) = rec else { return Ok(0) };
    let s2 = srv.clone();
    tokio::task::spawn_blocking(move || s2.with_store(|s| s.meta_set(PUBLISHED, "1"))).await??;
    let my_node = me_c.map(|c| c.id).unwrap_or_default();
    let _ = lookup(srv, &my_node, false).await;
    let (closest, _) = lookup(srv, &rec.id, false).await?;
    let mut stored = 0;
    for c in closest {
        if ask(
            &lan,
            &c,
            &Message {
                from: None,
                req: Request::Store {
                    record: rec.clone(),
                },
            },
        )
        .await
        .is_ok()
        {
            stored += 1;
        }
    }
    // And under the company's name, so people can find it by name.
    if !dht::normalize_name(&rec.name).is_empty() {
        let (closest, _) = lookup(srv, &dht::name_key(&rec.name), false).await?;
        for c in closest {
            let _ = ask(
                &lan,
                &c,
                &Message {
                    from: None,
                    req: Request::StoreName {
                        record: rec.clone(),
                    },
                },
            )
            .await;
        }
    }
    Ok(stored)
}

/// Set once this server named itself in the table, until it is withdrawn.
const PUBLISHED: &str = "dht_published";
/// Stands in for the address of a server that hid itself. It never resolves
/// (RFC 2606).
const NOWHERE: &str = "https://hidden.invalid";
/// How long the record that replaces ours lasts.
const WITHDRAWN_MS: i64 = 60_000;

/// Takes back what others hold about this server after it hid itself: a
/// newer record without its address, which ends within a minute, and the
/// same for its entry in the tables of the nodes it knows. Any node takes
/// these, whatever its version; one that can't be reached now drops the
/// record when it ends, a day after it was signed at most.
async fn withdraw(srv: &Shared, lan: &Lan) -> Result<()> {
    let s2 = srv.clone();
    let Some((rec, node, mut to)) = tokio::task::spawn_blocking(move || {
        s2.with_store(|s| {
            if s.meta_get(PUBLISHED)?.is_none() {
                return Ok(None);
            }
            let seq = s
                .meta_get("company_seq")?
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0)
                + 1;
            let now = blastfurnace_proto::now_ms();
            // A record lasts a day from the time given: this one a minute.
            let rec = CompanyRecord::new(
                &company_key(s)?,
                &s2.config.name,
                vec![NOWHERE.into()],
                seq,
                now - dht::RECORD_TTL_MS + WITHDRAWN_MS,
            );
            s.meta_set("company_seq", &seq.to_string())?;
            // The next one signed, for whoever asks here, is newer still.
            s.meta_delete("company_record")?;
            let known: Vec<Contact> = s
                .conn()
                .prepare("SELECT id, url FROM srv_dht_contacts ORDER BY seen_at DESC LIMIT 200")?
                .query_map([], |r| {
                    Ok(Contact {
                        id: r.get(0)?,
                        url: r.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(Some((rec, node_id(s)?, known)))
        })
    })
    .await??
    else {
        return Ok(());
    };
    // The nodes that keep the record, by its id and by its name.
    to.extend(lookup(srv, &rec.id, false).await?.0);
    if !dht::normalize_name(&rec.name).is_empty() {
        to.extend(lookup(srv, &dht::name_key(&rec.name), false).await?.0);
    }
    to.sort_by(|a, b| a.id.cmp(&b.id));
    to.dedup_by(|a, b| a.id == b.id);
    let from = Some(Contact {
        id: node,
        url: NOWHERE.into(),
    });
    let mut told = 0;
    for some in to.chunks(16) {
        let mut set = tokio::task::JoinSet::new();
        for c in some {
            let (c, lan, rec, from) = (c.clone(), lan.clone(), rec.clone(), from.clone());
            set.spawn(async move {
                let store = Message {
                    from,
                    req: Request::Store {
                        record: rec.clone(),
                    },
                };
                if ask(&lan, &c, &store).await.is_err() {
                    return false;
                }
                let _ = ask(
                    &lan,
                    &c,
                    &Message {
                        from: None,
                        req: Request::StoreName { record: rec },
                    },
                )
                .await;
                true
            });
        }
        while let Some(r) = set.join_next().await {
            told += u32::from(r.unwrap_or(false));
        }
    }
    // None reached: tried again at the next refresh.
    if told > 0 {
        let s2 = srv.clone();
        tokio::task::spawn_blocking(move || s2.with_store(|s| s.meta_delete(PUBLISHED))).await??;
    }
    Ok(())
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        loop {
            let _ = refresh(&srv).await;
            tokio::time::sleep(Duration::from_secs(30 * 60)).await;
        }
    });
}
