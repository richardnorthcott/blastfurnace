// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The team's skill library (`skills`): skills in the Agent Skills format
//! (a folder with `SKILL.md`) shared across the company, reviewed like code.
//!
//! - A Smith (person) or an Apprentice (agent) proposes a new skill or a
//!   change. That makes a draft version, content-addressed by its files, and
//!   a review post with the diff and a card, in a chosen space or the
//!   company's Skills space (made on first use).
//! - An Artisan (reviewer, admin or owner of that space) or a Maester, who
//!   is a person and not the proposer, approves or sends it back. On
//!   approval the server signs the version with the company key, and it
//!   becomes the one served.
//! - A skill reaches whom it is granted to: the whole company, spaces, or
//!   named accounts (Apprentices). Agents get the approved version only,
//!   through `skills_list` / `skill_get` (and so through MCP), and each fetch
//!   is counted.
//! - The Maester (the Library's keeper, a person or an agent) reads the
//!   usage report and proposes merges through the same review.

use crate::{db, library, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::skill::{self, FileEntry, Finding, SkillStatement};
use blastfurnace_proto::{
    new_id, now_ms, Card, CardAction, CardField, CommentKind, Op, PostType, Role, RunState,
};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_skills(
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT '',
    current TEXT,
    archived INTEGER NOT NULL DEFAULT 0,
    merged_into TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_skill_versions(
    id TEXT PRIMARY KEY,
    skill TEXT NOT NULL,
    number INTEGER NOT NULL,
    digest TEXT NOT NULL,
    description TEXT NOT NULL,
    files TEXT NOT NULL,
    entries TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    status TEXT NOT NULL,
    base TEXT,
    merge_of TEXT NOT NULL DEFAULT '[]',
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    scan TEXT NOT NULL DEFAULT '[]',
    proposed_by TEXT NOT NULL,
    proposed_at INTEGER NOT NULL,
    reviewed_by TEXT,
    reviewed_at INTEGER,
    note TEXT,
    statement TEXT,
    UNIQUE(skill, number)
);
CREATE TABLE IF NOT EXISTS srv_skill_grants(
    skill TEXT NOT NULL,
    scope TEXT NOT NULL,
    target TEXT NOT NULL,
    granted_by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(skill, scope, target)
);
CREATE TABLE IF NOT EXISTS srv_skill_usage(
    skill TEXT NOT NULL,
    version TEXT NOT NULL,
    account TEXT NOT NULL,
    run TEXT,
    via TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_skill_usage_skill ON srv_skill_usage(skill, at);
"#;

/// Where the company's Skills space is kept.
const SPACE_KEY: &str = "skills_space";
/// Most of a diff that goes into a review post.
const MAX_DIFF: usize = 100 * 1024;

// MARK: Who is asking

/// Whom skills are served to: the caller, or the Apprentice of a live run
/// the caller can see; and the spaces whose grants count.
struct Viewer {
    account: String,
    agent: bool,
    run: Option<String>,
    spaces: Vec<String>,
}

fn is_agent(s: &Store, account: &str) -> Result<bool> {
    Ok(s.account(account)?.is_some_and(|a| a.agent))
}

fn handle(s: &Store, account: &str) -> String {
    s.person(account).map(|p| p.handle).unwrap_or_default()
}

fn viewer(s: &Store, caller: &str, run: Option<&str>, space: Option<&str>) -> Result<Viewer> {
    if let Some(run) = run.filter(|r| !r.is_empty()) {
        let r: Option<(String, String, String)> = s
            .conn()
            .query_row(
                "SELECT space, agent, state FROM runs WHERE id = ?1",
                [run],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (rspace, agent, state) = r.context("not found: no such run")?;
        ensure!(s.role(&rspace, caller)?.is_some(), "not found: no such run");
        ensure!(
            matches!(state.as_str(), "queued" | "running" | "needs_approval"),
            "forbidden: that run has ended"
        );
        if let Some(sp) = space {
            ensure!(sp == rspace, "forbidden: that run is in another space");
        }
        return Ok(Viewer {
            agent: is_agent(s, &agent)?,
            account: agent,
            run: Some(run.to_string()),
            spaces: vec![rspace],
        });
    }
    let spaces = match space.filter(|x| !x.is_empty()) {
        Some(sp) => {
            ensure!(s.role(sp, caller)?.is_some(), "not found: no such space");
            vec![sp.to_string()]
        }
        None => {
            let mut q = s
                .conn()
                .prepare("SELECT space FROM members WHERE account = ?1")?;
            let v = q
                .query_map([caller], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            v
        }
    };
    Ok(Viewer {
        account: caller.to_string(),
        agent: is_agent(s, caller)?,
        run: None,
        spaces,
    })
}

fn granted(s: &Store, v: &Viewer, skill: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_skill_grants g WHERE g.skill = ?1 AND (g.scope = 'company'
            OR (g.scope = 'account' AND g.target = ?2)
            OR (g.scope = 'space' AND g.target IN (SELECT value FROM json_each(?3)))))",
        params![skill, v.account, serde_json::to_string(&v.spaces)?],
        |r| r.get(0),
    )?)
}

/// A person who may approve versions reviewed in `space`: an Artisan
/// (reviewer) or space admin there, or a Maester.
fn can_review(s: &Store, account: &str, space: &str) -> Result<bool> {
    if is_agent(s, account)? {
        return Ok(false);
    }
    Ok(matches!(
        s.role(space, account)?.as_deref(),
        Some("reviewer" | "admin" | "owner")
    ) || library::is_maester(s, account)?)
}

/// Members of the review space and Maesters may read drafts.
fn can_read_drafts(s: &Store, account: &str, space: &str) -> Result<bool> {
    Ok(s.role(space, account)?.is_some() || library::is_maester(s, account)?)
}

// MARK: Rows

#[derive(Clone)]
struct Skill {
    id: String,
    name: String,
    description: String,
    current: Option<String>,
    archived: bool,
}

fn skill_by(s: &Store, key: &str) -> Result<Option<Skill>> {
    Ok(s.conn()
        .query_row(
            "SELECT id, name, description, current, archived FROM srv_skills WHERE id = ?1 OR name = ?1",
            [key],
            |r| {
                Ok(Skill {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    description: r.get(2)?,
                    current: r.get(3)?,
                    archived: r.get(4)?,
                })
            },
        )
        .optional()?)
}

#[derive(Clone)]
struct Version {
    id: String,
    skill: String,
    number: i64,
    digest: String,
    description: String,
    files: BTreeMap<String, String>,
    entries: Vec<FileEntry>,
    bytes: i64,
    status: String,
    base: Option<String>,
    merge_of: Vec<String>,
    space: String,
    post: String,
    scan: Vec<Finding>,
    proposed_by: String,
    proposed_at: i64,
    reviewed_by: Option<String>,
    reviewed_at: Option<i64>,
    note: Option<String>,
    statement: Option<SkillStatement>,
}

const VERSION_COLS: &str = "id, skill, number, digest, description, files, entries, bytes, status, base, merge_of, space, post, scan,
     proposed_by, proposed_at, reviewed_by, reviewed_at, note, statement";

fn version_row(r: &rusqlite::Row) -> rusqlite::Result<Version> {
    let j = |i: usize| -> rusqlite::Result<String> { r.get(i) };
    Ok(Version {
        id: r.get(0)?,
        skill: r.get(1)?,
        number: r.get(2)?,
        digest: r.get(3)?,
        description: r.get(4)?,
        files: serde_json::from_str(&j(5)?).unwrap_or_default(),
        entries: serde_json::from_str(&j(6)?).unwrap_or_default(),
        bytes: r.get(7)?,
        status: r.get(8)?,
        base: r.get(9)?,
        merge_of: serde_json::from_str(&j(10)?).unwrap_or_default(),
        space: r.get(11)?,
        post: r.get(12)?,
        scan: serde_json::from_str(&j(13)?).unwrap_or_default(),
        proposed_by: r.get(14)?,
        proposed_at: r.get(15)?,
        reviewed_by: r.get(16)?,
        reviewed_at: r.get(17)?,
        note: r.get(18)?,
        statement: r
            .get::<_, Option<String>>(19)?
            .and_then(|t| serde_json::from_str(&t).ok()),
    })
}

fn version(s: &Store, id: &str) -> Result<Option<Version>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {VERSION_COLS} FROM srv_skill_versions WHERE id = ?1"),
            [id],
            version_row,
        )
        .optional()?)
}

fn versions_of(s: &Store, skill: &str) -> Result<Vec<Version>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {VERSION_COLS} FROM srv_skill_versions WHERE skill = ?1 ORDER BY number DESC"
    ))?;
    let v = q
        .query_map([skill], version_row)?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

fn executable(entries: &[FileEntry]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e.executable)
        .map(|e| e.path.clone())
        .collect()
}

// MARK: Review posts

fn cut(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut i = max.saturating_sub(1);
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    format!("{}…", &s[..i])
}

fn state_label(status: &str) -> &'static str {
    match status {
        "approved" => "Approved",
        "rejected" => "Sent back",
        _ => "Waiting for review",
    }
}

fn card(name: &str, v: &Version, base_number: Option<i64>) -> Card {
    let kb = (v.bytes as f64 / 1024.0).ceil() as i64;
    let runs = executable(&v.entries);
    let mut fields = vec![
        CardField {
            label: "State".into(),
            value: state_label(&v.status).into(),
        },
        CardField {
            label: "Skill".into(),
            value: name.into(),
        },
        CardField {
            label: "Version".into(),
            value: format!("{} ({})", v.number, v.id),
        },
        CardField {
            label: "Changes".into(),
            value: match (base_number, v.merge_of.is_empty()) {
                (Some(b), true) => format!("version {b}"),
                (None, true) => "New skill".into(),
                (b, false) => format!(
                    "Merges {}{}",
                    v.merge_of.len(),
                    b.map(|b| format!(" into version {b}")).unwrap_or_default()
                ),
            },
        },
        CardField {
            label: "Files".into(),
            value: format!("{} ({kb} KB)", v.entries.len()),
        },
        CardField {
            label: "Runs code".into(),
            value: if runs.is_empty() {
                "No".into()
            } else {
                cut(&runs.join(", "), 480)
            },
        },
        CardField {
            label: "Firewall".into(),
            value: if v.scan.is_empty() {
                "Clean".into()
            } else {
                let kinds: BTreeSet<&str> = v.scan.iter().map(|f| f.kind.as_str()).collect();
                cut(
                    &format!(
                        "{} warning(s): {}",
                        v.scan.len(),
                        kinds.into_iter().collect::<Vec<_>>().join(", ")
                    ),
                    480,
                )
            },
        },
        CardField {
            label: "Digest".into(),
            value: v.digest.chars().take(23).collect(),
        },
    ];
    if let Some(n) = &v.note {
        fields.push(CardField {
            label: "Note".into(),
            value: cut(n, 480),
        });
    }
    let actions = if v.status == "proposed" {
        vec![
            CardAction {
                id: "approve".into(),
                label: "Approve".into(),
                action: "skill_review".into(),
                params: json!({"version": v.id, "decision": "approve"}),
            },
            CardAction {
                id: "reject".into(),
                label: "Send back".into(),
                action: "skill_review".into(),
                params: json!({"version": v.id, "decision": "reject"}),
            },
        ]
    } else {
        vec![]
    };
    Card {
        kind: "skill".into(),
        title: cut(&format!("Skill {name}, version {}", v.number), 200),
        fields,
        actions,
    }
}

/// A line diff (longest common subsequence) with three lines of context.
fn diff_text(path: &str, old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a.len() * b.len() > 1_500_000 {
        return format!(
            "--- a/{path}\n+++ b/{path}\n(too large to compare line by line: {} lines → {} lines)\n",
            a.len(),
            b.len()
        );
    }
    let (n, m) = (a.len(), b.len());
    let mut l = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            l[i * (m + 1) + j] = if a[i] == b[j] {
                l[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                l[(i + 1) * (m + 1) + j].max(l[i * (m + 1) + j + 1])
            };
        }
    }
    let mut ops: Vec<(char, &str)> = vec![];
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            ops.push((' ', a[i]));
            i += 1;
            j += 1;
        } else if i < n && (j == m || l[(i + 1) * (m + 1) + j] >= l[i * (m + 1) + j + 1]) {
            // Removals before additions, as unified diffs show them.
            ops.push(('-', a[i]));
            i += 1;
        } else {
            ops.push(('+', b[j]));
            j += 1;
        }
    }
    let changed: Vec<usize> = (0..ops.len()).filter(|&k| ops[k].0 != ' ').collect();
    if changed.is_empty() {
        return String::new();
    }
    let near = |k: usize| changed.iter().any(|&c| c.abs_diff(k) <= 3);
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    let mut gap = false;
    for (k, (op, line)) in ops.iter().enumerate() {
        if *op != ' ' || near(k) {
            if gap {
                out.push_str("@@\n");
                gap = false;
            }
            out.push_str(&format!("{op}{line}\n"));
        } else {
            gap = true;
        }
    }
    out
}

fn diff_all(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>) -> String {
    let paths: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut out = String::new();
    for p in paths {
        let o = old.get(p).map(String::as_str).unwrap_or("");
        let n = new.get(p).map(String::as_str).unwrap_or("");
        if o != n {
            out.push_str(&diff_text(p, o, n));
        }
    }
    out
}

fn review_body(
    s: &Store,
    name: &str,
    v: &Version,
    base: Option<&Version>,
    merged: &[String],
) -> String {
    let who = handle(s, &v.proposed_by);
    let mut b = format!(
        "**Skill proposal: {name}**, version {}{}\n\n{}\n\nProposed by @{who}. Version `{}`, digest `{}`.\n",
        v.number,
        base.map(|b| format!(" (changes version {})", b.number))
            .unwrap_or_else(|| " (new skill)".into()),
        v.description,
        v.id,
        v.digest
    );
    if !merged.is_empty() {
        b.push_str(&format!(
            "\nOn approval this replaces {}, which are retired and whose grants move here.\n",
            merged
                .iter()
                .map(|m| format!("**{m}**"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(n) = &v.note {
        b.push_str(&format!("\n> {n}\n"));
    }
    let runs = executable(&v.entries);
    if !runs.is_empty() {
        b.push_str(&format!(
            "\n**Runs code:** {}. Agents may execute these; read them closely.\n",
            runs.iter()
                .map(|p| format!("`{p}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !v.scan.is_empty() {
        b.push_str("\n**Prompt firewall warnings** (this text reaches agents; approving needs a note saying why it's safe):\n");
        for f in v.scan.iter().take(30) {
            b.push_str(&format!(
                "- `{}` line {}: {} — “{}”\n",
                f.path,
                f.line,
                f.kind,
                f.excerpt.replace('`', "'")
            ));
        }
    }
    let empty = BTreeMap::new();
    let mut diff = diff_all(base.map(|b| &b.files).unwrap_or(&empty), &v.files);
    if diff.len() > MAX_DIFF {
        diff = format!(
            "{}\n…(cut; read every file with skill)\n",
            cut(&diff, MAX_DIFF)
        );
    }
    let fence = if diff.contains("````") {
        "`````"
    } else if diff.contains("```") {
        "````"
    } else {
        "```"
    };
    b.push_str(&format!(
        "\n{fence}diff\n{diff}{fence}\n\nAn Artisan or Maester who didn't propose it approves with the card's button or `skill_review`."
    ));
    b
}

impl Server {
    fn skill_comment(&self, s: &mut Store, space: &str, post: &str, body: String) -> Result<()> {
        self.wf_apply(
            s,
            space,
            Op::CommentCreate {
                comment: new_id("c"),
                post: post.into(),
                parent: None,
                body,
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: None,
            },
        )
    }

    fn skill_card(&self, s: &mut Store, v: &Version) -> Result<()> {
        let name: String = s.conn().query_row(
            "SELECT name FROM srv_skills WHERE id = ?1",
            [&v.skill],
            |r| r.get(0),
        )?;
        let base = match &v.base {
            Some(b) => version(s, b)?.map(|b| b.number),
            None => None,
        };
        let c = card(&name, v, base);
        self.wf_apply(
            s,
            &v.space,
            Op::PostEdit {
                post: v.post.clone(),
                title: None,
                body: None,
                card: Some(c),
            },
        )
    }

    /// The company's Skills space, made on first use: open, so anyone can
    /// join; server admins and Maesters review there as admins.
    fn skills_space(&self, s: &mut Store, actor: &str) -> Result<String> {
        let known = s.meta_get(SPACE_KEY)?.filter(|sp| {
            s.conn()
                .query_row("SELECT 1 FROM spaces WHERE id = ?1", [sp], |_| Ok(()))
                .optional()
                .ok()
                .flatten()
                .is_some()
        });
        let space = match known {
            Some(sp) => sp,
            None => {
                let sp = new_id("s");
                self.wf_apply(
                    s,
                    &sp,
                    Op::SpaceCreate {
                        name: "Skills".into(),
                        topic: "The team's skills for agents: proposals, reviews and tidying"
                            .into(),
                        space_kind: blastfurnace_proto::SpaceKind::Open,
                        project: false,
                        e2ee: false,
                    },
                )?;
                let mut keepers: Vec<String> = {
                    let mut q = s
                        .conn()
                        .prepare("SELECT id FROM srv_accounts WHERE admin = 1")?;
                    let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                    v
                };
                keepers.extend(library::maesters(s)?);
                keepers.sort();
                keepers.dedup();
                for k in keepers {
                    if k == self.bot.account || s.account(&k)?.is_none() {
                        continue;
                    }
                    let role = if is_agent(s, &k)? {
                        Role::Agent
                    } else {
                        Role::Admin
                    };
                    self.wf_apply(s, &sp, Op::MemberSet { account: k, role })?;
                }
                s.meta_set(SPACE_KEY, &sp)?;
                sp
            }
        };
        if s.role(&space, actor)?.is_none() {
            let role = if is_agent(s, actor)? {
                Role::Agent
            } else {
                Role::Member
            };
            self.wf_apply(
                s,
                &space,
                Op::MemberSet {
                    account: actor.into(),
                    role,
                },
            )?;
        }
        Ok(space)
    }
}

// MARK: Actions

pub fn propose(
    srv: &Server,
    s: &mut Store,
    actor: &str,
    files: &BTreeMap<String, String>,
    space: Option<&str>,
    merge_of: &[String],
    note: Option<&str>,
) -> Result<Value> {
    let checked = skill::check(files)?;
    // The firewall: secrets are refused outright; text that tries to steer
    // an agent is flagged for the reviewer and kept with the version.
    let scan = crate::guard::check_skill(files)?;
    let name = checked.front.name.clone();
    let existing = skill_by(s, &name)?;
    let mut merged_ids = vec![];
    let mut merged_names = vec![];
    for m in merge_of {
        let k = skill_by(s, m.trim())?.with_context(|| format!("not found: no skill {m}"))?;
        ensure!(
            k.name != name,
            "invalid: a skill can't be merged into itself"
        );
        ensure!(!k.archived, "invalid: {} is already retired", k.name);
        if !merged_ids.contains(&k.id) {
            merged_ids.push(k.id);
            merged_names.push(k.name);
        }
    }
    let vid = skill::version_id(&name, &checked.digest);
    if let Some(v) = version(s, &vid)? {
        match v.status.as_str() {
            "proposed" => {
                return Ok(json!({"skill": v.skill, "name": name, "version": v.id, "number": v.number, "status": v.status,
                                 "post": v.post, "space": v.space, "digest": v.digest, "existing": true}))
            }
            "approved" if existing.as_ref().and_then(|k| k.current.as_ref()) == Some(&v.id) => {
                bail!("invalid: nothing changed; that's the approved version {}", v.number)
            }
            "approved" => bail!(
                "invalid: those files are version {} of {name}; roll back to it with skill_rollback",
                v.number
            ),
            _ => bail!("invalid: those exact files were sent back as version {}; change them first", v.number),
        }
    }
    let space = match space.filter(|x| !x.is_empty()) {
        Some(sp) => {
            ensure!(
                matches!(s.role(sp, actor)?.as_deref(), Some(r) if r != "guest"),
                "not found: no such space"
            );
            ensure!(
                s.role(sp, &srv.bot.account)?.is_some(),
                "add @furnace to the space as an agent first, so it can post the review"
            );
            sp.to_string()
        }
        None => srv.skills_space(s, actor)?,
    };
    let now = now_ms();
    let skill_id = existing
        .as_ref()
        .map_or_else(|| new_id("sk"), |k| k.id.clone());
    let base = existing
        .as_ref()
        .and_then(|k| k.current.clone())
        .map(|c| version(s, &c))
        .transpose()?
        .flatten();
    let number: i64 = s.conn().query_row(
        "SELECT COALESCE(MAX(number), 0) + 1 FROM srv_skill_versions WHERE skill = ?1",
        [&skill_id],
        |r| r.get(0),
    )?;
    let note = note
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| crate::guard::clean(s, &cut(n, 2000)))
        .transpose()?;
    let post = new_id("p");
    let mut v = Version {
        id: vid.clone(),
        skill: skill_id.clone(),
        number,
        digest: checked.digest.clone(),
        description: checked.front.description.clone(),
        files: files.clone(),
        entries: checked.entries.clone(),
        bytes: checked.bytes as i64,
        status: "proposed".into(),
        base: base.as_ref().map(|b| b.id.clone()),
        merge_of: merged_ids.clone(),
        space: space.clone(),
        post: post.clone(),
        scan,
        proposed_by: actor.into(),
        proposed_at: now,
        reviewed_by: None,
        reviewed_at: None,
        note: None,
        statement: None,
    };
    let mut body = review_body(s, &name, &v, base.as_ref(), &merged_names);
    if let Some(n) = &note {
        body = body.replacen("\n\nProposed by", &format!("\n\n> {n}\n\nProposed by"), 1);
    }
    let c = card(&name, &v, base.as_ref().map(|b| b.number));
    srv.wf_apply(
        s,
        &space,
        Op::PostCreate {
            post: post.clone(),
            title: cut(
                &format!(
                    "Skill {}: {name} v{number}",
                    if base.is_some() || !merged_ids.is_empty() {
                        "change"
                    } else {
                        "proposal"
                    }
                ),
                300,
            ),
            body,
            post_type: PostType::Change,
            no_bump: false,
            card: Some(c),
        },
    )?;
    v.note = None;
    if existing.is_none() {
        s.conn().execute(
            "INSERT INTO srv_skills(id, name, description, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![skill_id, name, checked.front.description, actor, now],
        )?;
    }
    s.conn().execute(
        "INSERT INTO srv_skill_versions(id, skill, number, digest, description, files, entries, bytes, status, base, merge_of, space, post, scan, proposed_by, proposed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'proposed', ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![v.id, v.skill, v.number, v.digest, v.description, serde_json::to_string(&v.files)?, serde_json::to_string(&v.entries)?,
                v.bytes, v.base, serde_json::to_string(&v.merge_of)?, v.space, v.post, serde_json::to_string(&v.scan)?, actor, now],
    )?;
    db::audit(
        s,
        actor,
        "skill_proposed",
        &format!("{name} v{number} {vid} flagged={}", v.scan.len()),
    )?;
    Ok(json!({
        "skill": skill_id, "name": name, "version": vid, "number": number, "status": "proposed",
        "post": post, "space": space, "digest": v.digest, "base": v.base,
        "flagged": v.scan, "executable": executable(&v.entries), "merge_of": merged_names,
    }))
}

pub fn review(
    srv: &Server,
    s: &mut Store,
    actor: &str,
    vid: &str,
    approve: bool,
    note: Option<&str>,
    post: Option<&str>,
) -> Result<Value> {
    let mut v = version(s, vid)?.context("not found: no such skill version")?;
    if let Some(p) = post {
        // A card button always runs on its own post: it must be this version's.
        ensure!(
            p == v.post,
            "forbidden: that card isn't this version's review"
        );
    }
    ensure!(
        !is_agent(s, actor)?,
        "forbidden: a person reviews skills; Apprentices can't approve them"
    );
    ensure!(
        can_review(s, actor, &v.space)?,
        "forbidden: an Artisan (reviewer) or admin of the review space, or a Maester, reviews skills"
    );
    ensure!(
        v.proposed_by != actor,
        "forbidden: someone other than its proposer reviews it"
    );
    ensure!(
        v.status == "proposed",
        "invalid: version {} was already {}",
        v.number,
        state_label(&v.status).to_lowercase()
    );
    let k = skill_by(s, &v.skill)?.context("not found")?;
    let note = note
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| crate::guard::clean(s, &cut(n, 2000)))
        .transpose()?;
    let now = now_ms();
    let who = handle(s, actor);
    if approve {
        ensure!(
            v.base == k.current,
            "invalid: stale: the approved version changed since this was proposed; propose it again so the diff is against what's served"
        );
        ensure!(
            v.scan.is_empty() || note.is_some(),
            "invalid: the prompt firewall flagged this version; approve with a note saying why it's safe"
        );
        let st = SkillStatement {
            company: String::new(),
            skill: k.id.clone(),
            name: k.name.clone(),
            version: v.id.clone(),
            number: v.number,
            description: v.description.clone(),
            digest: v.digest.clone(),
            files: v.entries.clone(),
            approved_by: actor.into(),
            approved_at: now,
            key: String::new(),
            sig: String::new(),
        }
        .sign(&crate::dht::company_key(s)?);
        s.conn().execute(
            "UPDATE srv_skill_versions SET status = 'approved', reviewed_by = ?2, reviewed_at = ?3, note = ?4, statement = ?5 WHERE id = ?1",
            params![v.id, actor, now, note, serde_json::to_string(&st)?],
        )?;
        s.conn().execute(
            "UPDATE srv_skills SET current = ?2, description = ?3, archived = 0, merged_into = NULL, updated_at = ?4 WHERE id = ?1",
            params![k.id, v.id, v.description, now],
        )?;
        for m in &v.merge_of {
            s.conn().execute(
                "INSERT OR IGNORE INTO srv_skill_grants(skill, scope, target, granted_by, at)
                 SELECT ?2, scope, target, ?3, ?4 FROM srv_skill_grants WHERE skill = ?1",
                params![m, k.id, actor, now],
            )?;
            s.conn().execute(
                "UPDATE srv_skills SET archived = 1, merged_into = ?2, updated_at = ?3 WHERE id = ?1",
                params![m, k.id, now],
            )?;
        }
        v.status = "approved".into();
    } else {
        s.conn().execute(
            "UPDATE srv_skill_versions SET status = 'rejected', reviewed_by = ?2, reviewed_at = ?3, note = ?4 WHERE id = ?1",
            params![v.id, actor, now, note],
        )?;
        v.status = "rejected".into();
    }
    v.note = note.clone();
    srv.skill_card(s, &v)?;
    let msg = if approve {
        format!(
            "@{who} approved **{}** version {}. It's signed and served to everyone it's granted to.{}",
            k.name,
            v.number,
            note.as_deref()
                .map(|n| format!("\n\n> {n}"))
                .unwrap_or_default()
        )
    } else {
        format!(
            "@{who} sent **{}** version {} back: {}",
            k.name,
            v.number,
            note.as_deref().unwrap_or("see the thread")
        )
    };
    srv.skill_comment(s, &v.space, &v.post, msg)?;
    db::audit(
        s,
        actor,
        if approve {
            "skill_approved"
        } else {
            "skill_rejected"
        },
        &format!("{} v{} {}", k.name, v.number, v.id),
    )?;
    Ok(
        json!({"skill": k.id, "name": k.name, "version": v.id, "number": v.number, "status": v.status}),
    )
}

fn summary(k: &Skill, v: Option<&Version>) -> Value {
    json!({
        "id": k.id, "name": k.name, "description": k.description,
        "version": v.map(|v| v.id.clone()), "number": v.map(|v| v.number),
        "digest": v.map(|v| v.digest.clone()),
        "files": v.map(|v| v.entries.len()),
        "executable": v.map(|v| executable(&v.entries)),
    })
}

/// Skills the caller (or a run's Apprentice) may use: with `served`, or for
/// agents, only approved versions granted to them; otherwise also the
/// skills a person reviews or keeps, with drafts waiting.
pub fn list(
    s: &Store,
    caller: &str,
    run: Option<&str>,
    space: Option<&str>,
    served: bool,
) -> Result<Value> {
    let v = viewer(s, caller, run, space)?;
    let maester = !v.agent && library::is_maester(s, &v.account)?;
    let skills: Vec<Skill> = {
        let mut q = s.conn().prepare(
            "SELECT id, name, description, current, archived FROM srv_skills ORDER BY name",
        )?;
        let r = q
            .query_map([], |r| {
                Ok(Skill {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    description: r.get(2)?,
                    current: r.get(3)?,
                    archived: r.get(4)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        r
    };
    let mut out = vec![];
    for k in skills {
        let g = granted(s, &v, &k.id)?;
        let cur = match &k.current {
            Some(c) => version(s, c)?,
            None => None,
        };
        if served || v.agent || v.run.is_some() {
            if g && !k.archived {
                if let Some(c) = &cur {
                    out.push(summary(&k, Some(c)));
                }
            }
            continue;
        }
        let pending: Vec<Version> = versions_of(s, &k.id)?
            .into_iter()
            .filter(|x| x.status == "proposed")
            .filter(|x| can_read_drafts(s, &v.account, &x.space).unwrap_or(false))
            .collect();
        if !(g || maester || !pending.is_empty()) {
            continue;
        }
        let mut row = summary(&k, cur.as_ref());
        row["granted"] = json!(g);
        row["archived"] = json!(k.archived);
        row["pending"] =
            json!(pending
            .iter()
            .map(|p| json!({"version": p.id, "number": p.number, "post": p.post, "space": p.space,
                            "proposed_by": handle(s, &p.proposed_by), "flagged": p.scan.len()}))
            .collect::<Vec<_>>());
        if maester {
            row["grants"] = grants_of(s, &k.id)?;
        }
        out.push(row);
    }
    Ok(json!(out))
}

fn grants_of(s: &Store, skill: &str) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT g.scope, g.target, COALESCE(sp.name, a.handle, '') FROM srv_skill_grants g
         LEFT JOIN spaces sp ON g.scope = 'space' AND sp.id = g.target
         LEFT JOIN accounts a ON g.scope = 'account' AND a.id = g.target
         WHERE g.skill = ?1 ORDER BY g.scope, g.target",
    )?;
    let v: Vec<Value> = q
        .query_map([skill], |r| {
            Ok(json!({"scope": r.get::<_, String>(0)?, "target": r.get::<_, String>(1)?, "label": r.get::<_, String>(2)?}))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

/// One skill with its files. Agents and runs get the approved version only;
/// a person may name a draft they review. A served fetch is counted.
#[allow(clippy::too_many_arguments)]
pub fn fetch(
    s: &Store,
    caller: &str,
    key: &str,
    want: Option<&str>,
    run: Option<&str>,
    space: Option<&str>,
    via: Option<&str>,
) -> Result<Value> {
    let v = viewer(s, caller, run, space)?;
    let k = skill_by(s, key)?.context("not found: no such skill")?;
    let g = granted(s, &v, &k.id)? && !k.archived;
    let agentish = v.agent || v.run.is_some();
    let ver = match want.filter(|w| !w.is_empty()) {
        Some(w) => {
            let x = version(s, w)?
                .filter(|x| x.skill == k.id)
                .context("not found: no such version of that skill")?;
            if agentish {
                ensure!(
                    k.current.as_deref() == Some(x.id.as_str()),
                    "forbidden: agents get the approved version only"
                );
            }
            x
        }
        None => match &k.current {
            Some(c) => version(s, c)?.context("not found")?,
            None => bail!("not found: {} has no approved version yet", k.name),
        },
    };
    let served = ver.status == "approved" && k.current.as_deref() == Some(ver.id.as_str()) && g;
    if !served {
        ensure!(
            !agentish,
            "not found: {} isn't granted here, or has no approved version",
            k.name
        );
        let may = can_read_drafts(s, &v.account, &ver.space)?
            || (ver.status == "approved" && g)
            || library::is_maester(s, &v.account)?;
        ensure!(may, "not found: no such skill");
    }
    if served {
        let via = if v.run.is_some() {
            "run"
        } else if v.agent {
            "agent"
        } else {
            match via {
                Some("sync") => "sync",
                Some("pull") => "pull",
                _ => "person",
            }
        };
        s.conn().execute(
            "INSERT INTO srv_skill_usage(skill, version, account, run, via, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![k.id, ver.id, v.account, v.run, via, now_ms()],
        )?;
    }
    Ok(json!({
        "id": k.id, "name": k.name, "description": ver.description, "version": ver.id, "number": ver.number,
        "status": ver.status, "current": k.current.as_deref() == Some(ver.id.as_str()), "served": served,
        "digest": ver.digest, "files": ver.files, "entries": ver.entries, "executable": executable(&ver.entries),
        "statement": ver.statement, "flagged": ver.scan, "post": ver.post, "space": ver.space,
    }))
}

pub fn versions(s: &Store, caller: &str, key: &str) -> Result<Value> {
    let k = skill_by(s, key)?.context("not found: no such skill")?;
    let v = viewer(s, caller, None, None)?;
    let all = versions_of(s, &k.id)?;
    let ok = granted(s, &v, &k.id)?
        || library::is_maester(s, caller)?
        || all
            .iter()
            .any(|x| s.role(&x.space, caller).ok().flatten().is_some());
    ensure!(ok && !v.agent, "not found: no such skill");
    let rows: Vec<Value> = all
        .iter()
        .map(|x| {
            json!({
                "version": x.id, "number": x.number, "status": x.status, "digest": x.digest,
                "current": k.current.as_deref() == Some(x.id.as_str()), "base": x.base,
                "proposed_by": handle(s, &x.proposed_by), "proposed_at": x.proposed_at,
                "reviewed_by": x.reviewed_by.as_deref().map(|r| handle(s, r)), "reviewed_at": x.reviewed_at,
                "note": x.note, "post": x.post, "space": x.space, "flagged": x.scan.len(),
                "files": x.entries.len(), "executable": executable(&x.entries),
            })
        })
        .collect();
    Ok(
        json!({"skill": k.id, "name": k.name, "current": k.current, "archived": k.archived, "versions": rows}),
    )
}

/// Serves an earlier approved version again. Its signature still holds.
pub fn rollback(srv: &Server, s: &mut Store, actor: &str, key: &str, to: &str) -> Result<Value> {
    let k = skill_by(s, key)?.context("not found: no such skill")?;
    let to = version(s, to)?
        .filter(|x| x.skill == k.id)
        .or_else(|| {
            to.parse::<i64>().ok().and_then(|n| {
                versions_of(s, &k.id)
                    .ok()?
                    .into_iter()
                    .find(|x| x.number == n)
            })
        })
        .context("not found: no such version of that skill")?;
    ensure!(
        !is_agent(s, actor)?
            && (library::is_maester(s, actor)? || can_review(s, actor, &to.space)?),
        "forbidden: a Maester, or an Artisan of the review space, rolls skills back"
    );
    ensure!(
        to.status == "approved",
        "invalid: only an approved version can be served"
    );
    ensure!(
        k.archived || k.current.as_deref() != Some(to.id.as_str()),
        "invalid: version {} is already the one served",
        to.number
    );
    let from = k
        .current
        .as_deref()
        .and_then(|c| version(s, c).ok().flatten());
    s.conn().execute(
        "UPDATE srv_skills SET current = ?2, description = ?3, archived = 0, updated_at = ?4 WHERE id = ?1",
        params![k.id, to.id, to.description, now_ms()],
    )?;
    let who = handle(s, actor);
    srv.skill_comment(
        s,
        &to.space,
        &to.post,
        format!(
            "@{who} rolled **{}** back to version {}{}; it's served again.",
            k.name,
            to.number,
            from.as_ref()
                .map(|f| format!(" (from version {})", f.number))
                .unwrap_or_default()
        ),
    )?;
    db::audit(
        s,
        actor,
        "skill_rollback",
        &format!("{} v{} {}", k.name, to.number, to.id),
    )?;
    Ok(
        json!({"skill": k.id, "name": k.name, "version": to.id, "number": to.number, "from": from.map(|f| f.number)}),
    )
}

/// Grants or revokes: to the whole company (Maesters), a space (its admins,
/// or Maesters) or a named account such as an Apprentice (Maesters).
pub fn grant(
    s: &mut Store,
    actor: &str,
    key: &str,
    scope: &str,
    target: Option<&str>,
    on: bool,
) -> Result<Value> {
    let k = skill_by(s, key)?.context("not found: no such skill")?;
    ensure!(!is_agent(s, actor)?, "forbidden: a person grants skills");
    let maester = library::is_maester(s, actor)?;
    let target = match scope {
        "company" => {
            ensure!(
                maester,
                "forbidden: a Maester or Master Smith grants a skill to the whole company"
            );
            String::new()
        }
        "space" => {
            let sp = target.context("invalid: which space?")?;
            ensure!(
                s.role(sp, actor)?.is_some() || maester,
                "not found: no such space"
            );
            ensure!(
                maester || matches!(s.role(sp, actor)?.as_deref(), Some("admin" | "owner")),
                "forbidden: a space admin or a Maester grants skills to a space"
            );
            sp.to_string()
        }
        "account" => {
            ensure!(
                maester,
                "forbidden: a Maester grants skills to named Apprentices"
            );
            let h = target.context("invalid: whom?")?;
            match s.account(h)? {
                Some(a) => a.id,
                None => {
                    s.account_by_handle(h)?
                        .context("not found: no such account")?
                        .id
                }
            }
        }
        _ => bail!("invalid: grant to the company, a space or an account"),
    };
    if on {
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_skill_grants(skill, scope, target, granted_by, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![k.id, scope, target, actor, now_ms()],
        )?;
    } else {
        s.conn().execute(
            "DELETE FROM srv_skill_grants WHERE skill = ?1 AND scope = ?2 AND target = ?3",
            params![k.id, scope, target],
        )?;
    }
    db::audit(
        s,
        actor,
        if on { "skill_granted" } else { "skill_revoked" },
        &format!("{} {scope} {target}", k.name),
    )?;
    Ok(json!({"skill": k.id, "name": k.name, "grants": grants_of(s, &k.id)?}))
}

fn words(t: &str) -> BTreeSet<String> {
    t.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_lowercase)
        .collect()
}

/// The data the Maester tidies with: per skill, how often it's fetched and
/// by how many accounts, whether it's unused or stale, and pairs that look
/// like duplicates.
pub fn usage(s: &Store, actor: &str, days: i64) -> Result<Value> {
    ensure!(
        library::is_maester(s, actor)?,
        "forbidden: the Maesters and Master Smiths read skill usage"
    );
    let days = days.clamp(1, 3650);
    let now = now_ms();
    let since = now - days * 86_400_000;
    let mut rows = vec![];
    let mut texts: Vec<(String, String, BTreeSet<String>)> = vec![];
    let skills: Vec<Skill> = {
        let mut q = s.conn().prepare(
            "SELECT id, name, description, current, archived FROM srv_skills WHERE archived = 0 AND current IS NOT NULL ORDER BY name",
        )?;
        let r = q
            .query_map([], |r| {
                Ok(Skill {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    description: r.get(2)?,
                    current: r.get(3)?,
                    archived: r.get(4)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        r
    };
    for k in &skills {
        let cur = version(s, k.current.as_deref().unwrap_or(""))?.context("lost version")?;
        let (uses, recent, last, accounts): (i64, i64, Option<i64>, i64) = s.conn().query_row(
            "SELECT count(*), COALESCE(SUM(at >= ?2), 0), MAX(at), count(DISTINCT account) FROM srv_skill_usage WHERE skill = ?1",
            params![k.id, since],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let by_via: BTreeMap<String, i64> = {
            let mut q = s.conn().prepare(
                "SELECT via, count(*) FROM srv_skill_usage WHERE skill = ?1 GROUP BY via",
            )?;
            let m = q
                .query_map([&k.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            m
        };
        let approved_at = cur.reviewed_at.unwrap_or(cur.proposed_at);
        let grants = grants_of(s, &k.id)?;
        rows.push(json!({
            "id": k.id, "name": k.name, "description": k.description, "version": cur.id, "number": cur.number,
            "approved_at": approved_at, "uses": uses, "uses_recent": recent, "last_used": last,
            "accounts": accounts, "by_via": by_via, "grants": grants,
            "unused": uses == 0,
            "stale": recent == 0 && approved_at < since,
            "ungranted": grants.as_array().is_none_or(|a| a.is_empty()),
        }));
        let md = cur.files.get(skill::SKILL_MD).cloned().unwrap_or_default();
        texts.push((
            k.name.clone(),
            cur.digest.clone(),
            words(&format!("{} {md}", k.description)),
        ));
    }
    let mut dups = vec![];
    for i in 0..texts.len() {
        for j in i + 1..texts.len() {
            let (a, da, wa) = &texts[i];
            let (b, db_, wb) = &texts[j];
            if da == db_ {
                dups.push(json!({"a": a, "b": b, "why": "same files", "similarity": 1.0}));
                continue;
            }
            let inter = wa.intersection(wb).count() as f64;
            let union = wa.union(wb).count().max(1) as f64;
            let sim = inter / union;
            if sim >= 0.5 {
                dups.push(json!({"a": a, "b": b, "why": "similar text", "similarity": (sim * 100.0).round() / 100.0}));
            }
        }
    }
    Ok(json!({"days": days, "now": now, "skills": rows, "duplicates": dups}))
}

/// Asks for the library to be tidied: a Request post in the Skills space
/// with the usage report, and, given an Apprentice, a run for it on a node.
pub fn curate(
    srv: &Server,
    s: &mut Store,
    actor: &str,
    agent: Option<&str>,
    days: i64,
) -> Result<Value> {
    let report = usage(s, actor, days)?;
    let space = srv.skills_space(s, actor)?;
    let mut body = format!(
        "**Tidy the skill library**\n\nUsage over the last {} days. Propose merges with `skill_propose` and `merge_of` (they're reviewed like any change), \
         and ask a Maester to revoke grants of skills nobody uses. Nothing changes until a reviewer approves it.\n\n| Skill | Version | Uses ({}d) | All uses | Accounts | Flags |\n|---|---|---|---|---|---|\n",
        report["days"], report["days"]
    );
    for r in report["skills"].as_array().into_iter().flatten() {
        let mut flags = vec![];
        for f in ["unused", "stale", "ungranted"] {
            if r[f] == true {
                flags.push(f);
            }
        }
        body.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            r["name"].as_str().unwrap_or(""),
            r["number"],
            r["uses_recent"],
            r["uses"],
            r["accounts"],
            flags.join(", ")
        ));
    }
    let dups = report["duplicates"].as_array().cloned().unwrap_or_default();
    if !dups.is_empty() {
        body.push_str("\n**Possible duplicates**\n");
        for d in &dups {
            body.push_str(&format!(
                "- {} and {}: {} ({})\n",
                d["a"].as_str().unwrap_or(""),
                d["b"].as_str().unwrap_or(""),
                d["why"].as_str().unwrap_or(""),
                d["similarity"]
            ));
        }
    }
    let post = new_id("p");
    srv.wf_apply(
        s,
        &space,
        Op::PostCreate {
            post: post.clone(),
            title: "Tidy the skill library".into(),
            body: cut(&body, blastfurnace_proto::MAX_BODY - 1024),
            post_type: PostType::Request,
            no_bump: false,
            card: None,
        },
    )?;
    let mut asked = None;
    if let Some(h) = agent
        .map(|a| a.trim_start_matches('@'))
        .filter(|h| !h.is_empty())
    {
        let a = s
            .account_by_handle(h)?
            .context("not found: no such agent")?;
        ensure!(a.agent, "invalid: @{h} isn't an agent");
        if s.role(&space, &a.id)?.is_none() {
            srv.wf_apply(
                s,
                &space,
                Op::MemberSet {
                    account: a.id.clone(),
                    role: Role::Agent,
                },
            )?;
        }
        let node: Option<String> = s
            .conn()
            .query_row("SELECT device FROM nodes WHERE space = ?1 AND accepting = 1 ORDER BY updated_at DESC LIMIT 1", [&space], |r| r.get(0))
            .optional()?;
        let node = node.context(
            "invalid: no node is taking work in the Skills space, so no Apprentice can tidy it yet",
        )?;
        let comment = new_id("c");
        srv.wf_apply(
            s,
            &space,
            Op::CommentCreate {
                comment: comment.clone(),
                post: post.clone(),
                parent: None,
                body: format!("@{h} please tidy the skill library: read `skill_usage`, then propose merges with `skill_propose` (merge_of) for review."),
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: None,
            },
        )?;
        srv.wf_apply(
            s,
            &space,
            Op::RunSet {
                run: new_id("r"),
                post: post.clone(),
                request_comment: Some(comment),
                agent: a.id,
                state: RunState::Queued,
                steps: vec![],
                summary: Some("Tidy the skill library".into()),
                result_comment: None,
                node: Some(node),
            },
        )?;
        asked = Some(h.to_string());
    }
    db::audit(s, actor, "skill_curate", &post)?;
    Ok(json!({"post": post, "space": space, "asked": asked, "report": report}))
}

// MARK: HTTP

use crate::{auth, blocking, ApiResult};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/skills", get(get_list).post(post_propose))
        // `_` is in no skill name and no id, so these can't clash with one.
        .route("/v1/skills/_usage", get(get_usage))
        .route("/v1/skills/_curate", post(post_curate))
        .route("/v1/skills/{id}", get(get_one))
        .route("/v1/skills/{id}/versions", get(get_versions))
        .route("/v1/skills/{id}/review", post(post_review))
        .route("/v1/skills/{id}/rollback", post(post_rollback))
        .route("/v1/skills/{id}/grants", post(post_grant))
}

#[derive(Deserialize)]
struct ListQ {
    run: Option<String>,
    space: Option<String>,
    served: Option<bool>,
}

async fn get_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                list(
                    s,
                    &a.account,
                    q.run.as_deref(),
                    q.space.as_deref(),
                    q.served.unwrap_or(false),
                )
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct OneQ {
    version: Option<String>,
    run: Option<String>,
    space: Option<String>,
    via: Option<String>,
}

async fn get_one(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<OneQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                fetch(
                    s,
                    &a.account,
                    &id,
                    q.version.as_deref(),
                    q.run.as_deref(),
                    q.space.as_deref(),
                    q.via.as_deref(),
                )
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct Propose {
    files: BTreeMap<String, String>,
    space: Option<String>,
    #[serde(default)]
    merge_of: Vec<String>,
    note: Option<String>,
}

async fn post_propose(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<Propose>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            propose(
                &s2,
                s,
                &a.account,
                &b.files,
                b.space.as_deref(),
                &b.merge_of,
                b.note.as_deref(),
            )
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct Review {
    decision: String,
    note: Option<String>,
    post: Option<String>,
}

async fn post_review(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(version): Path<String>,
    Json(b): Json<Review>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let approve = match b.decision.as_str() {
        "approve" => true,
        "reject" => false,
        _ => {
            return Err(crate::ApiError(
                axum::http::StatusCode::BAD_REQUEST,
                "invalid: decision is approve or reject".into(),
            ))
        }
    };
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            review(
                &s2,
                s,
                &a.account,
                &version,
                approve,
                b.note.as_deref(),
                b.post.as_deref(),
            )
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn get_versions(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| versions(s, &a.account, &id))).await?,
    ))
}

#[derive(Deserialize)]
struct Rollback {
    version: String,
}

async fn post_rollback(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Rollback>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out =
        blocking(move || s2.with_store(|s| rollback(&s2, s, &a.account, &id, &b.version))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct Grant {
    scope: String,
    target: Option<String>,
    on: Option<bool>,
}

async fn post_grant(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Grant>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                grant(
                    s,
                    &a.account,
                    &id,
                    &b.scope,
                    b.target.as_deref(),
                    b.on.unwrap_or(true),
                )
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct UsageQ {
    days: Option<i64>,
}

async fn get_usage(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<UsageQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| usage(s, &a.account, q.days.unwrap_or(30)))).await?,
    ))
}

#[derive(Deserialize)]
struct Curate {
    agent: Option<String>,
    days: Option<i64>,
}

async fn post_curate(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Curate>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| curate(&s2, s, &a.account, b.agent.as_deref(), b.days.unwrap_or(30)))
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_show_changed_lines_with_context() {
        let d = diff_text(
            "SKILL.md",
            "a\nb\nc\nd\ne\nf\ng\nh\ni\n",
            "a\nb\nc\nd\nE\nf\ng\nh\ni\n",
        );
        assert!(d.contains("-e\n+E\n"), "{d}");
        assert!(d.starts_with("--- a/SKILL.md\n+++ b/SKILL.md\n"));
        assert!(!d.contains(" a\n"), "{d}");
        assert_eq!(diff_text("x", "same", "same"), "");
        let added = diff_all(
            &BTreeMap::new(),
            &BTreeMap::from([("n.md".into(), "hi".into())]),
        );
        assert!(added.contains("+hi"));
    }
}
