// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Database schema and migrations.

use anyhow::Result;
use rusqlite::Connection;

const MIGRATIONS: &[&str] = &[
    // 1: everything
    r#"
CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);

-- The ordered log. seq is the host's sequence number.
CREATE TABLE events(
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    space TEXT NOT NULL,
    author TEXT NOT NULL,
    kind TEXT NOT NULL,
    json TEXT NOT NULL,
    received INTEGER NOT NULL,
    -- content erased after a delete; the signature no longer covers it
    redacted INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX events_space ON events(space, seq);

CREATE TABLE accounts(
    id TEXT PRIMARY KEY,
    handle TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    agent INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE devices(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    public TEXT NOT NULL,
    name TEXT NOT NULL,
    revoked INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX devices_account ON devices(account);

CREATE TABLE spaces(
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    topic TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL,
    project INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);

CREATE TABLE members(
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    role TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, account)
);
CREATE INDEX members_account ON members(account);

CREATE TABLE posts(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    author TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    post_type TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'open',
    answer TEXT,
    no_bump INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    edited_at INTEGER,
    seq INTEGER NOT NULL,
    activity_at INTEGER NOT NULL,
    activity_seq INTEGER NOT NULL,
    -- why the post is back on top: reply | run | answer | edit
    bump_kind TEXT,
    bump_author TEXT,
    bump_comment TEXT,
    branched_from_post TEXT,
    branched_from_comment TEXT,
    next_child INTEGER NOT NULL DEFAULT 0,
    comment_count INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX posts_feed ON posts(space, activity_seq DESC);
CREATE INDEX posts_activity ON posts(activity_seq DESC);

CREATE TABLE comments(
    id TEXT PRIMARY KEY,
    post TEXT NOT NULL,
    parent TEXT,
    path TEXT NOT NULL,
    depth INTEGER NOT NULL,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    kind TEXT NOT NULL,
    anchor TEXT,
    created_at INTEGER NOT NULL,
    edited_at INTEGER,
    seq INTEGER NOT NULL,
    next_child INTEGER NOT NULL DEFAULT 0,
    -- 0 live, 1 deleted, 2 moved away by a branch
    deleted INTEGER NOT NULL DEFAULT 0,
    copied_from TEXT
);
CREATE UNIQUE INDEX comments_path ON comments(post, path);
CREATE INDEX comments_parent ON comments(parent);
CREATE INDEX comments_seq ON comments(post, seq);

-- Earlier versions of edited posts and comments.
CREATE TABLE versions(
    target TEXT NOT NULL,
    seq INTEGER NOT NULL,
    title TEXT,
    body TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(target, seq)
);

CREATE TABLE branches(
    from_post TEXT NOT NULL,
    from_comment TEXT NOT NULL,
    new_post TEXT NOT NULL,
    mode TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(from_comment, new_post)
);

CREATE TABLE tasks(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    comment TEXT,
    title TEXT NOT NULL,
    owner TEXT,
    due INTEGER,
    status TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 0,
    labels TEXT NOT NULL DEFAULT '[]',
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX tasks_owner ON tasks(owner, status);
CREATE INDEX tasks_space ON tasks(space, status);

CREATE TABLE reactions(
    target TEXT NOT NULL,
    account TEXT NOT NULL,
    emoji TEXT NOT NULL,
    PRIMARY KEY(target, account, emoji)
);

CREATE TABLE runs(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    request_comment TEXT,
    agent TEXT NOT NULL,
    state TEXT NOT NULL,
    steps TEXT NOT NULL DEFAULT '[]',
    summary TEXT,
    result_comment TEXT,
    requested_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX runs_post ON runs(post);

-- @mentions, by lowercased handle.
CREATE TABLE mentions(
    source TEXT NOT NULL,
    post TEXT NOT NULL,
    handle TEXT NOT NULL,
    author TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(source, handle)
);
CREATE INDEX mentions_handle ON mentions(handle, seq);

-- People who wrote the post or a comment in it.
CREATE TABLE participants(
    post TEXT NOT NULL,
    account TEXT NOT NULL,
    PRIMARY KEY(post, account)
);
CREATE INDEX participants_account ON participants(account);

-- Per-account reading state. Local on clients; on the server it syncs
-- between an account's devices.
CREATE TABLE readstate(
    account TEXT NOT NULL,
    post TEXT NOT NULL,
    seen_seq INTEGER NOT NULL DEFAULT 0,
    followed INTEGER,
    snoozed_until INTEGER,
    PRIMARY KEY(account, post)
);

CREATE VIRTUAL TABLE fts USING fts5(
    target UNINDEXED, post UNINDEXED, space UNINDEXED, title, body,
    tokenize = 'trigram'
);
"#,
    // 2: nodes, machines that run agents, and where each run is placed.
    r#"
CREATE TABLE nodes(
    space TEXT NOT NULL,
    device TEXT NOT NULL,
    account TEXT NOT NULL,
    name TEXT NOT NULL,
    runners TEXT NOT NULL DEFAULT '[]',
    accepting INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, device)
);
ALTER TABLE runs ADD COLUMN node TEXT;
CREATE INDEX runs_node ON runs(node, state);
"#,
    // 3: lists (trackers) and their items.
    r#"
CREATE TABLE lists(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    columns TEXT NOT NULL DEFAULT '[]',
    view TEXT NOT NULL DEFAULT 'table',
    group_by TEXT,
    pinned TEXT NOT NULL DEFAULT '[]',
    archived INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX lists_space ON lists(space);
CREATE TABLE list_pins(list TEXT NOT NULL, target TEXT NOT NULL, PRIMARY KEY(list, target));
CREATE INDEX list_pins_target ON list_pins(target);
CREATE TABLE list_items(
    id TEXT PRIMARY KEY,
    list TEXT NOT NULL,
    vals TEXT NOT NULL DEFAULT '{}',
    position INTEGER NOT NULL DEFAULT 0,
    removed INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX list_items_list ON list_items(list, removed, position);
"#,
    // 4: server-driven cards on posts and comments.
    r#"
ALTER TABLE posts ADD COLUMN card TEXT;
ALTER TABLE comments ADD COLUMN card TEXT;
"#,
    // 5: task plans (start, milestones, dependencies) and goals.
    r#"
ALTER TABLE tasks ADD COLUMN start INTEGER;
ALTER TABLE tasks ADD COLUMN milestone INTEGER NOT NULL DEFAULT 0;
CREATE TABLE task_deps(
    task TEXT NOT NULL,
    depends_on TEXT NOT NULL,
    lag_days INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(task, depends_on)
);
CREATE INDEX task_deps_on ON task_deps(depends_on);
CREATE TABLE goals(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    target INTEGER,
    owner TEXT,
    status TEXT NOT NULL,
    progress INTEGER,
    archived INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX goals_space ON goals(space, archived);
CREATE TABLE goal_links(
    goal TEXT NOT NULL,
    target TEXT NOT NULL,
    -- task or post
    kind TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(goal, target)
);
CREATE INDEX goal_links_target ON goal_links(target);
"#,
    // 6: a redacted entry names the delete that redacted it, so replicas
    // can check it (spec §4.6); and redaction erases cards too. Entries
    // redacted before this find their delete: the first later one in the
    // space that names the item, or the post a comment is on.
    r#"
ALTER TABLE events ADD COLUMN redacted_by TEXT;
CREATE INDEX events_redacted_by ON events(redacted_by) WHERE redacted_by IS NOT NULL;
UPDATE events SET json = json_remove(json, '$.event.op.card') WHERE redacted = 1;
UPDATE events SET redacted_by = (
    SELECT d.id FROM events d
    WHERE d.kind = 'delete' AND d.space = events.space AND d.seq > events.seq
      AND json_extract(d.json, '$.event.op.target') IN (
          json_extract(events.json, '$.event.op.post'),
          json_extract(events.json, '$.event.op.comment'),
          (SELECT c.post FROM comments c WHERE c.id = json_extract(events.json, '$.event.op.comment')))
    ORDER BY d.seq LIMIT 1)
WHERE redacted = 1;
"#,
    // 7: Forge Floor (`floor`): a run's review by who asked, the artifacts
    // it reported, and newest-activity order across spaces.
    r#"
ALTER TABLE runs ADD COLUMN review TEXT;
ALTER TABLE runs ADD COLUMN review_by TEXT;
ALTER TABLE runs ADD COLUMN review_note TEXT;
ALTER TABLE runs ADD COLUMN review_at INTEGER;
ALTER TABLE runs ADD COLUMN artifacts TEXT NOT NULL DEFAULT '[]';
CREATE INDEX runs_seq ON runs(seq);
CREATE INDEX runs_requested_by ON runs(requested_by, state);
"#,
];

pub fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);")?;
    let current: usize = conn
        .query_row("SELECT v FROM meta WHERE k = 'schema'", [], |r| {
            r.get::<_, String>(0)
        })
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO meta(k, v) VALUES ('schema', ?1) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [(i + 1).to_string()],
        )?;
        tx.commit()?;
    }
    e2ee(conn)
}

/// End-to-end encrypted spaces (feature `e2ee`): the MLS epoch the host is
/// at, and the devices whose leaves are in the group. Kept out of the
/// numbered migrations (whose numbers other features use) and applied when
/// missing, so it can land in any order with them.
fn e2ee(conn: &Connection) -> Result<()> {
    let has: bool = conn.query_row(
        "SELECT count(*) FROM pragma_table_info('spaces') WHERE name = 'e2ee'",
        [],
        |r| r.get::<_, i64>(0),
    )? > 0;
    if !has {
        conn.execute_batch(
            "ALTER TABLE spaces ADD COLUMN e2ee INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE spaces ADD COLUMN mls_epoch INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mls_roster(
            space TEXT NOT NULL,
            device TEXT NOT NULL,
            account TEXT NOT NULL,
            seq INTEGER NOT NULL,
            PRIMARY KEY(space, device)
        );",
    )?;
    Ok(())
}
