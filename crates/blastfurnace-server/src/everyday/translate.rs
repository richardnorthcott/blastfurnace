// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Translation (feature `translate`): a post or comment in another
//! language, by the server's AI (the `ai.complete` path: the admin's
//! provider, the per-person hourly limit, the secret firewall both ways,
//! the space's Spend).
//!
//! Each translation is kept per target and language, tied to the text it
//! was made from, so asking again (or a second person asking) costs
//! nothing, and an edit makes a fresh one. A space can turn translation
//! off (`manage.space`). An end-to-end encrypted space is refused: its
//! server can't read the words, so apps translate on the device there, with
//! a model of their own, or not at all. Each person picks the language
//! they translate into and whether apps do it by themselves
//! (`personal_prefs {translate_to, auto_translate}`).

use crate::ai::AskReq;
use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{post, put};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_translations(
    target TEXT NOT NULL,
    lang TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    text TEXT NOT NULL,
    model TEXT NOT NULL DEFAULT '',
    at INTEGER NOT NULL,
    PRIMARY KEY(target, lang)
);
CREATE TABLE IF NOT EXISTS srv_translate_off(
    space TEXT PRIMARY KEY,
    set_by TEXT NOT NULL,
    at INTEGER NOT NULL
);
"#;

/// The words of a post or comment, and its space.
fn source(s: &Store, account: &str, target: &str) -> Result<(String, String, &'static str)> {
    let (space, _) =
        crate::chat::target_of(s, target)?.context("not found: no such post or comment")?;
    ensure!(
        s.role(&space, account)?.is_some(),
        "not found: no such post or comment"
    );
    if let Some((t, b)) = s
        .conn()
        .query_row(
            "SELECT title, body FROM posts WHERE id = ?1",
            [target],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        let text = if b.trim().is_empty() {
            t
        } else {
            format!("{t}\n\n{b}")
        };
        return Ok((space, text, "post"));
    }
    let b: String =
        s.conn()
            .query_row("SELECT body FROM comments WHERE id = ?1", [target], |r| {
                r.get(0)
            })?;
    Ok((space, b, "comment"))
}

pub fn space_off(s: &Store, space: &str) -> Result<bool> {
    Ok(s.conn()
        .prepare("SELECT 1 FROM srv_translate_off WHERE space = ?1")?
        .exists([space])?)
}

/// Turns translation on or off for a space (`manage.space`).
pub fn set_space(s: &Store, actor: &str, space: &str, on: bool) -> Result<Value> {
    ensure!(s.role(space, actor)?.is_some(), "not found: no such space");
    ensure!(
        crate::perms::can(s, actor, space, "manage.space")?,
        "forbidden: turning translation on or off needs manage.space"
    );
    if on {
        s.conn()
            .execute("DELETE FROM srv_translate_off WHERE space = ?1", [space])?;
    } else {
        s.conn().execute(
            "INSERT OR REPLACE INTO srv_translate_off(space, set_by, at) VALUES (?1, ?2, ?3)",
            params![space, actor, now_ms()],
        )?;
        s.conn().execute(
            "DELETE FROM srv_translations WHERE target IN (SELECT id FROM posts WHERE space = ?1)
             OR target IN (SELECT c.id FROM comments c JOIN posts p ON p.id = c.post WHERE p.space = ?1)",
            [space],
        )?;
    }
    crate::db::audit(s, actor, "translate_set", &format!("{space} {on}"))?;
    Ok(json!({"space": space, "translate": on}))
}

/// `translate {target, to?}`: the target in language `to` (or the
/// person's `translate_to`).
pub async fn translate(
    srv: &Shared,
    account: &str,
    target: &str,
    to: Option<&str>,
) -> Result<Value> {
    let (acct, tgt, to) = (
        account.to_string(),
        target.to_string(),
        to.map(str::to_string),
    );
    let (space, text, kind, lang, hash, hit) = srv.with_store(|s| {
        let (space, text, kind) = source(s, &acct, &tgt)?;
        crate::e2ee::refuse(s, &space, "translation by the server")?;
        ensure!(
            !space_off(s, &space)?,
            "forbidden: translation is off in this space"
        );
        let lang = match to.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
            Some(l) => l.to_string(),
            None => super::personal::prefs(s, &acct)?.translate_to,
        };
        ensure!(
            super::personal::lang_ok(&lang),
            "invalid: to is a language tag such as en, ja or pt-BR (or set translate_to)"
        );
        let hash = hex::encode(Sha256::digest(text.as_bytes()));
        let hit: Option<(String, String)> = s
            .conn()
            .query_row(
                "SELECT text, model FROM srv_translations WHERE target = ?1 AND lang = ?2 AND source_hash = ?3",
                params![tgt, lang, hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok((space, text, kind, lang, hash, hit))
    })?;
    if let Some((t, model)) = hit {
        return Ok(
            json!({"target": target, "kind": kind, "to": lang, "text": t, "model": model, "cached": true}),
        );
    }
    ensure!(
        !text.trim().is_empty(),
        "invalid: there are no words to translate"
    );
    let system = format!(
        "Translate the user's message into the language with the BCP 47 tag {lang}. \
         Answer with the translation only. Keep Markdown, code, links, @mentions and names as they are. \
         If it is already in that language, answer it unchanged."
    );
    let a = crate::ai::answer(
        srv,
        account,
        AskReq {
            system,
            prompt: text,
            space: Some(space),
        },
    )
    .await?;
    let out = a["text"].as_str().unwrap_or("").trim().to_string();
    let model = a["model"].as_str().unwrap_or("").to_string();
    let (t2, l2, o2, m2) = (target.to_string(), lang.clone(), out.clone(), model.clone());
    srv.with_store(move |s| {
        s.conn().execute(
            "INSERT INTO srv_translations(target, lang, source_hash, text, model, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(target, lang) DO UPDATE SET source_hash = excluded.source_hash, text = excluded.text,
               model = excluded.model, at = excluded.at",
            params![t2, l2, hash, o2, m2, now_ms()],
        )?;
        Ok(())
    })?;
    Ok(
        json!({"target": target, "kind": kind, "to": lang, "text": out, "model": model, "cached": false}),
    )
}

#[derive(Deserialize)]
struct TranslateReq {
    target: String,
    #[serde(default)]
    to: Option<String>,
}

#[derive(Deserialize)]
struct OnReq {
    on: bool,
}

async fn translate_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<TranslateReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        translate(&srv, &a.account, &b.target, b.to.as_deref()).await?,
    ))
}

async fn space_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<OnReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_space(s, &a.account, &space, b.on))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/translate", post(translate_route))
        .route("/v1/spaces/{id}/translate", put(space_route))
}
