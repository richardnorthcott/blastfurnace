// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Invites (feature `invites` 2): mailed to people (`invites_send`) or as
//! a link to hand round (`invite_link`), with the spaces they lead to. The
//! one-time code of `invites` 1 (`invite`) is the same thing without
//! either, in the same table.
//!
//! Who may invite is what already held: a server admin brings new people
//! onto the server; someone with `invite.create` in a community brings
//! them into that community (with a lightweight account, as its join links
//! do). Each space is checked as if the sender added the person there, and
//! checked again when the invite is used, so an invite is worth nothing
//! once its sender may no longer add people. @furnace, an admin of the
//! space, signs the membership.
//!
//! A sender learns only what became of their own mail and links. Nothing
//! says that an address already has an account.

use super::*;
use crate::mail::{clean_email, esc, label_mac, mail_key, page};
use crate::tuyeres::same;
use axum::extract::{Path, Query};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use blastfurnace_proto::{new_id, Op, Role};
use std::collections::BTreeSet;

/// People in one `invites_send`.
const PER_CALL: usize = 300;
/// Mails one sender may have sent in a day, and the whole server.
const PER_SENDER: i64 = 500;
const PER_SERVER: i64 = 2000;
/// Invitation mails one address gets in a week, whoever sends them.
const PER_ADDRESS: i64 = 3;
const DAY: i64 = 86_400_000;
const MAX_NOTE: usize = 500;

/// Columns added to `srv_invites` with `invites` 2.
pub const COLUMNS: &[(&str, &str, &str)] = &[
    ("srv_invites", "id", "TEXT"),
    ("srv_invites", "email", "TEXT"),
    ("srv_invites", "name", "TEXT"),
    ("srv_invites", "spaces", "TEXT NOT NULL DEFAULT '[]'"),
    ("srv_invites", "role", "TEXT NOT NULL DEFAULT 'member'"),
    ("srv_invites", "max_uses", "INTEGER NOT NULL DEFAULT 1"),
    ("srv_invites", "uses", "INTEGER NOT NULL DEFAULT 0"),
    ("srv_invites", "revoked_at", "INTEGER"),
    ("srv_invites", "mail", "TEXT"),
    ("srv_invites", "mailed_at", "INTEGER"),
    // The areas a new account is limited to (feature `access.areas`).
    ("srv_invites", "areas", "TEXT"),
];

const FIELDS: &str = "hash, id, created_by, email, name, spaces, role, max_uses, uses, used_by, created_at, expires_at, revoked_at, mail, areas";
/// Not used up, revoked or over.
const LIVE: &str = "revoked_at IS NULL AND uses < max_uses AND (max_uses > 1 OR used_by IS NULL)";

#[derive(Debug, Clone)]
pub struct Invite {
    hash: String,
    id: Option<String>,
    by: String,
    email: Option<String>,
    name: Option<String>,
    spaces: Vec<String>,
    role: String,
    max_uses: i64,
    uses: i64,
    used: bool,
    created_at: i64,
    expires_at: i64,
    revoked: bool,
    mail: Option<String>,
    areas: Option<Vec<String>>,
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Invite> {
    Ok(Invite {
        hash: r.get(0)?,
        id: r.get(1)?,
        by: r.get(2)?,
        email: r.get(3)?,
        name: r.get(4)?,
        spaces: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        role: r.get(6)?,
        max_uses: r.get(7)?,
        uses: r.get(8)?,
        used: r.get::<_, Option<String>>(9)?.is_some(),
        created_at: r.get(10)?,
        expires_at: r.get(11)?,
        revoked: r.get::<_, Option<i64>>(12)?.is_some(),
        mail: r.get(13)?,
        // One that can't be read opens nothing rather than everything.
        areas: r
            .get::<_, Option<String>>(14)?
            .map(|a| serde_json::from_str(&a).unwrap_or_default()),
    })
}

// MARK: who may invite

fn live_admin(s: &Store, account: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT admin = 1 AND disabled = 0 FROM srv_accounts WHERE id = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

fn switched_off(s: &Store, account: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT disabled FROM srv_accounts WHERE id = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(true))
}

/// Whether `by` may bring new people onto the server for these spaces: a
/// server admin, or someone who may make join links in every one of them
/// (communities).
fn may_bring(s: &Store, by: &str, spaces: &[String]) -> Result<bool> {
    if by == "cli" || live_admin(s, by)? {
        return Ok(true);
    }
    if spaces.is_empty() || switched_off(s, by)? {
        return Ok(false);
    }
    for sp in spaces {
        if !(crate::community::is_community(s, sp)?
            && crate::community::can(s, sp, by, "invite.create")?)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether `by` may add people to `space`.
fn may_add(s: &Store, by: &str, space: &str) -> Result<bool> {
    if switched_off(s, by)? {
        return Ok(false);
    }
    if crate::community::is_community(s, space)? {
        return crate::community::can(s, space, by, "invite.create");
    }
    crate::perms::can(s, by, space, "manage.members")
}

fn space_kind(s: &Store, space: &str) -> Result<(String, String)> {
    s.conn()
        .query_row(
            "SELECT name, kind FROM spaces WHERE id = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found: no such space")
}

/// Whether @furnace can sign people into the space.
fn furnace_adds(srv: &crate::Server, s: &Store, space: &str) -> Result<bool> {
    Ok(matches!(
        s.role(space, &srv.bot.account)?.as_deref(),
        Some("admin" | "owner")
    ))
}

/// Checks a new invite: the sender's rights and each space.
fn check(
    srv: &crate::Server,
    s: &Store,
    by: &str,
    spaces: &[String],
    role: &str,
    link: bool,
    areas: Option<&[String]>,
) -> Result<()> {
    ensure!(
        matches!(role, "guest" | "member"),
        "invalid: role is guest or member; give people more once they have joined"
    );
    ensure!(spaces.len() <= 20, "invalid: at most 20 spaces");
    ensure!(
        areas.is_none() || by == "cli" || live_admin(s, by)?,
        "forbidden: only server admins choose what a new member can use"
    );
    for sp in spaces {
        // A space the sender isn't in isn't said to exist.
        ensure!(s.role(sp, by)?.is_some(), "not found: no such space");
        let (name, kind) = space_kind(s, sp)?;
        ensure!(
            kind != "dm",
            "invalid: nobody is invited to a direct message"
        );
        ensure!(
            may_add(s, by, sp)?,
            "forbidden: only space admins can invite people to {name}"
        );
        if let Some(a) = areas {
            ensure!(
                crate::areas::opens(s, a, sp)?,
                "invalid: {name} isn't in the areas you chose for them"
            );
        }
        ensure!(
            !s.space_e2ee(sp)?.unwrap_or(false),
            "invalid: {name} is end-to-end encrypted, so only a member's device can add people; invite them to the server, then add them"
        );
        if crate::community::is_community(s, sp)? {
            ensure!(
                !link || crate::community::joins_freely(s, sp)?,
                "invalid: {name} checks who joins; make a join link there instead (community_link_create)"
            );
        }
        ensure!(
            furnace_adds(srv, s, sp)? || (kind == "open" && role == "member"),
            "invalid: add @furnace to {name} as an admin first; it signs people in when they accept"
        );
    }
    ensure!(
        may_bring(s, by, spaces)?,
        "forbidden: only server admins can invite people to this server"
    );
    Ok(())
}

// MARK: using one

/// The live invite a code opens, if its sender may still invite.
pub fn by_code(s: &Store, code: &str) -> Result<Option<Invite>> {
    let i = s
        .conn()
        .query_row(
            &format!(
                "SELECT {FIELDS} FROM srv_invites WHERE hash = ?1 AND {LIVE} AND expires_at > ?2"
            ),
            params![sha(code.trim()), now_ms()],
            row,
        )
        .optional()?;
    Ok(match i {
        Some(i) if may_bring(s, &i.by, &i.spaces)? => Some(i),
        _ => None,
    })
}

/// The live invites mailed to an address. Only for its proven holder.
pub fn open_for(s: &Store, email: &str) -> Result<Vec<Invite>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {FIELDS} FROM srv_invites WHERE email = ?1 AND {LIVE} AND expires_at > ?2 ORDER BY created_at"
    ))?;
    let all = q
        .query_map(params![email, now_ms()], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = vec![];
    for i in all {
        if may_bring(s, &i.by, &i.spaces)? {
            out.push(i);
        }
    }
    Ok(out)
}

impl Invite {
    pub fn same(&self, o: &Invite) -> bool {
        self.hash == o.hash
    }

    /// As its sender and the proven holder of its address see it, with
    /// `secret`; whoever merely has the link isn't told a secret space's
    /// name, as the mail doesn't say it either.
    pub fn shown(&self, s: &Store, secret: bool) -> Result<Value> {
        let mut spaces = vec![];
        for sp in &self.spaces {
            if let Ok((name, kind)) = space_kind(s, sp) {
                let name = (secret || kind != "secret").then_some(name);
                spaces.push(json!({"id": sp, "name": name}));
            }
        }
        let from = match s.account(&self.by)? {
            Some(a) => json!({"handle": a.handle, "name": a.name}),
            None => Value::Null,
        };
        Ok(
            json!({"id": self.id, "spaces": spaces, "from": from, "role": self.role,
            "areas": self.areas, "expires_at": self.expires_at}),
        )
    }
}

/// Uses an invite for an account. Fails if it was used up meanwhile, or
/// by this account before.
pub fn take(s: &Store, i: &Invite, account: &str) -> Result<()> {
    let n = s.conn().execute(
        &format!(
            "UPDATE srv_invites SET uses = uses + 1, used_by = ?2 WHERE hash = ?1 AND {LIVE} AND expires_at > ?3"
        ),
        params![i.hash, account, now_ms()],
    )?;
    ensure!(n == 1, "forbidden: that invite is not valid");
    if let Some(id) = &i.id {
        let n = s.conn().execute(
            "INSERT OR IGNORE INTO srv_invite_uses(invite, account, at) VALUES (?1, ?2, ?3)",
            params![id, account, now_ms()],
        )?;
        ensure!(n == 1, "invalid: you used that invite already");
    }
    Ok(())
}

/// After an account was made with invites: if none is from a server admin
/// it is a lightweight account, as a community's join link makes.
pub fn note_registered(s: &Store, list: &[Invite], account: &str) -> Result<()> {
    for i in list {
        if i.by == "cli" || live_admin(s, &i.by)? {
            return Ok(());
        }
    }
    match list.iter().find_map(|i| i.spaces.first()) {
        Some(sp) => crate::community::note_lightweight(s, account, sp),
        None => Ok(()),
    }
}

/// Limits whoever joins with a one-time code to these areas.
pub fn set_areas(s: &Store, code: &str, areas: &[String]) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_invites SET areas = ?2 WHERE hash = ?1",
        params![sha(code), json!(areas).to_string()],
    )?;
    Ok(())
}

/// Limits a new account to the areas its invites say (feature
/// `access.areas`); whether it was. Of several invites, one without areas
/// doesn't lift another's.
pub fn limit_registered(s: &Store, list: &[Invite], account: &str) -> Result<bool> {
    let mut areas = vec![];
    let mut by = None;
    for i in list {
        if let Some(a) = &i.areas {
            areas.extend(a.iter().cloned());
            by = by.or(Some(i.by.as_str()));
        }
    }
    let Some(by) = by else { return Ok(false) };
    crate::areas::limit_new(s, account, &crate::areas::clean(&areas)?, by)?;
    Ok(true)
}

/// Adds the account to the invites' spaces, where the sender may still add
/// people. `joined`: @furnace added them. `join`: an open space their own
/// device joins.
pub fn enter(srv: &crate::Server, s: &mut Store, account: &str, list: &[Invite]) -> Result<Value> {
    let (mut joined, mut join) = (BTreeSet::new(), BTreeSet::new());
    for i in list {
        for sp in &i.spaces {
            if s.role(sp, account)?.is_some()
                || s.is_banned(sp, account)?
                || !may_add(s, &i.by, sp)?
            {
                continue;
            }
            let Ok((_, kind)) = space_kind(s, sp) else {
                continue;
            };
            if furnace_adds(srv, s, sp)? {
                let role: Role = serde_json::from_value(json!(i.role))?;
                let op = Op::MemberSet {
                    account: account.into(),
                    role,
                };
                match crate::desk::bot_apply(srv, s, sp, op) {
                    Ok(()) => {
                        joined.insert(sp.clone());
                    }
                    Err(e) => crate::report!("invite: joining {sp}: {e:#}"),
                }
            } else if kind == "open" && i.role == "member" {
                join.insert(sp.clone());
            }
        }
    }
    Ok(json!({"joined": joined, "join": join}))
}

// MARK: making them

struct New<'a> {
    by: &'a str,
    email: Option<&'a str>,
    name: &'a str,
    spaces: &'a [String],
    role: &'a str,
    days: i64,
    uses: i64,
    areas: Option<&'a [String]>,
}

/// Makes an invite; answers its id, its code and when it ends.
fn create(s: &Store, n: &New) -> Result<(String, String, i64)> {
    let code = db::create_invite(s, n.by, n.days)?;
    let id = new_id("iv");
    s.conn().execute(
        "UPDATE srv_invites SET id = ?2, email = ?3, name = ?4, spaces = ?5, role = ?6, max_uses = ?7, areas = ?8 WHERE hash = ?1",
        params![sha(&code), id, n.email, n.name, json!(n.spaces).to_string(), n.role, n.uses, n.areas.map(|a| json!(a).to_string())],
    )?;
    let until = s.conn().query_row(
        "SELECT expires_at FROM srv_invites WHERE id = ?1",
        [&id],
        |r| r.get(0),
    )?;
    Ok((id, code, until))
}

fn urlenc(t: &str) -> String {
    t.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The web page that opens the app, and the app's own link.
pub(crate) fn links(base: &str, code: &str) -> (String, String) {
    (
        format!("{base}/join/{code}"),
        format!(
            "blastfurnace://join?server={}&invite={}",
            urlenc(base),
            urlenc(code)
        ),
    )
}

/// What someone needs before a link to `base` opens for them.
fn needs(base: &str) -> Option<&'static str> {
    (crate::reach::scope(base) == "tailscale").then_some("tailscale")
}

const TAILSCALE_FIRST: &str =
    "This server is on a private Tailscale network. Before you open the link, \
     install Tailscale (https://tailscale.com/download) and connect to the network \
     you were added to. If you weren't added to one yet, ask whoever invited you.";

/// One line, without control characters (a name going into a mail).
fn line(t: &str, n: usize) -> String {
    t.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(n)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Why mail to an address is held back: `bounced`, `complained` or
/// `stopped` (its holder asked for no more invitations).
pub fn suppressed(s: &Store, email: &str) -> Result<Option<String>> {
    let own: Option<String> = s
        .conn()
        .query_row(
            "SELECT reason FROM srv_mail_suppressed WHERE email = ?1",
            [email],
            |r| r.get(0),
        )
        .optional()?;
    if own.is_some() {
        return Ok(own);
    }
    // What the relay said about the address as a space's stakeholder.
    Ok(s.conn()
        .query_row(
            "SELECT CASE WHEN bouncing_at IS NOT NULL THEN 'bounced' ELSE 'complained' END
             FROM srv_mail_stakeholders WHERE email = ?1 AND (bouncing_at IS NOT NULL OR unsubscribed_via = 'complaint') LIMIT 1",
            [email],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn suppress(s: &Store, email: &str, reason: &str) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_mail_suppressed(email, reason, at) VALUES (?1, ?2, ?3)
         ON CONFLICT(email) DO UPDATE SET reason = excluded.reason, at = excluded.at
         WHERE srv_mail_suppressed.reason = 'bounced'",
        params![email, reason, now_ms()],
    )?;
    Ok(())
}

/// Mail arrived after all: forget a bounce (never a wish for no more).
pub fn delivered(s: &Store, email: &str) -> Result<()> {
    s.conn().execute(
        "DELETE FROM srv_mail_suppressed WHERE email = ?1 AND reason = 'bounced'",
        [email],
    )?;
    Ok(())
}

// MARK: the stop link

const STOP_MAC: usize = 20;

/// The address that stops invitations to whoever mail `id` went to.
pub fn stop_url(srv_url: &str, s: &Store, id: &str, email: &str) -> Result<String> {
    let mac = label_mac(&mail_key(s)?, "blastfurnace-invite-stop-v1", id, email);
    Ok(format!(
        "{}/v1/invites/stop/{}{}",
        srv_url.trim_end_matches('/'),
        id.trim_start_matches("mo_"),
        &mac[..STOP_MAC]
    ))
}

/// One-click `List-Unsubscribe` for an invitation.
pub fn stop_headers(
    srv_url: &str,
    s: &Store,
    id: &str,
    email: &str,
) -> Result<Vec<(String, String)>> {
    Ok(vec![
        (
            "List-Unsubscribe".into(),
            format!("<{}>", stop_url(srv_url, s, id, email)?),
        ),
        (
            "List-Unsubscribe-Post".into(),
            "List-Unsubscribe=One-Click".into(),
        ),
    ])
}

/// The address a stop token is for, if its signature is good.
fn stop_address(s: &Store, tok: &str) -> Result<Option<String>> {
    if !tok.is_ascii() || tok.len() <= STOP_MAC {
        return Ok(None);
    }
    let (id, mac) = tok.split_at(tok.len() - STOP_MAC);
    let id = format!("mo_{id}");
    let email: Option<String> = s
        .conn()
        .query_row(
            "SELECT to_addr FROM srv_mail_outbox WHERE id = ?1 AND purpose = 'invite'",
            [&id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(email) = email else { return Ok(None) };
    let want = label_mac(&mail_key(s)?, "blastfurnace-invite-stop-v1", &id, &email);
    Ok(same(&want.as_bytes()[..STOP_MAC], mac.as_bytes()).then_some(email))
}

/// The page of an invitation's stop link. Opening it changes nothing.
async fn r_stop_page(State(srv): State<Shared>, Path(tok): Path<String>) -> Response {
    let ok = blocking(move || srv.with_store(|s| stop_address(s, &tok))).await;
    match ok {
        Ok(Some(e)) => page(
            "Stop invitations",
            &format!(
                "<p>No one on this server will be able to mail an invitation to {} again.</p><form method=post><button>Stop invitations</button></form>",
                esc(&e)
            ),
        ),
        _ => page("Link not valid", "<p>That link isn't valid.</p>"),
    }
}

/// Stops invitations to the address a mail went to (one click, RFC 8058).
async fn r_stop(State(srv): State<Shared>, Path(tok): Path<String>) -> Response {
    let r = blocking(move || {
        srv.with_store(|s| {
            let e = stop_address(s, &tok)?.context("not found: that link isn't valid")?;
            suppress(s, &e, "stopped")?;
            db::audit(s, "-", "invites_stopped", "")
        })
    })
    .await;
    match r {
        Ok(()) => page(
            "Done",
            "<p>You won't get more invitations from this server.</p>",
        ),
        Err(e) => e.into_response(),
    }
}

// MARK: sending

#[derive(Debug, Deserialize)]
pub struct PersonB {
    email: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
pub struct SendB {
    people: Vec<PersonB>,
    #[serde(default)]
    spaces: Vec<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    days: Option<i64>,
    /// The address the links lead to: `auto`, `public` or `tailscale`.
    #[serde(default)]
    via: Option<String>,
    /// The areas new accounts are limited to (server admins).
    #[serde(default)]
    areas: Option<Vec<String>>,
}

fn unique(v: &[String]) -> Vec<String> {
    v.iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The mail. Plain text; the note is quoted line by line, so it can't
/// pass for the server's own words.
#[allow(clippy::too_many_arguments)]
fn letter(
    s: &Store,
    server: &str,
    who: &str,
    spaces: &[String],
    note: &str,
    link: &str,
    stop: &str,
    days: i64,
    needs: Option<&str>,
) -> Result<String> {
    let mut names = vec![];
    for sp in spaces {
        let (name, kind) = space_kind(s, sp)?;
        // A secret space's name isn't put in a mail.
        if kind != "secret" {
            names.push(line(&name, 80));
        }
    }
    let mut t = format!("{who} invited you to join {server}.\n");
    if !names.is_empty() {
        t.push_str(&format!("You'll be added to: {}.\n", names.join(", ")));
    }
    if !note.is_empty() {
        t.push_str(&format!("\nTheir note:\n{note}\n"));
    }
    if needs == Some("tailscale") {
        t.push_str(&format!("\n{TAILSCALE_FIRST}\n"));
    }
    t.push_str(&format!(
        "\nOpen this link to join. It works once, for {days} days:\n\n{link}\n\n\
         If you don't know who this is, ignore this mail: nothing happens unless you open the link.\n\
         To stop invitations from this server: {stop}\n"
    ));
    Ok(t)
}

/// `invites_send`: an invite for each person, mailed where it can be.
pub fn send(srv: &crate::Server, s: &Store, by: &str, b: &SendB) -> Result<Value> {
    ensure!(!b.people.is_empty(), "invalid: people is required");
    ensure!(
        b.people.len() <= PER_CALL,
        "invalid: invite at most {PER_CALL} people at a time"
    );
    let spaces = unique(&b.spaces);
    let base = crate::reach::base(srv, b.via.as_deref())?;
    let role = b.role.as_deref().unwrap_or("member");
    let areas = b.areas.as_deref().map(crate::areas::clean).transpose()?;
    check(srv, s, by, &spaces, role, false, areas.as_deref())?;
    let days = b.days.unwrap_or(14);
    ensure!((1..=30).contains(&days), "invalid: days is 1 to 30");
    let note = b.note.as_deref().unwrap_or("").trim();
    ensure!(
        note.chars().count() <= MAX_NOTE,
        "invalid: a note is at most {MAX_NOTE} characters"
    );
    let note = crate::guard::outbound(s, note)
        .lines()
        .map(|l| format!("> {}", line(l, MAX_NOTE)))
        .collect::<Vec<_>>()
        .join("\n");
    let now = now_ms();
    let mailed = |who: &str| -> Result<i64> {
        Ok(s.conn().query_row(
            "SELECT count(*) FROM srv_invites WHERE mailed_at > ?1 AND (?2 = '' OR created_by = ?2)",
            params![now - DAY, who],
            |r| r.get(0),
        )?)
    };
    let n = b.people.len() as i64;
    ensure!(
        mailed(by)? + n <= PER_SENDER && mailed("")? + n <= PER_SERVER,
        "slow down: too many invitations today; send the rest tomorrow, or hand round a link (invite_link)"
    );
    let can_mail = super::email::ready(s)?;
    let me = s.account(by)?.context("no such account")?;
    let server = line(&srv.config.name, 80);
    let who = format!("{} (@{})", line(&me.name, 80), me.handle);
    let tx = s.conn().unchecked_transaction()?;
    let mut out = vec![];
    let mut seen = BTreeSet::new();
    let mut queued = 0;
    for p in &b.people {
        let Ok(email) = clean_email(&p.email) else {
            out.push(json!({"email": line(&p.email, 200), "state": "invalid", "link": null}));
            continue;
        };
        if !seen.insert(email.clone()) {
            continue;
        }
        // A new invite replaces the sender's earlier one.
        let old: Vec<String> = s
            .conn()
            .prepare(&format!(
                "SELECT id FROM srv_invites WHERE email = ?1 AND created_by = ?2 AND {LIVE}"
            ))?
            .query_map([&email, by], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in old {
            withdraw(s, &id)?;
        }
        let recent: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_invites WHERE email = ?1 AND mailed_at > ?2",
            params![email, now - 7 * DAY],
            |r| r.get(0),
        )?;
        let (id, code, until) = create(
            s,
            &New {
                by,
                email: Some(&email),
                name: &line(&p.name, 80),
                spaces: &spaces,
                role,
                days,
                uses: 1,
                areas: areas.as_deref(),
            },
        )?;
        let (link, app_link) = links(&base, &code);
        let state = if !can_mail {
            "link"
        } else if suppressed(s, &email)?.is_some() {
            "suppressed"
        } else if recent >= PER_ADDRESS {
            "limited"
        } else {
            let mid = new_id("mo");
            let stop = stop_url(&base, s, &mid, &email)?;
            let text = letter(
                s,
                &server,
                &who,
                &spaces,
                &note,
                &link,
                &stop,
                days,
                needs(&base),
            )?;
            crate::mail::queue_server(
                srv,
                s,
                &mid,
                &email,
                &format!("{} via {server}", line(&me.name, 80)),
                &format!("{} invited you to {server}", line(&me.name, 80)),
                &text,
                "invite",
            )?;
            s.conn().execute(
                "UPDATE srv_invites SET mail = ?2, mailed_at = ?3 WHERE id = ?1",
                params![id, mid, now],
            )?;
            queued += 1;
            "queued"
        };
        out.push(
            json!({"email": email, "state": state, "link": link, "app_link": app_link,
            "invite": id, "expires_at": until}),
        );
    }
    db::audit(
        s,
        by,
        "invites_sent",
        &format!(
            "{} people, {queued} mailed, spaces {}",
            out.len(),
            spaces.join(",")
        ),
    )?;
    tx.commit()?;
    Ok(json!({"people": out, "queued": queued, "mail": can_mail, "needs": needs(&base)}))
}

/// Ends an invite, and its mail if that hasn't gone yet.
fn withdraw(s: &Store, id: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_invites SET revoked_at = coalesce(revoked_at, ?2) WHERE id = ?1",
        params![id, now_ms()],
    )?;
    s.conn().execute(
        "UPDATE srv_mail_outbox SET status = 'failed', reason = 'revoked', text = '', updated_at = ?2
         WHERE status = 'queued' AND id = (SELECT mail FROM srv_invites WHERE id = ?1)",
        params![id, now_ms()],
    )?;
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
pub struct LinkB {
    #[serde(default)]
    spaces: Vec<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    days: Option<i64>,
    #[serde(default)]
    uses: Option<i64>,
    /// The address the link leads to: `auto`, `public` or `tailscale`.
    #[serde(default)]
    via: Option<String>,
    /// The areas new accounts are limited to (server admins).
    #[serde(default)]
    areas: Option<Vec<String>>,
}

/// `invite_link`: a link for anyone it is given to.
fn make_link(srv: &crate::Server, s: &Store, by: &str, b: &LinkB) -> Result<Value> {
    let spaces = unique(&b.spaces);
    let base = crate::reach::base(srv, b.via.as_deref())?;
    let role = b.role.as_deref().unwrap_or("member");
    let (days, uses) = (b.days.unwrap_or(7), b.uses.unwrap_or(1));
    ensure!((1..=30).contains(&days), "invalid: days is 1 to 30");
    ensure!((1..=1000).contains(&uses), "invalid: uses is 1 to 1000");
    let areas = b.areas.as_deref().map(crate::areas::clean).transpose()?;
    check(srv, s, by, &spaces, role, true, areas.as_deref())?;
    let live: i64 = s.conn().query_row(
        &format!("SELECT count(*) FROM srv_invites WHERE created_by = ?1 AND email IS NULL AND id IS NOT NULL AND {LIVE} AND expires_at > ?2"),
        params![by, now_ms()],
        |r| r.get(0),
    )?;
    ensure!(
        live < 100,
        "slow down: you have 100 live invite links; revoke some first"
    );
    let (id, code, until) = create(
        s,
        &New {
            by,
            email: None,
            name: "",
            spaces: &spaces,
            role,
            days,
            uses,
            areas: areas.as_deref(),
        },
    )?;
    db::audit(
        s,
        by,
        "invite_created",
        &format!("{id} uses {uses} days {days} spaces {}", spaces.join(",")),
    )?;
    let (link, app_link) = links(&base, &code);
    Ok(
        json!({"invite": id, "link": link, "app_link": app_link, "spaces": spaces,
        "role": role, "areas": areas, "uses": uses, "expires_at": until, "needs": needs(&base)}),
    )
}

/// `invites`: yours; with `all`, everyone's (server admins).
fn list(s: &Store, me: &str, all: bool) -> Result<Value> {
    let admin = db::is_admin(s, me)?;
    ensure!(
        !all || admin,
        "forbidden: server admins see everyone's invites"
    );
    let mut q = s.conn().prepare(&format!(
        "SELECT {FIELDS} FROM srv_invites WHERE id IS NOT NULL AND (?1 = '' OR created_by = ?1) ORDER BY created_at DESC LIMIT 2000"
    ))?;
    let rows = q
        .query_map([if all { "" } else { me }], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let now = now_ms();
    let mut out = vec![];
    for i in rows {
        let mail: Option<(String, Option<String>)> = match &i.mail {
            Some(m) => s
                .conn()
                .query_row(
                    "SELECT status, delivery FROM srv_mail_outbox WHERE id = ?1",
                    [m],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?,
            None => None,
        };
        let state = if i.uses >= i.max_uses || (i.max_uses == 1 && i.used) {
            "accepted"
        } else if i.revoked {
            "revoked"
        } else if i.expires_at <= now {
            "expired"
        } else {
            match &mail {
                Some((_, Some(d))) if d == "bounced" || d == "complained" => "bounced",
                Some((st, _)) if st == "failed" => "failed",
                Some((st, _)) if st == "queued" => "queued",
                Some(_) => "sent",
                None => "open",
            }
        };
        let mut v = i.shown(s, true)?;
        v["email"] = json!(i.email);
        v["name"] = json!(i.name);
        v["state"] = json!(state);
        v["uses"] = json!(i.uses);
        v["max_uses"] = json!(i.max_uses);
        v["created_at"] = json!(i.created_at);
        out.push(v);
    }
    Ok(json!({ "invites": out }))
}

fn revoke(s: &Store, me: &str, id: &str) -> Result<()> {
    let by: String = s
        .conn()
        .query_row(
            "SELECT created_by FROM srv_invites WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .filter(|by: &String| by == me || db::is_admin(s, me).unwrap_or(false))
        .context("not found: no such invite")?;
    withdraw(s, id)?;
    db::audit(s, me, "invite_revoked", &format!("{id} by {by}"))
}

/// Why an invite link no longer works, in plain words, if it was one:
/// used, withdrawn or expired. Only for whoever holds the code.
pub fn dead_reason(s: &Store, code: &str) -> Result<Option<&'static str>> {
    let i = s
        .conn()
        .query_row(
            &format!("SELECT {FIELDS} FROM srv_invites WHERE hash = ?1"),
            [sha(code.trim())],
            row,
        )
        .optional()?;
    let Some(i) = i else { return Ok(None) };
    let used = i.uses >= i.max_uses || (i.max_uses == 1 && i.used);
    Ok(Some(if i.revoked || !may_bring(s, &i.by, &i.spaces)? {
        "This invite was withdrawn."
    } else if used {
        "This invite has already been used."
    } else if i.expires_at <= now_ms() {
        "This invite has expired."
    } else {
        return Ok(None);
    }))
}

/// What an invite link leads to, for whoever holds it.
pub fn info(srv: &crate::Server, s: &Store, base: &str, code: &str) -> Result<Option<Value>> {
    let Some(i) = by_code(s, code)? else {
        return Ok(None);
    };
    let mut v = i.shown(s, false)?;
    if let Some(o) = v.as_object_mut() {
        o.remove("id");
    }
    v["kind"] = json!("invite");
    v["name"] = json!(srv.config.name);
    v["server"] = json!(base);
    v["app_link"] = json!(links(base, code).1);
    v["get_app"] = crate::admin::newcomer_app(s);
    Ok(Some(v))
}

/// What the link for a new server's first admin leads to: a setup token in
/// place of an invite's code.
pub fn setup_info(srv: &crate::Server, s: &Store, base: &str, code: &str) -> Result<Option<Value>> {
    if !code.starts_with(crate::setup::TOKEN_PREFIX) {
        return Ok(None);
    }
    ensure!(
        crate::setup::needed(s)? && crate::setup::valid_at(s, code, now_ms())?,
        "not found: this link was used or has expired"
    );
    Ok(Some(json!({
        "kind": "setup", "name": srv.config.name, "server": base,
        "registration": "setup", "spaces": [],
        "app_link": links(base, code).1,
        "get_app": crate::admin::newcomer_app(s),
    })))
}

/// The join page's words for a first admin's link.
pub fn setup_page_body(v: &Value) -> String {
    format!(
        "<h1>Set up {}</h1><p>This link makes you the first admin of this team. It works once: open it, make your account, then invite the others.</p>{}",
        esc(v["name"].as_str().unwrap_or("")),
        ways_in(v, "blastfurnace join <this page's address>"),
    )
}

/// The join page's words for an invite link.
pub fn page_body(v: &Value) -> String {
    let names: Vec<String> = v["spaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["name"].as_str().map(esc))
        .collect();
    let from = match v["from"]["name"].as_str() {
        Some(n) => format!("{} invited you. ", esc(n)),
        None => String::new(),
    };
    let spaces = if names.is_empty() {
        String::new()
    } else {
        format!("You'll be added to {}.", names.join(", "))
    };
    format!(
        "<h1>Join {}</h1><p>{from}{spaces}</p>{}",
        esc(v["name"].as_str().unwrap_or("")),
        ways_in(v, "blastfurnace join <this page's address>"),
    )
}

/// How to take up a link: open it in an app that's installed; get the app
/// an admin suggests for newcomers; or the command line.
pub fn ways_in(v: &Value, command: &str) -> String {
    let get = match (v["get_app"]["name"].as_str(), v["get_app"]["url"].as_str()) {
        (Some(n), Some(u)) if u.starts_with("https://") => format!(
            "<p>New here? <a class=button href=\"{}\">Get {}</a>, then open this link again. It makes your account with it.</p>",
            esc(u),
            esc(n)
        ),
        _ => String::new(),
    };
    format!(
        "{get}<p><a class=button href=\"{}\">Open in your app</a></p>\
         <p>Or, with the command line client: <code>{}</code></p>",
        esc(v["app_link"].as_str().unwrap_or("")),
        esc(command),
    )
}

// MARK: HTTP

/// Invites people by mail; answers each one's state and link.
async fn r_send(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<SendB>) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    let s2 = srv.clone();
    let v = blocking(move || s2.with_store(|s| send(&s2, s, &a.account, &b))).await?;
    crate::mail::wake();
    Ok(Json(v))
}

/// Makes an invite link to hand round.
async fn r_link(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<LinkB>) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| make_link(&srv, s, &a.account, &b))).await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
struct ListQ {
    /// Everyone's, for server admins.
    #[serde(default)]
    all: bool,
}

/// Your invites and what became of them.
async fn r_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account, q.all))).await?,
    ))
}

/// Revokes an invite of yours (server admins: anyone's).
async fn r_revoke(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    blocking(move || srv.with_store(|s| revoke(s, &a.account, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct AcceptB {
    /// From an invite link.
    #[serde(default)]
    code: Option<String>,
    /// Or the id of one mailed to the address linked to your account.
    #[serde(default)]
    invite: Option<String>,
}

/// The invite a signed-in person names: by its code, or by its id when it
/// was mailed to their own linked address.
fn named(s: &Store, me: &str, b: &AcceptB) -> Result<Option<Invite>> {
    if let Some(c) = &b.code {
        return by_code(s, c);
    }
    let email: Option<String> = s
        .conn()
        .query_row(
            "SELECT email FROM srv_account_emails WHERE account = ?1",
            [me],
            |r| r.get(0),
        )
        .optional()?;
    let Some(email) = email else { return Ok(None) };
    Ok(open_for(s, &email)?
        .into_iter()
        .find(|i| i.id.is_some() && i.id == b.invite))
}

/// Uses an invite with the account you're signed in to: joins its spaces.
async fn r_accept(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AcceptB>) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    limit(&srv, "invite-accept", &a.account, 30, 10)?;
    let s2 = srv.clone();
    let v = blocking(move || {
        s2.with_store(|s| {
            let i = named(s, &a.account, &b)?.context("forbidden: that invite is not valid")?;
            let mut new = false;
            for sp in &i.spaces {
                new |= s.role(sp, &a.account)?.is_none();
            }
            ensure!(new, "invalid: you have an account here already, and nothing in that invite is new to you");
            let tx = s.conn().unchecked_transaction()?;
            take(s, &i, &a.account)?;
            db::audit(s, &a.account, "invite_accepted", i.id.as_deref().unwrap_or(""))?;
            tx.commit()?;
            enter(&s2, s, &a.account, &[i])
        })
    })
    .await?;
    srv.notify();
    Ok(Json(v))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/invites", get(r_list).post(r_send))
        .route("/v1/invites/link", post(r_link))
        .route("/v1/invites/accept", post(r_accept))
        .route("/v1/invites/{id}", delete(r_revoke))
        .route("/v1/invites/stop/{token}", get(r_stop_page).post(r_stop))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_suggests_the_app_an_admin_named() {
        let mut v = json!({"name": "Studio", "app_link": "blastfurnace://join?server=x&code=y",
                           "from": {"name": "Aiko"}, "spaces": [{"name": "Design"}]});
        let plain = page_body(&v);
        assert!(plain.contains("Open in your app"));
        assert!(!plain.contains("New here?"));
        v["get_app"] = json!({"name": "Smithy <b>", "url": "https://apps.example/smithy?a=1&b=2"});
        let page = page_body(&v);
        assert!(page.contains("Get Smithy &lt;b&gt;"), "{page}");
        assert!(
            page.contains("https://apps.example/smithy?a=1&amp;b=2"),
            "{page}"
        );
        // Only https.
        v["get_app"]["url"] = json!("javascript:alert(1)");
        assert!(!page_body(&v).contains("New here?"));
    }

    #[test]
    fn a_dead_invite_says_why_in_plain_words() {
        let s = Store::memory().unwrap();
        crate::db::migrate(&s).unwrap();
        assert_eq!(dead_reason(&s, "nothing").unwrap(), None);
        let now = now_ms();
        for (code, uses, revoked, expires, want) in [
            ("used", 1, None, now + 60_000, "already been used"),
            ("gone", 0, Some(now), now + 60_000, "withdrawn"),
            ("late", 0, None, now - 1, "expired"),
        ] {
            s.conn()
                .execute(
                    "INSERT INTO srv_invites(hash, id, created_by, email, name, spaces, role, max_uses, uses, created_at, expires_at, revoked_at)
                     VALUES (?1, ?2, 'cli', '', '', '[]', 'member', 1, ?3, ?4, ?5, ?6)",
                    params![sha(code), format!("i_{code}"), uses, now, expires, revoked],
                )
                .unwrap();
            let why = dead_reason(&s, code).unwrap().unwrap();
            assert!(why.contains(want), "{code}: {why}");
        }
    }
}
