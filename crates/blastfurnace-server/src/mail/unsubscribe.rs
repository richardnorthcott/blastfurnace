// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unsubscribing from a space's digests and notifications.
//!
//! Each digest and notification carries `List-Unsubscribe` (a mailto
//! address and an https link) and `List-Unsubscribe-Post:
//! List-Unsubscribe=One-Click` (RFC 8058), and a footer link. The token in
//! both is the stakeholder's id and an HMAC over it and their address
//! (label `blastfurnace-mail-unsubscribe-v1`), so it needs no row and
//! works until the stakeholder is removed. Opening the link changes
//! nothing (mail scanners open links); the page's buttons, or the one-click
//! POST, unsubscribe. Unsubscribing stops digests and notifications for
//! that space only; the address stays a stakeholder, so members can still
//! email it directly, unless they choose "remove me".

use super::*;

const LABEL: &str = "blastfurnace-mail-unsubscribe-v1";
/// Hex digits of a stakeholder id after `sh_`.
const ID_HEX: usize = 24;
/// Hex digits of the token's signature.
const MAC_HEX: usize = 20;

/// A stakeholder an unsubscribe token names.
pub(super) struct Who {
    id: String,
    space: String,
    email: String,
    unsubscribed: bool,
}

fn token(s: &Store, id: &str, email: &str) -> Result<Option<String>> {
    let Some(hex_id) = id
        .strip_prefix("sh_")
        .filter(|h| h.len() == ID_HEX && h.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return Ok(None);
    };
    let mac = label_mac(&mail_key(s)?, LABEL, id, email);
    Ok(Some(format!("{hex_id}{}", &mac[..MAC_HEX])))
}

/// The stakeholder a token names, if its signature is good.
fn check(s: &Store, tok: &str) -> Result<Option<Who>> {
    let tok = tok.trim().to_ascii_lowercase();
    if tok.len() != ID_HEX + MAC_HEX || !tok.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let id = format!("sh_{}", &tok[..ID_HEX]);
    let row: Option<(String, String, Option<i64>)> = s
        .conn()
        .query_row(
            "SELECT space, email, unsubscribed_at FROM srv_mail_stakeholders WHERE id = ?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((space, email, unsub)) = row else {
        return Ok(None);
    };
    let want = label_mac(&mail_key(s)?, LABEL, &id, &email);
    if !same(&want.as_bytes()[..MAC_HEX], &tok.as_bytes()[ID_HEX..]) {
        return Ok(None);
    }
    Ok(Some(Who {
        id,
        space,
        email,
        unsubscribed: unsub.is_some(),
    }))
}

/// The stakeholder's token for a space, if they are one.
fn token_for(s: &Store, space: &str, email: &str) -> Result<Option<String>> {
    let id: Option<String> = s
        .conn()
        .query_row(
            "SELECT id FROM srv_mail_stakeholders WHERE space = ?1 AND email = ?2",
            params![space, email],
            |r| r.get(0),
        )
        .optional()?;
    match id {
        Some(id) => token(s, &id, email),
        None => Ok(None),
    }
}

fn link(base: &str, tok: &str) -> String {
    format!("{}/v1/mail/unsubscribe/{tok}", base.trim_end_matches('/'))
}

/// The footer of a digest or notification.
pub(super) fn footer(s: &Store, base: &str, space: &str, email: &str) -> Result<String> {
    Ok(match token_for(s, space, email)? {
        Some(t) => format!(
            "\n\nTo stop these emails from {}: {}",
            space_name(s, space)?,
            link(base, &t)
        ),
        None => String::new(),
    })
}

/// `List-Id`, `List-Unsubscribe` and `List-Unsubscribe-Post` for a digest
/// or notification to a stakeholder; nothing for other mail.
pub(super) fn headers(
    s: &Store,
    st: &Settings,
    base: &str,
    d: &Due,
) -> Result<Vec<(String, String)>> {
    if !matches!(d.purpose.as_str(), "digest" | "notification") || st.domain.is_empty() {
        return Ok(vec![]);
    }
    let (Some(tok), Some(row)) = (token_for(s, &d.space, &d.to)?, space_row(s, &d.space)?) else {
        return Ok(vec![]);
    };
    let name: String = space_name(s, &d.space)?
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '\\' | '<' | '>'))
        .take(80)
        .collect();
    let mailto = format!("{}+u_{tok}@{}", row.base(), st.domain);
    Ok(vec![
        (
            "List-Id".into(),
            format!("\"{name}\" <{}.{}.{}>", row.local, row.tag, st.domain),
        ),
        (
            "List-Unsubscribe".into(),
            format!(
                "<mailto:{mailto}?subject=unsubscribe>, <{}>",
                link(base, &tok)
            ),
        ),
        (
            "List-Unsubscribe-Post".into(),
            "List-Unsubscribe=One-Click".into(),
        ),
    ])
}

/// Stops digests and notifications to a stakeholder.
fn unsubscribe(s: &Store, w: &Who, via: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_mail_stakeholders SET unsubscribed_at = coalesce(unsubscribed_at, ?2), unsubscribed_via = coalesce(unsubscribed_via, ?3) WHERE id = ?1",
        params![w.id, now_ms(), via],
    )?;
    db::audit(
        s,
        "stakeholder",
        "stakeholder_unsubscribe",
        &format!("{} {} via {via}", w.space, w.email),
    )
}

fn resubscribe(s: &Store, w: &Who) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_mail_stakeholders SET unsubscribed_at = NULL, unsubscribed_via = NULL WHERE id = ?1",
        [&w.id],
    )?;
    db::audit(
        s,
        "stakeholder",
        "stakeholder_resubscribe",
        &format!("{} {}", w.space, w.email),
    )
}

/// Unsubscribes the stakeholder with this address in a space (a spam
/// complaint from the relay). Answers whether there was one.
pub(super) fn by_address(s: &Store, email: &str, via: &str) -> Result<usize> {
    let ids: Vec<(String, String)> = s
        .conn()
        .prepare("SELECT id, space FROM srv_mail_stakeholders WHERE email = ?1 AND unsubscribed_at IS NULL")?
        .query_map([email], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (id, space) in &ids {
        unsubscribe(
            s,
            &Who {
                id: id.clone(),
                space: space.clone(),
                email: email.into(),
                unsubscribed: false,
            },
            via,
        )?;
    }
    Ok(ids.len())
}

/// Mail to `+u_<token>`: the mailto form of the link.
pub(super) fn by_mail(s: &Store, space: &str, tok: &str) -> Result<Value> {
    match check(s, tok)? {
        Some(w) if w.space == space => {
            unsubscribe(s, &w, "mail")?;
            Ok(json!({"accepted": true, "action": "unsubscribed", "space": space}))
        }
        _ => Ok(json!({"accepted": false, "reason": "bad_unsubscribe_address", "bounce": null})),
    }
}

pub(super) fn routes() -> Router<Shared> {
    Router::new().route(
        "/v1/mail/unsubscribe/{token}",
        get(unsub_page).post(unsub_post),
    )
}

/// The link's page. Opening it changes nothing.
async fn unsub_page(State(srv): State<Shared>, Path(tok): Path<String>) -> Response {
    if !allow("mail-unsub", 600) {
        return page("Try again soon", "<p>Too many requests.</p>");
    }
    let s2 = srv.clone();
    let r = blocking(move || {
        s2.with_store(|s| {
            let Some(w) = check(s, &tok)? else {
                return Ok(None);
            };
            Ok(Some((
                w.unsubscribed,
                w.email,
                space_name(s, &w.space)?,
                tok,
            )))
        })
    })
    .await;
    let Ok(Some((unsubscribed, email, name, tok))) = r else {
        return page(
            "Link not valid",
            "<p>This link is wrong, or the address isn't on this project any more.</p>",
        );
    };
    let button =
        |v: &str, label: &str| format!("<button name=\"choice\" value=\"{v}\">{label}</button>");
    let (say, buttons) = if unsubscribed {
        (
            format!(
                "{} no longer gets the digest and thread updates of {}.",
                esc(&email),
                esc(&name)
            ),
            format!(
                "{}{}",
                button("resubscribe", "Subscribe again"),
                button("remove", "Remove me from the project")
            ),
        )
    } else {
        (
            format!(
                "{} gets the digest and thread updates of {} by email.",
                esc(&email),
                esc(&name)
            ),
            format!(
                "{}{}",
                button("unsubscribe", "Unsubscribe"),
                button("remove", "Remove me from the project")
            ),
        )
    };
    page(
        &format!("Emails from {name}"),
        &format!(
            "<p>{say}</p><p>Unsubscribing stops the digest and updates; the project's members can still write to you. Removing you also ends your reply addresses.</p><form method=\"post\" action=\"{}\">{buttons}</form>",
            esc(&format!("/v1/mail/unsubscribe/{tok}"))
        ),
    )
}

/// The page's buttons, and the one-click POST of RFC 8058 (a body of
/// `List-Unsubscribe=One-Click`).
async fn unsub_post(
    State(srv): State<Shared>,
    Path(tok): Path<String>,
    Form(b): Form<HashMap<String, String>>,
) -> Response {
    if !allow("mail-unsub", 600) {
        return page("Try again soon", "<p>Too many requests.</p>");
    }
    let one_click = b
        .get("List-Unsubscribe")
        .is_some_and(|v| v.eq_ignore_ascii_case("One-Click"));
    let choice = match b.get("choice").map(String::as_str) {
        Some(c @ ("unsubscribe" | "remove" | "resubscribe")) => c.to_string(),
        _ if one_click => "unsubscribe".to_string(),
        _ => return page("Choose", "<p>Unsubscribe, or remove yourself.</p>"),
    };
    let s2 = srv.clone();
    let r = blocking(move || {
        s2.with_store(|s| {
            let Some(w) = check(s, &tok)? else {
                return Ok(None);
            };
            let name = space_name(s, &w.space)?;
            match choice.as_str() {
                "unsubscribe" => unsubscribe(s, &w, if one_click { "one_click" } else { "link" })?,
                "resubscribe" => resubscribe(s, &w)?,
                _ => {
                    drop_stakeholder(s, &w.space, &w.email)?;
                    db::audit(
                        s,
                        "stakeholder",
                        "stakeholder_remove",
                        &format!("{} {} (by themselves)", w.space, w.email),
                    )?;
                }
            }
            Ok(Some((choice, name)))
        })
    })
    .await;
    match r {
        Ok(Some((c, name))) => {
            let name = esc(&name);
            let said = match c.as_str() {
                "unsubscribe" => {
                    format!("You won't get the digest and updates of {name} any more.")
                }
                "resubscribe" => format!("You'll get the digest and updates of {name} again."),
                _ => format!("You've been removed from {name}; its reply addresses stop working."),
            };
            page("Done", &format!("<p>{said}</p>"))
        }
        _ => page(
            "Link not valid",
            "<p>This link is wrong, or the address isn't on this project any more.</p>",
        ),
    }
}
