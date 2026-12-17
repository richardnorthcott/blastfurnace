// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Mail tab: a space's email threads (posts that mail came in on or
//! went out from), newest mail first, for its members.

use super::*;

/// One person on a thread.
fn person(
    s: &Store,
    space: &str,
    email: &str,
    kind_hint: Option<(&str, &str)>,
    show_members: Option<&str>,
    admin: bool,
) -> Result<Value> {
    if let Some(account) = linked_account(s, email)? {
        if s.role(space, &account)?.is_some() {
            let p = s.person(&account)?;
            // A member's linked address is theirs to show: to them and to space admins.
            let mine = show_members == Some(account.as_str());
            return Ok(
                json!({"kind": "member", "name": p.name, "handle": p.handle, "account": account,
                "email": (mine || admin).then(|| email.to_string())}),
            );
        }
    }
    let (kind, name) = match stakeholder_name(s, space, email)? {
        Some(n) => ("stakeholder".to_string(), n),
        None => match kind_hint {
            Some((k, n)) => (k.to_string(), n.to_string()),
            None => ("guest".to_string(), String::new()),
        },
    };
    let name = if name.is_empty() {
        email.to_string()
    } else {
        name
    };
    Ok(json!({"kind": kind, "name": name, "email": email}))
}

/// The space's email threads (members of the space).
pub(super) fn threads(
    s: &Store,
    actor: &str,
    space: &str,
    limit: i64,
    before: Option<i64>,
) -> Result<Value> {
    ensure!(
        s.role(space, actor)?.is_some(),
        "forbidden: not a member of that space"
    );
    let admin = is_space_admin(s, space, actor)?;
    let limit = limit.clamp(1, 200);
    let mut q = s.conn().prepare(
        "WITH t AS (SELECT post, max(at) AS last, count(*) AS n FROM srv_mail_messages
                    WHERE space = ?1 AND post != '' GROUP BY post)
         SELECT p.id, p.title, p.post_type, p.state, p.activity_at, p.activity_seq, t.last, t.n
         FROM t JOIN posts p ON p.id = t.post AND p.space = ?1 AND p.deleted = 0
         WHERE ?2 IS NULL OR t.last < ?2
         ORDER BY t.last DESC, p.id DESC LIMIT ?3",
    )?;
    let rows = q
        .query_map(params![space, before, limit], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = vec![];
    for (post, title, kind, state, activity_at, activity_seq, last, n) in &rows {
        // Who: people on the thread, senders of mail on it, and recipients.
        let mut who: Vec<(String, Option<(String, String)>)> = vec![];
        let mut q = s.conn().prepare(
            "SELECT email, kind, name FROM srv_mail_participants WHERE post = ?1 ORDER BY seq, email",
        )?;
        for x in q.query_map([post], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (e, k, nm) = x?;
            who.push((e, Some((k, nm))));
        }
        let mut q = s.conn().prepare(
            "SELECT sender, min(at) FROM srv_mail_messages WHERE post = ?1 AND sender IS NOT NULL AND sender != ''
             GROUP BY sender ORDER BY min(at)",
        )?;
        for e in q.query_map([post], |r| r.get::<_, String>(0))? {
            let e = e?;
            if !who.iter().any(|(x, _)| *x == e) {
                who.push((e, None));
            }
        }
        let mut participants = vec![];
        for (e, hint) in who.iter().take(50) {
            participants.push(person(
                s,
                space,
                e,
                hint.as_ref().map(|(k, n)| (k.as_str(), n.as_str())),
                Some(actor),
                admin,
            )?);
        }
        let seen: Option<i64> = s
            .conn()
            .query_row(
                "SELECT seen_seq FROM srv_readmarks WHERE account = ?1 AND post = ?2",
                params![actor, post],
                |r| r.get(0),
            )
            .optional()?;
        let held: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_mail_held WHERE post = ?1",
            [post],
            |r| r.get(0),
        )?;
        out.push(json!({
            "post": post, "title": title, "type": kind, "state": state,
            "last_message_at": last, "activity_at": activity_at, "messages": n,
            "participants": participants,
            // Read state syncs only for devices that send it: null when unknown.
            "unread": seen.map(|seq| *activity_seq > seq),
            "held": held,
        }));
    }
    let held: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_mail_held WHERE space = ?1",
        [space],
        |r| r.get(0),
    )?;
    let next = (rows.len() as i64 == limit)
        .then(|| rows.last().map(|r| r.6))
        .flatten();
    Ok(json!({"space": space, "threads": out, "held": held, "next_before": next}))
}

pub(super) fn routes() -> Router<Shared> {
    Router::new().route("/v1/mail/spaces/{space}/threads", get(get_threads))
}

#[derive(Deserialize)]
struct ThreadsQ {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    before: Option<i64>,
}

async fn get_threads(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Query(q): Query<ThreadsQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| threads(s, &a.account, &space, q.limit.unwrap_or(50), q.before))
        })
        .await?,
    ))
}
