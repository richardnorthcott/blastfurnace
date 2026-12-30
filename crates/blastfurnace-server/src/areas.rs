// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Accounts limited to areas (feature `access.areas`): a server admin
//! chooses which parts of the server a member can use, for support staff and
//! others who don't build the product. Without a limit nothing changes.
//!
//! A limited account is closed out by default. It reaches:
//!
//! - **Requests**: only those [`OPEN`] lists for its areas. A request that
//!   isn't in that table is refused, so a new one stays closed until
//!   someone decides; a test fails while a request is in neither table.
//! - **Spaces**: direct messages, and the spaces of its areas (support
//!   desks, communities). Everything read through a space follows from
//!   membership, so the store itself refuses to add the account to any other
//!   space, whichever code tries ([`migrate`]).
//! - **Events**: only the kinds [`allowed_op`] names.
//! - **Tokens** that act for it (integrations, connectors, MCP, bot apps)
//!   stop working while it is limited, and so do its workflows.
//!
//! Setting a limit takes the person out of the other spaces in the same
//! step, with events their own app follows by deleting what it kept, and
//! ends what their open requests were still waiting for.

use crate::{admin, blocking, db, ApiError, ApiResult, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, Event, Op, Signed, SpaceKind};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_access(
    account TEXT PRIMARY KEY,
    areas TEXT NOT NULL,
    set_by TEXT NOT NULL,
    at INTEGER NOT NULL
);
"#;

pub const CALENDAR: &str = "calendar";
pub const SUPPORT: &str = "support";
pub const COMMUNITY: &str = "community";

/// Every area: its id, its name and what it opens.
const AREAS: &[(&str, &str, &str)] = &[
    (
        CALENDAR,
        "Calendars",
        "The team's calendars, bookings and meeting times",
    ),
    (
        SUPPORT,
        "Support",
        "Support desks they are a member of, with their tickets and user forums",
    ),
    (
        COMMUNITY,
        "Communities",
        "Public community spaces they are a member of",
    ),
];

/// A ready-made choice: its id, its name, what it is for and its areas.
type Preset = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
);

const PRESETS: &[Preset] = &[(
    "support_staff",
    "Support staff",
    "Calendars, support and communities, for people who help customers",
    &[CALENDAR, SUPPORT, COMMUNITY],
)];

/// What a refusal starts with; also its `code`.
pub const REFUSED: &str = "outside_areas";
const SORRY: &str = "forbidden: outside_areas: your account doesn't include this part of the server; ask a server admin";

/// Whether a space with this `kind` and id is one that areas `areas` (a
/// JSON array) open. Shared by every check, the store's own included.
const SPACE_OPEN: &str = "(KIND = 'dm'
    OR (instr(AREAS, '\"support\"') > 0 AND EXISTS(SELECT 1 FROM srv_desks WHERE space = SPACE))
    OR (instr(AREAS, '\"community\"') > 0 AND EXISTS(SELECT 1 FROM srv_communities WHERE space = SPACE)))";

fn space_open(kind: &str, areas: &str, space: &str) -> String {
    SPACE_OPEN
        .replace("KIND", kind)
        .replace("AREAS", areas)
        .replace("SPACE", space)
}

/// The store's own guard, made anew at every start. A space another server
/// hosts says itself who is in it: there the row is left out, and the rest
/// of that server's log goes on.
pub fn migrate(s: &Store) -> Result<()> {
    let open = space_open(
        "coalesce((SELECT kind FROM spaces WHERE id = NEW.space), '')",
        "(SELECT areas FROM srv_access WHERE account = NEW.account)",
        "NEW.space",
    );
    s.conn().execute_batch(&format!(
        "DROP TRIGGER IF EXISTS srv_access_members;
         CREATE TRIGGER srv_access_members BEFORE INSERT ON members
         WHEN EXISTS(SELECT 1 FROM srv_access WHERE account = NEW.account) AND NOT {open}
         BEGIN
             SELECT RAISE(IGNORE) WHERE EXISTS(SELECT 1 FROM fed_links
                 WHERE space = NEW.space AND role = 'partner' AND state IN ('active', 'disconnected', 'removed'));
             SELECT RAISE(ABORT, 'forbidden: outside_areas: that account is limited to certain areas and can''t join this space');
         END;"
    ))?;
    Ok(())
}

/// What a limited account can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub areas: Vec<String>,
    /// When it was set: a new limit has another.
    pub rev: i64,
}

/// Every limited account, kept in memory beside `srv_access` so that a
/// request can be checked without asking the store.
pub type Limits = HashMap<String, Access>;

pub fn load(s: &Store) -> Result<Limits> {
    let mut q = s
        .conn()
        .prepare("SELECT account, areas, at FROM srv_access")?;
    let rows = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Access {
                    areas: serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default(),
                    rev: r.get(2)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The account's limit; `None`: it has none.
pub fn of(s: &Store, account: &str) -> Result<Option<Access>> {
    let r: Option<(String, i64)> = s
        .conn()
        .query_row(
            "SELECT areas, at FROM srv_access WHERE account = ?1",
            [account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(r.map(|(a, rev)| Access {
        areas: serde_json::from_str(&a).unwrap_or_default(),
        rev,
    }))
}

pub fn limited(s: &Store, account: &str) -> Result<bool> {
    Ok(of(s, account)?.is_some())
}

/// Refuses unless the account may use `area`.
pub fn need(s: &Store, account: &str, area: &str) -> Result<()> {
    if of(s, account)?.is_some_and(|a| !a.areas.iter().any(|x| x == area)) {
        bail!(SORRY);
    }
    Ok(())
}

/// The account's own access, for its app: `areas` null without a limit;
/// with one, also the only spaces it should still have.
pub fn view(s: &Store, account: &str) -> Result<Value> {
    let Some(a) = of(s, account)? else {
        return Ok(json!({"rev": 0, "areas": null}));
    };
    let spaces: Vec<String> = s
        .conn()
        .prepare("SELECT space FROM members WHERE account = ?1 ORDER BY space")?
        .query_map([account], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({"rev": a.rev, "areas": a.areas, "spaces": spaces}))
}

// MARK: requests

/// Requests a limited account can make, by the areas that open them (one
/// is enough). [`ANY`]: with every limit. A request not here is refused.
const OPEN: &[(&[&str], &[&str])] = &[
    (
        ANY,
        &[
            "GET /.well-known/blastfurnace",
            "GET /.well-known/oauth-authorization-server",
            "GET /.well-known/oauth-protected-resource",
            "GET /.well-known/oauth-protected-resource/mcp",
            // Signing in, and the account itself.
            "POST /v1/register",
            "POST /v1/login",
            "POST /v1/logout",
            "GET /v1/me",
            "POST /v1/password",
            "GET /v1/session",
            "POST /v1/session/reauth",
            "POST /v1/session/rotate",
            "GET /v1/mfa",
            "POST /v1/mfa/off",
            "POST /v1/mfa/recovery",
            "POST /v1/mfa/totp/confirm",
            "POST /v1/mfa/totp/start",
            "GET /v1/passkeys",
            "POST /v1/passkeys",
            "POST /v1/passkeys/options",
            "POST /v1/passkeys/register/options",
            "DELETE /v1/passkeys/{id}",
            "DELETE /v1/account/identity",
            "GET /v1/account/hidden",
            "PUT /v1/account/hidden",
            "GET /v1/account/identity",
            "POST /v1/account/identity",
            "POST /v1/signin/email",
            "POST /v1/signin/email/verify",
            "POST /v1/signin/git",
            "POST /v1/signin/pair",
            "POST /v1/signin/pair/nonce",
            "POST /v1/signin/pair/status",
            "GET /v1/signin/sso/callback",
            "POST /v1/signin/sso/finish",
            "GET /v1/signin/sso/providers",
            "POST /v1/signin/sso/start",
            "POST /v1/devices/{id}/revoke",
            "POST /v1/device_logs",
            "POST /v1/device_logs/get",
            "POST /v1/device_logs/mine",
            "POST /v1/device_logs/recover",
            "POST /v1/device_logs/recover/cancel",
            "GET /v1/verifications",
            "PUT /v1/verifications",
            "POST /v1/pair",
            "GET /v1/pair/{id}",
            "POST /v1/pair/{id}/decide",
            "POST /v1/pair/{id}/reveal",
            "GET /v1/server/identity",
            "GET /v1/company",
            "GET /v1/reach",
            "GET /v1/tools-down",
            // An invite adds them only to spaces of their areas.
            "POST /v1/invites/accept",
            "GET /v1/invites/stop/{token}",
            "POST /v1/invites/stop/{token}",
            // People, and the log of the spaces they are in.
            "GET /v1/directory",
            "GET /v1/avatars/{key}",
            "DELETE /v1/avatar",
            "POST /v1/avatar",
            "PUT /v1/avatar",
            "GET /v1/events",
            "POST /v1/events",
            "GET /v1/spaces/{id}/events",
            "GET /v1/e2ee/key_packages",
            "PUT /v1/e2ee/key_packages",
            "POST /v1/e2ee/claim",
            // Reading and writing in those spaces: each checks membership.
            "GET /v1/view/feed",
            "GET /v1/view/lanes",
            "GET /v1/view/post/{post}",
            "GET /v1/view/search",
            "GET /v1/view/space/{space}/members",
            "GET /v1/view/spaces",
            "GET /v1/permissions",
            "GET /v1/spaces/{id}/permissions",
            "GET /v1/spaces/{id}/roles",
            "GET /v1/spaces/{id}/automod",
            "PUT /v1/spaces/{id}/automod",
            "GET /v1/spaces/{id}/automod/held",
            "POST /v1/automod/held/{id}",
            "GET /v1/spaces/{id}/modlog",
            "GET /v1/spaces/{id}/pins",
            "POST /v1/pins",
            "GET /v1/pins/mine",
            "GET /v1/spaces/{id}/receipts",
            "PUT /v1/spaces/{id}/receipts",
            "GET /v1/receipts",
            "PUT /v1/spaces/{id}/translate",
            "POST /v1/translate",
            "GET /v1/translate/status",
            "POST /v1/translate/text",
            "GET /v1/spaces/{id}/emoji",
            "GET /v1/emoji",
            "GET /v1/polls/{id}",
            "POST /v1/polls/{id}/vote",
            "POST /v1/unfurl",
            "GET /v1/usergroups",
            "POST /v1/files/uploads",
            "DELETE /v1/files/uploads/{id}",
            "POST /v1/files/uploads/{id}",
            "POST /v1/files/uploads/{id}/finish",
            "GET /v1/files/attached",
            "GET /v1/files/{id}",
            "GET /v1/files/{id}/info",
            "GET /v1/files/{id}/text",
            "POST /v1/files/{id}/url",
            // Their own settings and lists.
            "GET /v1/readstate",
            "PUT /v1/readstate",
            "GET /v1/chat/mine",
            "GET /v1/keywords",
            "PUT /v1/keywords",
            "GET /v1/saved",
            "POST /v1/saved",
            "GET /v1/status",
            "PUT /v1/status",
            "GET /v1/scheduled",
            "POST /v1/scheduled",
            "PUT /v1/scheduled/{id}",
            "DELETE /v1/scheduled/{id}",
            "GET /v1/scheduled/series",
            "POST /v1/scheduled/series",
            "POST /v1/scheduled/series/{id}/events",
            "DELETE /v1/scheduled/series/{id}",
            "PUT /v1/scheduled/series/{id}/paused",
            "POST /v1/still-here",
            "GET /v1/mutes",
            "PUT /v1/mutes",
            "GET /v1/noise",
            "PUT /v1/noise",
            "POST /v1/noise/apply",
            "GET /v1/noise/digest",
            "GET /v1/noise/suggestions",
            "POST /v1/noise/undo",
            "GET /v1/folders",
            "PUT /v1/folders",
            "DELETE /v1/folders/{id}",
            "GET /v1/categories",
            "GET /v1/personal",
            "PUT /v1/personal/prefs",
            // What anyone reaches without an account.
            "GET /v1/public/approval",
            "POST /v1/public/approval",
            "GET /v1/public/approval/file/{id}",
            "GET /v1/public/apps",
            "GET /v1/public/communities",
            "GET /v1/public/communities/{space}",
            "GET /v1/public/community-templates",
            "GET /v1/public/desk/{slug}",
            "POST /v1/public/desk/{slug}/email",
            "GET /v1/public/desk/{slug}/forum",
            "POST /v1/public/desk/{slug}/forum",
            "POST /v1/public/desk/{slug}/forum/vote",
            "POST /v1/public/desk/{slug}/link",
            "GET /v1/public/desk/{slug}/mine",
            "GET /v1/public/desk/{slug}/picture",
            "POST /v1/public/desk/{slug}/picture",
            "GET /v1/public/desk/{slug}/stamp",
            "GET /v1/public/desk/{slug}/ticket",
            "POST /v1/public/desk/{slug}/ticket",
            "POST /v1/public/desk/{slug}/tickets",
            "GET /v1/public/directory",
            "GET /v1/public/form/{slug}",
            "POST /v1/public/form/{slug}",
            "GET /v1/public/form/{slug}/stamp",
            "GET /v1/public/join/{code}",
            "GET /v1/public/join/{code}/stamp",
            "GET /v1/public/teams",
            "GET /approve",
            "GET /desk/{slug}",
            "GET /desk/{slug}/sdk.js",
            "GET /desk/{slug}/widget.js",
            "GET /form/{slug}",
            "GET /join/{code}",
            "GET /web",
            "GET /web/",
            "GET /web/agents.js",
            "GET /web/app.js",
            "GET /web/bf.js",
            "GET /web/blastfurnace.wasm",
            "GET /web/dashboard.css",
            "GET /web/dashboard.js",
            "GET /web/style.css",
            "GET /web/text.js",
            // Its key names the account; `calendar::feed_for` checks it.
            "GET /v1/calendar.ics",
        ],
    ),
    (
        &[CALENDAR],
        &[
            "GET /v1/calendar",
            "DELETE /v1/calendar/events",
            "POST /v1/calendar/events",
            "PUT /v1/calendar/events",
            "DELETE /v1/calendar/feeds",
            "GET /v1/calendar/feeds",
            "POST /v1/calendar/feeds",
            "POST /v1/calendar/free",
            "GET /v1/calendar/link",
            "GET /v1/calendar/bookings",
            "POST /v1/calendar/bookings",
            "DELETE /v1/calendar/bookings/{id}",
            "GET /v1/calendar/resources",
            "POST /v1/calendar/resources",
            "DELETE /v1/calendar/resources/{id}",
            "GET /v1/calendar/resources/{id}/ics",
        ],
    ),
    (
        &[SUPPORT],
        &[
            "GET /v1/desks",
            "GET /v1/desk",
            "PUT /v1/desk",
            "POST /v1/desk/link",
            "POST /v1/desk/reply",
            "GET /v1/desk/report",
            "GET /v1/desk/report.csv",
            "GET /v1/desk/ticket",
            "PUT /v1/desk/ticket",
        ],
    ),
    (
        &[COMMUNITY],
        &[
            "POST /v1/community/join",
            "GET /v1/community/{space}",
            "PUT /v1/community/{space}",
            "POST /v1/community/{space}/approve",
            "GET /v1/community/{space}/links",
            "POST /v1/community/{space}/links",
            "DELETE /v1/community/links/{code}",
            "POST /v1/community/posts/{post}/open",
            "POST /v1/community/reports",
            "POST /v1/community/reports/{id}",
            "GET /v1/community/{space}/reports",
            "POST /v1/community/waiting/{id}",
            "GET /v1/community/{space}/waiting",
            "POST /v1/community/{space}/moderate",
            "GET /v1/community/{space}/moderation",
            "POST /v1/community/{space}/verify",
            // The bot apps a community's space has.
            "GET /v1/spaces/{space}/apps",
            "GET /v1/spaces/{space}/commands",
            "GET /v1/apps/invocations",
            "POST /v1/apps/invocations/{id}/cancel",
            "POST /v1/apps/invoke",
            "POST /v1/apps/press",
        ],
    ),
    (
        // Each checks that the space is one of theirs.
        &[SUPPORT, COMMUNITY],
        &[
            "GET /v1/daily-reports",
            "PUT /v1/daily-reports",
            "POST /v1/daily-reports/ask",
            "GET /v1/daily-reports/draft",
            "POST /v1/daily-reports/draft",
            "PUT /v1/daily-reports/me",
            "POST /v1/daily-reports/none",
            "POST /v1/daily-reports/withdraw",
        ],
    ),
    (
        &[CALENDAR, COMMUNITY],
        &[
            "GET /v1/calendar/community",
            "POST /v1/calendar/community",
            "GET /v1/calendar/community/{id}",
            "PUT /v1/calendar/community/{id}",
            "POST /v1/calendar/community/{id}/rsvp",
        ],
    ),
];
const ANY: &[&str] = &[];

/// Whether an account limited to `areas` may make a request (`path` as the
/// router has it).
pub fn route_open(method: &str, path: &str, areas: &[String]) -> bool {
    match route_needs(method, path) {
        Some(needs) => needs.is_empty() || needs.iter().any(|n| areas.iter().any(|a| a == n)),
        None => false,
    }
}

/// The areas that open a request; `None`: closed to every limited account.
fn route_needs(method: &str, path: &str) -> Option<&'static [&'static str]> {
    static MAP: std::sync::OnceLock<HashMap<&str, &[&str]>> = std::sync::OnceLock::new();
    let map = MAP.get_or_init(|| {
        OPEN.iter()
            .flat_map(|(needs, routes)| routes.iter().map(move |r| (*r, *needs)))
            .collect()
    });
    let method = if method == "HEAD" { "GET" } else { method };
    map.get(format!("{method} {path}").as_str()).copied()
}

pub(crate) fn refusal() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"error": SORRY, "code": REFUSED})),
    )
        .into_response()
}

/// Middleware: refuses a limited account's request outside its areas, also
/// one that was under way when the limit was set.
pub async fn only_open_areas(State(srv): State<Shared>, req: Request, next: Next) -> Response {
    let path = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_string());
    let (Some(path), Some(token)) = (path, crate::bearer(req.headers())) else {
        // No such request, or nobody signed in: each request asks for that.
        return next.run(req).await;
    };
    let method = req.method().as_str().to_string();
    if route_needs(&method, &path).is_some_and(|n| n.is_empty()) {
        return next.run(req).await;
    }
    let mut rx = srv.limits.subscribe();
    let mut run = std::pin::pin!(next.run(req));
    loop {
        // Marked seen before it is read, so a change from here on is news.
        if !rx.borrow_and_update().is_empty() {
            let (s2, token) = (srv.clone(), token.clone());
            let who = blocking(move || s2.with_store(|s| db::authenticate(s, &token))).await;
            let who = match who {
                Ok(w) => w.map(|(account, _)| account),
                Err(e) => return e.into_response(),
            };
            let closed = who.is_some_and(|a| {
                srv.limits
                    .borrow()
                    .get(&a)
                    .is_some_and(|l| !route_open(&method, &path, &l.areas))
            });
            if closed {
                return refusal();
            }
        }
        tokio::select! {
            biased;
            changed = rx.changed() => if changed.is_err() {
                return run.await;
            },
            r = &mut run => return r,
        }
    }
}

// MARK: events

/// Whether a limited account may send this kind of event. Every kind is
/// named, so a new one doesn't compile until someone decides.
fn allowed_op(op: &Op) -> bool {
    match op {
        // Direct messages only.
        Op::SpaceCreate {
            space_kind,
            project,
            ..
        } => *space_kind == SpaceKind::Dm && !project,
        // Talking, and running a support desk or community, each within
        // the space's own roles.
        Op::SpaceUpdate { .. }
        | Op::MemberSet { .. }
        | Op::MemberRemove { .. }
        | Op::MemberVerify { .. }
        | Op::PostCreate { .. }
        | Op::PostEdit { .. }
        | Op::PostSetState { .. }
        | Op::CommentCreate { .. }
        | Op::CommentEdit { .. }
        | Op::Branch { .. }
        | Op::React { .. }
        | Op::BoostAdd { .. }
        | Op::BoostRemove { .. }
        | Op::Attach { .. }
        | Op::Delete { .. }
        | Op::ListSet { .. }
        | Op::ListItemSet { .. }
        | Op::PollSet { .. }
        | Op::PollVote { .. }
        | Op::EmojiSet { .. }
        | Op::RoleSet { .. }
        | Op::RoleAssign { .. }
        | Op::Moderate { .. }
        | Op::MlsCommit { .. }
        | Op::SpaceHighSecurity {} => true,
        // Tasks and planning.
        Op::TaskSet { .. }
        | Op::TaskLink { .. }
        | Op::TaskTriage { .. }
        | Op::TaskRulesSet { .. }
        | Op::TriageSet { .. }
        | Op::SprintSet { .. }
        | Op::SprintScheduleSet { .. }
        | Op::VersionSet { .. }
        | Op::FieldDefSet { .. }
        | Op::StatusDefSet { .. }
        | Op::GoalSet { .. }
        | Op::GoalLink { .. }
        | Op::TimeSet { .. }
        | Op::TimeDelete { .. }
        | Op::TimeAdd { .. }
        | Op::TaskListSet { .. }
        | Op::TaskPlace { .. }
        | Op::HillSet { .. }
        | Op::HillMove { .. }
        | Op::GaugeSet { .. }
        | Op::GaugeMove { .. }
        | Op::GaugeRemove { .. }
        | Op::ViewSet { .. }
        | Op::ViewFollow { .. }
        | Op::SignoffSet { .. }
        | Op::SignoffAnswer { .. }
        | Op::SignoffPolicySet { .. }
        | Op::AnchoringSet { .. }
        // Docs & Files.
        | Op::DocSet { .. }
        | Op::DocVersion { .. }
        // Agents and their work.
        | Op::RunSet { .. }
        | Op::NodeSet { .. }
        | Op::RunReview { .. }
        | Op::RunCheck { .. }
        | Op::RunArtifacts { .. }
        | Op::RunSandbox { .. }
        | Op::AgentPolicySet { .. }
        | Op::CommissionSet { .. }
        | Op::CommissionRun { .. }
        | Op::CommissionReview { .. } => false,
    }
}

/// The host's rule for an event a client sends.
pub fn check_event(s: &Store, ev: &Signed) -> Result<()> {
    if limited(s, &ev.event.author)? && !allowed_op(&ev.event.op) {
        bail!(SORRY);
    }
    if let Op::MemberSet { account, .. } = &ev.event.op {
        if let Some(a) = of(s, account)? {
            ensure!(
                opens(s, &a.areas, &ev.event.space)?,
                "forbidden: outside_areas: that account is limited to certain areas and can't join this space; a server admin can change that"
            );
        }
    }
    Ok(())
}

/// Whether these areas open a space.
pub fn opens(s: &Store, areas: &[String], space: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            &format!(
                "SELECT {} FROM spaces WHERE id = ?1",
                space_open("kind", "?2", "?1")
            ),
            params![space, json!(areas).to_string()],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

// MARK: setting a limit

/// The areas asked for: known ones, each once, in the usual order.
pub fn clean(areas: &[String]) -> Result<Vec<String>> {
    for a in areas {
        ensure!(
            AREAS.iter().any(|(id, ..)| id == a),
            "invalid: there is no area \"{a}\""
        );
    }
    let out: Vec<String> = AREAS
        .iter()
        .filter(|(id, ..)| areas.iter().any(|a| a == id))
        .map(|(id, ..)| id.to_string())
        .collect();
    ensure!(!out.is_empty(), "invalid: choose at least one area");
    Ok(out)
}

/// A space the person would have to leave.
struct Outside {
    space: String,
    name: String,
    kind: String,
    /// Why this server can't take them out by itself.
    blocked: Option<&'static str>,
}

fn outside(s: &Store, account: &str, areas: &[String]) -> Result<Vec<Outside>> {
    let rows: Vec<(String, String, String, String, i64)> = s
        .conn()
        .prepare(&format!(
            "SELECT p.id, p.name, p.kind, m.role,
                    (SELECT count(*) FROM members WHERE space = p.id AND role = 'owner')
             FROM members m JOIN spaces p ON p.id = m.space
             WHERE m.account = ?1 AND NOT {} ORDER BY p.name, p.id",
            space_open("p.kind", "?2", "p.id")
        ))?
        .query_map(params![account, json!(areas).to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (space, name, kind, role, owners) in rows {
        let blocked = if crate::federation::replica_link(s, &space)?.is_some()
            || crate::federation::is_shared_host(s, &space)?
        {
            Some("shared")
        } else if role == "owner" && owners < 2 {
            Some("only_owner")
        } else {
            None
        };
        out.push(Outside {
            space,
            name,
            kind,
            blocked,
        });
    }
    Ok(out)
}

/// Takes a limited account out of the spaces its areas don't open.
fn take_out(srv: &Server, s: &mut Store, account: &str, areas: &[String]) -> Result<usize> {
    let mut n = 0;
    for o in outside(s, account, areas)? {
        let op = Op::MemberRemove {
            account: account.into(),
        };
        let ev = Event::new(&o.space, &srv.bot.account, &srv.bot.key.public().id(), op)
            .sign(&srv.bot.key);
        if o.blocked == Some("shared") {
            // Set aside by `set`; only a link made since can lead here.
            crate::report!("access: {account} is still in shared space {}", o.space);
            continue;
        }
        if let Err(e) = s.host_apply_own(&ev) {
            // Closed all the same: without the row nothing there is theirs.
            crate::report!("access: taking {account} out of {}: {e:#}", o.space);
            for t in ["members", "role_members"] {
                s.conn().execute(
                    &format!("DELETE FROM {t} WHERE space = ?1 AND account = ?2"),
                    params![o.space, account],
                )?;
            }
        }
        n += 1;
    }
    Ok(n)
}

/// At the start: finishes what a stop in the middle of `set` left over.
pub fn settle(srv: &Server) -> Result<()> {
    srv.with_store(|s| {
        for (account, a) in load(s)? {
            if let Err(e) = take_out(srv, s, &account, &a.areas) {
                crate::report!("access: {e:#}");
            }
        }
        Ok(())
    })
}

/// Keeps a new account's areas (from its invite), before it joins any space.
pub fn limit_new(s: &Store, account: &str, areas: &[String], by: &str) -> Result<()> {
    write(s, account, areas, by)?;
    db::audit(
        s,
        by,
        "access_limited",
        &format!("{account} by invite: {}", areas.join(",")),
    )
}

fn write(s: &Store, account: &str, areas: &[String], by: &str) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_access(account, areas, set_by, at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(account) DO UPDATE SET areas = excluded.areas, set_by = excluded.set_by,
             at = max(excluded.at, srv_access.at + 1)",
        params![account, json!(areas).to_string(), by, now_ms()],
    )?;
    Ok(())
}

/// Tells the requests under way, after a change was kept.
pub fn publish(srv: &Server, s: &Store) -> Result<()> {
    srv.limits.send_replace(load(s)?);
    Ok(())
}

#[derive(Deserialize)]
struct SetB {
    /// `null`: no limit. Left out is a mistake, not a lifted limit.
    #[serde(deserialize_with = "given")]
    areas: Option<Vec<String>>,
    /// Take the person out of the spaces the areas don't open. Without it
    /// nothing changes while there are any, and the answer lists them.
    #[serde(default)]
    leave: bool,
}

/// A member that has to be there, though it may be null.
fn given<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    Option::deserialize(d)
}

/// What came of setting a limit.
enum Done {
    Set(Value),
    /// They are in spaces the areas don't open; nothing changed.
    InOthers(Value),
}

/// Whether `new` lets an account do something `old` doesn't.
fn widens(old: Option<&Access>, new: Option<&[String]>) -> bool {
    match (old, new) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(o), Some(n)) => n.iter().any(|a| !o.areas.contains(a)),
    }
}

/// The person `id` names, if this server's admins may limit them.
fn person(s: &Store, id: &str) -> Result<blastfurnace_proto::AccountInfo> {
    let who = s.account(id)?.context("not found: no such account")?;
    let here: bool = s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_accounts WHERE id = ?1)",
        [&who.id],
        |r| r.get(0),
    )?;
    ensure!(here, "not found: no such account");
    Ok(who)
}

fn set(srv: &Server, s: &mut Store, by: &str, id: &str, b: &SetB) -> Result<Done> {
    let who = person(s, id)?;
    let Some(areas) = &b.areas else {
        let n = s
            .conn()
            .execute("DELETE FROM srv_access WHERE account = ?1", [&who.id])?;
        if n > 0 {
            db::audit(s, by, "access_full", &who.id)?;
            publish(srv, s)?;
        }
        return Ok(Done::Set(json!({"id": who.id, "areas": null, "left": 0})));
    };
    let areas = clean(areas)?;
    ensure!(
        !who.agent,
        "invalid: only people's accounts can be limited; an agent sees the spaces it is added to"
    );
    ensure!(
        !db::is_admin(s, &who.id)?,
        "invalid: @{} is a server admin, who can use everything",
        who.handle
    );
    let out = outside(s, &who.id, &areas)?;
    let can_leave = out.iter().all(|o| o.blocked.is_none());
    if !out.is_empty() && !(b.leave && can_leave) {
        let mut spaces = vec![];
        for o in &out {
            // A private space's name isn't told to an admin outside it.
            let known = o.kind == "open" || s.role(&o.space, by)?.is_some();
            spaces.push(json!({
                "id": o.space, "name": known.then_some(&o.name), "kind": o.kind,
                "blocked": o.blocked,
            }));
        }
        return Ok(Done::InOthers(json!({
            "error": format!("conflict: @{} is still in spaces outside those areas; nothing was changed", who.handle),
            "code": "in_other_spaces", "spaces": spaces, "can_leave": can_leave,
        })));
    }
    write(s, &who.id, &areas, by)?;
    db::audit(
        s,
        by,
        "access_limited",
        &format!("{}: {}", who.id, areas.join(",")),
    )?;
    // From here on the limit holds, whatever happens below.
    publish(srv, s)?;
    crate::jobs::close(s, &who.id)?;
    let left = take_out(srv, s, &who.id, &areas)?;
    Ok(Done::Set(
        json!({"id": who.id, "areas": areas, "left": left}),
    ))
}

/// The areas there are, and the ready-made choices.
fn choices() -> Value {
    let areas: Vec<Value> = AREAS
        .iter()
        .map(|(id, name, about)| json!({"id": id, "name": name, "about": about}))
        .collect();
    let presets: Vec<Value> = PRESETS
        .iter()
        .map(|(id, name, about, areas)| {
            json!({"id": id, "name": name, "about": about, "areas": areas})
        })
        .collect();
    json!({"areas": areas, "presets": presets})
}

#[derive(Deserialize)]
struct MembersQ {
    /// Part of a handle or name.
    #[serde(default)]
    q: String,
    /// The `next` of the page before.
    #[serde(default)]
    after: String,
    #[serde(default)]
    limit: Option<i64>,
    /// One account.
    #[serde(default)]
    id: Option<String>,
}

/// The server's accounts by handle, each with its areas.
fn members(s: &Store, q: &MembersQ) -> Result<Value> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let like = format!(
        "%{}%",
        q.q.trim()
            .trim_start_matches('@')
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let which =
        "a.id != 'a_furnace' AND (a.handle LIKE ?1 ESCAPE '\\' OR a.name LIKE ?1 ESCAPE '\\'
                   OR a.id IN (SELECT account FROM srv_hidden_accounts
                               WHERE handle LIKE ?1 ESCAPE '\\' OR name LIKE ?1 ESCAPE '\\'))
                 AND (?2 IS NULL OR a.id = ?2)";
    let total: i64 = s.conn().query_row(
        &format!(
            "SELECT count(*) FROM accounts a JOIN srv_accounts x ON x.id = a.id WHERE {which}"
        ),
        params![like, q.id],
        |r| r.get(0),
    )?;
    let mut rows: Vec<Value> = s
        .conn()
        .prepare(&format!(
            "SELECT a.id, a.handle, a.name, x.admin, a.agent, x.disabled, l.areas, b.handle, l.at
             FROM accounts a JOIN srv_accounts x ON x.id = a.id
             LEFT JOIN srv_access l ON l.account = a.id LEFT JOIN accounts b ON b.id = l.set_by
             WHERE {which} AND a.handle > ?3 ORDER BY a.handle LIMIT ?4"
        ))?
        .query_map(params![like, q.id, q.after, limit + 1], |r| {
            let areas: Option<Value> = r
                .get::<_, Option<String>>(6)?
                .map(|a| serde_json::from_str(&a).unwrap_or_else(|_| json!([])));
            Ok(json!({
                "id": r.get::<_, String>(0)?, "handle": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?, "admin": r.get::<_, bool>(3)?,
                "agent": r.get::<_, bool>(4)?, "disabled": r.get::<_, bool>(5)?,
                "areas": areas, "limited_by": r.get::<_, Option<String>>(7)?,
                "limited_at": r.get::<_, Option<i64>>(8)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    // Server admins see who a hidden admin is (accounts.hidden).
    let hidden = crate::hidden::ids(s)?;
    for m in &mut rows {
        let id = m["id"].as_str().unwrap_or("").to_string();
        if hidden.contains(&id) {
            if let Some(a) = crate::hidden::own(s, &id)? {
                m["name"] = json!(a.name);
            }
            m["hidden"] = json!(true);
        }
    }
    let next = more
        .then(|| rows.last().map(|r| r["handle"].clone()))
        .flatten();
    Ok(json!({"members": rows, "total": total, "next": next}))
}

/// The areas an account can be limited to, and the ready-made choices.
async fn get_access(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin::admin(&srv, &h).await?;
    Ok(Json(choices()))
}

/// The server's accounts, and which are limited to what.
async fn get_members(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<MembersQ>,
) -> ApiResult {
    admin::admin(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| members(s, &q))).await?,
    ))
}

/// Limits an account to areas, or lifts its limit. An admin key may only
/// take access away; giving some back takes a person and their password.
async fn put_access(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<SetB>,
) -> Result<Response, ApiError> {
    let by = admin::admin(&srv, &h).await?;
    if let Some(a) = &b.areas {
        clean(a)?;
    }
    let (s2, id2, new) = (srv.clone(), id.clone(), b.areas.clone());
    let more =
        blocking(move || s2.with_store(|s| Ok(widens(of(s, &id2)?.as_ref(), new.as_deref()))))
            .await?;
    if more {
        if admin::bearer_is_key(&h) {
            return Ok((
                StatusCode::FORBIDDEN,
                Json(json!({"error": "forbidden: an admin key can't give an account more access; a server admin does that, signed in", "code": "needs_person"})),
            )
                .into_response());
        }
        crate::sessions::require_fresh(&srv, &h).await?;
    }
    let s2 = srv.clone();
    let v = blocking(move || {
        let v = s2.with_store(|s| {
            // Limited further meanwhile: what was checked no longer holds.
            ensure!(
                more || !widens(of(s, &id)?.as_ref(), b.areas.as_deref()),
                "conflict: someone changed this account's access just now; look again"
            );
            set(&s2, s, &by, &id, &b)
        })?;
        if matches!(&v, Done::Set(v) if !v["areas"].is_null()) {
            crate::voice::let_go(&s2, &id);
        }
        Ok(v)
    })
    .await?;
    Ok(match v {
        Done::Set(v) => {
            srv.wake_all();
            Json(v).into_response()
        }
        Done::InOthers(v) => (StatusCode::CONFLICT, Json(v)).into_response(),
    })
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/admin/access", get(get_access))
        .route("/v1/admin/members", get(get_members))
        .route("/v1/admin/members/{id}/access", put(put_access))
}

/// Requests closed to every limited account: one request, every method of a
/// path, or (ending in `/`) every path under it. One is refused just the
/// same without a line here; the test below asks for one, so that closing it
/// was a decision.
#[cfg(test)]
const CLOSED: &[&str] = &[
    "/api/v1/",
    "/dashboard",
    "/dashboard/",
    "/forms/builder",
    "/hooks/{id}",
    "/mcp",
    "/oauth/",
    "/scim/v2/",
    "/v1/admin/",
    "/v1/agents/",
    "/v1/ai/",
    "/v1/anchor",
    "/v1/anchor/",
    "/v1/app",
    "/v1/app/",
    "/v1/basecamp",
    "/v1/basecamp/",
    "/v1/bellows",
    "/v1/bellows/",
    "/v1/budget",
    "/v1/changes",
    "/v1/changes/",
    "/v1/client-approvals",
    "/v1/client-approvals/",
    "/v1/channels/",
    "/v1/commissions",
    "/v1/commissions/",
    "/v1/connectors",
    "/v1/connectors/",
    "/v1/credits",
    "/v1/credits/",
    // Another service, with a sign-in of its own.
    "/v1/daily-reports/basecamp",
    "/v1/daily-reports/basecamp/",
    "/v1/dashboard/",
    "/v1/dht",
    "/v1/exports",
    "/v1/exports/",
    "/v1/federation/",
    "/v1/firewall",
    "/v1/flux",
    "/v1/flux/",
    "/v1/forge/",
    "/v1/forms",
    "/v1/forms/",
    "/v1/git/",
    "/v1/hooks",
    "/v1/hooks/",
    "/v1/hub",
    "/v1/hub/",
    "/v1/integration",
    "/v1/integration/",
    "/v1/integrations",
    "/v1/integrations/",
    "/v1/interactions/",
    "/v1/isolation",
    "/v1/isolation/",
    "/v1/library",
    "/v1/library/",
    // Jobs to yourself run agents, which no area has.
    "/v1/jobs",
    "/v1/jobs/",
    "/v1/machines",
    "/v1/machines/",
    "/v1/mail/",
    "/v1/mcp",
    "/v1/mcp/",
    "/v1/mcp-asks/",
    "/v1/meetings",
    "/v1/meetings/",
    "/v1/memory",
    "/v1/memory/",
    // Full members and admins tell of an old server.
    "/v1/needs",
    "/v1/outside-agents",
    "/v1/outside-agents/",
    "/v1/portfolios",
    "/v1/portfolios/",
    "/v1/posts/",
    "/v1/radicle",
    "/v1/resolve",
    "/v1/reviews/",
    "/v1/routing",
    "/v1/routing/",
    "/v1/runs",
    "/v1/runs/",
    "/v1/sandboxes",
    "/v1/sandboxes/",
    "/v1/search",
    "/v1/secrets",
    "/v1/secrets/",
    "/v1/skills",
    "/v1/skills/",
    "/v1/slack",
    "/v1/slack/",
    "/v1/slag",
    "/v1/slag/",
    "/v1/smelter/",
    "/v1/space-hooks",
    "/v1/space-hooks/",
    "/v1/spend",
    "/v1/spend/",
    "/v1/standing",
    "/v1/standing/",
    "/v1/t3",
    "/v1/t3/",
    "/v1/tasks/",
    "/v1/teams",
    "/v1/teams/",
    "/v1/terminals",
    "/v1/terminals/",
    "/v1/tongs",
    "/v1/tongs/",
    "/v1/tools",
    "/v1/tools/",
    "/v1/voice/",
    "/v1/weld",
    "/v1/weld/",
    "/v1/workflow-approvals",
    "/v1/workflow-approvals/",
    "/v1/workflow-hook/",
    "/v1/workflows",
    "/v1/workflows/",
    "/v1/workload/",
    "/v1/spaces/joinable",
    "GET /v1/apps",
    "POST /v1/apps",
    "POST /v1/apps/manifest/check",
    "DELETE /v1/apps/{id}",
    "GET /v1/apps/{id}",
    "PUT /v1/apps/{id}",
    "POST /v1/apps/{id}/approve",
    "POST /v1/apps/{id}/installs",
    "DELETE /v1/apps/{id}/installs/{space}",
    "PUT /v1/apps/{id}/listed",
    "POST /v1/apps/{id}/rotate",
    "POST /v1/categories",
    "PUT /v1/spaces/{id}/category",
    "POST /v1/emoji",
    "POST /v1/usergroups",
    "DELETE /v1/usergroups/{handle}",
    "POST /v1/community/forks/{link}",
    "POST /v1/community/import",
    "POST /v1/community/templates/check",
    "POST /v1/community/{space}/enable",
    "POST /v1/community/{space}/export",
    "GET /v1/community/{space}/forks",
    "POST /v1/community/{space}/forks",
    "POST /v1/community/{space}/moved",
    "GET /v1/community/{space}/template",
    "GET /v1/files",
    "POST /v1/files",
    "GET /v1/files/oauth",
    "POST /v1/files/search",
    "DELETE /v1/files/{id}",
    "POST /v1/files/{id}/attach",
    "POST /v1/files/{id}/browse",
    "POST /v1/files/{id}/choose",
    "POST /v1/files/{id}/library",
    "GET /v1/files/{id}/sign-in",
    "POST /v1/files/{id}/sync",
    "GET /v1/invites",
    "POST /v1/invites",
    "POST /v1/invites/link",
    "DELETE /v1/invites/{id}",
    "GET /v1/spaces/{id}/federation",
    "POST /v1/spaces/{id}/federation/invites",
    "POST /v1/spaces/{id}/federation/links/{link}",
    "POST /v1/spaces/{id}/hooks",
    "GET /v1/spaces/{id}/integrations",
    "PUT /v1/spaces/{id}/integrations",
    "POST /v1/spaces/{id}/posts",
    "GET /v1/scheduled/spaces/{space}",
    "POST /v1/spaces/{id}/tasks",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every request the server answers is either opened for an area or
    /// closed on purpose.
    #[test]
    fn every_request_names_its_area() {
        let doc: Value =
            serde_json::from_str(include_str!("../../../docs/reference/openapi.json")).unwrap();
        let mut known = BTreeSet::new();
        let mut undecided = vec![];
        for (path, ops) in doc["paths"].as_object().unwrap() {
            for m in ops.as_object().unwrap().keys() {
                if !["get", "put", "post", "delete", "patch", "head"].contains(&m.as_str()) {
                    continue;
                }
                let r = format!("{} {path}", m.to_uppercase());
                let open = route_needs(&m.to_uppercase(), path).is_some();
                let closed = CLOSED.iter().any(|c| {
                    path.as_str() == *c || r == *c || c.ends_with('/') && path.starts_with(c)
                });
                if !open && !closed {
                    undecided.push(r.clone());
                }
                known.insert(r);
            }
        }
        assert!(
            undecided.is_empty(),
            "put these in OPEN (with the areas that open them) or CLOSED in areas.rs: {undecided:#?}"
        );
        for (_, routes) in OPEN {
            for r in *routes {
                assert!(known.contains(*r), "no such request: {r}");
            }
        }
    }
}
