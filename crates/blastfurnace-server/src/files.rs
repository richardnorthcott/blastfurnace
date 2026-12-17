// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The team's file stores, on the Library's shelves.
//!
//! A space admin connects Google Drive, OneDrive or SharePoint, Dropbox,
//! Box, Notion or Confluence to a space. Every 30 minutes the server lists
//! what changed there and keeps a card for each file in the Library under
//! Files/<space>/<source>/: its name, link, kind, who changed it and when,
//! and for documents with plain text (Google Docs, Notion pages, Confluence
//! pages) the first part of the text. So search, agents and the Scribe find
//! them, and only the space's members can read the cards. The files stay
//! where they are; Blastfurnace only reads.
//!
//! Sign-in is OAuth (the host registers Blastfurnace as an app with each provider
//! and gives the client id and secret), or a token for Notion and
//! Confluence. Tokens are kept in the server's encrypted database and
//! never sent to devices. Everything written to the Library passes the
//! prompt firewall.

use crate::{db, library, Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_file_sources(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    provider TEXT NOT NULL,
    name TEXT NOT NULL,
    config TEXT NOT NULL,
    secret TEXT NOT NULL DEFAULT '{}',
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_sync INTEGER,
    status TEXT NOT NULL DEFAULT 'needs sign-in'
);
CREATE TABLE IF NOT EXISTS srv_file_items(
    source TEXT NOT NULL,
    item TEXT NOT NULL,
    modified TEXT NOT NULL,
    path TEXT NOT NULL,
    PRIMARY KEY(source, item)
);
"#;

pub const PROVIDERS: &[(&str, &str)] = &[
    ("google", "Google Drive"),
    ("microsoft", "OneDrive and SharePoint"),
    ("dropbox", "Dropbox"),
    ("box", "Box"),
    ("notion", "Notion"),
    ("confluence", "Confluence"),
];

struct OAuth {
    authorize: String,
    token: String,
    scope: &'static str,
    extra: &'static str,
}

fn oauth(provider: &str, cfg: &Value) -> Option<OAuth> {
    let tenant = cfg["tenant"].as_str().unwrap_or("common");
    Some(match provider {
        "google" => OAuth {
            authorize: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            scope: "https://www.googleapis.com/auth/drive.readonly",
            extra: "&access_type=offline&prompt=consent",
        },
        "microsoft" => OAuth {
            authorize: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize"),
            token: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"),
            scope: "offline_access Files.Read.All Sites.Read.All",
            extra: "",
        },
        "dropbox" => OAuth {
            authorize: "https://www.dropbox.com/oauth2/authorize".into(),
            token: "https://api.dropboxapi.com/oauth2/token".into(),
            scope: "files.metadata.read",
            extra: "&token_access_type=offline",
        },
        "box" => OAuth {
            authorize: "https://account.box.com/api/oauth2/authorize".into(),
            token: "https://api.box.com/oauth2/token".into(),
            scope: "",
            extra: "",
        },
        "notion" => OAuth {
            authorize: "https://api.notion.com/v1/oauth/authorize".into(),
            token: "https://api.notion.com/v1/oauth/token".into(),
            scope: "",
            extra: "&owner=user",
        },
        _ => return None,
    })
}

fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

fn redirect(srv: &Server) -> Result<String> {
    let base = srv.config.public_url.trim_end_matches('/');
    ensure!(
        !base.is_empty(),
        "the server needs --public-url for sign-in to come back to it"
    );
    Ok(format!("{base}/v1/files/oauth"))
}

fn state_key(s: &Store) -> Result<Vec<u8>> {
    if let Some(k) = s.meta_get("files_state_key")? {
        return Ok(hex::decode(k)?);
    }
    let k = db::random_token();
    s.meta_set("files_state_key", &hex::encode(k.as_bytes()))?;
    Ok(k.into_bytes())
}

fn sign_state(s: &Store, source: &str, exp: i64) -> Result<String> {
    let mut m = Hmac::<sha2::Sha256>::new_from_slice(&state_key(s)?)?;
    m.update(format!("{source}.{exp}").as_bytes());
    Ok(format!(
        "{source}.{exp}.{}",
        hex::encode(m.finalize().into_bytes())
    ))
}

fn check_state(s: &Store, state: &str) -> Result<String> {
    let mut it = state.splitn(3, '.');
    let (src, exp, mac) = (
        it.next().unwrap_or(""),
        it.next().unwrap_or(""),
        it.next().unwrap_or(""),
    );
    let e: i64 = exp
        .parse()
        .map_err(|_| anyhow!("unauthorized: bad state"))?;
    ensure!(
        e > now_ms(),
        "unauthorized: that sign-in link expired; start again"
    );
    let mut m = Hmac::<sha2::Sha256>::new_from_slice(&state_key(s)?)?;
    m.update(format!("{src}.{exp}").as_bytes());
    m.verify_slice(&hex::decode(mac).unwrap_or_default())
        .map_err(|_| anyhow!("unauthorized: bad state"))?;
    Ok(src.to_string())
}

/// Adds a source. `config`: client_id and client_secret (OAuth), or token
/// (Notion integration secret; Confluence API token with email and
/// base_url); folder to list (optional); tenant for Microsoft; drive for a
/// SharePoint site's drive path (e.g. /sites/{site-id}/drive).
pub fn add(
    srv: &Server,
    s: &Store,
    actor: &str,
    space: &str,
    provider: &str,
    name: &str,
    config: &Value,
) -> Result<Value> {
    ensure!(
        can_manage(s, space, actor)?,
        "forbidden: space admins connect file stores"
    );
    ensure!(
        PROVIDERS.iter().any(|p| p.0 == provider),
        "a provider is one of {}",
        PROVIDERS.iter().map(|p| p.0).collect::<Vec<_>>().join(", ")
    );
    ensure!(
        !name.trim().is_empty() && name.len() <= 80,
        "give it a name"
    );
    let mut cfg = config.as_object().cloned().unwrap_or_default();
    let mut secret = serde_json::Map::new();
    for k in ["client_secret", "token", "api_token"] {
        if let Some(v) = cfg.remove(k) {
            secret.insert(k.into(), v);
        }
    }
    let has = |m: &serde_json::Map<String, Value>, k: &str| {
        m.get(k)
            .and_then(Value::as_str)
            .is_some_and(|v| !v.is_empty())
    };
    match provider {
        "confluence" => ensure!(
            has(&cfg, "base_url")
                && has(&cfg, "email")
                && (has(&secret, "api_token") || has(&secret, "token")),
            "Confluence needs base_url (https://you.atlassian.net), email and api_token"
        ),
        "notion" if has(&secret, "token") => {}
        _ => ensure!(
            has(&cfg, "client_id") && has(&secret, "client_secret"),
            "{provider} needs the client_id and client_secret of the app you registered with it"
        ),
    }
    if let Some(b) = cfg.get("base_url").and_then(Value::as_str) {
        // Plain http only to this machine, in development builds (for tests).
        ensure!(
            b.starts_with("https://")
                || (cfg!(debug_assertions) && b.starts_with("http://127.0.0.1:")),
            "base_url must be https"
        );
    }
    let id = new_id("fs");
    let ready = has(&secret, "token") || has(&secret, "api_token");
    s.conn().execute(
        "INSERT INTO srv_file_sources(id, space, provider, name, config, secret, created_by, created_at, status) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, space, provider, name, Value::Object(cfg).to_string(), Value::Object(secret).to_string(), actor, now_ms(), if ready { "waiting" } else { "needs sign-in" }],
    )?;
    db::audit(
        s,
        actor,
        "file_source_added",
        &format!("{id} {provider} {name}"),
    )?;
    let mut out = json!({ "id": id, "status": if ready { "waiting" } else { "needs sign-in" } });
    if !ready {
        out["sign_in"] = json!(sign_in_url(srv, s, actor, &id)?);
        out["redirect_uri"] = json!(redirect(srv)?);
    }
    Ok(out)
}

/// The address to open in a browser to give Blastfurnace read access.
pub fn sign_in_url(srv: &Server, s: &Store, actor: &str, id: &str) -> Result<String> {
    let (space, provider, cfg): (String, String, String) = s
        .conn()
        .query_row(
            "SELECT space, provider, config FROM srv_file_sources WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("not found")?;
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins connect file stores"
    );
    let cfg: Value = serde_json::from_str(&cfg)?;
    let o = oauth(&provider, &cfg).context("this provider signs in with a token, not a browser")?;
    let state = sign_state(s, id, now_ms() + 15 * 60_000)?;
    let mut u = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&state={}{}",
        o.authorize,
        enc(cfg["client_id"].as_str().unwrap_or("")),
        enc(&redirect(srv)?),
        enc(&state),
        o.extra
    );
    if !o.scope.is_empty() {
        u.push_str(&format!("&scope={}", enc(o.scope)));
    }
    Ok(u)
}

fn load(s: &Store, id: &str) -> Result<(String, String, String, Value, Value)> {
    s.conn()
        .query_row(
            "SELECT space, provider, name, config, secret FROM srv_file_sources WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?
        .context("not found")
        .map(|(a, b, c, d, e)| {
            (
                a,
                b,
                c,
                serde_json::from_str(&d).unwrap_or_default(),
                serde_json::from_str(&e).unwrap_or_default(),
            )
        })
}

async fn token_request(
    provider: &str,
    cfg: &Value,
    secret: &Value,
    url: &str,
    pairs: &[(&str, &str)],
) -> Result<Value> {
    let id = cfg["client_id"].as_str().unwrap_or("");
    let sec = secret["client_secret"].as_str().unwrap_or("");
    let http = reqwest::Client::new();
    let req = if provider == "notion" {
        let body: serde_json::Map<String, Value> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        http.post(url).basic_auth(id, Some(sec)).json(&body)
    } else {
        let mut p = pairs.to_vec();
        p.push(("client_id", id));
        p.push(("client_secret", sec));
        http.post(url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form(&p))
    };
    let r = req.timeout(Duration::from_secs(20)).send().await?;
    let st = r.status();
    let v: Value = r.json().await.unwrap_or_default();
    ensure!(
        st.is_success(),
        "sign-in failed at {provider}: {}",
        v["error_description"]
            .as_str()
            .or(v["error"].as_str())
            .unwrap_or(st.as_str())
    );
    Ok(v)
}

/// The OAuth callback: swaps the code for tokens.
pub async fn finish(srv: &Shared, state: &str, code: &str) -> Result<String> {
    let id = srv.with_store(|s| check_state(s, state))?;
    let (_, provider, name, cfg, mut secret) = srv.with_store(|s| load(s, &id))?;
    let o = oauth(&provider, &cfg).context("not an OAuth source")?;
    let uri = redirect(srv)?;
    let v = token_request(
        &provider,
        &cfg,
        &secret,
        &o.token,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &uri),
        ],
    )
    .await?;
    store_tokens(&mut secret, &v);
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_file_sources SET secret = ?2, status = 'waiting' WHERE id = ?1",
            params![id, secret.to_string()],
        )?;
        db::audit(s, "oauth", "file_source_signed_in", &id)
    })?;
    let s2 = srv.clone();
    let id2 = id.clone();
    tokio::spawn(async move {
        let _ = sync_one(&s2, &id2).await;
    });
    Ok(name)
}

fn store_tokens(secret: &mut Value, v: &Value) {
    if let Some(a) = v["access_token"].as_str() {
        secret["access_token"] = json!(a);
    }
    if let Some(r) = v["refresh_token"].as_str() {
        secret["refresh_token"] = json!(r);
    }
    let exp = v["expires_in"].as_i64().unwrap_or(3600);
    secret["expires_at"] = json!(now_ms() + (exp - 60).max(60) * 1000);
}

async fn access(
    srv: &Shared,
    id: &str,
    provider: &str,
    cfg: &Value,
    secret: &mut Value,
) -> Result<String> {
    if let Some(t) = secret["token"].as_str().or(secret["api_token"].as_str()) {
        return Ok(t.to_string());
    }
    let fresh = secret["expires_at"].as_i64().is_some_and(|e| e > now_ms());
    if let (true, Some(a)) = (fresh, secret["access_token"].as_str()) {
        return Ok(a.to_string());
    }
    let refresh = secret["refresh_token"]
        .as_str()
        .context("needs sign-in again")?
        .to_string();
    let o = oauth(provider, cfg).context("not an OAuth source")?;
    let v = token_request(
        provider,
        cfg,
        secret,
        &o.token,
        &[("grant_type", "refresh_token"), ("refresh_token", &refresh)],
    )
    .await?;
    store_tokens(secret, &v);
    let sv = secret.to_string();
    srv.with_store(|s| {
        Ok(s.conn().execute(
            "UPDATE srv_file_sources SET secret = ?2 WHERE id = ?1",
            params![id, sv],
        )?)
    })?;
    secret["access_token"]
        .as_str()
        .map(str::to_string)
        .context("no access token came back")
}

/// One file or page as the card shows it.
#[derive(Debug, Default)]
struct Item {
    id: String,
    name: String,
    link: String,
    kind: String,
    modified: String,
    by: String,
    text: Option<String>,
}

const TEXT_CAP: usize = 16 * 1024;

fn strip_tags(h: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in h.chars() {
        match c {
            '<' => tag = true,
            '>' => {
                tag = false;
                out.push(' ');
            }
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn list(
    provider: &str,
    cfg: &Value,
    secret: &Value,
    token: &str,
) -> Result<(Vec<Item>, bool)> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let folder = cfg["folder"].as_str().unwrap_or("");
    let mut items = vec![];
    let complete;
    match provider {
        "google" => {
            let mut q =
                "trashed = false and mimeType != 'application/vnd.google-apps.folder'".to_string();
            if !folder.is_empty() {
                q.push_str(&format!(" and '{}' in parents", folder.replace('\'', "")));
            }
            let u = format!(
                "https://www.googleapis.com/drive/v3/files?pageSize=200&orderBy=modifiedTime%20desc&supportsAllDrives=true&includeItemsFromAllDrives=true&fields={}&q={}",
                enc("nextPageToken,files(id,name,mimeType,modifiedTime,webViewLink,lastModifyingUser(displayName))"),
                enc(&q)
            );
            let v: Value = http
                .get(u)
                .bearer_auth(token)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            complete = v["nextPageToken"].is_null();
            for f in v["files"].as_array().into_iter().flatten() {
                let mut it = Item {
                    id: f["id"].as_str().unwrap_or("").into(),
                    name: f["name"].as_str().unwrap_or("").into(),
                    link: f["webViewLink"].as_str().unwrap_or("").into(),
                    kind: f["mimeType"]
                        .as_str()
                        .unwrap_or("")
                        .rsplit(['.', '/'])
                        .next()
                        .unwrap_or("")
                        .into(),
                    modified: f["modifiedTime"].as_str().unwrap_or("").into(),
                    by: f["lastModifyingUser"]["displayName"]
                        .as_str()
                        .unwrap_or("")
                        .into(),
                    text: None,
                };
                if f["mimeType"] == "application/vnd.google-apps.document" {
                    let u = format!(
                        "https://www.googleapis.com/drive/v3/files/{}/export?mimeType=text/plain",
                        enc(&it.id)
                    );
                    if let Ok(r) = http.get(u).bearer_auth(token).send().await {
                        if let Ok(t) = r.text().await {
                            it.text = Some(t.chars().take(TEXT_CAP).collect());
                        }
                    }
                }
                items.push(it);
            }
        }
        "microsoft" => {
            let base = cfg["drive"].as_str().unwrap_or("/me/drive");
            let u = if folder.is_empty() {
                format!("https://graph.microsoft.com/v1.0{base}/root/children?$top=200")
            } else {
                format!(
                    "https://graph.microsoft.com/v1.0{base}/items/{}/children?$top=200",
                    enc(folder)
                )
            };
            let v: Value = http
                .get(u)
                .bearer_auth(token)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            complete = v["@odata.nextLink"].is_null();
            for f in v["value"].as_array().into_iter().flatten() {
                items.push(Item {
                    id: f["id"].as_str().unwrap_or("").into(),
                    name: f["name"].as_str().unwrap_or("").into(),
                    link: f["webUrl"].as_str().unwrap_or("").into(),
                    kind: if f["folder"].is_object() {
                        "folder".into()
                    } else {
                        f["file"]["mimeType"].as_str().unwrap_or("file").into()
                    },
                    modified: f["lastModifiedDateTime"].as_str().unwrap_or("").into(),
                    by: f["lastModifiedBy"]["user"]["displayName"]
                        .as_str()
                        .unwrap_or("")
                        .into(),
                    text: None,
                });
            }
        }
        "dropbox" => {
            let v: Value = http
                .post("https://api.dropboxapi.com/2/files/list_folder")
                .bearer_auth(token)
                .json(&json!({ "path": folder, "recursive": cfg["recursive"].as_bool().unwrap_or(false), "limit": 500 }))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            complete = !v["has_more"].as_bool().unwrap_or(false);
            for f in v["entries"].as_array().into_iter().flatten() {
                let p = f["path_display"].as_str().unwrap_or("");
                items.push(Item {
                    id: f["id"].as_str().unwrap_or(p).into(),
                    name: f["name"].as_str().unwrap_or("").into(),
                    link: format!(
                        "https://www.dropbox.com/home{}",
                        p.split('/').map(enc).collect::<Vec<_>>().join("/")
                    ),
                    kind: f[".tag"].as_str().unwrap_or("file").into(),
                    modified: f["server_modified"].as_str().unwrap_or("").into(),
                    by: String::new(),
                    text: None,
                });
            }
        }
        "box" => {
            let f = if folder.is_empty() { "0" } else { folder };
            let u = format!("https://api.box.com/2.0/folders/{}/items?limit=500&fields=name,modified_at,type,modified_by", enc(f));
            let v: Value = http
                .get(u)
                .bearer_auth(token)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            complete = v["total_count"].as_i64().unwrap_or(0) <= 500;
            for f in v["entries"].as_array().into_iter().flatten() {
                let id = f["id"].as_str().unwrap_or("");
                let ty = f["type"].as_str().unwrap_or("file");
                items.push(Item {
                    id: id.into(),
                    name: f["name"].as_str().unwrap_or("").into(),
                    link: format!("https://app.box.com/{ty}/{id}"),
                    kind: ty.into(),
                    modified: f["modified_at"].as_str().unwrap_or("").into(),
                    by: f["modified_by"]["name"].as_str().unwrap_or("").into(),
                    text: None,
                });
            }
        }
        "notion" => {
            let v: Value = http
                .post("https://api.notion.com/v1/search")
                .bearer_auth(token)
                .header("Notion-Version", "2022-06-28")
                .json(&json!({ "page_size": 100, "sort": { "direction": "descending", "timestamp": "last_edited_time" } }))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            complete = !v["has_more"].as_bool().unwrap_or(false);
            for p in v["results"].as_array().into_iter().flatten() {
                let title = p["properties"]
                    .as_object()
                    .and_then(|m| m.values().find(|x| x["type"] == "title"))
                    .and_then(|t| t["title"].as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|r| r["plain_text"].as_str())
                            .collect::<String>()
                    })
                    .or_else(|| {
                        p["title"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|r| r["plain_text"].as_str()).collect())
                    })
                    .unwrap_or_default();
                items.push(Item {
                    id: p["id"].as_str().unwrap_or("").into(),
                    name: if title.is_empty() {
                        "Untitled".into()
                    } else {
                        title
                    },
                    link: p["url"].as_str().unwrap_or("").into(),
                    kind: p["object"].as_str().unwrap_or("page").into(),
                    modified: p["last_edited_time"].as_str().unwrap_or("").into(),
                    by: String::new(),
                    text: None,
                });
            }
        }
        "confluence" => {
            let base = cfg["base_url"].as_str().unwrap_or("").trim_end_matches('/');
            let mut cql = "type=page".to_string();
            if !folder.is_empty() {
                cql.push_str(&format!(" and space=\"{}\"", folder.replace('"', "")));
            }
            cql.push_str(" order by lastmodified desc");
            let u = format!(
                "{base}/wiki/rest/api/content/search?limit=100&expand=version,body.storage&cql={}",
                enc(&cql)
            );
            let api = secret["api_token"].as_str().unwrap_or(token);
            let v: Value = http
                .get(u)
                .basic_auth(cfg["email"].as_str().unwrap_or(""), Some(api))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            complete = v["_links"]["next"].is_null();
            for p in v["results"].as_array().into_iter().flatten() {
                items.push(Item {
                    id: p["id"].as_str().unwrap_or("").into(),
                    name: p["title"].as_str().unwrap_or("").into(),
                    link: format!("{base}/wiki{}", p["_links"]["webui"].as_str().unwrap_or("")),
                    kind: "page".into(),
                    modified: p["version"]["when"].as_str().unwrap_or("").into(),
                    by: p["version"]["by"]["displayName"]
                        .as_str()
                        .unwrap_or("")
                        .into(),
                    text: p["body"]["storage"]["value"]
                        .as_str()
                        .map(|h| strip_tags(h).chars().take(TEXT_CAP).collect()),
                });
            }
        }
        other => bail!("unknown provider {other}"),
    }
    Ok((items, complete))
}

fn slug(t: &str) -> String {
    let s: String = t
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches('-').chars().take(80).collect::<String>();
    if s.is_empty() {
        "untitled".into()
    } else {
        s
    }
}

fn card(source: &str, provider: &str, it: &Item) -> String {
    let label = PROVIDERS
        .iter()
        .find(|p| p.0 == provider)
        .map(|p| p.1)
        .unwrap_or(provider);
    let mut b = format!("# {}\n\n[Open in {label}]({})\n\n", it.name, it.link);
    b.push_str(&format!(
        "- Kind: {}\n- Changed: {}{}\n- From: {source}\n",
        it.kind,
        it.modified,
        if it.by.is_empty() {
            String::new()
        } else {
            format!(" by {}", it.by)
        }
    ));
    if let Some(t) = &it.text {
        let t = t.trim();
        if !t.is_empty() {
            b.push_str("\n## Text\n\n");
            b.push_str(t);
            if t.chars().count() >= TEXT_CAP {
                b.push_str("\n\n…");
            }
            b.push('\n');
        }
    }
    b
}

pub async fn sync_one(srv: &Shared, id: &str) -> Result<Value> {
    let (space, provider, name, cfg, mut secret) = srv.with_store(|s| load(s, id))?;
    let r: Result<Value> = async {
        let token = access(srv, id, &provider, &cfg, &mut secret).await?;
        let (items, complete) = list(&provider, &cfg, &secret, &token).await?;
        let dir = format!("Files/{space}/{}", slug(&name));
        srv.with_store(|s| {
            let known: std::collections::HashMap<String, (String, String)> = {
                let mut q = s.conn().prepare("SELECT item, modified, path FROM srv_file_items WHERE source = ?1")?;
                let m = q.query_map([id], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, String>(1)?, r.get::<_, String>(2)?))))?.collect::<Result<_, _>>()?;
                m
            };
            let book = library::book(srv, s);
            let (mut added, mut changed, mut removed) = (0, 0, 0);
            let mut seen = std::collections::HashSet::new();
            for it in &items {
                if it.id.is_empty() {
                    continue;
                }
                seen.insert(it.id.clone());
                let path = format!("{dir}/{}-{}.md", slug(&it.name), hex::encode(sha2_short(&it.id)));
                match known.get(&it.id) {
                    Some((m, p)) if *m == it.modified && *p == path => continue,
                    Some((_, p)) if *p != path => {
                        let _ = book.delete(p);
                        changed += 1;
                    }
                    Some(_) => changed += 1,
                    None => added += 1,
                }
                let body = crate::guard::outbound(s, &card(&name, &provider, it));
                book.write(&path, &body, &srv.bot.account)?;
                s.conn().execute(
                    "INSERT INTO srv_file_items(source, item, modified, path) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(source, item) DO UPDATE SET modified = excluded.modified, path = excluded.path",
                    params![id, it.id, it.modified, path],
                )?;
            }
            if complete {
                for (item, (_, p)) in known.iter().filter(|(k, _)| !seen.contains(*k)) {
                    let _ = book.delete(p);
                    s.conn().execute("DELETE FROM srv_file_items WHERE source = ?1 AND item = ?2", params![id, item])?;
                    removed += 1;
                }
            }
            let status = format!("{} files", items.len());
            s.conn().execute("UPDATE srv_file_sources SET last_sync = ?2, status = ?3 WHERE id = ?1", params![id, now_ms(), status])?;
            Ok(json!({ "files": items.len(), "added": added, "changed": changed, "removed": removed, "complete": complete }))
        })
    }
    .await;
    if let Err(e) = &r {
        let msg = format!("{e:#}").chars().take(300).collect::<String>();
        let _ = srv.with_store(|s| {
            Ok(s.conn().execute(
                "UPDATE srv_file_sources SET status = ?2 WHERE id = ?1",
                params![id, format!("error: {msg}")],
            )?)
        });
    }
    r
}

fn sha2_short(s: &str) -> Vec<u8> {
    use sha2::Digest;
    sha2::Sha256::digest(s.as_bytes())[..6].to_vec()
}

pub fn sources(s: &Store, viewer: &str, space: Option<&str>) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT f.id, f.space, sp.name, f.provider, f.name, f.config, f.last_sync, f.status,
                (SELECT count(*) FROM srv_file_items i WHERE i.source = f.id)
         FROM srv_file_sources f JOIN spaces sp ON sp.id = f.space JOIN members m ON m.space = f.space AND m.account = ?1
         WHERE (?2 IS NULL OR f.space = ?2) ORDER BY sp.name, f.name",
    )?;
    let v: Vec<Value> = q
        .query_map(params![viewer, space], |r| {
            let cfg: Value = serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default();
            let provider: String = r.get(3)?;
            Ok(json!({
                "id": r.get::<_, String>(0)?, "space": r.get::<_, String>(1)?, "space_name": r.get::<_, String>(2)?,
                "provider": provider, "provider_name": PROVIDERS.iter().find(|p| p.0 == provider).map(|p| p.1).unwrap_or(""),
                "name": r.get::<_, String>(4)?, "folder": cfg["folder"], "last_sync": r.get::<_, Option<i64>>(6)?,
                "status": r.get::<_, String>(7)?, "files": r.get::<_, i64>(8)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

pub fn remove(srv: &Server, s: &Store, actor: &str, id: &str) -> Result<()> {
    let (space, ..) = load(s, id)?;
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins disconnect file stores"
    );
    let paths: Vec<String> = s
        .conn()
        .prepare("SELECT path FROM srv_file_items WHERE source = ?1")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let book = library::book(srv, s);
    for p in paths {
        let _ = book.delete(&p);
    }
    s.conn()
        .execute("DELETE FROM srv_file_items WHERE source = ?1", [id])?;
    s.conn()
        .execute("DELETE FROM srv_file_sources WHERE id = ?1", [id])?;
    db::audit(s, actor, "file_source_removed", id)
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        loop {
            let ids: Vec<String> = srv
                .with_store(|s| {
                    let mut q = s.conn().prepare(
                        "SELECT id FROM srv_file_sources WHERE status != 'needs sign-in'",
                    )?;
                    let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                    Ok(v)
                })
                .unwrap_or_default();
            for id in ids {
                if let Err(e) = sync_one(&srv, &id).await {
                    crate::report!("files {id}: {e:#}");
                }
            }
            tokio::time::sleep(Duration::from_secs(30 * 60)).await;
        }
    });
}

// MARK: HTTP

use crate::{auth, blocking, ApiResult};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/files", get(get_sources).post(post_source))
        .route(
            "/v1/files/{id}",
            get(crate::attachments::download_route).delete(del_source),
        )
        .route("/v1/files/{id}/sync", post(post_sync))
        .route("/v1/files/{id}/sign-in", get(get_sign_in))
        .route("/v1/files/oauth", get(oauth_back))
}

#[derive(Deserialize)]
struct SpaceQ {
    space: Option<String>,
}

async fn get_sources(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| sources(s, &a.account, q.space.as_deref()))).await?,
    ))
}

#[derive(Deserialize)]
struct NewSource {
    space: String,
    provider: String,
    name: String,
    #[serde(default)]
    config: Value,
}

async fn post_source(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<NewSource>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            add(
                &s2,
                s,
                &a.account,
                &b.space,
                &b.provider,
                &b.name,
                &b.config,
            )
        })
    })
    .await?;
    if out["status"] == "waiting" {
        let id = out["id"].as_str().unwrap_or("").to_string();
        tokio::spawn(async move {
            let _ = sync_one(&srv, &id).await;
        });
    }
    Ok(Json(out))
}

async fn del_source(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || s2.with_store(|s| remove(&s2, s, &a.account, &id))).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn post_sync(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let id2 = id.clone();
    blocking({
        let srv = srv.clone();
        move || {
            srv.with_store(|s| {
                let (space, ..) = load(s, &id2)?;
                ensure!(library::member(s, &space, &a.account)?, "not found");
                Ok(())
            })
        }
    })
    .await?;
    Ok(Json(sync_one(&srv, &id).await?))
}

async fn get_sign_in(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(blocking(move || s2.with_store(|s| Ok(json!({ "url": sign_in_url(&s2, s, &a.account, &id)?, "redirect_uri": redirect(&s2)? })))).await?))
}

#[derive(Deserialize)]
struct Back {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

fn page(title: &str, text: &str) -> Html<String> {
    let esc = |t: &str| {
        t.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    Html(format!(
        "<!doctype html><meta charset=utf-8><title>{t}</title><body style=\"font:16px -apple-system,system-ui;margin:4em auto;max-width:32em\"><h1>{t}</h1><p>{x}</p></body>",
        t = esc(title),
        x = esc(text)
    ))
}

async fn oauth_back(State(srv): State<Shared>, Query(b): Query<Back>) -> Html<String> {
    if let Some(e) = b.error {
        return page(
            "Not connected",
            &format!(
                "The provider said: {e}. You can close this window and try again from Blastfurnace."
            ),
        );
    }
    match (b.state, b.code) {
        (Some(st), Some(code)) => match finish(&srv, &st, &code).await {
            Ok(name) => page("Connected", &format!("Blastfurnace can now read {name}. Its files will appear in the Library in a minute; you can close this window.")),
            Err(e) => page("Not connected", &format!("{e:#}")),
        },
        _ => page("Not connected", "Something was missing from the sign-in. Start again from Blastfurnace."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_and_slugs() {
        assert_eq!(slug("Q3 plan / draft #2"), "Q3-plan---draft--2");
        assert_eq!(strip_tags("<p>Hello <b>team</b></p>"), "Hello team");
        let c = card(
            "Specs",
            "google",
            &Item {
                name: "API spec".into(),
                link: "https://docs.google.com/x".into(),
                kind: "document".into(),
                modified: "2026-12-14".into(),
                by: "Aiko".into(),
                text: Some("Body".into()),
                ..Default::default()
            },
        );
        assert!(
            c.contains("[Open in Google Drive](https://docs.google.com/x)")
                && c.contains("by Aiko")
                && c.contains("## Text")
        );
        assert_eq!(form(&[("a", "b c"), ("x", "é")]), "a=b%20c&x=%C3%A9");
    }
}
