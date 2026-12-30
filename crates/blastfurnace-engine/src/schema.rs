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
    // 8: end-to-end encrypted spaces (`e2ee`): the MLS epoch the host is
    // at, and the devices whose leaves are in each space's group.
    r#"
ALTER TABLE spaces ADD COLUMN e2ee INTEGER NOT NULL DEFAULT 0;
ALTER TABLE spaces ADD COLUMN mls_epoch INTEGER NOT NULL DEFAULT 0;
CREATE TABLE mls_roster(
    space TEXT NOT NULL,
    device TEXT NOT NULL,
    account TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, device)
);
"#,
    // 9: custom roles and permissions, moderation, custom emoji and
    // polls (features `roles`, `moderation`, `emoji`, `polls`).
    r#"
ALTER TABLE spaces ADD COLUMN slow_mode INTEGER NOT NULL DEFAULT 0;
CREATE TABLE roles(
    space TEXT NOT NULL,
    id TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    color TEXT,
    -- NULL for an override of a built-in role
    position INTEGER,
    mentionable INTEGER NOT NULL DEFAULT 0,
    allow TEXT NOT NULL DEFAULT '[]',
    deny TEXT NOT NULL DEFAULT '[]',
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, id)
);
CREATE TABLE role_members(
    space TEXT NOT NULL,
    role TEXT NOT NULL,
    account TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, role, account)
);
CREATE INDEX role_members_account ON role_members(space, account);
CREATE TABLE mod_timeouts(
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    until INTEGER NOT NULL,
    by TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, account)
);
CREATE TABLE mod_bans(
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    by TEXT NOT NULL,
    reason TEXT,
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, account)
);
CREATE TABLE mod_log(
    seq INTEGER PRIMARY KEY,
    space TEXT NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    account TEXT,
    reason TEXT,
    until INTEGER,
    seconds INTEGER,
    delete_hours INTEGER,
    at INTEGER NOT NULL
);
CREATE INDEX mod_log_space ON mod_log(space, seq);
CREATE TABLE emoji(
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    file TEXT NOT NULL,
    sticker INTEGER NOT NULL DEFAULT 0,
    by TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, name)
);
CREATE TABLE polls(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    author TEXT NOT NULL,
    question TEXT NOT NULL,
    options TEXT NOT NULL,
    multi INTEGER NOT NULL DEFAULT 0,
    anonymous INTEGER NOT NULL DEFAULT 0,
    closes_at INTEGER,
    results TEXT NOT NULL DEFAULT 'always',
    closed INTEGER NOT NULL DEFAULT 0,
    seq INTEGER NOT NULL
);
CREATE INDEX polls_post ON polls(post);
CREATE TABLE poll_votes(
    poll TEXT NOT NULL,
    account TEXT NOT NULL,
    choices TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(poll, account)
);
"#,
    // 10: time tracking and workload (features `time`, `workload`): task
    // estimates and the signed time entries.
    r#"
ALTER TABLE tasks ADD COLUMN estimate_minutes INTEGER;
CREATE TABLE time_entries(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    person TEXT NOT NULL,
    task TEXT,
    post TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    -- NULL while the timer runs
    minutes INTEGER,
    note TEXT NOT NULL DEFAULT '',
    -- a tombstone: deleted entries keep their row
    deleted INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX time_entries_space ON time_entries(space, started_at);
CREATE INDEX time_entries_person ON time_entries(person, started_at);
CREATE INDEX time_entries_task ON time_entries(task);
"#,
    // 11: profile pictures (feature `avatars`): the SHA-256 of the
    // account's picture, from the directory.
    r#"
ALTER TABLE accounts ADD COLUMN avatar TEXT;
"#,
    // 12: sprints (`sprints`): time boxes tasks are planned in. `carried`
    // counts the open tasks (and their estimate) a close handed on, so a
    // closed sprint's velocity still knows what was planned.
    r#"
CREATE TABLE sprints(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    start INTEGER NOT NULL,
    end_at INTEGER NOT NULL,
    goal TEXT NOT NULL DEFAULT '',
    closed INTEGER NOT NULL DEFAULT 0,
    closed_at INTEGER,
    carried INTEGER NOT NULL DEFAULT 0,
    carried_minutes INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX sprints_space ON sprints(space, start);
ALTER TABLE tasks ADD COLUMN sprint TEXT;
CREATE INDEX tasks_sprint ON tasks(sprint);
"#,
    // 13: custom task fields and statuses per space (`fields`). A task's
    // `status` stays its category, so done-ness reads the same everywhere.
    r#"
CREATE TABLE field_defs(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    type TEXT NOT NULL,
    options TEXT NOT NULL DEFAULT '[]',
    archived INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX field_defs_space ON field_defs(space);
CREATE TABLE status_defs(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    category TEXT NOT NULL,
    color TEXT NOT NULL DEFAULT '',
    position INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX status_defs_space ON status_defs(space);
ALTER TABLE tasks ADD COLUMN status_id TEXT;
ALTER TABLE tasks ADD COLUMN fields TEXT NOT NULL DEFAULT '{}';
CREATE INDEX tasks_status_id ON tasks(status_id);
"#,
    // 14: epics (`epics`): a task's kind, and the task it belongs to.
    r#"
ALTER TABLE tasks ADD COLUMN kind TEXT NOT NULL DEFAULT 'task';
ALTER TABLE tasks ADD COLUMN parent TEXT;
CREATE INDEX tasks_parent ON tasks(parent);
"#,
    // 15: repeating tasks (`recurring`): the rule, and for an occurrence
    // the series' first task and its number.
    r#"
ALTER TABLE tasks ADD COLUMN repeat TEXT;
ALTER TABLE tasks ADD COLUMN repeat_of TEXT;
ALTER TABLE tasks ADD COLUMN occurrence INTEGER NOT NULL DEFAULT 0;
"#,
    // 16: run checks (`run.checks`): each check as applied (`record`, the
    // op's JSON) with the event that signed it, the files its evidence
    // names (members of the run's space may read them), and where a
    // send-back review points.
    r#"
CREATE TABLE run_checks(
    id TEXT PRIMARY KEY,
    run TEXT NOT NULL,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    record TEXT NOT NULL,
    event TEXT NOT NULL,
    author TEXT NOT NULL,
    device TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX run_checks_run ON run_checks(run, seq);
CREATE TABLE run_check_files(
    file TEXT NOT NULL,
    check_id TEXT NOT NULL,
    run TEXT NOT NULL,
    space TEXT NOT NULL,
    PRIMARY KEY(file, check_id)
);
CREATE INDEX run_check_files_check ON run_check_files(check_id);
ALTER TABLE runs ADD COLUMN review_point TEXT;
"#,
    // 17: commissions (`commissions`): runs in one space toward one
    // outcome. Every change keeps the sequence number it came with, and the
    // highest wins, so the tables come out the same in whatever order a
    // replica takes the events. A row whose `seq` is 0 was named before its
    // `commission_set` came. `runs.state_seq` is when a run's state last
    // changed, to tell runs a review covered from later ones.
    r#"
CREATE TABLE commissions(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    brief TEXT NOT NULL DEFAULT '',
    owner TEXT,
    post TEXT,
    archived INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL DEFAULT 0,
    created_seq INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL DEFAULT 0,
    seq INTEGER NOT NULL DEFAULT 0,
    stopped INTEGER NOT NULL DEFAULT 0,
    stopped_by TEXT,
    -- a space admin stopped it, so only one starts it again
    stopped_admin INTEGER NOT NULL DEFAULT 0,
    stopped_at INTEGER,
    stopped_seq INTEGER NOT NULL DEFAULT 0,
    review TEXT,
    review_by TEXT,
    review_note TEXT,
    review_at INTEGER,
    review_seq INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX commissions_space ON commissions(space, archived);
-- The last time each run was put in, and taken out of, each commission.
-- A run is in the one it was last put in, unless since taken out of it.
CREATE TABLE commission_runs(
    run TEXT NOT NULL,
    commission TEXT NOT NULL,
    space TEXT NOT NULL,
    added_by TEXT,
    by_admin INTEGER NOT NULL DEFAULT 0,
    on_seq INTEGER NOT NULL DEFAULT 0,
    off_seq INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(run, commission)
);
CREATE INDEX commission_runs_commission ON commission_runs(commission);
ALTER TABLE runs ADD COLUMN state_seq INTEGER NOT NULL DEFAULT 0;
"#,
    // 18: log entries a replica can't apply yet (see kept.rs), kept as the
    // host sent them, and the words of sealed events as this device opened
    // them, so a space can be made again from its log.
    r#"
CREATE TABLE kept(
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL,
    space TEXT NOT NULL,
    kind TEXT NOT NULL,
    -- NULL once a delete took the words of what it is about
    entry TEXT,
    opened TEXT,
    why TEXT NOT NULL
);
CREATE INDEX kept_space ON kept(space, seq);
CREATE TABLE opened(id TEXT PRIMARY KEY, space TEXT NOT NULL, op TEXT NOT NULL);
CREATE INDEX opened_space ON opened(space);
-- What only this device knows about a space, while it is made again.
CREATE TABLE kept_marks(
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    post TEXT NOT NULL,
    seen_seq INTEGER NOT NULL,
    followed INTEGER,
    snoozed_until INTEGER,
    PRIMARY KEY(account, post)
);
CREATE TABLE kept_words(
    space TEXT NOT NULL,
    tbl TEXT NOT NULL,
    id TEXT NOT NULL,
    col TEXT NOT NULL,
    val TEXT NOT NULL,
    PRIMARY KEY(tbl, id, col)
);
"#,
    // 19: the sandbox a run works in, what it left and what was enforced
    // (`sandboxes`, `isolation`); agents' policies per space (`isolation`).
    // The latest event stands, by sequence number.
    r#"
CREATE TABLE run_sandboxes(
    run TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    sandbox TEXT NOT NULL,
    name TEXT NOT NULL,
    local INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    ends_at INTEGER,
    skills TEXT NOT NULL DEFAULT '[]',
    work_left TEXT,
    enforced TEXT,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE TABLE agent_policies(
    space TEXT NOT NULL,
    agent TEXT NOT NULL,
    policy TEXT NOT NULL,
    set_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, agent)
);
ALTER TABLE nodes ADD COLUMN isolation TEXT NOT NULL DEFAULT '[]';
"#,
    // 20: where each post's or comment's words are in the search index, so
    // changing them doesn't read all of it.
    r#"
CREATE TABLE fts_rows(target TEXT PRIMARY KEY, space TEXT NOT NULL, row INTEGER NOT NULL);
INSERT OR REPLACE INTO fts_rows(target, space, row) SELECT target, space, rowid FROM fts;
CREATE INDEX fts_rows_space ON fts_rows(space);
"#,
    // 21: finding log entries by what they name, so deleting, reading
    // files and slow mode don't read the whole log. A query uses one only
    // when it repeats the index's own `kind` condition and expression.
    r#"
CREATE INDEX events_post ON events(json_extract(json, '$.event.op.post'))
    WHERE kind IN ('post_create', 'post_edit');
CREATE INDEX events_comment ON events(json_extract(json, '$.event.op.comment'))
    WHERE kind IN ('comment_create', 'comment_edit');
CREATE INDEX events_attach_target ON events(json_extract(json, '$.event.op.target'))
    WHERE kind = 'attach';
CREATE INDEX events_attach_file ON events(json_extract(json, '$.event.op.file.id'))
    WHERE kind = 'attach';
CREATE INDEX events_member ON events(json_extract(json, '$.event.op.account'), seq)
    WHERE kind IN ('member_set', 'member_remove');
CREATE INDEX events_author ON events(space, author, received);
"#,
    // 22: a run's own working copy on its node (`worktrees`), but for where
    // it is: the node's client adds that for its owner.
    r#"
ALTER TABLE run_sandboxes ADD COLUMN worktree TEXT;
"#,
    // 23: task numbers and links (`tasks.numbers`). A task's number is its
    // place among the tasks first made in its space, in the host's order,
    // so every copy of the space gives the same one; deleted tasks keep
    // theirs, so numbers are never used twice.
    r#"
ALTER TABLE tasks ADD COLUMN number INTEGER;
ALTER TABLE spaces ADD COLUMN task_prefix TEXT;
ALTER TABLE spaces ADD COLUMN task_next INTEGER NOT NULL DEFAULT 1;
CREATE TEMP TABLE task_first AS
    SELECT space, json_extract(json, '$.event.op.task') AS task, min(seq) AS first
    FROM events WHERE kind = 'task_set' GROUP BY space, task;
CREATE TEMP TABLE task_rank AS
    SELECT space, task, row_number() OVER (PARTITION BY space ORDER BY first) AS n FROM task_first;
UPDATE tasks SET number = (SELECT n FROM task_rank r WHERE r.task = tasks.id AND r.space = tasks.space);
UPDATE spaces SET task_next = 1 + coalesce((SELECT max(n) FROM task_rank r WHERE r.space = spaces.id), 0);
DROP TABLE task_first;
DROP TABLE task_rank;
CREATE UNIQUE INDEX tasks_number ON tasks(space, number);
CREATE TABLE task_links(
    space TEXT NOT NULL,
    task TEXT NOT NULL,
    other TEXT NOT NULL,
    kind TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(task, other)
);
CREATE INDEX task_links_other ON task_links(other);
"#,
    // 24: shared task views (`tasks.views`).
    r#"
CREATE TABLE task_views(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    filter TEXT NOT NULL,
    group_by TEXT NOT NULL,
    sort TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    removed INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX task_views_space ON task_views(space);
CREATE TABLE task_view_follows(
    view TEXT NOT NULL,
    account TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(view, account)
);
"#,
    // 25: triage (`tasks.triage`).
    r#"
ALTER TABLE tasks ADD COLUMN triage INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN triage_until INTEGER;
CREATE TABLE triage_settings(
    space TEXT PRIMARY KEY,
    on_ INTEGER NOT NULL,
    rota TEXT NOT NULL,
    rota_days INTEGER NOT NULL,
    rules TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
"#,
    // 26: sprint schedules (`sprints.schedule`) and subtask rules
    // (`tasks.subtask_rules`).
    r#"
CREATE TABLE sprint_schedules(
    space TEXT PRIMARY KEY,
    on_ INTEGER NOT NULL,
    length_days INTEGER NOT NULL,
    cooldown_days INTEGER NOT NULL,
    anchor TEXT NOT NULL,
    time_zone TEXT NOT NULL,
    ahead INTEGER NOT NULL,
    by TEXT NOT NULL,
    seq INTEGER NOT NULL
);
CREATE TABLE task_rules(
    space TEXT PRIMARY KEY,
    close_parent INTEGER NOT NULL,
    close_subtasks INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
"#,
    // A node's terminals (feature `terminals`): {on, reason?}, or none.
    r#"
ALTER TABLE nodes ADD COLUMN terminals TEXT;
"#,
    // 28: high-security spaces (`e2ee.high_security`): the flag, the logs
    // admins vouched for, and (filled by a host only) which devices each
    // account's device log approves now.
    r#"
ALTER TABLE spaces ADD COLUMN high_security INTEGER NOT NULL DEFAULT 0;
CREATE TABLE member_keys(
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    gen INTEGER NOT NULL,
    n INTEGER NOT NULL,
    head TEXT NOT NULL,
    by TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(space, account)
);
CREATE TABLE device_trust(
    device TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    gen INTEGER NOT NULL
);
"#,
    // 29: sign-offs (`signoffs`): what is asked, its rounds, the answers,
    // and a space's saved rules.
    r#"
CREATE TABLE signoffs(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    by TEXT NOT NULL,
    ask TEXT NOT NULL,
    rules TEXT NOT NULL,
    policy TEXT,
    due_at INTEGER,
    round INTEGER NOT NULL,
    state TEXT NOT NULL,
    state_seq INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX signoffs_post ON signoffs(post);
CREATE INDEX signoffs_space ON signoffs(space, state);
CREATE TABLE signoff_rounds(
    signoff TEXT NOT NULL,
    round INTEGER NOT NULL,
    digest TEXT NOT NULL,
    why TEXT NOT NULL,
    by TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    settled_at INTEGER,
    state TEXT NOT NULL,
    PRIMARY KEY(signoff, round)
);
CREATE TABLE signoff_answers(
    signoff TEXT NOT NULL,
    round INTEGER NOT NULL,
    account TEXT NOT NULL,
    approve INTEGER NOT NULL,
    note TEXT NOT NULL,
    counts_for TEXT NOT NULL,
    at INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    event TEXT NOT NULL,
    PRIMARY KEY(signoff, round, account)
);
CREATE TABLE signoff_policies(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    rules TEXT NOT NULL,
    due_days INTEGER,
    removed INTEGER NOT NULL DEFAULT 0,
    by TEXT NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX signoff_policies_space ON signoff_policies(space);
"#,
    // 30: which threads get blockchain proofs (`anchoring.switches`): every
    // change, so a stretch without them can be explained. The latest row
    // of a section ('' for the space itself) holds; mode '' follows the
    // level above.
    r#"
CREATE TABLE anchoring_switches(
    seq INTEGER PRIMARY KEY,
    space TEXT NOT NULL,
    section TEXT NOT NULL,
    mode TEXT NOT NULL,
    note TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    event TEXT NOT NULL
);
CREATE INDEX anchoring_switches_space ON anchoring_switches(space, section, seq);
"#,
    // 31: versions (`tasks.versions`): milestones of a space, or of one
    // epic in it. `moved_on` keeps how many open tasks releasing one
    // handed on.
    r#"
CREATE TABLE project_versions(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    epic TEXT,
    name TEXT NOT NULL,
    note TEXT NOT NULL,
    target INTEGER,
    started INTEGER NOT NULL DEFAULT 0,
    released INTEGER NOT NULL DEFAULT 0,
    released_at INTEGER,
    moved_on INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX project_versions_space ON project_versions(space);
ALTER TABLE tasks ADD COLUMN version TEXT;
CREATE INDEX tasks_version ON tasks(version);
"#,
    // 32: Docs & Files (`docs`): files with their versions, and links to
    // documents kept elsewhere. `n` counts a file's versions from 1; a
    // deleted one keeps its number.
    r#"
CREATE TABLE docs(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    url TEXT,
    note TEXT NOT NULL,
    folder TEXT NOT NULL,
    post TEXT,
    brought TEXT,
    deleted INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    first_seq INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX docs_space ON docs(space);
CREATE TABLE doc_versions(
    id TEXT PRIMARY KEY,
    doc TEXT NOT NULL,
    space TEXT NOT NULL,
    n INTEGER NOT NULL,
    file TEXT NOT NULL,
    record TEXT NOT NULL,
    note TEXT NOT NULL,
    restores TEXT,
    brought TEXT,
    deleted INTEGER NOT NULL DEFAULT 0,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX doc_versions_doc ON doc_versions(doc, n);
CREATE INDEX doc_versions_file ON doc_versions(file);
CREATE INDEX doc_versions_space ON doc_versions(space);
"#,
    // 33: task lists (`tasks.lists`), hill charts (`hills`), gauges
    // (`gauges`), boosts (`boosts`), and time logged for others or on the
    // space itself (`time` 2; `post` is then ''). `by` is whose it is, `sent_by` who
    // signed it, `origin` where an integration brought it from.
    r#"
CREATE TABLE task_lists(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    note TEXT NOT NULL,
    color TEXT NOT NULL,
    parent TEXT,
    position INTEGER NOT NULL,
    post TEXT,
    archived INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX task_lists_space ON task_lists(space, position);
CREATE INDEX task_lists_parent ON task_lists(parent);
CREATE TABLE task_places(
    task TEXT PRIMARY KEY,
    list TEXT NOT NULL,
    position INTEGER NOT NULL
);
CREATE INDEX task_places_list ON task_places(list, position);
CREATE TABLE hill_items(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    position INTEGER NOT NULL,
    was INTEGER NOT NULL DEFAULT 0,
    moved_at INTEGER,
    moved_seq INTEGER,
    removed INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX hill_items_space ON hill_items(space);
CREATE TABLE hill_updates(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    dots TEXT NOT NULL,
    note TEXT NOT NULL,
    post TEXT,
    edited_at INTEGER,
    origin TEXT,
    sent_by TEXT NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX hill_updates_space ON hill_updates(space, at);
CREATE TABLE gauges(
    space TEXT PRIMARY KEY,
    shown INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE TABLE gauge_updates(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    position INTEGER NOT NULL,
    status TEXT NOT NULL,
    note TEXT NOT NULL,
    post TEXT,
    edited_at INTEGER,
    removed INTEGER NOT NULL DEFAULT 0,
    origin TEXT,
    sent_by TEXT NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX gauge_updates_space ON gauge_updates(space, at);
CREATE TABLE boosts(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    target TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    text TEXT NOT NULL,
    removed INTEGER NOT NULL DEFAULT 0,
    origin TEXT,
    sent_by TEXT NOT NULL,
    seq INTEGER NOT NULL
);
CREATE INDEX boosts_target ON boosts(target);
CREATE INDEX boosts_space ON boosts(space);
CREATE INDEX events_boost_target ON events(json_extract(json, '$.event.op.target'))
    WHERE kind = 'boost_add';
ALTER TABLE time_entries ADD COLUMN sent_by TEXT;
ALTER TABLE time_entries ADD COLUMN day TEXT;
ALTER TABLE time_entries ADD COLUMN origin TEXT;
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
    let current = legacy_numbering(conn, current)?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO meta(k, v) VALUES ('schema', ?1) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [(i + 1).to_string()],
        )?;
        tx.commit()?;
    }
    Ok(())
}

/// Builds of `main` from 2026-12-18 numbered the roles migration 12, after
/// three empty placeholders (9 to 11), and no release carried that
/// numbering. A database such a build left at 12 has run what is 9 here,
/// so it continues from 9. The `schema_numbering` mark, set on every
/// database this code opens, tells a later real 12 from that one.
fn legacy_numbering(conn: &Connection, current: usize) -> Result<usize> {
    let marked: bool = conn
        .query_row(
            "SELECT 1 FROM meta WHERE k = 'schema_numbering'",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if marked {
        return Ok(current);
    }
    let tx = conn.unchecked_transaction()?;
    let current = if current == 12 {
        tx.execute("UPDATE meta SET v = '9' WHERE k = 'schema'", [])?;
        9
    } else {
        current
    };
    tx.execute(
        "INSERT INTO meta(k, v) VALUES ('schema_numbering', '2')",
        [],
    )?;
    tx.commit()?;
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every table, index and trigger, with each table's columns.
    fn shape(conn: &Connection) -> Vec<String> {
        let mut q = conn
            .prepare(
                "SELECT type, name, tbl_name FROM sqlite_master
                 WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
            )
            .unwrap();
        let objects: Vec<(String, String, String)> = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut out = Vec::new();
        for (kind, name, table) in objects {
            out.push(format!("{kind} {name} on {table}"));
            if kind == "table" {
                let mut c = conn
                    .prepare(&format!("PRAGMA table_info(\"{name}\")"))
                    .unwrap();
                let cols: Vec<String> = c
                    .query_map([], |r| {
                        Ok(format!(
                            "  {} {} notnull={} default={:?} pk={}",
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, i64>(5)?
                        ))
                    })
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                out.extend(cols);
            }
        }
        out
    }

    fn version(conn: &Connection) -> String {
        conn.query_row("SELECT v FROM meta WHERE k = 'schema'", [], |r| r.get(0))
            .unwrap()
    }

    /// A store left at any earlier schema (as a build that had only the
    /// first `n` migrations left it) opens with this code and ends up
    /// exactly like a fresh one; opening it again changes nothing.
    #[test]
    fn a_store_at_every_earlier_schema_upgrades_to_the_latest() {
        let fresh = Connection::open_in_memory().unwrap();
        migrate(&fresh).unwrap();
        let want = shape(&fresh);
        assert_eq!(version(&fresh), MIGRATIONS.len().to_string());
        for n in 0..MIGRATIONS.len() {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch("CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);")
                .unwrap();
            for sql in &MIGRATIONS[..n] {
                conn.execute_batch(sql).unwrap();
            }
            conn.execute(
                "INSERT INTO meta(k, v) VALUES ('schema', ?1)",
                [n.to_string()],
            )
            .unwrap();
            // Builds that had migration 9 or later mark their numbering
            // (see `legacy_numbering`).
            if n >= 9 {
                conn.execute(
                    "INSERT INTO meta(k, v) VALUES ('schema_numbering', '2')",
                    [],
                )
                .unwrap();
            }
            migrate(&conn).unwrap();
            assert_eq!(version(&conn), MIGRATIONS.len().to_string(), "from {n}");
            assert_eq!(shape(&conn), want, "a store at schema {n}");
            migrate(&conn).unwrap();
            assert_eq!(shape(&conn), want, "opened twice from {n}");
        }
    }
}
