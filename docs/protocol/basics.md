# Basics: events, operations, versions, HTTP and discovery

The event format, every operation, capabilities, the HTTP API, discovery and anchoring.
Part of the [protocol reference](README.md).

## Events

```json
{
  "id": "e_<base64url SHA-256 of the canonical event>",
  "event": {
    "v": 1,
    "space": "s_…",
    "author": "a_…",
    "device": "d_…",
    "ts": 1797241166378,
    "op": { "kind": "post_create", "post": "p_…", "title": "…", "body": "…", "post_type": "question", "no_bump": false }
  },
  "sig": "<base64url: Ed25519 signature (64 bytes) followed by ML-DSA-65 signature>"
}
```

- Canonical form: the `event` object as JSON with keys sorted and no
  insignificant whitespace. The id is the SHA-256 of those bytes.
- Ed25519 signs `blastfurnace-event-v1` ‖ 0x00 ‖ canonical bytes; ML-DSA-65
  signs the canonical bytes with `blastfurnace-event-v1` as its FIPS 204
  context. Both must verify.
- `ts` is the author's clock. Order comes from the host's sequence number.
- Ids: `s_` space, `a_` account, `d_` device, `p_` post, `c_` comment,
  `t_` task, `g_` goal, `r_` run, `e_` event. New ids are 96 random bits in hex.
  Ids derived during a branch copy are a hash of the source and target,
  so every replica derives the same ones.
- Limits: body 256 KiB, title 300 characters.
- Deleting a post or comment redacts the log entries that carried its
  words: title and body become `[deleted]`, the card goes, and the entry is
  sent as `{seq, event, redacted: true, redaction}` with `redaction` the
  signed `delete`. Replicas check that delete instead of the entry's own
  signature, which no longer verifies (spec §4.6).
  The `attach` entries of files on the post or comment are redacted too
  (the file's name becomes `[deleted]`), which takes the files off.

## Operations (`op.kind`)

| kind | fields |
| --- | --- |
| `space_create` | name, topic, space_kind (open, closed, secret, dm), project, e2ee? (see [End-to-end encrypted spaces](e2ee.md#end-to-end-encrypted-spaces-e2ee)) |
| `space_update` | name?, topic?, archived? |
| `member_set` / `member_remove` | account, role? (guest, agent, member, reviewer, admin, owner) |
| `post_create` | post, title, body, post_type (discussion, question, decision, announcement, incident, request, change, release, idea), no_bump, card? |
| `post_edit` | post, title?, body?, card? (replaces the card; a card-only edit doesn't mark the text edited) |
| `post_set_state` | post, state (open, resolved), answer? |
| `comment_create` | comment, post, parent?, body, comment_kind (comment, decision, task, question, run_result, moved, system), anchor?, card? |
| `comment_edit` | comment, body |
| `branch` | new_post, from_post, from_comment, title, mode (copy, move) |
| `task_set` | task, post, comment?, title, owner?, due?, status, priority, labels, start?, milestone?, depends_on?, clear?, estimate_minutes? (see [Plans](#plans-dependencies-goals-and-portfolios) and [Time tracking](#time-tracking-and-workload-time-workload)) |
| `goal_set` | goal, title, description?, target?, owner?, status (on_track, at_risk, off_track, done), progress?, archived? |
| `goal_link` | goal, target (a task, post or version), on |
| `react` | target, emoji, on |
| `run_set` | run, post, agent, state (queued, running, needs_approval, done, failed, stopped, paused), steps, summary?, request_comment?, result_comment?, node? |
| `node_set` | name, runners, accepting: this device offers to run agents in the space |
| `run_review` | run, verdict (accepted, sent_back), note?, request_comment? (with sent_back only): see [Forge Floor](agents.md#forge-floor-floor) |
| `commission_set` | commission, title, brief?, owner?, post?, archived?, stopped? (see [Commissions](agents.md#commissions-commissions)) |
| `commission_run` | commission, run, on |
| `commission_review` | commission, verdict: accepted\|sent_back, note? |
| `run_artifacts` | run, artifacts: [{kind, title, url?, post?, comment?, file?, sha256?}]: what a run made (see [Forge Floor](agents.md#forge-floor-floor)) |
| `list_set` | list, name, columns, view?, group_by?, pinned?, archived |
| `list_item_set` | item, list, values, position?, removed |
| `delete` | target (post or comment, or a doc or one version of it) |
| `mls_commit` | epoch, commit, welcome?, add?, remove? (encrypted spaces only) |
| `attach` | target (post or comment), file {id, name, mime, size, sha256, width?, height?}, on (see [File attachments](chat.md#file-attachments-filesattachments)) |
| `doc_set` | doc, doc_kind (file, link), name, url? (links only), note?, folder?, post?, from? (see [Docs & Files](chat.md#docs--files-docs)) |
| `doc_version` | doc, version, file {as in `attach`}, note?, restores?, from? |
| `role_set` | role, name?, color?, position?, mentionable?, allow?, deny?, removed? (see [Roles](roles.md#roles-moderation-auto-mod-emoji-polls-and-events-roles-moderation-automod-emoji-polls-eventsrsvp)) |
| `role_assign` | account, role, on |
| `moderate` | action (timeout, untimeout, kick, ban, unban, warn, slow_mode), account?, until?, seconds?, reason?, delete_hours? |
| `emoji_set` | name, file?, sticker?, removed? |
| `poll_set` | poll, post, question, options, multi?, anonymous?, closes_at?, results, closed? |
| `poll_vote` | poll, choices |
| `signoff_set` | signoff, post, ask, rules, policy?, due_at?, again?, cancelled? (see [Sign-offs](chat.md#sign-offs-signoffs)) |
| `signoff_answer` | signoff, round, digest, decision: approve\|reject\|withdraw, note? |
| `signoff_policy_set` | policy, name, rules, due_days?, removed? |
| `anchoring_set` | section? (counter, forecourt), mode? (off, marked, all), note? (see [Anchoring](#anchoring)) |
| `time_set` | entry, task?, post?, started_at, minutes?, note? (see [Time tracking](#time-tracking-and-workload-time-workload)) |
| `time_delete` | entry |
| `time_add` | entry, person?, task?, post?, started_at, minutes, day?, note?, from? (see [Time tracking](#time-tracking-and-workload-time-workload)) |
| `task_list_set` / `task_place` | see [Task lists](progress.md#task-lists-taskslists) |
| `hill_set` / `hill_move` | see [Hill charts](progress.md#hill-charts-hills) |
| `gauge_set` / `gauge_move` / `gauge_remove` | see [Gauges](progress.md#gauges-gauges) |
| `boost_add` / `boost_remove` | see [Boosts](progress.md#boosts-boosts) |

### Cards (feature `cards`)

A card is structured content shown with a post or comment, so an app can
show something it has no special screen for, and offer the right buttons:

```json
{
  "kind": "pull_request",
  "title": "enfour/butter#9",
  "fields": [{ "label": "State", "value": "Open" }, { "label": "Branch", "value": "threads → main" }],
  "actions": [{ "id": "close", "label": "Close", "action": "forge_action", "params": { "post": "p_…", "do": "close" } }]
}
```

`kind` and action ids are letters, digits, `_`, `-` and `.`; up to 20
fields and 8 actions. Each action names a client action and its
parameters; an app shows the buttons whose action it knows and may ask
for missing input (a comment's text, say) before running it. A new card's
actions may only be `ai_borrow_answer`, `app_action`, `automod_review`, `basecamp_action`,
`event_rsvp`, `forge_action`, `form_submissions`, `meeting_tasks`,
`poll_vote`, `react`, `resolve`, `run_permission`, `skill_review`,
`t3_action`, `tool_action` or `voice_join` (cards signed before this rule
still verify). Apps run one only when the person presses it, on the card's own
post, and ask before one that changes something outside, answers an
agent, allows an agent's tool or approves a skill (spec §5.13 lists
which presses ask; `card_action {target, id, confirmed?}` in the client
core does all this). The server
puts cards on posts it makes from pull requests and issues, and keeps their
State and buttons current. Cards are part of the signed event: an app
from before `cards` (0.5.0) can't verify an event that carries one.

**Links in fields** (feature `cards.links`). A field whose value is one
URI (`scheme:rest`, no spaces) is a link. New cards may not carry
`javascript:`, `vbscript:`, `data:`, `file:`, `blob:` or `filesystem:`
links (every replica checks, like the button rule). Apps open `http` and
`https` links, open app links whose scheme the server lists in
`link_schemes` at `/.well-known/blastfurnace` (the admin's Settings ▸
Integrations ▸ "App links in cards"; `blastfurnace`, `butter` and `mailto`
unless changed), **ask the person before opening any other scheme**, and
never open a refused one, even from an old event. Anything else in a
value is text. Apps should use the same rules for Markdown links in
bodies.

### Plans: dependencies, goals and portfolios

The data an app needs to draw a Gantt chart or a portfolio. The drawing is
the app's; times are milliseconds since 1970, like `due`.

**Task plans** (feature `tasks.dependencies`). `task_set` carries four more
fields. Unlike the others, each one left out keeps the task's current
value, so events signed before them keep their bytes and signatures, and
an app from before them that re-saves a task (to change its status, say)
doesn't wipe its plan:

```json
{ "kind": "task_set", "task": "t_…", "post": "p_…", "title": "Build", "due": 1797800000000,
  "status": "todo", "priority": 0, "labels": [],
  "start": 1797540000000, "milestone": false,
  "depends_on": [{ "task": "t_…", "lag_days": 1 }], "clear": ["start"] }
```

- `start`: when work starts. Must not be after `due`.
- `milestone`: a zero-length task. It has no start; it sits on its due date.
- `depends_on`: every task this one waits for (finish-to-start), with an
  optional `lag_days` (-365 to 365; left out when 0). `[]` clears them.
  At most 50; each must be a task in the same space, not the task itself,
  and none may make a loop. Every replica checks.
- `clear`: fields to empty that have no empty value; only `"start"`.

**Goals** (feature `goals`) are signed team data, like tasks. `goal_set`
replaces the goal (an app sends every field; `progress` left out means
worked out from linked work, else 0 to 100 set by hand). `goal_link` links
a task, a post or a version ([`tasks.versions`](projects.md#versions-and-putting-tasks-off-tasksversions))
in the same space (a post or a version brings all its tasks) or, with
`on: false`, unlinks it. Ids start `g_`. Agents and up may set goals; the
owner must be a member of the space.

**Portfolios** (feature `portfolios`) span spaces, so they aren't events:
the server keeps them for the person who made them, who may share one
with everyone on the server (`GET/PUT /v1/portfolios`, `GET/DELETE
/v1/portfolios/{id}`). Opening one rolls up only the spaces the viewer is
in; the rest are counted in `hidden`.

Client actions and their answers:

| Action | Answer |
| --- | --- |
| `task {…, start?, milestone?, depends_on?}` | `start: null` clears; `depends_on` takes ids, `{task, lag_days?}` objects or a comma-separated string. With `space` and no `post`, the task gets a `request` post of its own (titled like the task, `body` its text), answered as `post` |
| `task_depend {task, waits_for, lag_days?, remove?}` | Adds or removes one dependency |
| `tasks`, `tree` | Each task also has `start`, `milestone`, `depends_on: [{task, lag_days}]`, `goals: [g_…]` |
| `gantt {space}` | `{space, space_name, now, tasks: [{id, title, post, post_title, start, due, milestone, depends_on, owner, status, priority, labels, goals, late, waiting}], goals: [goal]}`. Cancelled tasks are left out; scheduled ones first. `late`: open and past due. `waiting`: open and waits for a task that isn't done |
| `goal {space or goal, title?, description?, target?, owner?, status?, progress?, archived?}` | `{goal}`. Changing one: fields left out keep; `progress: null` goes back to worked out |
| `goals {space?, goal?, archived?}` | `[{id, space, space_name, title, description, target, owner, status, progress, progress_set, tasks_total, tasks_done, archived, links: [{target, kind, title, status}], created_by, updated_at}]` |
| `goal_link {goal, target, on?}` | |
| `portfolios` | `{portfolios: [{id, name, owner, shared, mine, spaces, hidden, updated_at}]}` |
| `portfolio {portfolio}` | The same, with `now`, `totals: {open, done, overdue, milestones, on_track, at_risk, off_track}` and `spaces: [{space, name, project, archived, open, done, overdue, milestones: [{task, title, due}], goals: {on_track, at_risk, off_track, done}, heat, last_activity, events_week, risk, reasons}]` |
| `set_portfolio {portfolio?, name?, spaces?, shared?, remove?}` | `{portfolio}` |

A goal's worked-out progress is done tasks over all its tasks (linked
ones and those of linked posts, cancelled ones left out), rounded down; a
goal with no tasks is 0, or 100 when done. A space's `heat` is the
Bellows' scale from its last activity: hot (under a day), warm (3 days),
cooling (7 days), cold. Its `risk` is `off_track` when a goal is off
track, a milestone is overdue, or at least 3 and a quarter of the open
tasks are overdue; `at_risk` when a goal is at risk, a task is overdue, a
task due within a week waits for unfinished work, or nothing has happened
for a week with tasks open; else `on_track`. `reasons` says which, worst
first.

### Time tracking and workload (`time`, `workload`)

Time people spend on tasks and posts, and what that leaves for each
person over a stretch of days. Times are milliseconds since 1970.

**Time entries are signed events**, like tasks: a `time_set` in the space
of the task or post the time is on. So they reach every member's
replica, can be logged offline, and every replica checks the same
rules. Ids start `te_`.

```json
{"kind": "time_set", "entry": "te_…", "task": "t_…", "started_at": 1797240000000}
{"kind": "time_set", "entry": "te_…", "task": "t_…", "post": "p_…", "started_at": 1797240000000, "minutes": 42, "note": "Reviewed the layout"}
{"kind": "time_delete", "entry": "te_…"}
```

- An entry is on a task (`post`, when given, must be the task's post) or
  on a post; with `time_add`, also on the space itself. There are no
  entries outside a space: for time of your own, use a space only you are
  in.
- `minutes` is 1 to 1440 (a day); left out, the entry is a running timer.
  `note` is at most 1000 bytes and is sealed in encrypted spaces.
- `started_at` must be within a year before the event's `ts` and not
  more than five minutes after it.
- Only the entry's author sets it, and only members of the space track
  time there. A stopped entry can't run again. A `time_set` for a new
  running timer is refused by the host while its author has another one
  running in any space they are still in: one timer per person.
- `time_delete` is for the entry's author, or anyone with `manage.posts`
  in the space (admins and owners by default).
- Whoever is in a space sees its entries, except guests, who see their
  own; nobody else does.

**Timesheets (`time` 2).** `time_add` writes finished time, also on the
space itself (neither `task` nor `post`), for a day without a time of day,
and for a colleague:

```json
{"kind": "time_add", "entry": "te_…", "person": "a_…", "started_at": 1797206400000, "minutes": 90, "day": "2026-12-14", "note": "Workshop"}
```

- `person` is a member of the space who isn't a guest; left out, it is
  the author's own. Both may change or delete it, and rows say who logged
  it (`logged_by`).
- `day` is a date with no time zone, and `started_at` its midnight in UTC.
  Reports by day count it on that day whatever the reader's `utc_offset`.
- `minutes` is 1 to 1440; time an integration brings with
  [`from`](progress.md) may be up to 60,000, as other tools have no limit.
- Sent again with the same `entry`, it replaces the entry.

**Estimates.** `task_set` gains `estimate_minutes` (1 to 100000). Like
`start`, left out it keeps the task's estimate, so older apps that re-save
a task don't wipe it; `clear: ["estimate_minutes"]` removes it. Task rows
(`tasks`) carry `estimate_minutes` and `assignees` (the owner, as a list;
empty when there is none).

**Capacity** is about a person, not a space, so the server keeps it:
`GET /v1/workload/capacity` answers `{capacity: [{person, minutes_per_week, updated_at}]}`
for the caller and everyone who shares a space with them;
`PUT /v1/workload/capacity {person?, minutes_per_week}` sets it (0 to
10080; `null` clears). Anyone sets their own; a server admin may set
anyone's, which goes in the audit log.

| Action | Answer |
| --- | --- |
| `time_start {task or post, note?}` | `{entry, event, pending, stopped}`: stops the running timer first, if any (`stopped` is what `time_stop` answers) |
| `time_stop` | `{entry, minutes, event, pending}`: minutes are rounded to the nearest, 1 to 1440 |
| `time_log {task or post or space, minutes, at?, day?, person?, note?}` | `{entry, event, pending}`; `at` is when the time began, by default `minutes` ago; a space, `day` and `person` need `time` 2 |
| `time_edit {id, minutes?, at?, day?, person?, task or post or space?, note?}` | `{entry, event, pending}`; what is left out stays (`time` 2) |
| `time_entries {space?, person?, since?, until?}` | `[{id, person, task, task_title, post, post_title, space, space_name, started_at, minutes, note, running}]`, newest first; `since` and `until` (not included) bound `started_at`; a running timer counts the minutes so far |
| `time_delete {id}` | `{event, pending}` |
| `time_report {space?, person?, by, since, until, utc_offset?}` | `[{key, label, minutes}]`. `by`: `person` (key an account id, label the name), `task` (a task id and title; time on a post without a task is keyed by the post's id and title), `space`, or `day` (`YYYY-MM-DD`, `utc_offset` minutes east of UTC, in date order). The others come most minutes first |
| `workload {space?, since, until}` | `[{person, tasks: [{task, title, space, status, due, start, estimate_minutes, planned_minutes, logged_minutes}], planned_minutes, logged_minutes, capacity_minutes}]` |
| `workload_capacity_set {person?, minutes_per_week}` | `{person, minutes_per_week}` |

```json
{"action": "time_log", "task": "t_…", "minutes": 90, "note": "Pairing"}
{"action": "time_report", "space": "s_…", "by": "day", "since": 1797206400000, "until": 1797811200000, "utc_offset": 540}
[{"key": "2026-12-14", "label": "2026-12-14", "minutes": 150}, {"key": "2026-12-15", "label": "2026-12-15", "minutes": 42}]
{"action": "workload", "space": "s_…", "since": 1797206400000, "until": 1797811200000}
[{"person": {"id": "a_…", "handle": "ken", "name": "Ken", "agent": false},
  "tasks": [{"task": "t_…", "title": "Build", "space": "s_…", "status": "doing", "due": 1798416000000,
             "start": 1796601600000, "estimate_minutes": 1200, "planned_minutes": 400, "logged_minutes": 90}],
  "planned_minutes": 400, "logged_minutes": 90, "capacity_minutes": 2400}]
```

**How workload counts.** For each person, over `[since, until)` in the
spaces the caller is in (or the one `space`):

- **Planned**: every open (`todo` or `doing`) task they own whose window
  touches the range. Its estimate is spread evenly over the window, from
  `start` to `due`, and the part inside the range counts, rounded to the
  nearest minute. A task with only a due date (milestones too) puts all
  of it on the due date; one with only a start, on the start. Tasks with
  neither are unscheduled and left out. Tasks without an estimate are
  listed with 0. Time already logged doesn't lower it.
- **Logged**: the minutes of their time entries that started in the
  range (a running timer counts the minutes so far), on any task or post;
  each task in the list shows its own share. Tasks they logged time on
  are listed even when done or someone else's.
- **Capacity**: their weekly capacity times the range's length in weeks,
  rounded; `null` when they have none or the server can't be reached.

## Versions and capabilities

Servers, apps and other servers of different ages must work together,
including another team's server running an older or newer release. So
before anything else, a client or a peer server reads
`GET /.well-known/blastfurnace`:

```json
{
  "protocol": "blastfurnace",
  "version": 1,
  "min_version": 1,
  "software": "blastfurnace-server/0.5.0",
  "features": { "posts": 1, "tasks": 1, "bellows": 1, "anchoring": 1, "…": 1 },
  "digest": "3f1c0a9e5b7d2c44",
  "server": "Example",
  "registration": "invite"
}
```

- **Protocol versions** are whole numbers; the event field `v` carries
  one. Each side speaks every version from `min_version` to `version`, and
  the two use the highest version both speak. With no overlap they stop,
  and the error says which side is too old.
- **Features** each have their own version number. A feature only one
  side has is left unused, never an error; apps hide what needs it. A
  newer version of a feature still answers every older version's
  requests, so both sides use the lower of their two numbers.
- **Events an app can't read yet** (an op kind or members from a newer
  version) don't stop its sync. It checks their signature from the JSON
  as sent, keeps them aside, says "N items need a newer version" in
  `sync` and `status` (`needs_newer`, and `needs_newer_about` with the
  spaces), and makes their spaces again from the log once it is updated.
  An entry of a kind it knows that doesn't verify is still refused, and
  one of an unknown kind that doesn't verify is kept but flagged as
  unchecked. Apps released before 1.0 can't do this: they stop at the
  first unknown kind. Spec §4.7.
- **`software`** is for people and bug reports. Decisions use `version`
  and `features`, never the software version.
- **Unknown fields are ignored**, so the document can grow without a new
  protocol version.
- **Upgrades while connected:** every `GET /v1/events` answer carries
  `capabilities`, the server's current `digest`. When it changes, the
  client reads the document again; the `sync` action reports
  `capabilities_changed`.
- **Between servers:** before a server talks to a peer (discovery,
  federation, Weld) it reads the peer's document and agrees on a version
  and features the same way. A peer it can't talk to is left out.

### When one side is too old (`needs`)

Leaving a feature unused is right for the two programs, but the people
using them should know what to update. The well-known document has two more
members for that:

```json
{
  "needs": { "reports.daily": { "version": 1, "title": "Daily work reports", "app": "1.1.0" } },
  "off": ["signin.email"]
}
```

- **`needs`**: features this server has that want something of an app: the
  feature's version, what people call it, and the first client core
  (`blastfurnace-client`) with it, when that is known. Only features newer
  than 1.0.5 are in it, and only those an app has a part in. An app that
  hasn't the feature at that version is **too old**: it says so, names the
  feature, and offers its own way to update (its updater, or its store).
- **`off`**: features this server has whose host left them switched off. An
  app doesn't call a server old for lacking one of these. Servers up to
  1.0.7 don't send it; there, `open_registration`, `signin.email`,
  `signpost` and `signup.git` may be off, and so may `hosting` on a server
  whose release in `software` is 1.0.7 or later.
- Features an app has and the server lacks, less those in `off`, are what
  the **server is too old** for. The app names what's missing where a person
  meets it, and tells the server once:

| Route | |
| --- | --- |
| `POST /v1/needs` | `{features: [{feature, version, release?}]}`: what this server is too old for; `release` is the first server release with it. A person on their own device (not an agent, a token or a community visitor) -> `{ok, new}` |

The server sends each admin one direct message from `@furnace` with what is
missing and how to update this install. Whoever asks next, for the same or
for something else, changes that message at most: admins get one for each
version of the server. Only names and release numbers are taken from an
app, both checked, and a release an app gives never goes into a command.
`GET /v1/admin/upkeep` lists them too (`needs`).

A server from before the feature `needs` can't pass anything on, and its
members can't see who its admins are. There the app of a signed-in **admin**
says it on its own screen; other people's apps name the missing feature and
let them write to an admin they know. No app sends a message by itself.

In the client core: `capabilities` answers `updates` (`{app, server}`, each a
list of `{feature, version, title?, release?}`); `sync` does the telling, once
for each pair of versions; and an action of a feature the server lacks is
refused before it is sent, with the code `server_too_old` and the feature in
`needs`. With no protocol version in common the codes are `server_too_old`
and `app_too_old`. A server MAY refuse a request with `code: app_too_old`.

### New features say what they need

A feature added, or raised to a new version, is declared in `NEEDS` in
`crates/blastfurnace-proto/src/features.rs` in the same change: its title,
the first server and client core release with it (`NEXT` until the release
has its number), whether a host can switch it off, and its actions, ops and
routes. The document above, the refusals and the messages all come from that
table. The test `every_new_feature_says_what_it_needs` fails for a feature,
action, op or route that isn't in
[what 1.0.5 had](../reference/baseline-1.0.5.json) and isn't declared, and
`scripts/release.sh` stops while a `NEXT` is left.

The rules are implemented once, in `blastfurnace_proto::capabilities`
and `blastfurnace_proto::features`,
for every client and server. The `capabilities` action gives an app the
server's document, its own, and what they agreed.

## HTTP API

All bodies are JSON. Authenticated calls send `Authorization: Bearer <token>`.

| Method and path | Purpose |
| --- | --- |
| `GET /.well-known/blastfurnace` | What the server is: protocol versions, software version, features (see below), name, registration policy |
| `POST /v1/register` | handle, name, password, invite?, ticket?, device key → token (see [Getting started](onboarding.md#tickets)) |
| `POST /v1/login` | handle, password, ticket?, link?, device key → token |
| `POST /v1/logout` | End this token |
| `GET /v1/me` | The signed-in account |
| `POST /v1/password` | Change password (ends every session) |
| `POST /v1/devices/{id}/revoke` | Revoke one of your devices |
| `GET /v1/directory` | Accounts and device keys, with a version |
| `GET /v1/events?since&wait&limit` | Long-poll for events you may see (wait ≤ 55 s); carries the `capabilities` digest |
| `POST /v1/events` | Submit up to 200 signed events |
| `GET /v1/spaces/joinable` | Open spaces you aren't in |
| `GET /v1/spaces/{id}/events` | A space's history (backfill on join) |
| `POST /v1/spaces/{id}/hooks` | Make a forge webhook (space admins) |
| `POST /v1/admin/invites` | One-time invite code (server admins) |
| `GET /v1/admin/audit` | The audit log (server admins) |
| `POST /hooks/{id}` | Forge deliveries (signed with the hook's secret) |
| `PUT /v1/hooks/{id}/token` | `{token}`: the token a forge connection uses for people without their own (space admins) |
| `POST /v1/forge/{post}/action` | `{action: comment\|close\|reopen\|label, body?, labels?}` on the pull request or issue the post is linked to (`forge.write`); `{action: merge, method?, delete_branch?}` (`forge.merge`) and `{action: review, event, body?}` (`forge.review`) on a pull request: see Settling pull requests; `merge_stack`, `queue_add`, `queue_remove`, `swarm_approve`, `swarm_close`, `swarm_queue` (with `confirmed`): see Stacks, the merge queue, swarms and releases |
| `GET /v1/forge/pulls?space=&state=&sort=&limit=` | Pull requests in your spaces, with heat; `sort=heat` ranks them (`forge.merge`): see Settling pull requests |
| `GET /v1/forge/stacks?space=&repo=`, `GET /v1/forge/swarms?space=` | Stacked changes (`forge.stacks`) and agent change swarms (`forge.swarms`): see Stacks, the merge queue, swarms and releases |
| `GET /v1/forge/queue?space=&repo=` | The merge queues (`forge.queue`); `forge_action` `queue_add`/`queue_remove` change them |
| `GET/POST /v1/forge/releases` | Releases in your spaces; POST `{space, repo, tag, name?, notes?, draft?, target?, confirmed}` makes one on the forge (`forge.releases`) |
| `GET/PUT /v1/forge/settings?space=` | `{space, fixer?, scribe?, anchor_releases?}`: the space's fixer and Scribe agents and whether releases are anchored |
| `GET /v1/view/spaces`, `/v1/view/space/{space}/members`, `/v1/view/feed?space=&before=&limit=`, `/v1/view/post/{post}?focus=&depth=`, `/v1/view/lanes`, `/v1/view/search?q=&space=&limit=` | What an app builds from its replica, for clients that keep none, such as the web client (`view`). Same access rules as the event log. From `view` 2: `spaces` adds `seq` (wait for news with `GET /v1/events?since=`) and, on a direct message, its `people`; `post` takes `depth`, the levels of replies to give (4; deeper ones are counted in `hidden_replies`), and `focus`, one comment to start from; `feed?whole=true` gives each post all its words (`body`) and `files`; `members` is `{members: [{person, role}]}`; `search` finds posts and comments in your spaces (`{hits}`, best first; `from:handle` and `in:#name` narrow it; nothing from encrypted spaces); `lanes` is what needs you, agents' reports, what you follow and your tasks, under your own mutes, noise settings, keywords and user groups. Posts and comments a connector, integration or space hook wrote carry `via: {kind, name}` (see Integrations) |
| `GET/PUT /v1/changes`, `POST /v1/changes/link` | Jujutsu changes (`changes`): PUT `{repo, changes: [{change, commit, title}]}` records which Git commits belong to which jj change and links pull request posts whose head is one of them; GET `?post=` / `?repo=&change=` / `?repo=&commit=` returns `{change, commit, title, history, posts}`; link `{post, repo, change}` |
| `GET/PUT /v1/portfolios`, `GET/DELETE /v1/portfolios/{id}` | Portfolios (`portfolios`): list yours and shared ones; PUT `{id?, name, spaces, shared?}` makes or changes yours; GET one gives its roll-up (see Plans) |
| `GET/PUT /v1/readstate` | Your read, follow and snooze marks across devices (`readstate`): PUT `{marks: [{post, seen?, followed?, snoozed?}]}`, each part `{value, at}`, latest change per part wins; GET `?since=rev` returns the parts that changed |
| `POST /v1/radicle`, `GET /v1/radicle?space=` | Follow a Radicle repository `{space, rid, httpd, web?}` (space admins) → `{hook, events, error}`; list them (`forge.radicle`, see below) |
| `POST /v1/hooks/{id}/sync` | Read a polled forge connection (Radicle) now → `{events}` (members) |
| `GET/PUT /v1/forge/token` | `{host, token}`: your own token for a forge host; GET lists hosts, never tokens |
| `GET/PUT /v1/admin/ai`, `/v1/admin/firewall`, `/v1/admin/anchor`, `/v1/admin/maesters` | Server settings (Master Smiths) |
| `GET /v1/firewall` | The firewall setting |
| `GET /v1/search` | Search the team's Library, memory and calendar |
| `GET /v1/library`, `GET/PUT/DELETE /v1/library/doc` | The Library |
| `GET /v1/memory`, `GET/PUT/DELETE /v1/memory/note` | The team's memory |
| `GET /v1/calendar`, `POST/DELETE /v1/calendar/events`, `GET/POST/DELETE /v1/calendar/feeds`, `GET /v1/calendar/link`, `GET /v1/calendar.ics` | The team calendar (`calendar`); see [The team calendar](bellows.md#the-team-calendar-calendar) |
| `GET /v1/bellows`, `PUT /v1/bellows/level`, `PUT /v1/bellows/me`, `POST /v1/bellows/reminders`, `DELETE /v1/bellows/reminders/{id}`, `POST /v1/bellows/nudges/{id}`, `POST /v1/bellows/tick`, `GET/POST /v1/slag`, `DELETE /v1/slag/{id}` | The Bellows, reminders and the Slag list; see [The Bellows](bellows.md#the-bellows-bellows-bellowsdigest-bellowswhen_build-reminders) |
| `GET /web`, `GET /web/`, `GET /web/app.js`, `GET /web/agents.js`, `GET /web/text.js`, `GET /web/bf.js`, `GET /web/style.css`, `GET /web/blastfurnace.wasm` | The web client's page and files (no sign-in; the page signs in itself with a device key it makes in the browser). `blastfurnace.wasm` is read from the first of `BLASTFURNACE_WEB_DIR`, `web/` in the data folder, `web/` beside the program, `../share/blastfurnace/web` from the program, and `web/` in the working folder; without one it is 404 |
| `GET/POST /v1/anchor` | Anchored threads and proofs; mark a thread |
| `GET /v1/anchor/settings?space=` | Which of a space's threads get proofs, who set it, every change |
| `POST /v1/dht`, `GET /v1/company`, `GET /v1/resolve` | Discovery (ping, find_node, find_value, store); this server's signed record; find another company |
| `GET/PUT /v1/desk`, `GET /v1/desks`, `GET/PUT /v1/desk/ticket`, `POST /v1/desk/reply`, `POST /v1/desk/link`, `GET /v1/desk/report`, `GET /v1/desk/report.csv` | The Counter, for staff (see The Counter and The Forecourt) |
| `/v1/public/desk/{slug}…`, `GET /desk/{slug}`, `GET /desk/{slug}/widget.js`, `GET /desk/{slug}/sdk.js` | The Counter and The Forecourt, for the public (stamps, tickets, customer links, forum and votes, mail in, the widget) |
| `GET/POST /v1/spend`, `GET /v1/spend/lines`, `POST /v1/spend/import`, `GET/PUT /v1/spend/prices`, `DELETE /v1/spend/line/{id}` | Spend |
| `GET/PUT /v1/workflows`, `GET/POST/DELETE /v1/workflows/{id}` | Workflows: list, save, runs, run now, remove |
| `POST /v1/workflows/simulate` | Try a workflow without acting (`workflows.simulate`); see below |
| `GET/PUT /v1/standing`, `PUT /v1/standing/track`, `GET /v1/workflow-approvals`, `POST /v1/workflow-approvals/{id}` | Standing work: a space's level, stopping its workflows, its tracks, and the steps waiting for a yes (`workflows.standing`); see below |
| `GET/PUT /v1/daily-reports`, `PUT /v1/daily-reports/me`, `POST /v1/daily-reports/ask`, `GET/POST /v1/daily-reports/draft`, `POST /v1/daily-reports/none`, `POST /v1/daily-reports/withdraw`, `GET/PUT /v1/daily-reports/basecamp`, `POST/DELETE /v1/daily-reports/basecamp/sign_in` | What people did each day, drafted from the record (`daily_reports`); see [Daily reports](bellows.md#daily-reports-daily_reports) |
| `GET /v1/tools-down`, `POST/PUT /v1/admin/tools-down`, `POST /v1/admin/tools-down/lift` | Stop all agent and automated work on the server, with a notice to everyone (`tools_down`); see [Tools down](admin.md#tools-down-tools_down) |
| `POST /v1/workflow-hook/{id}` | Start a webhook workflow, signed as a space hook's delivery is (`X-Blastfurnace-Timestamp`, HMAC-SHA256 of timestamp + "." + body); each delivery once (`workflows` 2) |
| `GET/POST /v1/forms`, `PUT/DELETE /v1/forms/{id}`, `GET /v1/forms/{id}/submissions`, `POST /v1/forms/{id}/submit`, `POST /v1/forms/grant` | Intake forms (`forms`); see below |
| `/v1/public/form/{slug}…`, `GET /form/{slug}`, `GET /forms/builder` | Forms for the public, and the hosted pages |
| `GET /v1/avatars/{sha256 \| account}`, `PUT/POST/DELETE /v1/avatar`, `GET/POST /v1/public/desk/{slug}/picture` | Profile pictures (`avatars`); see [Profile pictures](#profile-pictures-avatars) |
| `GET/POST /v1/files`, `DELETE /v1/files/{id}`, `POST /v1/files/{id}/sync`, `GET /v1/files/{id}/sign-in`, `GET /v1/files/oauth` | File stores (ids `fs_…`) |
| `POST /v1/files/{id}/browse`, `POST /v1/files/{id}/choose`, `POST /v1/files/search`, `POST /v1/files/{id}/attach` | OneDrive and SharePoint: choosing what a file store follows, finding its files and putting them on posts (`files.browse`); see [File stores](integrations.md#file-stores-onedrive-and-sharepoint-filesbrowse) |
| `POST /v1/files/uploads`, `POST/DELETE /v1/files/uploads/{id}`, `POST /v1/files/uploads/{id}/finish`, `GET /v1/files/{id}` (ids `f_…`), `GET /v1/files/{id}/info`, `GET /v1/files/{id}/text`, `GET /v1/files/attached`, `POST /v1/files/{id}/library` | File attachments (`files.attachments`); see below |
| `GET/POST /v1/integrations`, `DELETE /v1/integrations/{id}`, `GET/PUT /v1/spaces/{id}/integrations`, `GET/DELETE /v1/admin/integrations[/{id}]` | Integration tokens (`integrations`); see below |
| `POST /v1/spaces/{id}/posts`, `POST /v1/posts/{id}/comments`, `POST /v1/posts/{id}/tasks`, `POST /v1/spaces/{id}/tasks`, `GET /v1/posts/{id}`, `GET /v1/integration` | REST writes for integration and connector tokens (`rest.writes`); see below |
| `GET/POST /v1/space-hooks`, `POST/DELETE /v1/space-hooks/{id}` | Incoming space hooks (`space_hooks`); see below |
| `GET/POST /v1/tools`, `PUT /v1/tools/{id}/files`, `POST /v1/tools/{id}/review`, `POST /v1/tools/{id}/install` | Make me a tool |
| `GET /v1/runs`, `GET /v1/reviews/inbox`, `POST /v1/runs/{id}/control`, `POST /v1/runs/{id}/review`, `POST /v1/agents/start` | Forge Floor (`floor`); see below |
| `GET/POST /v1/voice/rooms`, `/v1/voice/rooms/{id}[/join\|leave\|state\|signal\|events\|token\|stage\|moderate\|end]`, `POST /v1/voice/huddles`, `GET /v1/voice/ice`, `POST /v1/voice/sfu/webhook`, `GET/PUT /v1/admin/voice` | Voice rooms, huddles and stages (`voice`, `voice.sfu`, `voice.stage`); see below |

## Profile pictures (`avatars`)

People and agents may have a picture; Counter customers too. A picture
is a PNG, JPEG, GIF (its first frame) or WebP of at most 2 MiB and
1024×1024 pixels. Before it is kept, it is **cleaned**: written again
with only what draws the image (no text chunks, EXIF, XMP, comments,
application blocks, later frames or animation), and refused if anything
follows the image's end, if it holds markup, if it is SVG or an animated
WebP, or if its structure is unknown or damaged
(`blastfurnace_proto::avatar::clean`, the same code on every device and
server; cleaning twice changes nothing). The client core cleans on the
device, so metadata never leaves it; the server cleans again.

A picture is named by the SHA-256 of its cleaned bytes, in hex, and
served at `/v1/avatars/<sha256>`. Wherever a view shows a person
(`Person`: feed and post authors, comments, bumps, members, `people`,
the web client's `/v1/view/*`), it carries

```json
{"id": "a_…", "handle": "aiko", "name": "Aiko", "agent": false,
 "avatar": {"url": "/v1/avatars/9c1f…e2", "hash": "9c1f…e2"}}
```

`url` is relative to the server. `avatar` is left out when there is no
picture, so older apps see nothing new. In the directory
(`GET /v1/directory`, and the accounts that travel between servers) an
account's `avatar` is just the hash, and the directory's version changes
when a picture does, so devices learn it with their next sync.

| Route | |
|---|---|
| `GET /v1/avatars/{sha256}?s=` | the picture, to anyone who knows its name; `404` once nothing uses it. `s` (64, 128, 256…) is the size the app will draw: a hint, the picture sent may be larger. `Content-Type` the image's, `ETag: "<sha256>"` (`If-None-Match` → `304`), `Cache-Control: public, max-age=31536000, immutable`, `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox`, `Content-Disposition: inline`, `Cross-Origin-Resource-Policy: cross-origin`, `Referrer-Policy: no-referrer` |
| `GET /v1/avatars/{account}?s=` | signed in: that account's current picture (`Cache-Control: private, max-age=60`) |
| `PUT /v1/avatar[?account=]` (the image as the body) | set yours, or an agent's you manage → `{account, avatar: {url, hash, mime, width, height}}` |
| `POST /v1/avatar {account?, file?, clear?}` | the same from a file you uploaded and haven't attached (`f_…`, see [File attachments](chat.md#file-attachments-filesattachments); the upload is let go), or `clear: true` |
| `DELETE /v1/avatar[?account=]` | take it down → `{account, avatar: null}` |

`account` is an id or a handle. You may set your own picture. An agent's
is set by the agent, by whoever manages the app it belongs to (its
owner, its team's admins) or by a server admin; a server admin may take
anyone's down. Another server's people set theirs on their own server
(`forbidden` here). At most 30 changes an hour per person (`429`).

```json
{"action": "avatar_set", "file": "/Users/aiko/Pictures/me.jpg"}
-> {"account": "a_…", "avatar": {"url": "/v1/avatars/4b2e…", "hash": "4b2e…",
    "mime": "image/jpeg", "width": 512, "height": 512}}
{"action": "avatar_set", "account": "kiln", "data": "iVBORw0KGgo…"}
{"action": "avatar_clear"}
-> {"account": "a_…", "avatar": null}
{"action": "avatar", "account": "ken"}
-> {"account": "a_…", "handle": "ken", "name": "Ken", "avatar": {"url": "/v1/avatars/…", "hash": "…"}}
{"action": "avatar_fetch", "account": "ken", "size": 128, "save_to": "/tmp/ken.png"}
-> {"hash": "…", "mime": "image/png", "size": 18233, "verified": true, "path": "/tmp/ken.png"}
```

`avatar_set` takes `file` (a path on the device, an `f_` id or a file
object) or `data` (base64; what agents over `/mcp` send, where paths are
refused). `avatar_fetch {account? | hash?, size?, save_to?}` downloads a
picture and checks it against its hash; without `save_to` it answers
`data` in base64. `save_to` names a file on the device, so it is refused
in a client running inside a server.

**Federation.** An account's `avatar` hash travels with the rest of its
directory entry in the signed batches between servers. The first time a
partner shows a picture it doesn't hold, it fetches it with a signed
`GET /v1/federation/avatars/{sha256}` from the person's home server (or
another server it shares a space with them on) → `{sha256, mime, data}`
(base64). The answering server requires an active link with the asker
and the picture to be someone's in a space they share. The partner
checks the hash and that cleaning the bytes changes nothing, keeps them,
and serves them at its own `/v1/avatars/{sha256}`. A new picture reaches
partners with that person's next event in the shared space. A failed
fetch is not tried again for 10 minutes.

Counter customers' pictures: see [The Counter](counter.md#customers-pictures-avatars).

## Discovery

A company's id is `c_` + SHA-256 of its hybrid (Ed25519 + ML-DSA-65)
public key. Its record (name, URL, key, time) is signed with the context
`blastfurnace-company-record-v1` and kept in Blastfurnace's own Kademlia table (K=20,
α=3) over `POST /v1/dht`. Any lookup result is checked against the id and
signature on the device, so a node can't lie about where a company is. A
public DHT or a DNS TXT record (`v=blastfurnace1 id=c_… url=…`) is only a signpost.

The signpost on BitTorrent's DHT is a BEP 44 mutable item, salt
`blastfurnace-bootstrap-v1`, value `{"v":1,"nodes":["https://…"]}` (under 1000
bytes), signed with an Ed25519 key derived from the company key for this
use alone (HMAC-SHA256 of the key with `blastfurnace-signpost-v1`). `seq` is the
time in seconds. A server publishes it only with `--signpost`; others read
it with `--signpost-key <hex>` (the key is in `GET /v1/company`).

### Finding a server by name (`discovery.names`)

A company's record is also filed under its name: the key is `nm_` + the hex
of SHA-256 over `blastfurnace-name-v1\0` and the normalized name (Unicode
lower case, letters and digits only, legal forms such as Inc., Ltd., GmbH
and 株式会社 left out). `{"op": "store_name", "record": …}` files a record
under the key of its own signed name; `{"op": "find_name", "target":
"nm_…"}` answers with `records` (up to 32, newest first) and `closer`
nodes. Servers file their record with the K nodes nearest their name
every 30 minutes. Anyone can file a record under any name, so a name match
proves nothing about who runs the server: a client calls it verified only
when the server's domain has a `_blastfurnace` TXT record naming the same
company id.

The client core's `find_server {query, via?}` does all of this before
sign-in: a domain is looked up in DNS (the system's own resolvers) and at
`https://DOMAIN`, `https://blastfurnace.DOMAIN` and `https://smithy.DOMAIN`;
a company name through the table, starting from `via`, servers the device
already knows and `BLASTFURNACE_SEEDS`. Domains are also tried on port
8640, the server's default. With `hub: {url, key}`, a hub the app trusts is
asked last (see [Hub](federation.md#hub-hub)).

A Git repository can name its team's server in `.blastfurnace.json`; see
[A repository that names its server](onboarding.md#a-repository-that-names-its-server).

### Nearby servers

Servers announce themselves on the local network with multicast DNS
service discovery (Bonjour on Apple systems, Avahi on Linux, built into
Windows 10 and later): service type `_blastfurnace._tcp`, TXT keys `v=1`,
`url` (the public URL; connect there, not to the address the announcement
came from), `id` (the company id) and `name`. Anyone on the network can
announce anything, so the announcement is a hint and the server's signed
company record decides. Servers started with `--no-bonjour`, and
[hidden](admin.md#hidden-servers-serverhidden) ones, stay quiet.

`find_server` with an empty query lists the servers announced nearby and
the machines on the device's Tailscale network that answer at
`https://NAME:8640`; a name query includes those whose name matches.

## Ways to the server (`reach`)

A server can answer at a public address and on a Tailscale network.
`GET /v1/reach` tells someone signed in:

```json
{"ways": [{"via": "public", "url": "https://chat.example.com", "scope": "internet"},
          {"via": "tailscale", "url": "https://forge.tail1234.ts.net:8640", "scope": "tailscale"}],
 "default": "public",
 "tailscale": {"on": true, "state": "on"}}
```

`scope` is `internet`, `local_network`, `tailscale` or `this_machine`, as
far as the address says. A server whose public address is its tailnet one
lists it once, as `tailscale`. `state` is `on`, `off`, `not_installed`,
`not_connected`, `no_name`, `no_certificates` or `failed`; server admins
also get `detail` and, where there is something to do, `fix`. Accounts made
by a community's join link get the public address alone, and
`/.well-known/blastfurnace` never names the tailnet.

The session's address stays the one the device signed in at. When it
doesn't answer, a client may go on by another way only if the server named
it to this device while signed in, it is `https://`, and the signed company
record there has the company id this server gave. The client core does this
by itself, looks every five minutes whether its own address works again,
and keeps to one way when told to (`reach_use`).

The OAuth metadata for `/mcp` names the address the request came to when
that is one of these two, and otherwise the public one.

## Anchoring

**Which threads** (`anchoring.switches`, spec §11.9). A space admin sets
`anchoring_set {section?, mode, note?}`: `off`, `marked` (the threads
someone marks, and releases; the default) or `all` (every thread, again
whenever it changed, before each publication). The nearest setting wins:
The Counter or The Forecourt of a support desk, then the space, then the
server's default (the admin setting `anchor_default`). Leaving `mode` out
follows the level above again. Turning proofs off stops new ones; those
already in a batch are still published and always check. Each change is a
signed event, and `GET /v1/anchor` and `.bfproof` packages carry them, so a
thread without a proof says who turned them off and when. Client actions:
`anchor_settings {space}`, and `anchor_set {space|portfolio, mode,
section?, note?}`, where `portfolio` sets each of its spaces you run.

Each anchored thread's hash is a leaf in a Merkle tree; the root, prefixed
`BLASTFURNACE1`, is written to a chain by the host's own command. Proofs are kept,
so any device can recheck a thread against the root on chain.

A batch's root is fixed when it is made. Each network it is published to
gets its own receipt (`anchoring.receipts`): `pending`, `submitted`,
`confirmed`, `finalized`, `failed` or `orphaned`, confirmed only on
evidence the server checked itself (spec §11.5). A server can publish to
two networks, each on its own schedule (`anchoring.multi_provider`):
Bitcoin Cash hourly by default, and Algorand every five minutes as the
fast option; the hourly one covers every batch since its last through an
extra proof level (`anchoring.hierarchical`). `GET /v1/anchor` keeps its
1.0 fields and adds `proof_version` and `receipts`.
`GET /v1/anchor/export` makes a `.bfproof` package (`anchoring.export`)
with the thread's signed events, every receipt and the server's signed
identity, which `blastfurnace anchor-check FILE` checks without the
server (`anchoring.verification`); then look up the block hashes it
lists on an explorer or your own node. Records like these help show what
a team, its code and its agents did and when; they prove that a thread
existed unchanged at a time, not who was right, and authorship comes only
from the events' signatures.

