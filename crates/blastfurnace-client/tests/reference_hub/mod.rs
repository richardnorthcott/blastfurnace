// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A minimal reference hub for tests: the hub side of the open hub
//! protocol (spec §16), in memory, on a loopback port.
//!
//! **A test fixture, not a service.** It keeps everything in memory, sends
//! no real push notifications (it records the wake-ups), reads DNS from a
//! map the test fills, and has no rate limits, abuse handling or
//! persistence. Anyone may run a real hub from the spec; Enfour's own is
//! not in this repository.

#![allow(dead_code)]

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use blastfurnace_proto::federation::{follow_rotations, key_id, valid_domain};
use blastfurnace_proto::hub::{self as wire, BlockEntry, Blocklist, Listing, Profile, Sealed};
use blastfurnace_proto::{dht, httpsig, now_ms, DeviceKey, PublicDeviceKey};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Registered {
    profile: Profile,
    token: String,
    verified_at: Option<i64>,
}

#[derive(Default)]
struct Data {
    servers: HashMap<String, Registered>,
    txt: HashMap<String, Vec<String>>,
    invites: HashMap<String, Value>,
    relay: Vec<Sealed>,
    deposited: Vec<Sealed>,
    pushes: Vec<Value>,
    wakes: Vec<Value>,
    blocks: Vec<BlockEntry>,
    block_seq: i64,
    reports: Vec<Value>,
    nonces: HashSet<String>,
    requests: Vec<(String, String)>,
    /// Directory listings by (domain, kind, id).
    listings: HashMap<(String, String, String), Listing>,
}

pub struct HubState {
    key: DeviceKey,
    url: Mutex<String>,
    data: Mutex<Data>,
    tamper: AtomicBool,
    bell: tokio::sync::watch::Sender<u64>,
}

/// A running reference hub.
pub struct Hub {
    pub url: String,
    pub state: Arc<HubState>,
    rt: Option<tokio::runtime::Runtime>,
}

impl Hub {
    pub fn start() -> Hub {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))
            .unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let state = Arc::new(HubState {
            key: DeviceKey::generate(),
            url: Mutex::new(url.clone()),
            data: Mutex::new(Data::default()),
            tamper: AtomicBool::new(false),
            bell: tokio::sync::watch::channel(0).0,
        });
        let app = Router::new().fallback(handle).with_state(state.clone());
        rt.spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Hub {
            url,
            state,
            rt: Some(rt),
        }
    }

    pub fn key(&self) -> PublicDeviceKey {
        self.state.key.public()
    }

    /// Pretend DNS has this TXT record.
    pub fn set_txt(&self, name: &str, value: &str) {
        let mut d = self.state.data.lock().unwrap();
        d.txt
            .entry(name.to_string())
            .or_default()
            .push(value.to_string());
    }

    pub fn block_domain(&self, domain: &str, reason: &str) {
        let mut d = self.state.data.lock().unwrap();
        d.blocks.push(BlockEntry {
            kind: "domain".into(),
            value: domain.into(),
            reason: reason.into(),
        });
        d.block_seq += 1;
    }

    /// Change every answer after signing it.
    pub fn set_tamper(&self, on: bool) {
        self.state.tamper.store(on, Ordering::SeqCst);
    }

    /// Every message ever deposited at the relay, as the hub holds it.
    pub fn deposited(&self) -> Vec<Sealed> {
        self.state.data.lock().unwrap().deposited.clone()
    }

    /// Put a message in a server's relay mailbox, as a dishonest hub could.
    pub fn inject(&self, m: Sealed) {
        let mut d = self.state.data.lock().unwrap();
        d.relay.push(m);
        drop(d);
        self.state.bell.send_modify(|n| *n += 1);
    }

    pub fn profile(&self, domain: &str) -> Option<Profile> {
        self.state
            .data
            .lock()
            .unwrap()
            .servers
            .get(domain)
            .map(|r| r.profile.clone())
    }

    pub fn wakes(&self) -> Vec<Value> {
        self.state.data.lock().unwrap().wakes.clone()
    }

    pub fn pushes(&self) -> Vec<Value> {
        self.state.data.lock().unwrap().pushes.clone()
    }

    /// `(from, path)` of every request the hub received.
    pub fn requests(&self) -> Vec<(String, String)> {
        self.state.data.lock().unwrap().requests.clone()
    }

    /// Every directory listing the hub holds.
    pub fn listings(&self) -> Vec<Listing> {
        self.state
            .data
            .lock()
            .unwrap()
            .listings
            .values()
            .cloned()
            .collect()
    }

    /// Hold a listing without checking it, as a dishonest hub could.
    pub fn inject_listing(&self, l: Listing) {
        let mut d = self.state.data.lock().unwrap();
        d.listings
            .insert((l.domain.clone(), l.kind.clone(), l.id.clone()), l);
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

fn fail(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({"error": msg}))).into_response()
}

fn answer(h: &HubState, nonce: &str, body: Value) -> Response {
    let mut a = wire::sign_answer(&h.key, nonce, body, now_ms());
    if h.tamper.load(Ordering::SeqCst) {
        a["body"]["tampered"] = json!(true);
    }
    Json(a).into_response()
}

fn query(uri: &Uri) -> HashMap<String, String> {
    uri.query()
        .unwrap_or("")
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), decode(v)))
        .collect()
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(x) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The request's signature, checked: `(from, nonce)`. Only a registered
/// server's key is accepted, except for `register`, whose key is the one
/// in the profile it carries.
fn signed(
    h: &HubState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
    new_key: Option<&Profile>,
) -> Result<(String, String), Response> {
    let hv = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
    let target = format!(
        "{}{}",
        h.url.lock().unwrap(),
        uri.path_and_query().map(|p| p.as_str()).unwrap_or("/")
    );
    let c = httpsig::check_tagged(
        method.as_str(),
        &target,
        hv("signature-input"),
        hv("signature"),
        hv("content-digest"),
        hv(httpsig::FROM_HEADER),
        body,
        now_ms() / 1000,
        &[(httpsig::HUB_TAG, httpsig::MAX_LIFETIME_S)],
    )
    .map_err(|e| fail(StatusCode::UNAUTHORIZED, &e.to_string()))?;
    let from = c.from.trim().to_ascii_lowercase();
    let key = {
        let d = h.data.lock().unwrap();
        match (d.servers.get(&from), new_key) {
            (Some(r), Some(p)) if r.profile.key_id != p.key_id => {
                // A new key only through rotations signed by the old one.
                let old = r.profile.public().unwrap();
                follow_rotations(&old, &p.rotations, &p.key_id)
                    .map_err(|_| fail(StatusCode::FORBIDDEN, "forbidden: not the registered key"))?
            }
            (Some(r), _) => r.profile.public().unwrap(),
            (None, Some(p)) => p.public().unwrap(),
            (None, None) => {
                return Err(fail(
                    StatusCode::FORBIDDEN,
                    "forbidden: register with this hub first",
                ))
            }
        }
    };
    if key_id(&key) != c.params.keyid {
        return Err(fail(
            StatusCode::FORBIDDEN,
            "forbidden: not the registered key",
        ));
    }
    c.verify(&key)
        .map_err(|e| fail(StatusCode::UNAUTHORIZED, &e.to_string()))?;
    let mut d = h.data.lock().unwrap();
    if !d
        .nonces
        .insert(format!("{}|{}", c.params.keyid, c.params.nonce))
    {
        return Err(fail(StatusCode::UNAUTHORIZED, "unsigned: replayed request"));
    }
    d.requests.push((from.clone(), uri.path().to_string()));
    Ok((from, c.params.nonce))
}

/// The nonce a public read binds its answer to: the signature's, or
/// `?nonce=` for unsigned reads.
fn public_nonce(uri: &Uri, headers: &HeaderMap) -> String {
    if let Some(p) = headers
        .get("signature-input")
        .and_then(|v| v.to_str().ok())
        .and_then(|si| httpsig::parse_input(si).ok())
    {
        return p.nonce;
    }
    query(uri).get("nonce").cloned().unwrap_or_default()
}

fn hit(r: &Registered) -> Value {
    json!({"profile": r.profile, "verified": r.verified_at.is_some(), "verified_at": r.verified_at})
}

async fn handle(
    State(h): State<Arc<HubState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_string();
    let Some(rest) = path.strip_prefix(wire::PREFIX) else {
        return fail(StatusCode::NOT_FOUND, "not found");
    };
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    let jbody: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let now = now_ms();
    match (method.as_str(), parts.as_slice()) {
        ("GET", []) => {
            let n = public_nonce(&uri, &headers);
            let k = h.key.public();
            answer(
                &h,
                &n,
                json!({"name": "Reference hub (test fixture)", "key": k.to_b64(), "key_id": key_id(&k),
                       "services": wire::SERVICES, "retention_days": wire::RETENTION_DAYS}),
            )
        }
        ("PUT", ["servers", domain]) => {
            let p: Profile = match serde_json::from_value(jbody) {
                Ok(p) => p,
                Err(e) => return fail(StatusCode::BAD_REQUEST, &format!("invalid: {e}")),
            };
            if let Err(e) = p.verify(now) {
                return fail(StatusCode::BAD_REQUEST, &e.to_string());
            }
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, Some(&p)) {
                Ok(x) => x,
                Err(r) => return r,
            };
            if from != *domain || p.domain != from {
                return fail(
                    StatusCode::FORBIDDEN,
                    "forbidden: a profile for another domain",
                );
            }
            let mut d = h.data.lock().unwrap();
            let r = d.servers.entry(from.clone()).or_insert(Registered {
                profile: p.clone(),
                token: hex::encode(rand::random::<[u8; 12]>()),
                verified_at: None,
            });
            r.profile = p;
            let out = json!({"registered": true, "listed": r.profile.listed,
                             "verified": r.verified_at.is_some(), "verified_at": r.verified_at});
            drop(d);
            answer(&h, &nonce, out)
        }
        ("DELETE", ["servers", domain]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            if from != *domain {
                return fail(StatusCode::FORBIDDEN, "forbidden: another domain");
            }
            let mut d = h.data.lock().unwrap();
            d.servers.remove(&from);
            d.relay.retain(|m| m.to != from);
            d.listings.retain(|(dom, _, _), _| *dom != from);
            answer(&h, &nonce, json!({"removed": true}))
        }
        ("GET", ["directory"]) => {
            let n = public_nonce(&uri, &headers);
            let q = query(&uri);
            let d = h.data.lock().unwrap();
            let results: Vec<Value> = if let Some(dom) = q.get("domain") {
                d.servers.get(dom).map(hit).into_iter().collect()
            } else if let Some(name) = q.get("name") {
                let want = dht::normalize_name(name);
                d.servers
                    .values()
                    .filter(|r| r.profile.listed && dht::normalize_name(&r.profile.name) == want)
                    .map(hit)
                    .collect()
            } else {
                return fail(StatusCode::BAD_REQUEST, "invalid: give domain or name");
            };
            drop(d);
            answer(&h, &n, json!({"results": results}))
        }
        ("PUT", ["listings", kind, id]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let l: Listing = match serde_json::from_value(jbody) {
                Ok(l) => l,
                Err(e) => return fail(StatusCode::BAD_REQUEST, &format!("invalid: {e}")),
            };
            let mut d = h.data.lock().unwrap();
            let Some(key) = d.servers.get(&from).map(|r| r.profile.public().unwrap()) else {
                return fail(
                    StatusCode::FORBIDDEN,
                    "forbidden: register with this hub first",
                );
            };
            if l.domain != from || l.kind != *kind || l.id != *id {
                return fail(
                    StatusCode::FORBIDDEN,
                    "forbidden: a listing for another server",
                );
            }
            if let Err(e) = l.verify(&key, now) {
                return fail(StatusCode::BAD_REQUEST, &e.to_string());
            }
            d.listings
                .insert((from, kind.to_string(), id.to_string()), l);
            drop(d);
            answer(&h, &nonce, json!({"listed": true}))
        }
        ("DELETE", ["listings", kind, id]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let mut d = h.data.lock().unwrap();
            let gone = d
                .listings
                .remove(&(from, kind.to_string(), id.to_string()))
                .is_some();
            drop(d);
            answer(&h, &nonce, json!({"removed": gone}))
        }
        ("GET", ["listings"]) => {
            let n = public_nonce(&uri, &headers);
            let q = query(&uri);
            let kind = q.get("kind").cloned().unwrap_or_default();
            if !wire::LISTING_KINDS.contains(&kind.as_str()) {
                return fail(StatusCode::BAD_REQUEST, "invalid: kind is app or community");
            }
            let has = |l: &Listing| {
                let text = q.get("q").map(|t| t.to_lowercase()).unwrap_or_default();
                (text.is_empty()
                    || format!("{} {} {}", l.name, l.description, l.tags.join(" "))
                        .to_lowercase()
                        .contains(&text))
                    && q.get("category")
                        .is_none_or(|c| c.is_empty() || *c == l.category)
                    && q.get("tag")
                        .is_none_or(|t| t.is_empty() || l.tags.contains(t))
                    && q.get("language")
                        .is_none_or(|g| g.is_empty() || *g == l.language)
            };
            let d = h.data.lock().unwrap();
            let results: Vec<Value> = d
                .listings
                .iter()
                .filter(|((_, k, _), l)| *k == kind && has(l))
                .filter_map(|((dom, _, _), l)| {
                    d.servers
                        .get(dom)
                        .map(|r| json!({"listing": l, "profile": r.profile, "verified": r.verified_at.is_some()}))
                })
                .collect();
            drop(d);
            answer(&h, &n, json!({"results": results}))
        }
        ("POST", ["verify"]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let mut d = h.data.lock().unwrap();
            let token = d.servers[&from].token.clone();
            let (name, value) = wire::verify_record(&from, &token);
            if jbody["check"].as_bool().unwrap_or(false) {
                let found = d.txt.get(&name).is_some_and(|v| v.contains(&value));
                if !found {
                    return fail(
                        StatusCode::NOT_FOUND,
                        &format!("not found: no TXT record {value} at {name} yet"),
                    );
                }
                d.servers.get_mut(&from).unwrap().verified_at = Some(now);
            }
            let r = &d.servers[&from];
            let out = json!({"domain": from, "record": {"name": name, "type": "TXT", "value": value},
                             "verified": r.verified_at.is_some(), "verified_at": r.verified_at});
            drop(d);
            answer(&h, &nonce, out)
        }
        ("POST", ["invites"]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let to = jbody["to"].as_str().unwrap_or("").to_string();
            if !valid_domain(&to) {
                return fail(StatusCode::BAD_REQUEST, "invalid: to is a domain");
            }
            let code = format!("hi-{}", hex::encode(rand::random::<[u8; 6]>()));
            let days = jbody["days"].as_i64().unwrap_or(7).clamp(1, 30);
            let expires_at = now + days * 24 * 3600 * 1000;
            let mut d = h.data.lock().unwrap();
            let r = &d.servers[&from];
            let inv = json!({"code": code, "from": {"domain": from, "name": r.profile.name,
                                                    "verified": r.verified_at.is_some()},
                             "to": to, "space_name": jbody["space_name"], "link": jbody["link"],
                             "created_at": now, "expires_at": expires_at});
            d.invites.insert(code.clone(), inv);
            let url = format!("{}/i/{code}", h.url.lock().unwrap());
            drop(d);
            answer(
                &h,
                &nonce,
                json!({"code": code, "url": url, "expires_at": expires_at}),
            )
        }
        ("GET", ["invites", code]) => {
            let n = public_nonce(&uri, &headers);
            let d = h.data.lock().unwrap();
            let Some(inv) = d.invites.get(*code).cloned() else {
                return fail(StatusCode::NOT_FOUND, "not found: no such invite");
            };
            if inv["expires_at"].as_i64().unwrap_or(0) < now {
                return fail(StatusCode::NOT_FOUND, "not found: the invite has expired");
            }
            let to = inv["to"].as_str().unwrap_or("");
            let target = match d.servers.get(to) {
                Some(r) => hit(r),
                None => json!({"profile": null}),
            };
            let mut out = inv;
            out["target"] = target;
            drop(d);
            answer(&h, &n, out)
        }
        ("POST", ["relay"]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let to = jbody["to"].as_str().unwrap_or("").to_string();
            let mut d = h.data.lock().unwrap();
            let takes = d
                .servers
                .get(&to)
                .is_some_and(|r| r.profile.services.iter().any(|s| s == "relay"));
            if !takes {
                return fail(
                    StatusCode::NOT_FOUND,
                    "not found: that server takes no relayed traffic",
                );
            }
            let m = Sealed {
                id: jbody["id"].as_str().unwrap_or("").to_string(),
                from,
                to,
                enc: jbody["enc"].as_str().unwrap_or("").to_string(),
                ct: jbody["ct"].as_str().unwrap_or("").to_string(),
                at: now,
            };
            d.relay.push(m.clone());
            d.deposited.push(m.clone());
            drop(d);
            h.bell.send_modify(|n| *n += 1);
            let expires = now + wire::RETENTION_DAYS * 24 * 3600 * 1000;
            answer(&h, &nonce, json!({"id": m.id, "expires_at": expires}))
        }
        ("GET", ["relay"]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let wait = query(&uri)
                .get("wait")
                .and_then(|w| w.parse::<u64>().ok())
                .unwrap_or(0)
                .min(25);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(wait);
            let mut rx = h.bell.subscribe();
            loop {
                let msgs: Vec<Sealed> = {
                    let mut d = h.data.lock().unwrap();
                    let keep = now_ms() - wire::RETENTION_DAYS * 24 * 3600 * 1000;
                    d.relay.retain(|m| m.at > keep);
                    d.relay
                        .iter()
                        .filter(|m| m.to == from)
                        .take(100)
                        .cloned()
                        .collect()
                };
                if !msgs.is_empty() || tokio::time::Instant::now() >= deadline {
                    return answer(&h, &nonce, json!({"messages": msgs}));
                }
                let _ = tokio::time::timeout_at(deadline, rx.changed()).await;
            }
        }
        ("POST", ["relay", "ack"]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let ids: Vec<String> = serde_json::from_value(jbody["ids"].clone()).unwrap_or_default();
            let mut d = h.data.lock().unwrap();
            let before = d.relay.len();
            d.relay.retain(|m| !(m.to == from && ids.contains(&m.id)));
            let n = before - d.relay.len();
            drop(d);
            answer(&h, &nonce, json!({"deleted": n}))
        }
        ("POST", ["push", "register"]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let handle = format!("ph_{}", hex::encode(rand::random::<[u8; 12]>()));
            h.data
                .lock()
                .unwrap()
                .pushes
                .push(json!({"from": from, "handle": handle,
                "platform": jbody["platform"], "token": jbody["token"]}));
            answer(&h, &nonce, json!({"handle": handle}))
        }
        ("POST", ["push", "wake"]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            if jbody
                .as_object()
                .is_none_or(|o| o.keys().any(|k| k != "handles"))
            {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "invalid: wake-ups carry no content",
                );
            }
            let n = jbody["handles"].as_array().map(|a| a.len()).unwrap_or(0);
            h.data
                .lock()
                .unwrap()
                .wakes
                .push(json!({"from": from, "body": jbody}));
            answer(&h, &nonce, json!({"sent": n}))
        }
        ("GET", ["blocklist"]) => {
            let n = public_nonce(&uri, &headers);
            let d = h.data.lock().unwrap();
            let list = Blocklist {
                v: 1,
                hub: String::new(),
                seq: d.block_seq,
                at: now,
                entries: d.blocks.clone(),
                sig: String::new(),
            }
            .sign(&h.key);
            drop(d);
            answer(&h, &n, json!({"list": list}))
        }
        ("POST", ["reports"]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let about = jbody["about"].as_str().unwrap_or("").to_string();
            let id = format!("hr_{}", hex::encode(rand::random::<[u8; 12]>()));
            let mut d = h.data.lock().unwrap();
            let delivered = d.servers.contains_key(&about);
            d.reports
                .push(json!({"id": id, "from": from, "about": about,
                "reason": jbody["reason"], "details": jbody["details"], "at": now}));
            drop(d);
            answer(&h, &nonce, json!({"id": id, "delivered": delivered}))
        }
        ("GET", ["reports"]) => {
            let (from, nonce) = match signed(&h, &method, &uri, &headers, &body, None) {
                Ok(x) => x,
                Err(r) => return r,
            };
            let since = query(&uri)
                .get("since")
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let d = h.data.lock().unwrap();
            let kid = d.servers.get(&from).map(|r| r.profile.key_id.clone());
            let mine: Vec<Value> = d
                .reports
                .iter()
                .filter(|r| {
                    (r["about"].as_str() == Some(from.as_str())
                        || r["about"].as_str() == kid.as_deref())
                        && r["at"].as_i64().unwrap_or(0) > since
                })
                .cloned()
                .collect();
            drop(d);
            answer(&h, &nonce, json!({"reports": mine}))
        }
        _ => fail(StatusCode::NOT_FOUND, "not found"),
    }
}
