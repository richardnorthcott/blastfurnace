// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Counter's mail, through project mail (feature `counter.mail`).
//!
//! - **In.** Mail reaches the server through project mail's inbound
//!   webhook (`/v1/mail/inbound`, signed by the relay). Mail to the desk's
//!   own address, `<slug>+desk@<mail domain>`, and mail from people who
//!   aren't members to the space's own address (when the space has a
//!   Counter), opens a ticket. A customer's reply, found by the reply
//!   address the desk gave them, by `In-Reply-To`/`References`, or by
//!   `[#1234]` in the subject from the same (authenticated) address, is
//!   added to their ticket as a customer message, kept apart from the
//!   team's internal comments. Nobody outside is ever added to the
//!   thread, so internal talk never goes out.
//! - **Out.** A staff reply (`desk_reply`) goes to the customer through
//!   the email channel's relay, with a reply address
//!   `<slug>+desk+r_<token>@<mail domain>` that works only for that
//!   customer and ticket. When the desk has a notify address, Syrup (or
//!   whatever is there) sends mail instead, as before.
//!
//! The signed desk mail-in (`/v1/public/desk/{slug}/email`) still works.

use super::{bot_apply, customer_reply_to, desk_of, open_ticket, DeskConfig, NewTicket};
use crate::Server;
use anyhow::{Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{FileRef, Op};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

/// A desk's address.
pub fn address(domain: &str, slug: &str) -> String {
    format!("{slug}+desk@{domain}")
}

/// A reply address for one customer and ticket.
pub fn reply_address(domain: &str, slug: &str, token: &str) -> String {
    format!("{slug}+desk+r_{token}@{domain}")
}

/// The desk's address, when mail can reach it.
pub fn public_address(s: &Store, slug: &str, cfg: &DeskConfig) -> Option<String> {
    let st = crate::mail::settings(s);
    (cfg.mail && st.enabled && !st.domain.is_empty()).then(|| address(&st.domain, slug))
}

/// Whether mail from outside to the space's own address makes tickets.
pub fn takes_space_mail(s: &Store, space: &str) -> Result<bool> {
    Ok(desk_of(s, space)?.is_some_and(|(_, c)| c.mail))
}

/// Whether a post is a Counter ticket's thread.
pub fn is_ticket_post(s: &Store, post: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row("SELECT 1 FROM srv_tickets WHERE post = ?1", [post], |_| {
            Ok(())
        })
        .optional()?
        .is_some())
}

/// A message for a desk, as project mail read it.
#[derive(Debug, Clone, Default)]
pub struct DeskMail {
    pub space: String,
    /// The reply token in the address it was sent to.
    pub token: Option<String>,
    pub from: String,
    pub from_name: String,
    pub subject: String,
    pub text: String,
    pub message_id: String,
    /// In-Reply-To, then References.
    pub refs: Vec<String>,
    /// SPF or DKIM aligned with the sender's domain.
    pub verified: bool,
    pub dmarc_fail: bool,
    pub files: Vec<FileRef>,
    pub skipped: Vec<String>,
}

fn refuse(reason: &str, bounce: &str) -> Value {
    json!({ "accepted": false, "reason": reason, "bounce": bounce })
}

/// The ticket number in a subject such as `Re: [#1234] Printer`.
fn subject_number(subject: &str) -> Option<i64> {
    let i = subject.find("[#")?;
    let rest = &subject[i + 2..];
    let end = rest.find(']')?;
    rest[..end].trim().parse().ok()
}

type Found = Option<(String, String, String)>;

/// (ticket id, email, status) of the ticket on a post.
fn by_post(s: &Store, space: &str, post: &str) -> Result<Found> {
    Ok(s.conn()
        .query_row(
            "SELECT id, email, status FROM srv_tickets WHERE space = ?1 AND post = ?2",
            params![space, post],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

/// Lands a message: a reply on the customer's ticket, or a new ticket.
pub fn land(srv: &Server, s: &mut Store, m: &DeskMail) -> Result<Value> {
    let Some((slug, cfg)) = desk_of(s, &m.space)? else {
        return Ok(refuse(
            "no_such_address",
            "There's no help desk at that address.",
        ));
    };
    if !cfg.mail {
        return Ok(refuse("disabled", "This help desk doesn't take mail."));
    }
    if s.role(&m.space, &srv.bot.account)?.is_none() {
        return Ok(refuse(
            "no_furnace",
            "This help desk can't take mail right now.",
        ));
    }
    // Which ticket it answers, if any.
    let mut found: Found = None;
    if let Some(tok) = &m.token {
        match crate::mail::ticket_token(s, tok)? {
            Some((space, post, email)) if space == m.space && email == m.from => {
                found = by_post(s, &m.space, &post)?;
            }
            _ => {
                return Ok(refuse(
                    "bad_reply_address",
                    &format!(
                    "That reply address wasn't made for {}, or has expired. Write to {} instead.",
                    m.from,
                    public_address(s, &slug, &cfg).unwrap_or_default()
                ),
                ))
            }
        }
    }
    if found.is_none() && !m.dmarc_fail {
        for r in &m.refs {
            let post: Option<String> = s
                .conn()
                .query_row(
                    "SELECT post FROM srv_mail_messages WHERE message_id = ?1 AND space = ?2",
                    params![r, m.space],
                    |x| x.get(0),
                )
                .optional()?;
            if let Some(p) = post {
                if let Some(t) = by_post(s, &m.space, &p)?.filter(|t| t.1 == m.from) {
                    found = Some(t);
                    break;
                }
            }
        }
    }
    if found.is_none() && m.verified {
        if let Some(n) = subject_number(&m.subject) {
            found = s
                .conn()
                .query_row(
                    "SELECT id, email, status FROM srv_tickets WHERE space = ?1 AND number = ?2 AND email = ?3",
                    params![m.space, n, m.from],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
        }
    }
    let raw = if found.is_some() {
        crate::tuyeres::email::new_part(&m.text)
    } else {
        m.text.clone()
    };
    let mut body = crate::mail::body_text(&raw);
    if body.is_empty() {
        body = if m.files.is_empty() {
            "(no text)".into()
        } else {
            "(files attached)".into()
        };
    }
    let (action, id) = match found.filter(|t| t.2 != "closed") {
        Some((id, _, _)) => {
            customer_reply_to(srv, s, &id, &body)?;
            ("ticket_reply", id)
        }
        None => {
            if m.dmarc_fail {
                return Ok(refuse(
                    "dmarc",
                    "Your message failed the sender checks (DMARC) your mail provider publishes, so it wasn't taken.",
                ));
            }
            let mut subject: String = m.subject.trim().chars().take(200).collect();
            if subject.is_empty() {
                subject = "(no subject)".into();
            }
            let t = NewTicket {
                name: m.from_name.clone(),
                email: m.from.clone(),
                kind: String::new(),
                subject,
                body,
                stamp: String::new(),
                nonce: String::new(),
                website: String::new(),
            };
            let r = open_ticket(srv, s, &m.space, &t, "email")?;
            ("ticket", r["ticket"].as_str().unwrap_or("").to_string())
        }
    };
    let (number, post): (i64, String) = s.conn().query_row(
        "SELECT number, post FROM srv_tickets WHERE id = ?1",
        [&id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    for f in &m.files {
        bot_apply(
            srv,
            s,
            &m.space,
            Op::Attach {
                target: post.clone(),
                file: f.clone(),
                on: true,
            },
        )?;
    }
    if !m.message_id.is_empty() {
        crate::mail::remember(s, &m.message_id, &m.space, &post, None, "in", &m.from)?;
    }
    Ok(json!({
        "accepted": true, "action": action, "space": m.space, "post": post, "ticket": number,
        "attachments": m.files.len(), "skipped": m.skipped,
    }))
}

/// Whether project mail can send: a mail domain and the email channel.
fn ready(srv: &Server, s: &Store) -> Result<Option<crate::mail::Settings>> {
    let st = crate::mail::settings(s);
    if st.domain.is_empty() {
        return Ok(None);
    }
    Ok(crate::tuyeres::email_channel(srv, s)?.map(|_| st))
}

/// Queues mail to a customer from the desk. With a post, the reply address
/// works for that customer and ticket only. Answers the outbox id, or an
/// error when the desk can't send mail.
#[allow(clippy::too_many_arguments)]
pub fn send(
    srv: &Server,
    s: &Store,
    space: &str,
    slug: &str,
    post: Option<&str>,
    to: &str,
    from_name: &str,
    subject: &str,
    text: &str,
    in_reply_to: Option<String>,
    purpose: &str,
) -> Result<String> {
    let st = ready(srv, s)?.context("project mail isn't set up on this server")?;
    let reply_to = match post {
        Some(p) => reply_address(
            &st.domain,
            slug,
            &crate::mail::issue_ticket_token(s, space, p, to)?,
        ),
        None => address(&st.domain, slug),
    };
    let id = crate::mail::queue(
        s,
        &st,
        space,
        post,
        to,
        from_name,
        subject,
        text,
        &reply_to,
        in_reply_to,
        purpose,
    )?;
    crate::mail::wake();
    Ok(id)
}

/// A staff reply, out to the customer by mail. None when the desk doesn't
/// send mail.
pub fn mail_reply(
    srv: &Server,
    s: &Store,
    ticket: &str,
    slug: &str,
    cfg: &DeskConfig,
    who: &str,
    body: &str,
) -> Result<Option<String>> {
    if !cfg.mail || ready(srv, s)?.is_none() {
        return Ok(None);
    }
    let (space, number, post, email, subject, token): (
        String,
        i64,
        String,
        String,
        String,
        String,
    ) = s.conn().query_row(
        "SELECT space, number, post, email, subject, token FROM srv_tickets WHERE id = ?1",
        [ticket],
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
    )?;
    let link = super::sdk::follow_url(&srv.config.public_url, slug, "t", &token);
    let text = format!(
        "{body}\n\n— {who}, {}\n\nReply to this email to answer, or follow your ticket at {link}",
        cfg.name
    );
    let id = send(
        srv,
        s,
        &space,
        slug,
        Some(&post),
        &email,
        &format!("{who} at {}", cfg.name),
        &format!("Re: [#{number}] {subject}"),
        &text,
        crate::mail::in_reply_to(s, &post)?,
        "counter_reply",
    )?;
    Ok(Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_in_subjects() {
        assert_eq!(subject_number("Re: [#1042] Printer"), Some(1042));
        assert_eq!(subject_number("Re: Printer"), None);
        assert_eq!(subject_number("[#x] y"), None);
        assert_eq!(
            reply_address("mail.example.com", "help", "abc"),
            "help+desk+r_abc@mail.example.com"
        );
    }
}
