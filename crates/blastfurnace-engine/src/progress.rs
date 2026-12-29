// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Task lists (feature `tasks.lists`), hill charts (`hills`), gauges
//! (`gauges`) and boosts (`boosts`).
//!
//! A hill and a gauge are people's own judgement, so each move is kept with
//! who made it and why; what a chart shows is its latest move. A move holds
//! the whole hill as it was then, names too, so its history reads right
//! after pieces are renamed or taken off.
//!
//! What an integration brings from another tool carries an
//! [`Origin`]: whose it was, and when. Someone without an account is kept
//! as `name:` and their name, which [`Store::person`] reads.

use crate::origin::{brought, may_bring, origin_json, whose, Brought};
use crate::{Person, Store};
use anyhow::{anyhow, bail, ensure, Result};
use blastfurnace_proto::origin::Origin;
use blastfurnace_proto::progress::{Health, MAX_ITEMS};
use blastfurnace_proto::Op;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// A hill nobody has touched for this long is asked about.
pub const HILL_STALE_MS: i64 = 14 * 86_400_000;
/// Hills nobody has touched for this long leave the page of all hills.
pub const HILL_OLD_MS: i64 = 90 * 86_400_000;

/// Who sends an op, and what they may do.
pub(crate) struct Author<'a> {
    pub me: &'a str,
    /// This store is the host.
    pub host: bool,
    /// The host, or a replica of a space with roles: permissions count.
    pub strict: bool,
    pub write: bool,
    pub agent: bool,
    /// `manage.posts` and `manage.space`.
    pub posts: bool,
    pub space: bool,
    pub e2ee: bool,
}

impl Author<'_> {
    fn chk(&self, ok: bool, why: &str) -> Result<()> {
        ensure!(ok || !self.strict, "forbidden: {why}");
        Ok(())
    }

    /// Only integrations say that something was someone else's.
    pub fn origin(&self, from: Option<&Origin>) -> Result<()> {
        may_bring(from, self.agent, self.strict)
    }
}

fn same_space(c: &Connection, table: &str, id: &str, space: &str) -> Result<Option<bool>> {
    let s: Option<String> = c
        .query_row(
            &format!("SELECT space FROM {table} WHERE id = ?1"),
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(s.map(|s| s == space))
}

/// `id` names a row of `table` in `space`. A replica may not hold it (a
/// partner linked from a later day), and takes the host's word.
fn must(c: &Connection, a: &Author, table: &str, id: &str, space: &str, what: &str) -> Result<()> {
    match same_space(c, table, id, space)? {
        Some(true) => Ok(()),
        Some(false) => bail!("invalid: the {what} is in another space"),
        None => {
            ensure!(!a.host, "invalid: no such {what}");
            Ok(())
        }
    }
}

/// The post an update is talked about on.
fn thread(c: &Connection, a: &Author, post: Option<&str>, space: &str) -> Result<()> {
    post.map(|p| must(c, a, "posts", p, space, "post"))
        .transpose()?;
    Ok(())
}

/// One piece of a hill as a move keeps it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Dot {
    pub item: String,
    pub name: String,
    pub position: u8,
    /// Where it was before this move.
    pub was: u8,
}

const ITEM_NAME: &str = "coalesce(CASE i.kind
      WHEN 'task' THEN (SELECT title FROM tasks WHERE id = i.ref)
      WHEN 'list' THEN (SELECT name FROM task_lists WHERE id = i.ref)
      ELSE (SELECT name FROM project_versions WHERE id = i.ref) END, '')";

pub(crate) fn apply(
    c: &Connection,
    seq: i64,
    space: &str,
    ts: i64,
    a: &Author,
    op: &Op,
) -> Result<()> {
    match op {
        Op::TaskListSet {
            list,
            name,
            note,
            color,
            parent,
            position,
            post,
            archived,
            removed,
        } => {
            a.chk(a.write, "you can't change task lists in this space")?;
            ensure!(
                !a.e2ee,
                "e2ee: task lists aren't available in end-to-end encrypted spaces yet"
            );
            let known = same_space(c, "task_lists", list, space)?;
            ensure!(
                known != Some(false),
                "the task list belongs to another space"
            );
            if *removed {
                ensure!(known.is_some() || !a.host, "not found: no such task list");
                c.execute(
                    "UPDATE task_lists SET parent = NULL WHERE parent = ?1",
                    [list],
                )?;
                c.execute("DELETE FROM task_places WHERE list = ?1", [list])?;
                c.execute(
                    "UPDATE hill_items SET removed = 1 WHERE space = ?1 AND kind = 'list' AND ref = ?2",
                    params![space, list],
                )?;
                c.execute("DELETE FROM task_lists WHERE id = ?1", [list])?;
                return Ok(());
            }
            if let Some(p) = parent {
                must(c, a, "task_lists", p, space, "task list")?;
                let deep: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM task_lists WHERE id = ?1 AND parent IS NOT NULL)
                         OR EXISTS(SELECT 1 FROM task_lists WHERE parent = ?2)",
                    params![p, list],
                    |r| r.get(0),
                )?;
                ensure!(
                    !deep || !a.host,
                    "invalid: a group can't hold groups of its own"
                );
            }
            thread(c, a, post.as_deref(), space)?;
            c.execute(
                "INSERT INTO task_lists(id, space, name, note, color, parent, position, post, archived,
                                        created_by, created_at, updated_at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, note = excluded.note, color = excluded.color,
                   parent = excluded.parent, position = excluded.position, post = excluded.post,
                   archived = excluded.archived, updated_at = excluded.updated_at, seq = excluded.seq",
                params![list, space, name.trim(), note, color, parent, position, post, archived, a.me, ts, seq],
            )?;
        }
        Op::TaskPlace {
            task,
            list,
            position,
        } => {
            a.chk(a.write, "you can't change tasks in this space")?;
            must(c, a, "tasks", task, space, "task")?;
            match list {
                Some(l) => {
                    must(c, a, "task_lists", l, space, "task list")?;
                    c.execute(
                        "INSERT INTO task_places(task, list, position) VALUES (?1, ?2, ?3)
                         ON CONFLICT(task) DO UPDATE SET list = excluded.list, position = excluded.position",
                        params![task, l, position],
                    )?;
                }
                None => {
                    c.execute("DELETE FROM task_places WHERE task = ?1", [task])?;
                }
            }
        }
        Op::HillSet {
            item,
            task,
            list,
            version,
            removed,
        } => {
            a.chk(a.write, "you can't change this space's hill chart")?;
            ensure!(
                !a.e2ee,
                "e2ee: hill charts aren't available in end-to-end encrypted spaces yet"
            );
            let (kind, table, what, id) = match (task, list, version) {
                (Some(t), ..) => ("task", "tasks", "task", t),
                (_, Some(l), _) => ("list", "task_lists", "task list", l),
                (.., Some(v)) => ("version", "project_versions", "version", v),
                _ => bail!("a piece of a hill is a task, a task list or a version"),
            };
            let known = same_space(c, "hill_items", item, space)?;
            ensure!(known != Some(false), "the piece is on another hill");
            if !removed {
                must(c, a, table, id, space, what)?;
                let (twice, many): (bool, i64) = c.query_row(
                    "SELECT coalesce(sum(kind = ?2 AND ref = ?3), 0) > 0, count(*) FROM hill_items
                     WHERE space = ?1 AND removed = 0 AND id != ?4",
                    params![space, kind, id, item],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                ensure!(!twice || !a.host, "invalid: that is on the hill already");
                ensure!(
                    many < MAX_ITEMS as i64 || !a.host,
                    "invalid: a hill has at most {MAX_ITEMS} pieces"
                );
            }
            // Taken off and put back, a piece is where it was.
            c.execute(
                "INSERT INTO hill_items(id, space, kind, ref, position, moved_at, removed, created_at, seq)
                 VALUES (?1, ?2, ?3, ?4, 0, NULL, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET removed = excluded.removed, seq = excluded.seq",
                params![item, space, kind, id, removed, ts, seq],
            )?;
        }
        Op::HillMove {
            update,
            positions,
            note,
            post,
            from,
        } => {
            a.chk(a.write, "you can't change this space's hill chart")?;
            a.origin(from.as_ref())?;
            ensure!(
                !a.e2ee,
                "e2ee: hill charts aren't available in end-to-end encrypted spaces yet"
            );
            thread(c, a, post.as_deref(), space)?;
            if again(
                c,
                "hill_updates",
                update,
                space,
                a,
                note,
                post.as_deref(),
                ts,
            )? {
                return Ok(());
            }
            ensure!(
                !positions.is_empty() || !a.host,
                "invalid: say what moved, and where to"
            );
            let at = from.as_ref().map_or(ts, |o| o.at);
            for (item, to) in positions {
                let known = same_space(c, "hill_items", item, space)?;
                ensure!(
                    known == Some(true) || !a.host,
                    "invalid: {item} isn't on this hill"
                );
                // Moves brought in later from another tool don't undo one
                // made since.
                c.execute(
                    "UPDATE hill_items SET was = position, position = ?2, moved_at = ?3, moved_seq = ?4
                     WHERE id = ?1 AND space = ?5 AND (moved_at IS NULL OR moved_at <= ?3)",
                    params![item, to, at, seq, space],
                )?;
            }
            let dots: Vec<Dot> = c
                .prepare_cached(&format!(
                    "SELECT i.id, {ITEM_NAME}, i.position, CASE WHEN i.moved_seq = ?2 THEN i.was ELSE i.position END
                     FROM hill_items i WHERE i.space = ?1 AND i.removed = 0 ORDER BY i.created_at, i.id"
                ))?
                .query_map(params![space, seq], |r| {
                    Ok(Dot { item: r.get(0)?, name: r.get(1)?, position: r.get(2)?, was: r.get(3)? })
                })?
                .collect::<rusqlite::Result<_>>()?;
            c.execute(
                "INSERT INTO hill_updates(id, space, by, at, dots, note, post, origin, sent_by, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    update, space, whose(a.me, from.as_ref()), at, serde_json::to_string(&dots)?, note, post,
                    origin_json(a.me, from.as_ref()), a.me, seq
                ],
            )?;
        }
        Op::GaugeSet { on } => {
            a.chk(
                a.space || a.agent,
                "only space admins show or hide the gauge",
            )?;
            ensure!(
                !a.e2ee,
                "e2ee: gauges aren't available in end-to-end encrypted spaces yet"
            );
            c.execute(
                "INSERT INTO gauges(space, shown, seq) VALUES (?1, ?2, ?3)
                 ON CONFLICT(space) DO UPDATE SET shown = excluded.shown, seq = excluded.seq",
                params![space, on, seq],
            )?;
        }
        Op::GaugeMove {
            update,
            position,
            status,
            note,
            post,
            from,
        } => {
            a.chk(a.write, "you can't move this space's gauge")?;
            a.origin(from.as_ref())?;
            ensure!(
                !a.e2ee,
                "e2ee: gauges aren't available in end-to-end encrypted spaces yet"
            );
            thread(c, a, post.as_deref(), space)?;
            if again(
                c,
                "gauge_updates",
                update,
                space,
                a,
                note,
                post.as_deref(),
                ts,
            )? {
                return Ok(());
            }
            c.execute(
                "INSERT INTO gauge_updates(id, space, by, at, position, status, note, post, origin, sent_by, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    update, space, whose(a.me, from.as_ref()), from.as_ref().map_or(ts, |o| o.at), position,
                    status.name(), note, post, origin_json(a.me, from.as_ref()), a.me, seq
                ],
            )?;
        }
        Op::GaugeRemove { update } => {
            let Some((s, by)) = c
                .query_row(
                    "SELECT space, by FROM gauge_updates WHERE id = ?1 AND removed = 0",
                    [update],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            else {
                bail!("not found: no such gauge update");
            };
            ensure!(s == space, "not found: no such gauge update");
            a.chk(
                by == a.me || a.posts,
                "only its author or a moderator can take it back",
            )?;
            // Its row stays: sent again, it doesn't come back.
            c.execute(
                "UPDATE gauge_updates SET removed = 1, note = '', seq = ?2 WHERE id = ?1",
                params![update, seq],
            )?;
        }
        Op::BoostAdd {
            boost,
            target,
            text,
            from,
        } => {
            a.origin(from.as_ref())?;
            ensure!(target_of(c, target, space)?, "nothing to boost");
            if let Some((s, by, was)) = c
                .query_row(
                    "SELECT space, sent_by, target FROM boosts WHERE id = ?1",
                    [boost],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?
            {
                ensure!(
                    s == space && was == *target,
                    "the boost is on something else"
                );
                ensure!(by == a.me, "forbidden: only its author can change a boost");
                c.execute(
                    "UPDATE boosts SET text = ?2, seq = ?3 WHERE id = ?1 AND removed = 0",
                    params![boost, text, seq],
                )?;
                return Ok(());
            }
            c.execute(
                "INSERT INTO boosts(id, space, target, by, at, text, origin, sent_by, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    boost,
                    space,
                    target,
                    whose(a.me, from.as_ref()),
                    from.as_ref().map_or(ts, |o| o.at),
                    text,
                    origin_json(a.me, from.as_ref()),
                    a.me,
                    seq
                ],
            )?;
        }
        Op::BoostRemove { boost } => {
            let (s, by): (String, String) = c
                .query_row(
                    "SELECT space, by FROM boosts WHERE id = ?1 AND removed = 0",
                    [boost],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| anyhow!("not found: no such boost"))?;
            ensure!(s == space, "not found: no such boost");
            ensure!(
                by == a.me || a.posts,
                "forbidden: only its author or a moderator can take a boost back"
            );
            c.execute(
                "UPDATE boosts SET removed = 1, text = '', seq = ?2 WHERE id = ?1",
                params![boost, seq],
            )?;
        }
        _ => bail!("not an op about progress"),
    }
    Ok(())
}

/// Whether a post or comment of `space` is there to boost.
fn target_of(c: &Connection, target: &str, space: &str) -> Result<bool> {
    let row: Option<(String, bool)> = c
        .query_row(
            "SELECT space, deleted FROM posts WHERE id = ?1
             UNION ALL SELECT p.space, max(p.deleted, c.deleted) FROM comments c JOIN posts p ON p.id = c.post
               WHERE c.id = ?1",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.is_some_and(|(s, deleted)| s == space && !deleted))
}

/// An update sent again: its note changes, and where it is talked about if
/// it wasn't anywhere yet. What it said of the project stays.
#[allow(clippy::too_many_arguments)]
fn again(
    c: &Connection,
    table: &str,
    id: &str,
    space: &str,
    a: &Author,
    note: &str,
    post: Option<&str>,
    ts: i64,
) -> Result<bool> {
    let old: Option<(String, String, String, bool)> = c
        .query_row(
            &format!("SELECT space, sent_by, note, post IS NULL FROM {table} WHERE id = ?1"),
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((s, by, was, bare)) = old else {
        return Ok(false);
    };
    ensure!(s == space, "the update belongs to another space");
    // Whoever wants to talk about it may give it a post.
    ensure!(
        by == a.me || (bare && post.is_some() && note == was),
        "forbidden: only its author can change an update"
    );
    let gone = if table == "gauge_updates" {
        " AND removed = 0"
    } else {
        ""
    };
    c.execute(
        &format!(
            "UPDATE {table} SET note = ?2, post = coalesce(post, ?3),
               edited_at = CASE WHEN ?4 THEN ?5 ELSE edited_at END WHERE id = ?1{gone}"
        ),
        params![id, note, post, was != note, ts],
    )?;
    Ok(true)
}

// MARK: Reading

/// How many of some tasks are done; cancelled ones aren't counted.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct TaskSum {
    pub total: i64,
    pub done: i64,
}

/// A task list as apps show it.
#[derive(Debug, Clone, Serialize)]
pub struct TaskListRow {
    pub id: String,
    pub space: String,
    pub name: String,
    pub note: String,
    pub color: String,
    /// The list it is a group in.
    pub parent: Option<String>,
    pub position: i64,
    pub post: Option<String>,
    pub archived: bool,
    /// Its own tasks, and those of its groups.
    pub tasks: TaskSum,
    /// Its piece on the hill, when it is there.
    pub hill: Option<String>,
    pub created_by: Person,
    pub updated_at: i64,
}

/// A piece of the hill as apps show it.
#[derive(Debug, Clone, Serialize)]
pub struct HillItem {
    pub id: String,
    /// `task`, `list` or `version`, and which one.
    pub kind: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub name: String,
    pub color: String,
    pub position: u8,
    /// Null until it is first moved.
    pub moved_at: Option<i64>,
    pub tasks: TaskSum,
}

#[derive(Debug, Clone, Serialize)]
pub struct HillUpdate {
    pub id: String,
    pub by: Person,
    pub at: i64,
    pub note: String,
    pub edited_at: Option<i64>,
    /// The post it is talked about on, and how many comments it has.
    pub post: Option<String>,
    pub comments: i64,
    pub dots: Vec<Dot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brought: Option<Brought>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hill {
    pub space: String,
    pub space_name: String,
    pub items: Vec<HillItem>,
    pub updated_at: Option<i64>,
    /// Pieces are still under way and nobody has moved one for two weeks.
    pub stale: bool,
    pub latest: Option<HillUpdate>,
    pub updates: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GaugeUpdate {
    pub id: String,
    pub by: Person,
    pub at: i64,
    pub position: u8,
    /// `on_track`, `at_risk` or `off_track`.
    pub status: String,
    pub note: String,
    pub edited_at: Option<i64>,
    pub post: Option<String>,
    pub comments: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brought: Option<Brought>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Gauge {
    pub space: String,
    pub space_name: String,
    /// Shown: projects show theirs unless it is switched off, other spaces
    /// only once it is switched on or moved.
    pub on: bool,
    pub latest: Option<GaugeUpdate>,
    pub updates: i64,
}

/// A few words about a post or comment.
#[derive(Debug, Clone, Serialize)]
pub struct Boost {
    pub id: String,
    pub by: Person,
    pub at: i64,
    pub text: String,
    pub mine: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brought: Option<Brought>,
}

/// A boost someone got.
#[derive(Debug, Clone, Serialize)]
pub struct BoostGot {
    #[serde(flatten)]
    pub boost: Boost,
    pub space: String,
    pub post: String,
    pub post_title: String,
    /// The comment, when it isn't the post itself.
    pub comment: Option<String>,
    /// The first words of what was boosted.
    pub about: String,
}

const COMMENTS: &str = "(SELECT count(*) FROM comments x WHERE x.post = u.post AND x.deleted = 0)";

impl Store {
    /// The spaces whose hill and hours the viewer may see: guests don't.
    fn sees_plans(&self, space: &str, viewer: &str) -> Result<()> {
        let role = self.role(space, viewer)?;
        ensure!(role.is_some(), "not found: no such space");
        ensure!(
            role.as_deref() != Some("guest"),
            "forbidden: guests don't see this"
        );
        Ok(())
    }

    fn list_sum(&self, list: &str) -> Result<TaskSum> {
        Ok(self
            .conn()
            .prepare_cached(
                "SELECT count(*), coalesce(sum(t.status = 'done'), 0) FROM task_places p
             JOIN task_lists l ON l.id = p.list JOIN tasks t ON t.id = p.task
             WHERE (l.id = ?1 OR l.parent = ?1) AND t.status != 'cancelled'",
            )?
            .query_row([list], |r| {
                Ok(TaskSum {
                    total: r.get(0)?,
                    done: r.get(1)?,
                })
            })?)
    }

    /// The task lists of the viewer's spaces, groups after the list they
    /// are in. A group of an archived list is put away with it.
    pub fn task_lists(
        &self,
        viewer: &str,
        space: Option<&str>,
        archived: bool,
    ) -> Result<Vec<TaskListRow>> {
        if let Some(s) = space {
            ensure!(self.role(s, viewer)?.is_some(), "not found: no such space");
        }
        type R = (
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            i64,
            Option<String>,
            bool,
            Option<String>,
            String,
            i64,
        );
        let rows: Vec<R> = self
            .conn()
            .prepare_cached(
                "SELECT l.id, l.space, l.name, l.note, l.color, l.parent, l.position, l.post, l.archived,
                        (SELECT i.id FROM hill_items i WHERE i.space = l.space AND i.kind = 'list' AND i.ref = l.id AND i.removed = 0),
                        l.created_by, l.updated_at
                 FROM task_lists l JOIN members m ON m.space = l.space AND m.account = ?1
                 LEFT JOIN task_lists u ON u.id = l.parent
                 WHERE (?2 IS NULL OR l.space = ?2) AND (?3 OR (l.archived = 0 AND coalesce(u.archived, 0) = 0))
                 ORDER BY l.space, coalesce(u.position, l.position), coalesce(u.id, l.id), l.parent IS NOT NULL,
                          l.position, l.id",
            )?
            .query_map(params![viewer, space, archived], |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?,
                    r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(
                |(
                    id,
                    space,
                    name,
                    note,
                    color,
                    parent,
                    position,
                    post,
                    archived,
                    hill,
                    by,
                    updated_at,
                )| {
                    Ok(TaskListRow {
                        tasks: self.list_sum(&id)?,
                        created_by: self.person(&by)?,
                        id,
                        space,
                        name,
                        note,
                        color,
                        parent,
                        position,
                        post,
                        archived,
                        hill,
                        updated_at,
                    })
                },
            )
            .collect()
    }

    fn hill_items(&self, space: &str) -> Result<Vec<HillItem>> {
        let mut items: Vec<HillItem> = self
            .conn()
            .prepare_cached(&format!(
                "SELECT i.id, i.kind, i.ref, {ITEM_NAME}, i.position, i.moved_at,
                        coalesce((SELECT color FROM task_lists WHERE id = i.ref AND i.kind = 'list'), '')
                 FROM hill_items i WHERE i.space = ?1 AND i.removed = 0 ORDER BY i.created_at, i.id"
            ))?
            .query_map([space], |r| {
                Ok(HillItem {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    reference: r.get(2)?,
                    name: r.get(3)?,
                    position: r.get(4)?,
                    moved_at: r.get(5)?,
                    color: r.get(6)?,
                    tasks: TaskSum::default(),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        for i in &mut items {
            i.tasks = match i.kind.as_str() {
                "list" => self.list_sum(&i.reference)?,
                k => {
                    let by = if k == "task" { "parent" } else { "version" };
                    self.conn().query_row(
                        &format!(
                            "SELECT count(*), coalesce(sum(status = 'done'), 0) FROM tasks
                             WHERE {by} = ?1 AND space = ?2 AND status != 'cancelled'"
                        ),
                        params![i.reference, space],
                        |r| {
                            Ok(TaskSum {
                                total: r.get(0)?,
                                done: r.get(1)?,
                            })
                        },
                    )?
                }
            };
        }
        Ok(items)
    }

    /// Moves of a space's hill, newest first, before `before` (ms) if given.
    pub fn hill_history(
        &self,
        viewer: &str,
        space: &str,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<HillUpdate>> {
        self.sees_plans(space, viewer)?;
        type R = (
            String,
            String,
            i64,
            String,
            String,
            Option<i64>,
            Option<String>,
            i64,
            Option<String>,
        );
        let rows: Vec<R> = self
            .conn()
            .prepare_cached(&format!(
                "SELECT u.id, u.by, u.at, u.dots, u.note, u.edited_at, u.post, {COMMENTS}, u.origin
                 FROM hill_updates u WHERE u.space = ?1 AND (?2 IS NULL OR u.at < ?2)
                 ORDER BY u.at DESC, u.seq DESC LIMIT ?3"
            ))?
            .query_map(params![space, before, limit.min(500) as i64], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(
                |(id, by, at, dots, note, edited_at, post, comments, origin)| {
                    Ok(HillUpdate {
                        by: self.person(&by)?,
                        dots: serde_json::from_str(&dots).unwrap_or_default(),
                        brought: brought(origin),
                        id,
                        at,
                        note,
                        edited_at,
                        post,
                        comments,
                    })
                },
            )
            .collect()
    }

    /// A space's hill chart as it is now.
    pub fn hill(&self, viewer: &str, space: &str, now: i64) -> Result<Hill> {
        self.sees_plans(space, viewer)?;
        let items = self.hill_items(space)?;
        let latest = self.hill_history(viewer, space, None, 1)?.pop();
        let (space_name, updates, put): (String, i64, Option<i64>) = self.conn().query_row(
            "SELECT s.name, (SELECT count(*) FROM hill_updates WHERE space = s.id),
                    (SELECT min(created_at) FROM hill_items WHERE space = s.id AND removed = 0)
             FROM spaces s WHERE s.id = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let updated_at = latest.as_ref().map(|u| u.at);
        let since = updated_at.max(put);
        Ok(Hill {
            stale: items.iter().any(|i| i.position < 100)
                && since.is_some_and(|t| now - t > HILL_STALE_MS),
            space: space.into(),
            space_name,
            items,
            updated_at,
            latest,
            updates,
        })
    }

    /// Every hill the viewer sees, the freshest first. Those nobody has
    /// moved for three months are left out.
    pub fn hills(&self, viewer: &str, now: i64) -> Result<Vec<Hill>> {
        let spaces: Vec<String> = self
            .conn()
            .prepare_cached(
                "SELECT DISTINCT i.space FROM hill_items i JOIN spaces s ON s.id = i.space AND s.archived = 0
                 JOIN members m ON m.space = i.space AND m.account = ?1 AND m.role != 'guest'
                 WHERE i.removed = 0",
            )?
            .query_map([viewer], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = vec![];
        for s in spaces {
            let h = self.hill(viewer, &s, now)?;
            if h.updated_at.is_some_and(|t| now - t <= HILL_OLD_MS) {
                out.push(h);
            }
        }
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.space.cmp(&b.space)));
        Ok(out)
    }

    /// Updates of a space's gauge, newest first.
    pub fn gauge_history(
        &self,
        viewer: &str,
        space: &str,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<GaugeUpdate>> {
        ensure!(
            self.role(space, viewer)?.is_some(),
            "not found: no such space"
        );
        type R = (
            String,
            String,
            i64,
            u8,
            String,
            String,
            Option<i64>,
            Option<String>,
            i64,
            Option<String>,
        );
        let rows: Vec<R> = self
            .conn()
            .prepare_cached(&format!(
                "SELECT u.id, u.by, u.at, u.position, u.status, u.note, u.edited_at, u.post, {COMMENTS}, u.origin
                 FROM gauge_updates u WHERE u.space = ?1 AND u.removed = 0 AND (?2 IS NULL OR u.at < ?2)
                 ORDER BY u.at DESC, u.seq DESC LIMIT ?3"
            ))?
            .query_map(params![space, before, limit.min(500) as i64], |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?,
                    r.get(8)?, r.get(9)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(
                |(id, by, at, position, status, note, edited_at, post, comments, origin)| {
                    Ok(GaugeUpdate {
                        by: self.person(&by)?,
                        brought: brought(origin),
                        id,
                        at,
                        position,
                        status,
                        note,
                        edited_at,
                        post,
                        comments,
                    })
                },
            )
            .collect()
    }

    /// A space's gauge.
    pub fn gauge(&self, viewer: &str, space: &str) -> Result<Gauge> {
        let latest = self.gauge_history(viewer, space, None, 1)?.pop();
        let (space_name, project, shown, updates): (String, bool, Option<bool>, i64) =
            self.conn().query_row(
                "SELECT s.name, s.project AND NOT s.e2ee, (SELECT shown FROM gauges WHERE space = s.id),
                        (SELECT count(*) FROM gauge_updates WHERE space = s.id AND removed = 0)
                 FROM spaces s WHERE s.id = ?1",
                [space],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
        Ok(Gauge {
            on: shown.unwrap_or(project || latest.is_some()),
            space: space.into(),
            space_name,
            latest,
            updates,
        })
    }

    /// Every gauge that says something, those in trouble first.
    pub fn gauges(&self, viewer: &str) -> Result<Vec<Gauge>> {
        let spaces: Vec<String> = self
            .conn()
            .prepare_cached(
                "SELECT DISTINCT u.space FROM gauge_updates u JOIN spaces s ON s.id = u.space AND s.archived = 0
                 JOIN members m ON m.space = u.space AND m.account = ?1 WHERE u.removed = 0",
            )?
            .query_map([viewer], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = spaces
            .iter()
            .map(|s| self.gauge(viewer, s))
            .collect::<Result<Vec<_>>>()?;
        out.retain(|g| g.on && g.latest.is_some());
        let rank = |g: &Gauge| {
            let s = g.latest.as_ref().map_or("", |u| u.status.as_str());
            [Health::OffTrack, Health::AtRisk, Health::OnTrack]
                .iter()
                .position(|h| h.name() == s)
        };
        out.sort_by_cached_key(|g| (rank(g), g.space_name.to_lowercase(), g.space.clone()));
        Ok(out)
    }

    /// The boosts on a post or comment, oldest first.
    pub(crate) fn boosts_on(&self, viewer: &str, target: &str) -> Result<Vec<Boost>> {
        let rows: Vec<(String, String, i64, String, Option<String>)> = self
            .conn()
            .prepare_cached(
                "SELECT id, by, at, text, origin FROM boosts WHERE target = ?1 AND removed = 0 AND text != ''
                 ORDER BY at, seq",
            )?
            .query_map([target], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(id, by, at, text, origin)| {
                Ok(Boost {
                    mine: by == viewer,
                    by: self.person(&by)?,
                    brought: brought(origin),
                    id,
                    at,
                    text,
                })
            })
            .collect()
    }

    /// The space of a boost the viewer can see.
    pub fn boost_space(&self, viewer: &str, boost: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT b.space FROM boosts b JOIN members m ON m.space = b.space AND m.account = ?1
                 WHERE b.id = ?2 AND b.removed = 0",
                params![viewer, boost],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Boosts others gave to what the viewer wrote, newest first.
    pub fn boosts_received(
        &self,
        viewer: &str,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<BoostGot>> {
        type R = (
            String,
            String,
            i64,
            String,
            Option<String>,
            String,
            String,
            String,
            Option<String>,
            String,
        );
        let rows: Vec<R> = self
            .conn()
            .prepare_cached(
                "SELECT b.id, b.by, b.at, b.text, b.origin, b.space, p.id, p.title, c.id, coalesce(c.body, p.body)
                 FROM boosts b JOIN members m ON m.space = b.space AND m.account = ?1
                 LEFT JOIN comments c ON c.id = b.target AND c.deleted = 0
                 JOIN posts p ON p.id = coalesce(c.post, b.target) AND p.deleted = 0
                 WHERE b.removed = 0 AND b.text != '' AND coalesce(c.author, p.author) = ?1 AND b.by != ?1
                   AND (?2 IS NULL OR b.at < ?2)
                 ORDER BY b.at DESC, b.seq DESC LIMIT ?3",
            )?
            .query_map(params![viewer, before, limit.min(500) as i64], |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?,
                    r.get(8)?, r.get(9)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(
                |(id, by, at, text, origin, space, post, post_title, comment, about)| {
                    Ok(BoostGot {
                        boost: Boost {
                            by: self.person(&by)?,
                            brought: brought(origin),
                            mine: false,
                            id,
                            at,
                            text,
                        },
                        about: blastfurnace_proto::text::preview(&about, 140),
                        space,
                        post,
                        post_title,
                        comment,
                    })
                },
            )
            .collect()
    }
}
