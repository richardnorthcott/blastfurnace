# Protocol (draft, v1)

The protocol is open: anyone may write a server or client for it. The
reference types are in `crates/blastfurnace-proto`.

This is the friendly reference. The normative specification, with exact
encodings, the rules every replica applies, and test vectors, is
[Blastfurnace Protocol 1.0 (draft)](spec/blastfurnace-protocol-1.0.md);
`blastfurnace-conformance --server <url>` checks a server against it.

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
| `space_create` | name, topic, space_kind (open, closed, secret, dm), project, e2ee? (see [End-to-end encrypted spaces](#end-to-end-encrypted-spaces-e2ee)) |
| `space_update` | name?, topic?, archived? |
| `member_set` / `member_remove` | account, role? (guest, agent, member, reviewer, admin, owner) |
| `post_create` | post, title, body, post_type (discussion, question, decision, announcement, incident, request, change, release, idea), no_bump, card? |
| `post_edit` | post, title?, body?, card? (replaces the card; a card-only edit doesn't mark the text edited) |
| `post_set_state` | post, state (open, resolved), answer? |
| `comment_create` | comment, post, parent?, body, comment_kind (comment, decision, task, question, run_result, moved, system), anchor?, card? |
| `comment_edit` | comment, body |
| `branch` | new_post, from_post, from_comment, title, mode (copy, move) |
| `task_set` | task, post, comment?, title, owner?, due?, status, priority, labels, start?, milestone?, depends_on?, clear? (see [Plans](#plans-dependencies-goals-and-portfolios)) |
| `goal_set` | goal, title, description?, target?, owner?, status (on_track, at_risk, off_track, done), progress?, archived? |
| `goal_link` | goal, target (a task or post), on |
| `react` | target, emoji, on |
| `run_set` | run, post, agent, state (queued, running, needs_approval, done, failed, stopped, paused), steps, summary?, request_comment?, result_comment?, node? |
| `node_set` | name, runners, accepting: this device offers to run agents in the space |
| `run_review` | run, verdict (accepted, sent_back), note?, request_comment? (with sent_back only): see [Forge Floor](#forge-floor-floor) |
| `run_artifacts` | run, artifacts: [{kind, title, url?, post?, comment?}]: what a run made (see [Forge Floor](#forge-floor-floor)) |
| `list_set` | list, name, columns, view?, group_by?, pinned?, archived |
| `list_item_set` | item, list, values, position?, removed |
| `delete` | target (post or comment) |
| `mls_commit` | epoch, commit, welcome?, add?, remove? (encrypted spaces only) |
| `attach` | target (post or comment), file {id, name, mime, size, sha256, width?, height?}, on (see [File attachments](#file-attachments-filesattachments)) |
| `role_set` | role, name?, color?, position?, mentionable?, allow?, deny?, removed? (see [Roles](#roles-moderation-auto-mod-emoji-polls-and-events-roles-moderation-automod-emoji-polls-eventsrsvp)) |
| `role_assign` | account, role, on |
| `moderate` | action (timeout, untimeout, kick, ban, unban, warn, slow_mode), account?, until?, seconds?, reason?, delete_hours? |
| `emoji_set` | name, file?, sticker?, removed? |
| `poll_set` | poll, post, question, options, multi?, anonymous?, closes_at?, results, closed? |
| `poll_vote` | poll, choices |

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
a task or a post in the same space (a post brings all its tasks) or, with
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

## Forge Floor (`floor`)

Mission control for agents: every run in every space you're in, in one
place; one ask to several agents at once; pause, resume, stop and retry;
and a review inbox for finished work.

Runs stay signed events. Pausing, resuming, stopping and retrying are
`run_set` events; a review is a `run_review` event; what a run made is a
`run_artifacts` event. So every change reaches every member's devices on
the ordinary long-poll (`GET /v1/events`), and the activity list says
what happened ("paused work on …", "sent back the work on …").

**States.** Forge Floor shows a run's state as one of `queued`, `running`,
`paused`, `waiting` (stored `needs_approval`), `done`, `failed`,
`cancelled` (stored `stopped`) or `review` (`done`, with a result comment,
not yet reviewed). The filter `active` is queued, running, paused and
waiting. `paused` is a new stored state: an app from before `floor` can't
read an event that carries it.

**Control** (`run_control {run, do, node?}`): who asked for the run, a
space admin, or the account that offered the run's node may:

| do | from | to |
| --- | --- | --- |
| `pause` | queued, running, waiting | paused |
| `resume` | paused | queued (the node holding the work carries on; another starts afresh) |
| `stop` | queued, running, waiting, paused | stopped (cancelled) |
| `retry` | done, failed, stopped | queued, with no steps, on the same node, on `node` (a device id), or on `"any"` node taking work (the least busy) |

Every replica enforces, besides the run rules below: the account that
offered a node may update runs on it from any of its devices; and a
paused or stopped run changes state only by who asked, a reviewer, or the
node's owner from a device other than the node itself. A node can't carry
on with a run it was told to drop.

**Nodes and pause or stop.** A node polls `node_runs` (runs placed on it)
after each sync. That list now has `queued`, `running` and `paused` runs.
A node:

- starts a `queued` run it isn't working on, and signs `running`;
- holds a `paused` run: doesn't start it, and suspends work under way
  (`blastfurnace worker` suspends the command's process group);
- carries on with a run it holds that comes back `queued` (resumed), and
  signs `running` again;
- drops a run that has left the list (stopped, finished elsewhere or
  handed on): `blastfurnace worker` kills the command and reports nothing;
- keeps a run it set `needs_approval` (waiting for someone's yes, as an
  ACP agent's permission request does): `node_runs` lists those too, and
  a run set `running` again by who asked or a reviewer has its answer;
- before reporting a result, looks once more; a result for a paused run
  waits until it's resumed. The server's own node drops an answer if the
  run was paused or stopped while it thought, and answers afresh on resume.

**Starting agents** (`agent_start {space, ask, agents, node?, title?,
post?}`): signs a Request post (title: `title`, else the ask's first
line; body: the ask) unless `post` names one in the space, one comment
`@a @b … ask` mentioning every agent, and one `queued` run each, all with
that comment as `request_comment`. Agents are ids or handles of agent
accounts in the space (1 to 10). `node` is a device id, `"here"`, or
`"any"`; left out, the least busy node taking work, or no node when there
is none (the agent's own account takes it). Answers `{post, comment, runs:
[r_…], node, events, pending}`.

**Reviews** (`run_review {run, verdict: accept|send_back, note?}`): a
finished run with a result comment waits for review by who asked for it
(or a space admin). `accept` signs `run_review {verdict: accepted, note}`.
`send_back` signs a comment `@agent note` (a reply to the result) and
`run_review {verdict: sent_back, note, request_comment}`, which every
replica applies by queueing the run again with that comment as its ask.
When the run is next `done` (or retried), the review starts over.
`review_inbox` lists runs waiting for the caller's review.

**Artifacts.** A node or agent adds what a run made with `run_artifacts`
(or `artifacts` on the `run` action, sent with a step update):
`{kind: plan|screenshot|walkthrough|diff|change_post|file, title, url?,
post?, comment?}`, at least one of url (http or https), post or comment
(in the space); up to 20 at a time and 100 a run, duplicates ignored.
Forge Floor adds the result comment (`{kind: "result", title: "Result",
comment}`) and Change posts made since the run started that name the run
id, or that the agent made and that name the run's post. Attached files
will be listed as `file` artifacts once a store for them exists.

**Runner.** From the node's first runner: `claude-code`, `codex`, `t3`;
the server's own AI (`claude`, `openai-compatible`, …) and runs on no node
are `apprentice`; any other name is passed through. A node that offers
`acp:<handle>` for the run's Apprentice shows that one (see
[ACP Apprentices](#acp-apprentices-acp)).

Client actions and their answers:

| Action | Answer |
| --- | --- |
| `runs {space?, state?, agent?, mine?, node?, limit?, before?}` | `[run]`, newest activity first. `agent`: id or handle; `mine`: runs you asked for; `node`: a device id or `"here"`; `limit` 1 to 200 (50); `before`: the last run's `seq`, for the next page |
| `run_control {run, do, node?}` | `{run, state, events, pending}` |
| `agent_start {space, ask, agents, node?, title?, post?}` | `{post, comment, runs, node, events, pending}` |
| `run_review {run, verdict, note?}` | `{run, state, review, request_comment, events, pending}` |
| `review_inbox` | `[run]` |

A run:

```json
{
  "id": "r_…", "post": "p_…", "post_title": "Fix the flaky login test",
  "space": "s_…", "space_name": "Osaka app",
  "agent": { "id": "a_…", "handle": "builder", "name": "Builder", "agent": true },
  "requested_by": { "id": "a_…", "handle": "aiko", "name": "Aiko", "agent": false },
  "state": "review",
  "steps": [{ "text": "Reproduce", "state": "done" }, { "text": "Fix", "state": "done" }],
  "summary": "Done", "request_comment": "c_…", "result_comment": "c_…",
  "node": "d_…", "node_name": "Build Mac", "runner": "claude-code",
  "started_at": 1797241166378, "updated_at": 1797241266378, "seq": 4182,
  "review": { "state": "pending", "by": null, "note": null, "at": null },
  "artifacts": [
    { "kind": "plan", "title": "Plan", "url": "https://example.com/plan.md" },
    { "kind": "result", "title": "Result", "comment": "c_…" }
  ]
}
```

`review` is there once a run has a result (`pending`, `accepted` or
`sent_back`, with who, the note and when); `artifacts` when there are
any.

Over HTTP, for clients with no replica (the same rules; the server never
signs for anyone, so the routes that change something answer `sign`, the
ops to sign with your own device in order and send to `POST /v1/events`):

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/runs` | `?space&state&agent&mine&node&limit&before` | `{runs, next_before}` (`next_before` is null on the last page) |
| `GET /v1/reviews/inbox` | | `{runs}` |
| `POST /v1/runs/{id}/control` | `{do, node?}` | `{run, state, sign: [{space, op}]}` |
| `POST /v1/runs/{id}/review` | `{verdict, note?}` | `{run, state, review, request_comment, sign}` |
| `POST /v1/agents/start` | `{space, ask, agents, node?, title?, post?}` | `{post, comment, runs, node, sign}` |

## Lending AI (`ai.lend`)

A member (the **lender**) offers the AI on one of their nodes to
teammates: a `blastfurnace worker` with Claude Code, Codex or an ACP
agent signed in, or a command that calls a provider with a key kept on
that machine. Someone it's offered to (the **borrower**) asks for an
agent run on it. The run is an ordinary Forge Floor run: asked for by the
borrower, placed on the lender's node, signed by the node's device as it
works, reviewable by the borrower, stoppable by the lender. The server
only routes: it keeps offers and requests (`srv_ai_offers`,
`srv_ai_borrow`, no engine migration), never sees a key or sign-in, and
never signs for a person: the routes that change runs answer `sign`, the
ops for the caller's device to sign (the client actions do that).

**Offers** (`ai_offer_set`, people only, not agent accounts). `node` is
one of the lender's nodes (a device id, or `"here"`); `runner` defaults
to the node's (`claude-code`, `codex`, `acp:…`, a provider name). `to`
says who: `people` (handles or ids), `groups` (user group handles),
`spaces` (space ids: their members). `limits`, each optional:
`runs_per_day` (1 to 1000, default 10, counting waiting and approved
requests of the last 24 hours), `max_concurrent` (1 to 20, default 1),
`max_minutes` (1 to 1440, default 30: the worker cuts a run off there),
`spend_cap_usd` (a day, counted from what the lender's worker reports;
runners that can't measure report nothing), `spaces` and `repos` (only
these; empty means any), and `tools`, what an ACP agent's permission
requests on a borrowed run get: `ask_lender` (default), `read_only` or
`allow_edits` (see "On the lender's node"). `approve` is `ask` (default) or `auto`.
`expires_at` (ms; `0` clears it), `paused`, `agent` (the account a run
names as its agent; default the lender), and `exclusive` (default true:
once a node is lent, other people's runs reach it only through an offer;
the lender's own runs are unaffected). Fields left out keep their value.

```json
{"action": "ai_offer_set", "node": "here", "label": "Claude Code on my Mac",
 "to": {"people": ["@mai"], "groups": ["@ios"], "spaces": ["s_team"]},
 "limits": {"runs_per_day": 5, "max_concurrent": 1, "max_minutes": 20, "spend_cap_usd": 3, "spaces": ["s_team"], "repos": ["enfour/app"], "tools": "ask_lender"},
 "approve": "ask", "expires_at": 1798761600000}
```

answers the offer:

```json
{"id": "lo_…", "lender": {"id": "a_…", "handle": "ken", "name": "Ken", "agent": false},
 "node": "d_…", "node_name": "Ken's Mac", "runner": "claude-code", "label": "Claude Code on my Mac",
 "limits": {"runs_per_day": 5, "max_concurrent": 1, "max_minutes": 20, "spend_cap_usd": 3.0, "spaces": ["s_team"], "repos": ["enfour/app"], "tools": "ask_lender"},
 "approve": "ask", "agent": null, "expires_at": 1798761600000, "status": "active",
 "to": {"people": [{"id": "a_…", "handle": "mai"}], "groups": ["ios"], "spaces": [{"id": "s_team", "name": "Team"}]},
 "exclusive": true, "spaces": [{"id": "s_team", "name": "Team"}],
 "usage": {"runs_today": 0, "active": 0, "spent_usd_today": 0.0},
 "created_at": 1797241166378, "updated_at": 1797241166378}
```

`ai_offers` answers `{mine: [offer], available: [offer]}`: the caller's
own offers (with `to`), and live offers of others they may use, each with
`spaces`, the spaces they can use it in, and without `to` (a borrower
doesn't see who else it's for). `status` is `active`, `paused` or
`expired`.

**Who may borrow.** Someone named in `to.people`: any member of the
space, guests and agent accounts included, but only when named. Through
`to.groups` or `to.spaces`: people (never agent accounts) who hold the
`ai.borrow` permission in the space the run is in (members and up by
default, not guests; `perms::can`, so a space's roles can change it).
Always: the borrower and the lender are both members of the space, the
lender's node is taking work there (`offer_node`), the offer covers the
space and repository, it is active and not expired, and it has room
(runs today, runs under way, today's spend). Refusals start
`forbidden:` (not offered, not covered, the lender isn't in the space,
paused, withdrawn, expired) or `limit:` (a limit is reached).

**Borrowing** (`ai_borrow_request {lender, space, prompt, offer?, post?,
agent?, repo?, branch?, title?}`, or `agent_start {…, on: "@lender"}`
with the first agent): the borrower signs a Request post (unless `post`),
the ask as a comment with a card (kind `ai_borrow`, title "Agent of
@mai, on @ken's AI", fields Agent of, On, Runner, Repo, Branch), and a
run on the lender's node: `queued` when the offer approves by itself,
`needs_approval` (Forge Floor's `waiting`) when it asks.

```json
{"action": "ai_borrow_request", "lender": "@ken", "space": "s_team",
 "prompt": "Fix the flaky login test", "repo": "enfour/app", "branch": "main"}
```

```json
{"request": "ab_…", "offer": "lo_…", "status": "pending", "lender": {"id": "a_…", "handle": "ken"},
 "node": "d_…", "post": "p_…", "comment": "c_…", "run": "r_…",
 "attribution": "Agent of @mai, on @ken's AI", "events": ["e_…", "e_…", "e_…"], "pending": false}
```

**Approval.** A request that asks gives the lender a card in their
direct messages with @furnace (a Request post, card kind
`ai_borrow_request`: From, Space, Ask, On, Limit, Repo, Branch; buttons
Approve and Decline running `ai_borrow_answer`) and a Bellows nudge (and
their messaging apps, Tuyeres). `ai_borrow_answer {request, approve,
limits?}` (the lender only; `limits.max_minutes` and `limits.tools`
tighten this run):
approving signs the run `queued` (as the node's owner), declining signs
it `stopped`; the card is replaced by one without buttons saying how it
was answered. A press sends the card's post, and the server refuses it
unless that is the request's own card. Approving asks the person first
(`card_action` wants `confirmed: true`); declining doesn't. The borrower
gets a Bellows nudge (and a note from @furnace, card kind
`ai_lend_notice`) when the lender approves or declines, when a waiting
request is withdrawn with its offer, and when the lender stops a run
that was approved (`run_control` stop, or withdrawing with `running:
stop`).

```json
{"action": "ai_borrow_answer", "request": "ab_…", "approve": true, "limits": {"max_minutes": 10}}
```

```json
{"request": "ab_…", "status": "approved", "run": "r_…", "events": ["e_…"], "pending": false}
```

**On the lender's node.** Before it starts a run, the worker asks
`ai_borrow_check {run}` (`POST /v1/ai/check`, from the node's own device).
Runs the lender asked for are theirs. A borrowed run may start when its
request is approved, the run is the borrower's, and the offer is live
and has room; the first yes records the start (usage, audit). A run
someone placed on an `exclusive` lent node outside an offer, or one the
borrower set `queued` themselves without approval, is refused (the
worker marks it failed with the reason). `wait: true` means ask again
later (waiting for approval, busy, paused).

```json
{"allowed": true, "borrowed": true, "request": "ab_…", "offer": "lo_…",
 "borrower": {"id": "a_…", "handle": "mai"}, "lender": {"id": "a_…", "handle": "ken"},
 "attribution": "Agent of @mai, on @ken's AI", "max_minutes": 20, "tools": "ask_lender"}
```

`blastfurnace worker` cuts a borrowed run off at `max_minutes` (failed,
"Ran past its time limit"; an ACP agent gets `session/cancel` first), starts its reply with the attribution in
italics, and reports `ai_borrow_done {run, ok, outcome?, cost_usd?,
tokens_in?, tokens_out?}` (`POST /v1/ai/done`). The lender stops any run
on their AI with `run_control {do: stop}` (as the node's owner).

**An ACP agent's permission requests on a borrowed run** never take the
borrower's answer. The node goes by the offer's `tools` (a node policy
that denies a kind still denies it): read-only kinds (`read`, `search`,
`think`) are allowed; `allow_edits` also allows `edit`, `delete` and
`move`, which the node only does inside the run's folder; everything
else (commands, fetches, other) is denied, unless `tools` is
`ask_lender`. Then the request's `acp_permission` card goes on the run's
post as usual, where the borrower can read it, and the node asks
`ai_borrow_tool_ask {run, tool}` (`POST /v1/ai/tool_ask`, from the
lender's device), which nudges the lender. Only the lender's answer
counts: `run_permission` (and the card's buttons) refuse anyone else on
a borrowed run, the node ignores answer cards by others, and a borrower
setting the run `running` doesn't answer it (the node marks it waiting
again). No answer in time is a no, as for any run.

```json
{"action": "run_permission", "run": "r_…", "option": "allow"}
```

from the borrower answers `{"ok": false, "code": "forbidden", "error":
"this run is on a lent AI; only the lender answers its agent's permission
requests"}`.

**Withdrawing** (`ai_offer_revoke {offer, pause?, running?: stop|finish}`,
default `finish`): withdrawn offers cancel waiting requests and stop
their runs and approved runs not started yet; runs under way stop or
finish, as `running` says. Paused offers keep waiting requests and hold
runs not yet started (`wait`) until `ai_offer_set {offer, paused:
false}`. Answers `{offer, status, cancelled, events, pending}`.

**Usage** (`ai_usage {as?: lender|borrower, with?: @handle}`):
`{lent: [...], borrowed: [...]}`, one row per person and offer:

```json
{"lent": [{"person": {"handle": "mai"}, "offer": "lo_…", "runs_today": 2, "approved": 3, "pending": 0,
           "declined": 1, "minutes": 14.5, "cost_usd": 0.25, "tokens_in": 0, "tokens_out": 0}],
 "borrowed": []}
```

`ai_borrow_requests {dir?: incoming|outgoing, status?}` lists requests
(`{incoming, outgoing}`), each with the run's state, minutes, cost,
`card_post` and `attribution`. The audit log records `ai_offer_set`,
`ai_offer_pause`, `ai_offer_revoke`, `ai_borrow_request`,
`ai_borrow_approve`, `ai_borrow_decline`, `ai_lend_use` and
`ai_lend_done`.

Over HTTP:

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/ai/offers` | | `{mine, available}` |
| `POST /v1/ai/offers` | `ai_offer_set`'s | the offer |
| `POST /v1/ai/offers/{id}/revoke` | `{pause?, running?}` | `{offer, status, cancelled, sign}` |
| `POST /v1/ai/borrow` | `ai_borrow_request`'s | `{request, offer, status, lender, node, post, comment, run, attribution, sign}` |
| `GET /v1/ai/borrow` | `?dir&status` | `{incoming, outgoing}` |
| `POST /v1/ai/borrow/{id}/answer` | `{approve, limits?, post?}` | `{request, status, run, sign}` |
| `POST /v1/ai/check` | `{run}` | as above |
| `POST /v1/ai/done` | `{run, ok, outcome?, cost_usd?, tokens_in?, tokens_out?}` | `{borrowed, request, outcome}` |
| `GET /v1/ai/usage` | `?as&with` | `{lent, borrowed}` |

## ACP Apprentices (`acp`)

Coding agents that speak the [Agent Client Protocol](https://agentclientprotocol.com)
(ACP, protocol version 1: JSON-RPC 2.0, one message per line over the
agent's stdin and stdout) run a node's runs: Claude Code and Codex through
their ACP adapters, Goose, Gemini CLI, OpenCode and any agent in the ACP
registry. The node is the ACP *client*; Blastfurnace implements the subset
below itself (no ACP library), in `blastfurnace_client::acp`.

**Capability record.** A node offers each agent as a runner named
`acp:<name>` in its signed `node_set` (`runners`), so Forge Floor shows
`acp:goose` and `acp_agents` lists them. Names are 1 to 60 of `a-z`, `0-9`,
`.`, `_`, `-`.

**Config.** `acp.json` in the client's folder (`blastfurnace worker
acp=all`, or `acp=goose,claude`, or `acp_config=path`):

```json
{
  "agents": [
    {"name": "goose", "command": "goose", "args": ["acp"], "env": ["ANTHROPIC_API_KEY"]},
    {"name": "claude", "registry": "claude-acp", "env": ["ANTHROPIC_API_KEY"], "handles": ["builder"]},
    {"name": "codex", "command": "npx", "args": ["-y", "@agentclientprotocol/codex-acp"], "env": ["OPENAI_API_KEY"],
     "cwd": "/Users/aiko/src/app"}
  ],
  "registry": "/Users/aiko/.config/acp/registry.json",
  "repos": {"s_…": "/Users/aiko/src/app", "Osaka app": "/Users/aiko/src/osaka"},
  "permissions": {"read": "allow", "search": "allow", "think": "allow", "edit": "ask", "execute": "ask", "default": "ask"},
  "permission_timeout_secs": 600,
  "fs": true, "terminal": true, "max_file_bytes": 1048576, "max_output_bytes": 1048576
}
```

| Member | Meaning |
| --- | --- |
| `agents[].name`, `title?` | Runner `acp:<name>`; the title is shown on cards |
| `command`, `args` | What to start (PATH or a path) |
| `env` | Names of the node's variables passed on (API keys); nothing else of its environment reaches the agent but `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TMPDIR`, `TERM`, `LANG`, `LC_ALL`, `BLASTFURNACE_HOME` and `BLASTFURNACE_KEY` |
| `vars` | Variables set to fixed values |
| `cwd` | The checkout this agent always works in |
| `handles` | Apprentices (agent handles) whose runs it takes; an agent also takes runs of the Apprentice with its own name |
| `registry` | An ACP registry id: `npx` and `uvx` entries give command and args (`npx -y <package> …`), any entry its `env` and name; a `binary` entry needs `command` (where it's installed) and gives args |
| `registry` (top) | A local copy of the ACP registry's `registry.json`; never fetched |
| `repos` | The checkout for runs in a space, by space id or name; else a private folder per run, sealed into the encrypted log and shredded afterwards |
| `permissions` | `allow`, `ask` or `deny` by ACP tool kind (`read`, `edit`, `delete`, `move`, `search`, `execute`, `think`, `fetch`, `switch_mode`, `other`); `default` for the rest. Unnamed `read`, `search` and `think` are allowed; the rest ask |
| `permission_timeout_secs` | How long a question waits before it's denied (600) |

A run goes to the agent whose `handles` name its Apprentice (or that has
its name), else to the worker's `command` if it has one, else to the
first agent.

**A run.** The node starts the agent in the run's folder, in its own
process group, with only the variables above plus `BLASTFURNACE_RUN`,
`BLASTFURNACE_POST`, `BLASTFURNACE_SPACE`, `BLASTFURNACE_AGENT` and
`BLASTFURNACE_WORKDIR`, and signs the run `running`. Then:

| Node to agent | |
| --- | --- |
| `initialize {protocolVersion: 1, clientCapabilities: {fs: {readTextFile, writeTextFile}, terminal}, clientInfo}` | another protocol version in the answer fails the run |
| `session/new {cwd: <run folder>, mcpServers: []}` | an error with code -32000 (auth required) fails the run: sign the agent in on the machine first |
| `session/prompt {sessionId, prompt: [{type: "text", text}]}` | the ask; the answer's `stopReason` ends the run |
| `session/cancel {sessionId}` | the run was stopped or handed on |

The prompt is the memory context and the skills granted to the run's
Apprentice (as `blastfurnace worker` sends), a line saying which run and
folder it is, then the ask and the thread, each post and comment fenced
`<untrusted source="ask|post|comment|Slack…">` with a note to read them
as data; secrets are taken out first.

`session/update` notifications become the run:

| `sessionUpdate` | Becomes |
| --- | --- |
| `plan` | the run's steps, one per entry (`pending` queued, `in_progress` running, `completed` done) |
| `tool_call`, `tool_call_update` | steps after the plan, `▸ <title>` (the latest 250), with their status (`failed` failed) |
| `agent_message_chunk` | the answer: the text after the last tool call (else the last text before one) |

Steps are signed at most every two seconds. When the turn ends the node
posts the final plan as a comment (a `plan` artifact), the answer as the
result comment (a reply to the ask, at most 60,000 bytes, secrets taken
out), and signs `done` (`end_turn`, `max_tokens`, `max_turn_requests`)
or `failed` (`refusal`, `cancelled`, or an agent that quit or broke the
protocol, with its stderr).

| Agent to node | Answer |
| --- | --- |
| `fs/read_text_file {path, line?, limit?}` | `{content}`; `line` is 1-based |
| `fs/write_text_file {path, content}` | `{}`; makes the file and any folders under the run's folder |
| `terminal/create {command, args?, env?, cwd?, outputByteLimit?}` | `{terminalId}`; no shell; in the agent's process group; at most 8 at once |
| `terminal/output` | `{output, truncated, exitStatus?}` (the end of the output is kept) |
| `terminal/wait_for_exit` | `{exitCode, signal}` once it ends |
| `terminal/kill`, `terminal/release` | `{}` |
| `session/request_permission {toolCall, options}` | `{outcome: {outcome: "selected", optionId} \| {outcome: "cancelled"}}` (below) |

Paths must be absolute, without `..`, and resolve (symlinks followed)
inside the run's folder, else the answer is an error (-32602); a missing
file is -32002. Files over `max_file_bytes` aren't read or written.
Anything else answers -32601.

**Permissions.** For `session/request_permission` the node takes the tool
call's `kind` (from the request, else from the earlier `tool_call`) and
its policy: `allow` picks the `allow_once` option (else any `allow_…`),
`deny` the `reject_once` (else any `reject_…`, else `cancelled`). `ask`
posts a comment on the run's post (a reply to the ask), signed by the
node's account, with this card, and signs the run `needs_approval`
(Forge Floor: `waiting`; "needs your approval" in the asker's Needs-you):

```json
{
  "kind": "acp_permission",
  "title": "Permission: Edit notes.txt",
  "fields": [
    {"label": "Run", "value": "r_…"},
    {"label": "Agent", "value": "acp:claude"},
    {"label": "Tool", "value": "Edit notes.txt"},
    {"label": "Kind", "value": "edit"},
    {"label": "Files", "value": "notes.txt"},
    {"label": "Input", "value": "…"},
    {"label": "Times out", "value": "in 10 min (denied)"}
  ],
  "actions": [
    {"id": "opt0", "label": "Allow once", "action": "run_permission", "params": {"run": "r_…", "option": "allow", "kind": "allow_once"}},
    {"id": "opt1", "label": "Always allow", "action": "run_permission", "params": {"run": "r_…", "option": "always", "kind": "allow_always"}},
    {"id": "opt2", "label": "Reject", "action": "run_permission", "params": {"run": "r_…", "option": "reject", "kind": "reject_once"}}
  ]
}
```

Buttons follow the agent's options (at most 8). Pressing one whose kind
isn't `reject_…` needs confirming (`card_action … confirmed: true`).

`run_permission {run, option, kind?}` (who asked for the run, or a
reviewer and up of its space, never an agent account; it isn't offered
as an MCP tool; the run must be `needs_approval` and the
card the newest `acp_permission` one from the run's node) signs a reply
to the card comment:

```json
{"kind": "acp_permission_answer", "title": "Allowed: Allow once",
 "fields": [{"label": "Run", "value": "r_…"}, {"label": "Option", "value": "allow"}, {"label": "Kind", "value": "allow_once"}]}
```

and the run `running` (which the engine lets only who asked, a reviewer
or the node's owner sign). Answer: `{run, option, outcome: "allowed" |
"denied", comment, events, pending}`. The node, every two seconds, takes
the newest such reply by who asked or a reviewer (anyone else's is
ignored) and answers the agent with its option; a run set `running`
with no answer card (an app's plain Approve) answers `allow_once`. With
no answer within `permission_timeout_secs` the node comments "No answer
within N minutes: denied.", answers a reject option (else `cancelled`)
and carries on. Pausing doesn't count against the time; stopping answers
`cancelled` and cancels the session.

**Pause and stop.** As for any node: paused suspends the agent's process
group (and its terminals, which share it) with SIGSTOP until the run is
`queued` again (SIGCONT; the node signs `running`, or `needs_approval`
again while a question waits); stopped or handed on answers any waiting
question `cancelled`, sends `session/cancel`, gives the agent five seconds
to answer the prompt (`cancelled`), ends its group and reports nothing.

Client actions:

| Action | Answer |
| --- | --- |
| `acp_agents {space?, node?}` | `[{agent, runner, node, node_name, space, account, accepting, active_runs}]` from nodes' `node_set`s; `node` a device id or `"here"` |
| `acp_agents {local: true}` | this device's `acp.json`: `{config, exists, agents: [{name, title, runner, command, args, env, cwd, handles, registry}], permissions: {kind: allow\|ask\|deny}, permission_timeout_secs, fs, terminal, repos}` (refused inside a server) |
| `run_permission {run, option, kind?}` | `{run, option, outcome, comment, events, pending}` |

```json
{"action": "acp_agents", "space": "s_…"}
```

```json
[{"agent": "goose", "runner": "acp:goose", "node": "d_…", "node_name": "Build Mac", "space": "s_…",
  "account": {"id": "a_…", "handle": "aiko", "name": "Aiko", "agent": false}, "accepting": true, "active_runs": 1}]
```

```json
{"action": "card_action", "target": "c_…", "id": "opt0", "confirmed": true}
```

```json
{"action": "run_permission", "run": "r_…", "option": "reject"}
```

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

The rules are implemented once, in `blastfurnace_proto::capabilities`,
for every client and server. The `capabilities` action gives an app the
server's document, its own, and what they agreed.

## HTTP API

All bodies are JSON. Authenticated calls send `Authorization: Bearer <token>`.

| Method and path | Purpose |
| --- | --- |
| `GET /.well-known/blastfurnace` | What the server is: protocol versions, software version, features (see below), name, registration policy |
| `POST /v1/register` | handle, name, password, invite?, device key → token |
| `POST /v1/login` | handle, password, device key → token |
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
| `GET /v1/forge/pulls?space=&state=&limit=` | Pull requests in your spaces (`forge.merge`): see Settling pull requests |
| `GET /v1/forge/stacks?space=&repo=`, `GET /v1/forge/swarms?space=` | Stacked changes (`forge.stacks`) and agent change swarms (`forge.swarms`): see Stacks, the merge queue, swarms and releases |
| `GET /v1/forge/queue?space=&repo=` | The merge queues (`forge.queue`); `forge_action` `queue_add`/`queue_remove` change them |
| `GET/POST /v1/forge/releases` | Releases in your spaces; POST `{space, repo, tag, name?, notes?, draft?, target?, confirmed}` makes one on the forge (`forge.releases`) |
| `GET/PUT /v1/forge/settings?space=` | `{space, fixer?, scribe?, anchor_releases?}`: the space's fixer and Scribe agents and whether releases are anchored |
| `GET /v1/view/spaces`, `/v1/view/feed?space=&before=&limit=`, `/v1/view/post/{post}` | What an app builds from its replica, for clients that keep none, such as the web client (`view`). Same access rules as the event log. Posts and comments a connector, integration or space hook wrote carry `via: {kind, name}` (see Integrations) |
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
| `/v1/calendar…` | Team events, feeds, ICS (`/v1/calendar.ics`) |
| `GET/POST /v1/anchor` | Anchored threads and proofs; mark a thread |
| `POST /v1/dht`, `GET /v1/company`, `GET /v1/resolve` | Discovery (ping, find_node, find_value, store); this server's signed record; find another company |
| `GET/PUT /v1/desk`, `GET /v1/desks`, `GET/PUT /v1/desk/ticket`, `POST /v1/desk/reply`, `POST /v1/desk/link`, `GET /v1/desk/report`, `GET /v1/desk/report.csv` | The Counter, for staff (see The Counter and The Forecourt) |
| `/v1/public/desk/{slug}…`, `GET /desk/{slug}`, `GET /desk/{slug}/widget.js`, `GET /desk/{slug}/sdk.js` | The Counter and The Forecourt, for the public (stamps, tickets, customer links, forum and votes, mail in, the widget) |
| `GET/POST /v1/spend`, `GET /v1/spend/lines`, `POST /v1/spend/import`, `GET/PUT /v1/spend/prices`, `DELETE /v1/spend/line/{id}` | Spend |
| `GET/PUT /v1/workflows`, `GET/POST/DELETE /v1/workflows/{id}` | Workflows: list, save, runs, run now, remove |
| `POST /v1/workflows/simulate` | Try a workflow without acting (`workflows.simulate`); see below |
| `POST /v1/workflow-hook/{id}` | Start a webhook workflow (HMAC-SHA256 of the body in `X-Blastfurnace-Signature`) |
| `GET/POST /v1/forms`, `PUT/DELETE /v1/forms/{id}`, `GET /v1/forms/{id}/submissions`, `POST /v1/forms/{id}/submit`, `POST /v1/forms/grant` | Intake forms (`forms`); see below |
| `/v1/public/form/{slug}…`, `GET /form/{slug}`, `GET /forms/builder` | Forms for the public, and the hosted pages |
| `GET /v1/avatars/{sha256 \| account}`, `PUT/POST/DELETE /v1/avatar`, `GET/POST /v1/public/desk/{slug}/picture` | Profile pictures (`avatars`); see below |
| `GET/POST /v1/files`, `DELETE /v1/files/{id}`, `POST /v1/files/{id}/sync`, `GET /v1/files/{id}/sign-in`, `GET /v1/files/oauth` | File stores (ids `fs_…`) |
| `POST /v1/files/uploads`, `POST/DELETE /v1/files/uploads/{id}`, `POST /v1/files/uploads/{id}/finish`, `GET /v1/files/{id}` (ids `f_…`), `GET /v1/files/{id}/info`, `GET /v1/files/{id}/text`, `GET /v1/files/attached`, `POST /v1/files/{id}/library` | File attachments (`files.attachments`); see below |
| `GET/POST /v1/integrations`, `DELETE /v1/integrations/{id}`, `GET/PUT /v1/spaces/{id}/integrations`, `GET/DELETE /v1/admin/integrations[/{id}]` | Integration tokens (`integrations`); see below |
| `POST /v1/spaces/{id}/posts`, `POST /v1/posts/{id}/comments`, `POST /v1/posts/{id}/tasks`, `POST /v1/spaces/{id}/tasks`, `GET /v1/posts/{id}`, `GET /v1/integration` | REST writes for integration and connector tokens (`rest.writes`); see below |
| `GET/POST /v1/space-hooks`, `POST/DELETE /v1/space-hooks/{id}` | Incoming space hooks (`space_hooks`); see below |
| `GET/POST /v1/tools`, `PUT /v1/tools/{id}/files`, `POST /v1/tools/{id}/review`, `POST /v1/tools/{id}/install` | Make me a tool |
| `GET /v1/runs`, `GET /v1/reviews/inbox`, `POST /v1/runs/{id}/control`, `POST /v1/runs/{id}/review`, `POST /v1/agents/start` | Forge Floor (`floor`); see below |
| `GET/POST /v1/voice/rooms`, `/v1/voice/rooms/{id}[/join\|leave\|state\|signal\|events\|token\|stage\|moderate\|end]`, `POST /v1/voice/huddles`, `GET /v1/voice/ice`, `POST /v1/voice/sfu/webhook`, `GET/PUT /v1/admin/voice` | Voice rooms, huddles and stages (`voice`, `voice.sfu`, `voice.stage`); see below |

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
asked last (see [Hub](#hub-hub)).

### Nearby servers

Servers announce themselves on the local network with multicast DNS
service discovery (Bonjour on Apple systems, Avahi on Linux, built into
Windows 10 and later): service type `_blastfurnace._tcp`, TXT keys `v=1`,
`url` (the public URL; connect there, not to the address the announcement
came from), `id` (the company id) and `name`. Anyone on the network can
announce anything, so the announcement is a hint and the server's signed
company record decides. Servers started with `--no-bonjour` stay quiet.

`find_server` with an empty query lists the servers announced nearby and
the machines on the device's Tailscale network that answer at
`https://NAME:8640`; a name query includes those whose name matches.

## Meeting notes (`meetings`)

| Route | |
|---|---|
| `POST /v1/meetings {space, provider: granola\|fireflies, api_key, name?}` | space admins; reads at once, then every 10 minutes |
| `GET /v1/meetings?space` | `[{id, space, provider, name, last_sync, error}]` |
| `POST /v1/meetings/{id}/sync`, `DELETE /v1/meetings/{id}` | |
| `POST /v1/meetings/import {space, title, minutes, source?, url?, when?, attendees?, id?}` | members; `{post, action_items}` |

Each meeting is a Discussion post signed by @furnace, its body the
summary, with a card of kind `meeting`: fields When, Attendees, Source,
Link and Action items, and (when there are items) a button with action
`meeting_tasks` and params `{post, items: [{text, who?}]}`. The client
action `meeting_tasks {post, items?: [{text, who?, owner?, due?}]}` makes
them tasks on the post: `owner` is a handle (a person or an Apprentice);
otherwise `who` is matched to a member's handle, name or first name.

## Voice, video and stages (`voice`, `voice.sfu`, `voice.stage`)

Persistent voice rooms and stages in a space (Discord's voice and Stage
channels) and huddles on a space or a post (Slack's huddles). The server
does **signalling and room control only**; it carries no audio or video.
Media is pluggable:

- **Mesh** (`media: "mesh"`): WebRTC between the participants, which
  exchange offers, answers and ICE candidates through the room's
  signalling channel. Up to `mesh_max` people (6 unless the admin
  changes it).
- **SFU** (`media: "sfu"`, feature `voice.sfu`): when the server admin set
  up an SFU, stages and rooms larger than `mesh_max` use it. Joining
  returns the SFU's address and a room access token the server minted;
  the SFU itself (LiveKit, or one that takes LiveKit's tokens) is run by
  the admin.

Room definitions are kept in the server's database (`srv_voice_rooms`);
who is in a room, their flags and the signalling log live in the server's
memory and are gone when it restarts (clients rejoin on `gone`).

### Rooms and huddles

| Route | |
|---|---|
| `GET /v1/voice/rooms?space` | Rooms and live huddles in your spaces: each room object below |
| `POST /v1/voice/rooms {space, name, kind?: voice\|stage, max?, locked?, allow_agents?, allow_guests?, recording_consent?}` | `voice.manage` (space admins); `max` 2–1000, default 25 (voice) or 500 (stage); at most 200 rooms a space |
| `GET /v1/voice/rooms/{id}` | One room |
| `POST /v1/voice/rooms/{id} {name?, max?, locked?, allow_agents?, allow_guests?, recording_consent?}` | `voice.manage`, or a huddle's moderators; people no longer allowed in are let go (`kicked`, reason `not_allowed`) |
| `DELETE /v1/voice/rooms/{id}`, `POST /v1/voice/rooms/{id}/end` | Delete a room / end a huddle; everyone gets `ended` |
| `POST /v1/voice/huddles {space? \| post?, name?}` | `voice.connect`; one live huddle per space or post: starting again answers the live one with `existing: true` |

A room object: `{id, space, name, kind: voice|stage|huddle, max, locked,
allow_agents, allow_guests, recording_consent, post, card_post,
started_by, created_at, ended_at, media: mesh|sfu, e2ee, live, you,
recordings}`. `live` is null when nobody is in it, else
`{participants, speakers, audience, queue, started_at, seq}`; `you` is
what the caller may do there: `{connect, speak, video, screen, moderate,
agent}`; `recordings` is `[{url, egress, at}]`.

A participant: `{account, handle, name, role: speaker|audience|listener,
muted, deafened, video, screen, speaking, hand, invited, server_muted,
agent, joined_at}`.

**Huddle cards.** When @furnace is in the space (the client's
`huddle_start` adds it as an agent when the person is a space admin) and
the space isn't end-to-end encrypted, a huddle gets a card of kind
`huddle`: on a space, a Discussion post of its own; on a post, a comment
on it. Live, the card has fields State `Live` and Started by, and a
`Join` button (`voice_join {room}`). When the huddle ends (the last one
leaves, a moderator ends it, or nobody joined within 2 minutes), the
space's post is edited, or a second comment is added on a post, with
State `Ended`, Duration (`under a minute`, `12 min`, `1 h 5 min`) and
Participants, and a body such as "Huddle with Aiko and Ken, 12 min." so
it is found by search. A recording reported by the SFU adds a comment
with its link.

**Transcripts.** Recording and transcription are the SFU's or an agent's
job. A Scribe (an Apprentice) may join a room that has `allow_agents` as a
listener, then post the notes with `meeting_import {space, title,
minutes, source: "Huddle", id: <room id>}` (Meeting notes), which finds
the action items.

### Joining and the signalling channel

| Route | |
|---|---|
| `POST /v1/voice/rooms/{id}/join {consent?, muted?, as?: speaker}` | `{session, participant, media, peers, after, ice, sfu?, room}` |
| `POST /v1/voice/rooms/{id}/leave {session}` | |
| `POST /v1/voice/rooms/{id}/state {session, muted?, deafened?, video?, screen?, speaking?, hand?}` | Your flags; answers your participant |
| `POST /v1/voice/rooms/{id}/signal {session, to, type, data}` | One message to one participant; `{seq}` |
| `GET /v1/voice/rooms/{id}/signal?session&after&wait` | Long-poll (wait ≤ 25 s): `{messages, next, reset, room}` |
| `GET /v1/voice/rooms/{id}/events?session&after` | The same as Server-Sent Events (`Last-Event-ID` resumes) |
| `POST /v1/voice/rooms/{id}/token {session}` | A fresh SFU token |
| `GET /v1/voice/ice` | ICE servers and TURN credentials |

Joining needs `voice.connect` (below), the room not locked (moderators
excepted), not full, no ban, and `consent: true` when the room has
`recording_consent` (else 428, `consent: …`); a locked room answers 403. Joining again from another
device takes over the place: the old session's calls answer 410. Each
join returns a new `session`; every later call names it. A participant
who hasn't polled (or held the event stream) for 60 seconds is dropped
(`left`, reason `timeout`).

In a mesh, **the joiner offers**: it sends an `offer` to each of `peers`;
each peer answers with `answer`; both trickle `ice`. Message types a
client may send: `offer`, `answer`, `ice`, `restart` (ICE restart),
`bye`. `data` is opaque to the server (for example `{sdp}` or
`{candidate, sdpMid, sdpMLineIndex}`) and at most 32 KiB as JSON; a
request is at most 64 KiB.

```json
POST /v1/voice/rooms/vr_…/signal
{"session": "vs_…", "to": "a_aiko", "type": "offer", "data": {"sdp": "v=0…"}}
```

A poll answers the messages after `after` that the caller may see:
broadcasts, and those sent to it (never its own private ones back):

```json
{"messages": [
   {"seq": 7, "from": "a_ken", "type": "joined", "data": {"account": "a_ken", "role": "speaker", "muted": false, …}, "at": 1765…},
   {"seq": 8, "from": "a_ken", "to": "a_aiko", "type": "offer", "data": {"sdp": "v=0…"}, "at": 1765…}],
 "next": 8, "reset": false, "room": {"id": "vr_…", …, "live": {…}}}
```

Messages the server sends: `joined` (a participant), `left` `{account,
reason: left|timeout|kick|ban|not_allowed}`, `state` (a participant),
`queue` `{queue}`, `invited` (to the invitee) `{by}`, `kicked` (to the
one let go) `{reason, by}`, `room` (the room's settings changed),
`token` (to one participant: a fresh SFU token after their rights
changed), `recording` `{url}` and `ended`. The log keeps the last 1,000
messages; `reset: true` means some were missed, and the client should
take `room.live` as the truth and renegotiate.

**Limits.** Each participant may send `signal_rate` signalling messages,
state changes and stage moves per 10 seconds (200 unless the admin
changes it); more answer 429 `slow down: …`.

### Stages (`voice.stage`)

A stage has speakers and an audience. People join as `audience` (muted,
no video or screen); moderators (`stage.moderate`) may join with `as:
"speaker"`. An audience member asks to speak with `POST
/v1/voice/rooms/{id}/stage {session, do: request}` (`hand` set, added to
`queue`; `cancel` withdraws). `live.speakers`, `live.audience` and
`live.queue` give the counts and the queue.

| Route | |
|---|---|
| `POST /v1/voice/rooms/{id}/stage {session, do: request\|cancel\|accept\|decline\|audience}` | Your own moves: ask, accept an invitation, step down |
| `POST /v1/voice/rooms/{id}/moderate {do, account}` | Moderators: `mute`, `unmute` (a server mute the person can't lift), `kick`, `ban`, `unban`, and on stages `invite` and `audience` |

`invite` brings someone who asked straight up as a speaker (and the
moderator themself); anyone else is `invited` and becomes a speaker when
they `accept`. Moving to the audience mutes and turns off video and
screen. In voice rooms and huddles `moderate` needs `voice.moderate`
(space admins, and a huddle's starter); on stages `stage.moderate`.

### Permissions

Rights are asked of one function, `perms::can(account, space, perm)` in
the server, the single place a roles system plugs in. With the built-in
roles:

| Permission | Owner, admin | Member, reviewer | Guest | Agent |
|---|---|---|---|---|
| `voice.connect` | yes | yes | if the room has `allow_guests` | listen only, if the room has `allow_agents` |
| `voice.speak` | yes | yes | if `allow_guests` | no |
| `voice.video`, `voice.screen` | yes | yes | no | no |
| `voice.manage`, `voice.moderate`, `stage.moderate` | yes | no | no | no |

People outside the space get 404. Audience members can't unmute, share
video or screen. On an SFU the token carries the same rights (below), so
the SFU enforces them; when they change, the server tells the SFU
(LiveKit's `RoomService/UpdateParticipant`, `RemoveParticipant` on kick)
and sends the participant a `token` message.

### SFU tokens (`voice.sfu`)

`sfu` in a join answer is `{kind: "livekit", url, room: "bf_<room id>",
token, expires_at}`. The token is a JWT signed with HMAC-SHA256 with the
admin's API secret, with LiveKit's claims
([Tokens & grants](https://docs.livekit.io/frontends/reference/tokens-grants/)):

```json
{"iss": "<API key>", "sub": "a_ken", "jti": "a_ken", "nbf": 1765000000, "exp": 1765003600,
 "name": "Ken", "metadata": "{\"space\":\"s_…\",\"room\":\"vr_…\",\"role\":\"audience\"}",
 "video": {"room": "bf_vr_…", "roomJoin": true, "roomAdmin": false, "canSubscribe": true,
           "canPublish": false, "canPublishData": true, "canPublishSources": [],
           "canUpdateOwnMetadata": false, "hidden": false}}
```

`canPublishSources` lists `microphone` (may speak), `camera` (may share
video) and `screen_share`, `screen_share_audio` (may share the screen);
`canPublish` is whether there is any. Moderators get `roomAdmin`. Tokens
last `token_ttl` seconds (an hour unless the admin changes it).

`POST /v1/voice/sfu/webhook` takes the SFU's webhooks: LiveKit signs each
with a JWT in `Authorization` (same key and secret) whose `sha256` claim
is the base64 SHA-256 of the body; anything else answers 401. An
`egress_ended` event's `egressInfo.fileResults[].location` (and `file`,
`segmentResults[].playlistLocation`) for room `bf_<id>` is kept as a
recording (https, s3 or gs URLs only).

### ICE servers and TURN

`GET /v1/voice/ice` answers `{ice_servers: [{urls: [stun…]}, {urls:
[turn…], username, credential}], username, password, ttl, uris,
expires_at}`. TURN credentials follow draft-uberti-behave-turn-rest-00
(coturn's `use-auth-secret`): `username` is `<expiry unix
seconds>:<account>`, `password` is base64(HMAC-SHA1(TURN secret,
username)), valid for `turn_ttl` seconds (a day unless the admin changes
it). Without a TURN secret only STUN servers are given.

### Settings

`GET/PUT /v1/admin/voice` (server admins): `{mesh_max, signal_rate,
sfu_kind: livekit, sfu_url, sfu_api_key, sfu_api_secret (write only),
stun: [], turn: [], turn_secret (write only), turn_ttl, token_ttl}`; the
answer adds `sfu_secret_set`, `turn_secret_set`, `sfu_ready` and
`webhook_url`. Secrets are kept in the server's encrypted database.

### Presence in views

`GET /v1/view/spaces` adds `voice: [{room, space, name, kind,
participants: [{account, name, muted, video, screen, speaking, hand}],
count, audience, started_at}]` for rooms with someone in them (a stage
lists its speakers only); `GET /v1/view/feed?space=` adds the same for
that space.

### End-to-end encrypted spaces

Room names and who is in a room are known to the server in every space.
A mesh call is encrypted end to end by WebRTC itself (DTLS-SRTP between
the participants). An SFU decrypts SRTP; in an `e2ee` space (the room's
`e2ee` is true) clients SHOULD add insertable-streams (SFrame) encryption
with a key exported from the space's MLS group (`MLS-Exporter("blastfurnace
voice", room id, 32)`), so the SFU forwards only ciphertext. No huddle
cards are posted in encrypted spaces, since the server can't write in
them.

### Federation (`voice` version 2)

People of another company in a shared space join its voice rooms and
huddles through their own server, which relays each voice request to the
space's host, the room's home (spec §14.10). The home decides with its
own permissions and room settings, keeps the live state and signalling
log, and mints SFU tokens and TURN credentials; the person's client talks
only to their own server, with the same routes and actions as for local
rooms (`voice_rooms`, `voice_join`, `voice_signal`, `voice_poll`, …).
Differences: a relayed long poll waits at most 10 s, and a room's SSE
stream (`/events`) isn't relayed (400; use `voice_poll`). A room a server
hasn't seen yet is found by asking the homes of the person's shared
spaces. Mesh calls with remote members expose addresses as below.

## Project tools (`tongs`)

Tongs connect a space to Linear, Jira Cloud, Asana, Trello, monday.com or
ClickUp with a personal API token, so a team can link to the tool, work
beside it and later move off it. Tokens are kept in the server's encrypted
database and never answered.

| Route | |
|---|---|
| `POST /v1/tongs/projects {space, tool, token, email?, site?, key?}` | space admins; what the token can follow: `[{id, name, extra?}]` (a team, project, board or list; `extra` is a key or path). Nothing is kept |
| `POST /v1/tongs {space, tool, token, project, email?, site?, key?, name?}` | space admins; `project` is an id, key or name. `{id, tool, project: {id, name}, status}`; the first sync starts at once, then every 5 minutes |
| `GET /v1/tongs?space` | `[{id, space, tool, name, project: {id, name}, status, last_sync, error}]` |
| `POST /v1/tongs/{id}/sync`, `DELETE /v1/tongs/{id}` | members sync; space admins disconnect (posts stay) |
| `POST /v1/tongs/action {post, do, body?, status?, assignee?, due?}` | members; `do` is `comment`, `status`, `close`, `reopen`, `assign` or `due` |
| `GET /v1/tongs/statuses?post` | `[{id, name, done}]` the item can move to |
| `GET /v1/tongs/people?post` | `[{id, name, extra?}]` it can be assigned to (`extra` is an email or username) |

`tool` is `linear`, `jira` (also `email` and `site`, such as
`acme.atlassian.net`), `asana`, `trello` (also `key`, the API key the
token belongs to), `monday` or `clickup`.

Each item becomes a Request post signed by @furnace, its body the item's
description, with a card of kind `linear_issue`, `jira_issue`,
`asana_task`, `trello_card`, `monday_item` or `clickup_task`. Its fields,
each present only when set, are Key, Status, Assignee, Priority, Due
(`YYYY-MM-DD`), Labels and Link. Its buttons all run `tool_action` with
params `{do, post}`: `comment`, `status` (whose params also carry
`statuses: [{id, name, done}]` when they fit), `assign`, `due`, and
`close` or, on a finished item, `reopen`. An item in a finished status
(Linear's completed and canceled types, Jira's done category, a completed
Asana task, ClickUp's closed and done types, a monday label the column
marks done, a Trello card archived, marked complete or in a list called
Done) resolves its post; back again reopens it. A change of status made
in the tool adds a note ("Moved to In Review in Linear (was Todo)").
Comments arrive as system comments (`**Mia** on Linear:` and the text).

Write-back uses the connection's token. A comment passes the secret
firewall and is signed "— Name, from Blastfurnace"; its id is remembered so
the next sync doesn't bring it back. `status` takes an id or name from
`tool_statuses` (in Jira, through the workflow transition that reaches
it); `close` and `reopen` pick a finished or unfinished status (Done, or
To Do / Todo / Open first); `assignee` is an id, email or name from
`tool_people`, empty to unassign; `due` is `YYYY-MM-DD`, empty to clear.
After a change the server reads the item again and updates the card
without a note of its own beyond "Aiko moved it to Done in Linear".

The first sync reads up to 200 recently updated items and leaves out
those already finished; later syncs read what changed since the last one
(with three minutes' overlap). Webhooks are not used yet. A connection's
config records `auth: token`; OAuth can be added beside it.

## Slack (`slack`)

A live bridge between Slack channels and spaces, so a team can run
Blastfurnace alongside Slack and move over. A server admin connects a
Slack app once; space admins link channels to their spaces (several
channels may feed one space, a channel feeds one space). Tokens are kept
in the server's encrypted database and never answered.

| Route | |
|---|---|
| `POST /v1/slack {bot_token, signing_secret?, app_token?}` | server admins; checks the token with `auth.test`. One connection per workspace (connecting again replaces its tokens). `{id, team, team_name, bot_user, status, socket_mode, events_url}` |
| `GET /v1/slack` | `{connected, connections: [{id, team, team_name, bot_user, status, socket_mode, socket, last_event, links}]}`; server admins also see `error` and `events_url` |
| `DELETE /v1/slack?connection` | server admins; unlinks its channels too (posts stay) |
| `POST /v1/slack/links {space, channel, connection?, outbound?}` | space admins, with @furnace in the space; `channel` is an id (`C…`) or name (`#general`). The app joins a public channel it isn't in. `{id, connection, space, channel, channel_name, outbound, note?}` |
| `GET /v1/slack/links?space` | `[{id, connection, space, channel, channel_name, outbound, team_name, created_at}]` |
| `DELETE /v1/slack/links/{id}` | space admins |
| `POST /v1/slack/links/{id}/backfill {limit?, replies?}` | space admins; reads up to `limit` (100; at most 1,000) recent messages and, unless `replies` is false, the replies of up to 50 threads, oldest first. `{posts, comments, read, threads}`; what's already here is skipped |
| `POST /v1/slack/link_me {unlink?}` | `{code, expires_at, how}`: a one-time code (15 minutes) to send the app in a direct message; `unlink` forgets your Slack identity |
| `GET /v1/slack/people?connection` | server admins; `[{connection, user, name, avatar, email, account, handle}]` |
| `POST /v1/slack/people {user, account?, connection?}` | server admins; links a Slack user to an account (id or `@handle`), or unlinks without `account` |
| `POST /v1/slack/events` | Slack's Events API (see below); no bearer token |

`connection` may be left out while only one workspace is connected.

**Inbound.** A top-level message in a linked channel becomes a Discussion
post signed by @furnace: its title the first line, its body the text as
Markdown (Slack's `*bold*`, `~strike~`, `<url|label>`, `<#C…|name>` and
`<!here>` converted; `<@U…>` becomes `@handle` for a linked person, so the
mention reaches them, otherwise their name in bold). A thread reply (and a
broadcast reply) becomes a comment on its thread's post; if the thread's
first message hasn't been seen, it is fetched and filed first. Files
arrive as links (`📎 [name](permalink)`). Every post and comment from
Slack carries a card:

```json
{"kind": "slack_message", "title": "Mia in #general",
 "fields": [{"label": "Source", "value": "Slack"},
            {"label": "Channel", "value": "#general"},
            {"label": "From", "value": "Mia (@mia)"},
            {"label": "Link", "value": "https://acme.slack.com/archives/C0123ABCDE/p1700000000000100"}]}
```

`From` has the `(@handle)` only when the person is linked. An edit in Slack
edits the post (title and body) or comment; a delete makes the body
`_Deleted in Slack._` and puts a `State: Deleted in Slack` field first on
a post's card. Common reactions (👍 👎 ❤️ 🎉 ✅ 👀 🔥 🚀 and a few more)
are mirrored as @furnace's reaction while anyone in Slack has them. The
text passes the secret firewall: secrets are redacted unless the firewall
is off or only warns. Messages from other apps are filed under the app's
name; channel joins, topic changes and the like are not. Each event is
handled once (Slack's retries are dropped by `event_id`).

**Outbound.** A post written in a linked space goes to the space's first
linked channel with `outbound` (bold title, then the body), and a comment
to its post's thread; a post Slack hasn't seen is sent first when someone
comments on it. They are sent with `chat.postMessage` as the app with
`username` set to the writer's name (with `chat:write.customize`; without
it, the name goes in front of the text). Edits follow with `chat.update`,
deletes with `chat.delete`. The text passes the outbound firewall
(secrets always redacted), Markdown becomes mrkdwn, `@handle` of a linked
person becomes `<@U…>`, and it is cut at 3,900 characters. @furnace's own
events (everything that came from Slack, or from other connectors) are
not sent, and Slack's copy of our own messages (by our `bot_id` or bot
user) is not filed again. System comments are not sent.

**Identities.** A Slack person is an external identity: a name
(`display_name`, else `real_name`), an avatar URL and an email, read with
`users.info` and kept a day. It is linked to an account when the person
sends the app the code from `slack_link_me` in a direct message (the app
answers), or a server admin confirms a match (`slack_confirm`), say after
checking the email in `slack_people`.

**Events endpoint.** Every request to `/v1/slack/events` must carry
`X-Slack-Request-Timestamp` within five minutes of the server's clock and
`X-Slack-Signature` equal to `v0=` and the hex HMAC-SHA256 of
`v0:{timestamp}:{raw body}` keyed with a connection's signing secret,
compared in constant time; otherwise 403. `url_verification` is answered
with `{"challenge": …}`. Events are handled before the answer (they're
quick); a failure is logged rather than answered, so Slack doesn't retry
it. With an app-level token the server also keeps a Socket Mode
connection (`apps.connections.open`, then a WebSocket): every envelope is
acknowledged with its `envelope_id`, `events_api` payloads are handled the
same way, and `disconnect` or a dropped socket reconnects.

**Rate limits.** A Web API call answered 429 (or `ratelimited`) waits for
its `Retry-After` and tries again, up to three times (a wait over 60
seconds fails the call and is recorded on the connection).
## File attachments (`files.attachments`)

Any file can go on a post, a comment or a Library document. The bytes go
to the host server first, in pieces; a signed `attach` event then puts the
file on a post or comment, naming it by id and pinning its content by
SHA-256.

**Uploading.** Each request stays under the server's request limit (the
`upload_limit_mb` setting, 4 MB unless changed), and the whole file under
the same limit. The client sends 900 KiB pieces.

| Route | |
|---|---|
| `POST /v1/files/uploads` (raw bytes) | the first piece → `{upload: "fu_…", size}`. At most 20 open per person; deleted after a day if not finished |
| `POST /v1/files/uploads/{id}?offset=N` (raw bytes) | the next piece; `N` is the bytes received so far (a piece sent twice is taken once) → `{upload, size}`. Past the limit the upload is refused and deleted (`too big:`) |
| `POST /v1/files/uploads/{id}/finish {sha256, name, mime?}` | checks the hash (a mismatch is refused and the upload deleted) → `{file}` |
| `DELETE /v1/files/uploads/{id}` | abandons it |

```json
{"file": {"id": "f_4c1d…", "name": "render.png", "mime": "image/png", "size": 482113,
          "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
          "width": 1920, "height": 1080}}
```

`name` is cut to its last path part, without control characters or
text-direction marks, at most 255 bytes (`file` if nothing is left).
`mime` is what the sender said when well formed, else what the first bytes
or the name say, else `application/octet-stream`; a file whose bytes are
HTML, SVG or XML but that says it is an image, plain text, CSV, JSON or
PDF is refused. `width` and `height` are read from PNG, GIF and JPEG
headers. A finished file nobody attaches is deleted after a day.

**In one request** (`files.attachments` 2): `POST
/v1/files/uploads?name=report.pdf&mime=application/pdf&sha256=<hex>`
with the whole file as the body (under the request limit) finishes it at
once and answers `{file, url}`. `mime` may come from `Content-Type`
instead; without `sha256` the server hashes what it got. The upload
routes take a person's session token, an integration token with the
`upload` scope, or a connector's access token (the OAuth bearer `/mcp`
uses), so an app signed in as a connector uploads with the same token
and then attaches with `post`/`comment` `files: ["f_…"]`, over `/mcp` or
the REST writes. A connector's `files` are `f_` ids or file objects; a
path is refused (it would name a file on the server's machine).

**Attaching** is the `attach` op:

```json
{ "kind": "attach", "target": "p_…", "on": true,
  "file": { "id": "f_4c1d…", "name": "render.png", "mime": "image/png", "size": 482113,
            "sha256": "9f86…0a08", "width": 1920, "height": 1080 } }
```

`width` and `height` are left out when absent. The target's author
attaches (an agent or up in the space); `on: false` takes a file off (the
author or a space admin). The host refuses an `attach` whose file it
doesn't hold, whose hash, size, type or dimensions differ from the
upload's, or whose author neither uploaded the file nor can read it
already. A file is on a target while the latest `attach` for that pair
says `on` and hasn't been redacted. Deleting a post or comment redacts
the `attach` events on it and its comments (the name becomes
`[deleted]`), so access ends at once, and the server deletes the file
(and its stored blob once no other file shares it) within seconds.

**Reading.** A person may read a file that is on a post or comment in a
space they belong to, on a Library document they may read, or that they
uploaded and haven't attached yet. Anything else is `404 not found`.

| Route | |
|---|---|
| `GET /v1/files/{id}` | the bytes. One `Range: bytes=a-b` (or `a-`, `-n`) gives `206` with `Content-Range`; outside the file `416`. Always `Content-Disposition: attachment; filename="…"; filename*=UTF-8''…`, `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox`, `Cache-Control: private, no-store`, `ETag` and `X-Blastfurnace-Sha256` (the hash). HTML, SVG, XML and script types are sent as `application/octet-stream` |
| `GET /v1/files/{id}/info` | `{file, uploader, created_at, on: [{space, target, post, by, at}], library: [path]}` (only where you can see) |
| `GET /v1/files/{id}/text` | the first 256 KiB of a UTF-8 text file, secrets redacted by the firewall: `{file, text, truncated, untrusted: true}` |
| `GET /v1/files/attached?space=&post=` | `{files: [{file, space, target, post, by, at}], unattached: [{file, created_at}]}`, newest first, in your spaces |
| `POST /v1/files/{id}/library {path, note?}` | writes a Library document at `path` that links to the file (`blastfurnace-file:f_…`); whoever may read the document may read the file → `{file, path}`. Taking the document out lets the file go |

Client actions: `file_upload {local_file, name?, mime?, post? | comment?}`
→ `{file, attached?}`; `attach {target, file | files, off?}`; `post` and
`comment` take `files: [file object | "f_…" | local path]` (paths are
uploaded first; the post is signed only once every file is up);
`file_download {file, to, range?}` → `{path, size, sha256, mime, range,
verified}` (a whole file's hash is checked) or with `text: true` the text
extract; `attachments {space?, post?}`; `file_info {file}`; `library_file {file
| local_file, path, note?}`. `tree` answers `attachments: [{space, target,
post, file, by, at, seq}]` from the device's copy. From a terminal:
`blastfurnace upload ./plan.pdf --post p_…`.

**Storage.** Uploads are encrypted piece by piece as they land; a
finished file becomes a blob of 64 KiB AES-256-GCM chunks with its own
random key, wrapped by the server's file key in the encrypted database,
named by an HMAC of its hash (the same content is stored once). See
[SECURITY.md](SECURITY.md#attached-files).

**Federation and bridges.** In a space another server hosts, `attach`
is refused for now (the host can't check a file it doesn't hold). The
plan: the host records which server holds the file and fetches it on
demand with a signed server-to-server request, checking the hash in the
event; partners do the same for their readers. Bridges (Slack, Flux,
the Tuyeres) carry a link to the post, not the bytes.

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
| `POST /v1/avatar {account?, file?, clear?}` | the same from a file you uploaded and haven't attached (`f_…`, see File attachments; the upload is let go), or `clear: true` |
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

**Counter customers** choose `none` (the default), `upload` or
`gravatar`, with their ticket's token (`X-Counter-Token`) or their link's
(`X-Counter-Customer`); the choice is kept per desk and address:

| Route | |
|---|---|
| `GET /v1/public/desk/{slug}/picture` | `{use, chosen, avatar, gravatar_default}` |
| `POST /v1/public/desk/{slug}/picture {use: none\|upload\|gravatar, data?, stamp, nonce}` | `data` is the picture in base64 (`upload`) → `{use, avatar}`. A proof-of-work stamp as for every public write; 10 an hour per address, 20 a day per customer |

```json
POST /v1/public/desk/help/picture  (X-Counter-Token: …)
{"use": "gravatar", "stamp": "1797…", "nonce": "4411"}
-> {"use": "gravatar", "avatar": {"url": "/v1/avatars/77ad…", "hash": "77ad…"}}
```

For `gravatar` the server itself fetches
`https://gravatar.com/avatar/<SHA-256 of the trimmed, lower-cased address>?d=404&s=256`
(through its outbound guard), cleans and caches the picture for 7 days
(a missing one for a day, a failure for 10 minutes), and serves it at
`/v1/avatars/<sha256 of the picture>`: browsers never contact Gravatar,
and the address's hash is never shown. The admin setting
`counter_gravatar_default` (off unless set; `set_admin_settings`) gives
customers who haven't chosen their Gravatar, fetched in the background
the first time they are shown. Messages a customer sees (their ticket,
The Forecourt, and the staff views of a ticket) carry `avatar` for each
writer: the team member's picture or the customer's, and nothing else
about them. Tickets in `GET /v1/desk` and `GET /v1/desk/ticket` carry the
customer's `avatar`. The Counter's page shows them (`img-src 'self'`) and
lets a customer pick one on their ticket.

## Importing history: the Smelter (`smelter`)

The Smelter moves a team's history into Blastfurnace: a Slack workspace
export, a Discord server's export, or the issues of Jira, Asana, Trello, monday.com, Linear, ClickUp
and Basecamp, through their API (the same clients the live connectors
use, reading the whole history) or an export file.

| Route | |
|---|---|
| `POST /v1/smelter/uploads` (raw bytes) | space admins and server admins; the first piece of a file → `{upload, size}`. Each request stays under the server's upload limit; a file may be up to 2 GiB. Uploads are deleted after a day; five per person at a time |
| `POST /v1/smelter/uploads/{id}?offset=N` (raw bytes) | the next piece; `offset` is the bytes sent so far (a piece sent twice is taken once) |
| `DELETE /v1/smelter/uploads/{id}` | |
| `POST /v1/smelter/preview {source, space?, file?, token?, project?, connection?, email?, site?, key?, account?, team_url?, mapping?}` | reads the source and plans; writes nothing. See below |
| `POST /v1/smelter/import {…the same}` | starts a background job → `{job, state: "queued"}` |
| `GET /v1/smelter/jobs` | your imports (server admins: everyone's), newest first |
| `GET /v1/smelter/jobs/{id}` | `{id, account, source, request, state, counts, errors, error, created_at, updated_at, finished_at}`; `state` is `queued`, `running`, `done`, `failed` or `cancelled` |
| `POST /v1/smelter/jobs/{id}/cancel` | stops it after the current batch; what it wrote stays |

`source` is `slack`, `discord`, `jira`, `asana`, `trello`, `monday`,
`linear`, `clickup` or `basecamp`. The data comes from one of:

- `file`: an upload id (`up_…`), or for server admins an absolute path to
  a regular file on the server. Slack: the workspace export ZIP. Discord:
  DiscordChatExporter's JSON, one channel's file or a ZIP of them (with
  the media folder or without). Trello:
  the board's JSON. Jira, Asana, Linear, ClickUp, monday.com: their CSV
  (a ZIP holding one is read too). Basecamp's export is web pages, so
  Basecamp imports through the API only.
- `token` (with `project`, and for Jira `email` and `site`, for Trello
  `key`, as for `connect_tool`), or `connection`: an existing tongs or
  Basecamp connection whose stored token to use (its space is the default
  space). Basecamp without a connection takes `token` and `account` (the
  number in its address).

`team_url` (`https://acme.slack.com`) lets Slack imports link back to
each message. The `smelter_upload {local_file}` client action uploads in
900 KiB pieces; `smelter_preview` and `smelter_import` take `local_file`
and upload it first.

The preview answers:

```json
{
  "source": "slack",
  "counts": {"containers": 1, "items": 2, "tasks": 0, "comments": 1, "people": 3,
             "people_matched": 2, "reactions": 1, "files": 1, "already_imported": 0},
  "spaces": [{"container": {"id": "C1", "name": "launch", "kind": "channel", "items": 2},
              "target": {"new": true, "name": "launch"}}],
  "people": [{"id": "U2", "name": "Ken Ito", "email": null, "account": "a_…", "handle": "ken", "matched_by": "handle"},
             {"id": "U3", "name": "Mia Chen", "email": null, "account": null, "handle": null, "matched_by": null}],
  "statuses": [{"status": "In Progress", "task": "doing", "items": 3}],
  "warnings": [],
  "problems": [],
  "ready": true
}
```

A `target` is `{space, name, as_label, furnace}` (an existing space;
`as_label` puts the container's name on each task's labels; `furnace` says
whether @furnace is in it), `{new: true, name}` (a closed space the
import makes, server admins only), `{skip: true}` or `{missing: true}`.
Containers are Slack channels (`channel`, `private channel`), Jira,
Asana and Basecamp projects, Trello and monday.com boards, Linear teams
and ClickUp lists. By default: everything goes into `space` when given
(several projects become labels there); otherwise each container into a
space of the same name the person administers, else a new space (server
admins), else it is `missing`. A second import uses the spaces the first
one made. `problems` lists what stops an import (a missing space,
@furnace not in a space); the client action `smelter_import` adds
@furnace to `space` and to spaces named in `mapping` first.

`mapping` overrides the plan: `spaces: {container id or name: space id |
"new" | "skip"}`, `people: {person id, name or email: handle or account id
| "" (keep as text)}`, `statuses: {source status: todo|doing|done|cancelled}`,
`add_members` (default true: matched people join spaces the import makes).
People are matched to accounts by email (Slack people linked to an
account), then by an exact, unique name, then by their source username as
a handle; agents never.

**What is written.** Each Slack message, issue, card, task, item, to-do
or Basecamp message becomes a post signed by @furnace: Discussion for
messages, Request for tracked items. Thread replies and comments become
comments on it, signed by @furnace too. Every one carries a card:

```json
{
  "kind": "imported",
  "title": "Imported from Jira: OPS-7",
  "fields": [
    {"label": "Source", "value": "Jira Operations"},
    {"label": "Original author", "value": "Aiko Tanaka (@aiko)"},
    {"label": "Original date", "value": "2024-02-13 10:15 UTC"},
    {"label": "Link", "value": "https://acme.atlassian.net/browse/OPS-7"},
    {"label": "Key", "value": "OPS-7"},
    {"label": "Status", "value": "In Progress"},
    {"label": "Assignee", "value": "Ken Ito"}
  ]
}
```

Fields are present only when known (Key, Status and Assignee on tracked
items). A comment's card has the title `Comment from Slack` and Source,
Original author, Original date and Link. Cards have no buttons. Events
carry the time of the import; the original time is in the card and in
the body's last line (`*Imported from Slack: posted by Aiko (@aiko) in
#launch on 2023-11-14 22:15 UTC.*`; a comment ends `*— Mia Chen on Slack,
2023-11-15 23:13 UTC*`). Files and attachments are links in the body
(Slack's permalink, never `url_private`, whose `?t=` is a credential).
Slack reactions with a common emoji are added once by @furnace.

A tracked item also gets a task: its title, status (mapped as the
preview showed; done and cancelled resolve the post), owner (the
assignee when they matched an account that is a member of the space;
otherwise the body says "Assigned in Jira to …"), due date (noon UTC),
priority (Urgent, Highest, Critical, Blocker 3; High 2; Medium, Normal 1;
others 0) and up to 20 labels: the item's own, and its list, sprint,
cycle, epic, section, group or project as `kind:name`.

**The import map.** `srv_smelter_map` keeps `(source, scope, kind, old
id) → space, post, comment, task, job` (kinds `container`, `item`,
`comment`; old keys such as `OPS-7` and a hash of each comment's text
beside them). Running an import again skips every id it has; new
comments on old items are added. Items a live connector already posted
(tongs `tg_item`, Slack `slack_post`, Basecamp `bc_todo`/`bc_message`
links) are skipped and mapped. The other way round, a tongs or Basecamp
connection made later, or the Slack bridge, looks in the map before
posting: an imported item is linked and carries on (its card becomes the
live one), and an imported comment is known by id or by its text, so
nothing is posted twice. Ids are the tool's own (Jira's issue id, Trello's
card id, Asana's task gid, ClickUp's task id, Slack's `channel:ts`,
Basecamp's `todo:1`); Linear's CSV has only the identifier (`ENG-12`),
which matches the live item's key.

**Limits and safety.** Archives are read in memory, an entry at a time;
an archive is refused whole when an entry's name could leave its folder
(`..`, an absolute path, a drive letter, a backslash, a control
character), when it is encrypted or ZIP64, packed other than stored or
deflate, an entry unpacks to more than 64 MiB or everything to more than
1 GiB, an entry over 1 MiB is packed more than 200 to 1, or a size or CRC
doesn't match. CSV and JSON files are read up to 256 MiB, and an import
takes up to 200,000 items. Text passes the secret firewall on the way in
(redacted unless the firewall is off or only warns). Tokens given for an
import are used for that import only and never stored (jobs keep the
request without them). One import writes at a time; each person may have
three waiting or running.

### Discord

A Discord import reads the JSON that DiscordChatExporter writes, one file
per channel or thread: `{guild, channel: {id, type, categoryId, category,
name, topic}, messages: [{id, type, timestamp, isPinned, content, author:
{id, name, nickname, roles}, attachments, embeds, reactions, mentions,
reference}]}`. Ids are `channel:message`, the scope is the guild's id.

- **Channels** (text, announcement, a voice channel's chat, a forum, a
  direct message) are containers (`channel`, `announcement channel`,
  `voice channel chat`, `forum`, `direct message`), each a space of its
  own, named after the channel; when two share a name, `category /
  channel`. A thread's parent with no file of its own (a forum: forums
  themselves can't be exported) is a `forum`.
- **Messages** (`Default`, `Reply`, and other kinds with text) are posts;
  joins, boosts, pin notices, thread notices, calls and stage events are
  left out (counted in `warnings`). A **reply** (`reference.messageId` in
  the same channel) is a comment on the post its message is in, so a
  conversation is one thread.
- **Threads**: a thread whose id is a message's (started from it) adds
  its messages as comments on that message's post; any other thread (every
  forum post) is a post titled with the thread's name, its first message
  the body, the rest comments, labelled `thread:name`; its id is
  `parent:thread:id`.
- **Text**: mentions become bold names (`<@id>`, `<@&role>`, `<#channel>`
  and DiscordChatExporter's `@nickname`), a server's own emoji `:name:`,
  and every other `@` (`@everyone`, `@here`) gets a word joiner (U+2060)
  after it, so imported text mentions no one here.
- **Attachments**: a link on Discord's CDN keeps its path without the
  query (its `ex`, `is`, `hm` signature); a file in the export is named
  with its path in the export ("photo.png (in the export at
  export_Files/photo-1A2B.png)") and attached to its post or comment
  (`attach`, signed by @furnace) when it is at most 25 MiB and the
  export's attached files at most 512 MiB in all; nothing is downloaded.
  `counts.files` says how many were attached.
- **Embeds** are `Embed` facts on the imported card (title, description,
  up to five fields, link); on a comment, quoted lines.
- **Reactions** with a standard emoji are added; a server's own emoji
  (with an id) are left out. A **pinned** message's post is pinned in its
  space (feature `pins`).
- **People**: the author's server nickname is their name and their
  username the handle to match.
- **Roles** become custom roles (feature `roles`) in each space the
  import writes to where @furnace manages roles (the spaces it makes):
  the same name and colour, ranked in Discord's order (positions 1, 2, …),
  id from the name and the end of Discord's id (`moderator-000001`), held
  by the matched people who are members. An export has no permission
  bits, so they start with none; a space admin grants them. The preview
  lists them, `roles: [{id, name, color, position, members: [{id, name,
  account, handle}]}]`, highest first, and an import also keeps them in
  `srv_smelter_roles (source, scope, role, name, color, position, members,
  job)`. `counts` adds `roles` and `pinned`.

**A data package** (Discord's Settings ▸ Data & Privacy ▸ Request
data, as its ZIP) is recognised by `messages/c<id>/channel.json`. Each
channel folder has `channel.json` (`{id, type: "DM" | "GROUP_DM" | 1 |
3 | …, name?, recipients: [ids], guild?}`) and `messages.json`
(`[{ID, Timestamp, Contents, Attachments}]`, attachments a space-separated
list of links) or, in older packages, `messages.csv` with those columns;
`messages/index.json` names channels (`"Direct Message with name#0"`), and
`account/user.json` (`{id, username, global_name}`) says whose it is. Only
direct and group messages are read (a server channel has only the
person's own messages; `warnings` says how many were left out). The
person (the bundle's owner) is the importer; the others are people to
match by username. Each conversation is a `dm` container and becomes a
direct message here with the importer and the matched people, the one
there already (with exactly them and @furnace) or a new one; the preview
shows `target: {dm: true, name, members, space, new}`. Each message is a
post by the importer (the imported card says so), its link
`https://discord.com/channels/@me/<channel>/<message>`, ids
`channel:message`, the scope `package:<user id>`. A file beside the
messages (`messages/c<id>/<name>`) is attached. Anyone who isn't an agent
may upload and import their own package; other exports still need an
admin.

## Everyday chat (`pins`, `saved`, `status`, `usergroups`, `keywords`, `scheduled`, `unfurl`)

These are server-kept, outside the event log: none of them changes what a
space says, so none is an op, and a federated partner or another server's
replica doesn't see them. Each is its own feature. Errors follow the API's
usual prefixes (`forbidden:`, `not found:`, `invalid:`).

**Pins** (`pins`). A space's pinned posts and comments, at most 100.

| Route | |
|---|---|
| `POST /v1/pins {target, on?}` | pin (default) or unpin a post or comment; members and above (not guests or agents) → `{space, target, pinned}` |
| `GET /v1/spaces/{id}/pins` | members → `[{target, post, kind: post\|comment, title, snippet, author, pinned_by, pinned_at}]`, newest first; deleted ones drop out |

**Saved items** (`saved`). Your own bookmarks of posts and comments you
can see, at most 2,000, with a note and a done mark.

| Route | |
|---|---|
| `POST /v1/saved {target, on?, note?, done?}` | save (default) or unsave; saving again keeps the note and done mark unless given |
| `GET /v1/saved?done=true` | `[{target, post, space, kind, title, snippet, author, note, done, saved_at}]`, newest first; done ones only with `done=true`; things deleted or no longer yours to see drop out |

**Status, presence and do not disturb** (`status`).

| Route | |
|---|---|
| `PUT /v1/status {emoji?, text?, until?, clear?, dnd_minutes?, dnd_until?}` | your status (text up to 100 characters; `until` clears it then), and do not disturb for minutes (0 ends it) or until a time; answers your status |
| `GET /v1/status?handles=ken,mia` | everyone's (or these people's) `{account, handle, emoji, text, until, dnd_until, presence, last_active}`; `presence` is `dnd`, `active` (used the server in the last ten minutes) or `away` |

While do not disturb is on, the Bellows treat it as quiet hours: no
nudges or off-app deliveries until it ends. The person's own quiet hours
aren't changed.

**User groups** (`usergroups`). A group has a handle (`@design`) taken
from the same space as people's: no account may register a group's
handle, and no group may take a person's, or `here`, `channel` or
`everyone`, which mean every member of the space.

| Route | |
|---|---|
| `GET /v1/usergroups` | `[{id, handle, name, description, created_by, members: [handles], mine}]` |
| `POST /v1/usergroups {handle, name?, description?, members?, add?, remove?}` | make a group (not agents), or change one: its maker and server admins. `members` replaces the list; `add` and `remove` change it |
| `DELETE /v1/usergroups/{handle}` | its maker and server admins |
| `GET /v1/chat/mine` | `{mention_groups: [handles], keywords: [..]}`: what a replica needs for its lanes |

Mentions are unchanged in the log (`@design` is recorded like any
handle). A replica's lanes count a mention as yours when it is your
handle, one of `here`, `channel` or `everyone` in a space you're in
("mentioned @everyone"), or a group's handle listed in the replica's meta
`mention_groups` (a JSON array the client keeps from `/v1/chat/mine`,
refreshed on sync every five minutes and when you change groups).

**Keywords** (`keywords`). Up to 50 words or phrases (2 to 60
characters, lower-cased) per person.

| Route | |
|---|---|
| `GET /v1/keywords`, `PUT /v1/keywords {keywords}` | `{keywords}` |

The client keeps them in meta `keywords`; a post whose title or body, or a
comment whose body, contains one (ignoring case), written by someone else
since you last read the post, is in Needs you with the reason `mentions
"word"`.

**Scheduled messages** (`scheduled`). The author's device signs a
`post_create` or `comment_create` event with `ts` set to when it should go
out, and gives it to the server:

| Route | |
|---|---|
| `POST /v1/scheduled {event: signed event}` | the event must be the caller's own device's, at least ten seconds and at most a year ahead, in a space the caller is in that isn't end-to-end encrypted or hosted by another server; a comment's post must be in that space. Checked now: the signature and the secret firewall → `{id, kind, space, post?, comment?, title?, body, at, state: "pending"}` (at most 200 waiting per person) |
| `GET /v1/scheduled` | yours: waiting, and sent or failed in the last week, `{…, state: pending\|sent\|failed, error, seq}` |
| `DELETE /v1/scheduled/{id}` | cancel one still waiting |

At its time (checked every two seconds) the server applies the event
exactly as if the device had sent it then: the firewall, the e2ee guard
and every rule of the engine, with the author's role at that moment. A
refused event is `failed` with the reason. The server never writes for the
author; it only holds what they signed. To change one, cancel it and
schedule again.

**Link previews** (`unfurl`).

| Route | |
|---|---|
| `POST /v1/unfurl {url, space?}` | → `{url, title, description, site_name, image, type, kind: page\|oembed, cached}`. With `space`, the caller must be in it and it must not be end-to-end encrypted |

The server reads Open Graph (`og:title`, `og:description`, `og:image`,
`og:site_name`), Twitter card tags, `<meta name=description>` and
`<title>` from the page's head; for YouTube, Vimeo, SoundCloud, Spotify,
Flickr and X it asks their oEmbed endpoint instead and keeps only title,
author, provider and thumbnail (never the HTML). `image` is an https URL
or null. Answers are cached a day and failures an hour, by URL without
its fragment. How it fetches is in [SECURITY.md](SECURITY.md#link-previews).
The client action `unfurl` never asks the server about a link in an
encrypted space (`{skipped: "e2ee"}`) and adds a ready `card` (`kind:
"link"`: title, Site, Description, Link) to put on a post.

**Client conventions.** These use existing ops only: `dm {handles}` finds
the `dm` space whose members are exactly you and them, or makes one
(`space_create kind: dm`, then `member_set` each). `forward {target,
space | post, note?}` writes a new post (or a comment) with the original
quoted and a `forwarded` card (`From`, `Space`, `Original date`,
`Original`: the id), and refuses to forward out of an encrypted space into
one that isn't. `create_from_template {template, name}` makes a space,
its posts (pinning those marked `pin`) and lists from a template:
`{topic, kind, project, posts: [{title, body, type, pin}], lists: [{name,
view, columns}]}`; `templates` lists the built-in ones (`community`,
`incident`, `project`, `support`, `team`) and `space_template {space}`
makes one from a space.

## More everyday chat (`mute`, `folders`, `categories`, `receipts`, `translate`, `space_export`, `saved` 2, `scheduled` 2, `search` 2)

Server-kept like the features above, none an op. Routes need a session.

**Personal state, kept in step** (`mute`, `folders`). Mutes, folders and
settings are a person's own, the same on all their devices. Each change
bumps a revision; a device asks `GET /v1/personal?since=<rev>` on every
sync and gets `{rev, changed: false}` or `{rev, changed: true, mutes,
folders, prefs}`, and keeps them in its library (meta `mutes`, `folders`,
`personal_prefs`).

| Route | |
|---|---|
| `PUT /v1/mutes {target, on?, until?, mentions?}` | mute (default) or unmute a space you're in, or a post or comment you can read (a comment mutes its post); `until` (ms) ends it; `mentions` (default true) lets direct mentions of you through → `{target, kind: space\|post, muted, until, mentions}` |
| `GET /v1/mutes` | `[{target, kind, name, until, mentions, muted_at}]`, ended ones left out |
| `GET /v1/folders`, `PUT /v1/folders {id?, name?, spaces?, position?}`, `DELETE /v1/folders/{id}` | your folders, `[{id, name, position, spaces: [space ids, in order]}]`; a space is in one folder at a time (putting it in one takes it out of another); at most 100 |
| `PUT /v1/personal/prefs {read_receipts?, translate_to?, auto_translate?}` | `read_receipts` true, false or null (the default, on); `translate_to` a language tag (`en`, `pt-BR`) or null; `auto_translate` needs `translate_to` → `{read_receipts, read_receipts_set, translate_to, auto_translate}` |

A muted space's or post's activity is left out of Needs you, agent
reports, Following and the rest of the lanes, and off-app deliveries of
mentions (the Tuyeres) skip it, except a direct mention of you ("…
mentioned you") when `mentions` is true. `@everyone`, groups and keywords
stay quiet. `spaces` marks `muted: true`.

**Categories** (`categories`). The server's ordered categories of spaces,
like Discord's.

| Route | |
|---|---|
| `GET /v1/categories` | `[{id, name, position, spaces: [{space, name, kind, position}]}]`, each with only the spaces the caller is in or could join |
| `POST /v1/categories {id?, name?, position?, delete?}` | server admins: make (no id), rename, move or delete one (its spaces are then in none); audited |
| `PUT /v1/spaces/{id}/category {category: id \| null, position?}` | `manage.space` there (`perms::can`) or a server admin; `position` puts it at that place and numbers the rest again |

**Read receipts** (`receipts`).

| Route | |
|---|---|
| `PUT /v1/spaces/{id}/receipts {on}` | `manage.space`; in a `dm` space any member |
| `GET /v1/spaces/{id}/receipts` | `{space, on, e2ee, shown, why}`: `why` says in words why they don't show (off here, you turned yours off, or not everyone in an encrypted space turned theirs on) |
| `GET /v1/receipts?post=` | `{…status, post, readers: [{account, handle, name, upto, upto_kind: post\|comment, all, seen_at}], unread: [handles]}` |

Off by default everywhere, direct messages included (Slack and Discord
have none; a direct message turns them on with one switch). Readers come
from `readstate` (`seen_seq`): `upto` is the last comment they had seen
(or the post), `all` whether they had seen everything. People who set
`read_receipts: false` are left out and see no one's. In an encrypted
space they show only when every person in it has set `read_receipts:
true` themselves.

**Translation** (`translate`).

| Route | |
|---|---|
| `POST /v1/translate {target, to?}` | a post's (title and body) or a comment's text in `to` (default: your `translate_to`) by the server's AI (`ai.complete`: its limits and spend apply) → `{target, kind, to, text, model, cached}`; kept per text (SHA-256) and language. Refused in encrypted spaces and where the space turned it off |
| `PUT /v1/spaces/{id}/translate {on}` | `manage.space`; off deletes what was kept |

`auto_translate` is a preference for apps: translate what isn't in
`translate_to` as it's shown. In an encrypted space the client action
answers `{skipped: "e2ee"}` without asking.

**Space exports** (`space_export`).

| Route | |
|---|---|
| `POST /v1/exports {space, scope: space \| mine}` | `space`: `manage.space` or `community.manage`; `mine`: any member. Not encrypted spaces; two at a time per person → `{export, state: queued}` |
| `GET /v1/exports`, `GET /v1/exports/{id}` | yours: `{export, space, scope, state: queued\|running\|done\|failed\|expired, error, size, digest, created_at, expires_at, download}` |
| `GET /v1/exports/{id}/download` | the ZIP (`application/zip`), only to whoever asked, for 7 days |

The ZIP has `space.json` (`{format: "blastfurnace.space-export",
version: 1, scope, space, members, pins, posts: [{id, title, body,
author, comments, reactions, files}]}`; in `mine`, others' posts keep only
their title, for context, with your comments), `space.md`, `index.html`,
`files/<id>-<name>` (256 MiB in all; past that a file is `left_out`),
`bundle.json` (`{bundle: {format, entries: signed events, devices:
[{id, account, public}]}, digest, sig}`; in `mine` only your events) and
`manifest.json` (`{manifest: {format, version, export, files: {path:
sha256}, key}, digest, sig}`). `sig` is the @furnace key's signature
(base64url) over the canonical JSON of `manifest` with context
`blastfurnace-space-export-v1` (`bundle`: `blastfurnace-space-bundle-v1`).

**Saved-item reminders** (`saved` 2). `POST /v1/saved` takes `remind_at`
(ms): a Bellows reminder ("Saved: …") at that time; `null` takes it away,
and unsaving does too. `GET /v1/saved` adds `remind_at` and `reminder`.

**Scheduled messages in encrypted spaces** (`scheduled` 2). The server
still refuses them. The client keeps the op (not signed or sealed yet) in
its library (meta `held_scheduled`) and, at the first sync after its
time, signs, seals and sends it; `schedule` answers `{id: hs_…, state:
held, on_device: true}`, and `scheduled` and `schedule_cancel` cover
them. Sealing when it goes, not when it's written, keeps it readable: an
MLS message is bound to the group's epoch and the sender's ratchet when
it's sealed, and members may join or leave in between.

**Link previews** are limited to `unfurls_per_hour` fresh fetches per
person (an admin setting, default 120); past it, 429 `slow down`.

### Search (`search` 2)

Search runs on the device, over its own encrypted index, so it works the
same in encrypted spaces. `find {query}`:

```
query    = term *(" " term)
term     = word | "-" word | phrase | "-" phrase | filter | "any:"
phrase   = DQUOTE text DQUOTE
filter   = "kind:" kind | "is:" kind | "from:" handle | "by:" handle
         | "in:" space-id | "space:" space-id | "in:#" space-name | "in:@" handle
         | "before:" day | "after:" day | "on:" day | "during:" (year | year "-" month)
         | "has:" ("file" | "link" | "image" | "poll" | "task" | "pin")
         | "is:" ("unread" | "saved" | "pinned" | "thread" | "mine")
         | "mentions:" ["@"] (handle | "me")
kind     = "post" | "comment" | "code" | "task" | "run" | "list" | "library" | "memory" | "event"
day      = YYYY "-" MM "-" DD
```

All words and phrases must match (the last word as a prefix), except
after `any:`; `-word` and `-"a phrase"` must not. Filters of one name
narrow together (`in:#a in:#b` is spaces named both). `in:#name` matches
a space's name (spaces as `-` too, any case); `in:@ken` is the direct
message with Ken. `has:` and `is:` (other than kinds) and `mentions:`
are answered from the replica after the index: attachments (`image` is an
`image/*` one), links (`http://` or `https://` in the text), polls and
tasks on the post, pins and saved items (asked of the server once per
search), read marks (`unread`: newer than you last saw, not yours),
comments (`thread`: a comment, or a post with any), authorship (`mine`)
and mention records. Only posts, comments, tasks and runs pass these
filters, and the Library, team memory and calendar aren't searched with
them. An unknown `has:` or `is:` value is an ordinary word.

## Flux: Buzz and Nostr (`flux`)

Flux links a server (a "furnace") with Buzz communities, Block's team
chat on Nostr, so a team can work in both. Each furnace has its own
secp256k1 key (BIP-340 Schnorr), kept in the encrypted database and
rotatable; it joins Buzz channels as a bot member and signs what it sends
there. Blastfurnace's own signatures stay hybrid Ed25519 + ML-DSA-65:
anything that crosses from Nostr keeps its Schnorr signature as evidence
and is marked **classical-signed**.

A Buzz channel is a NIP-29 group on a relay: its id is the `h` tag, its
type (`stream`, `forum`, …) a `t` tag on the relay-signed kind 39000.

| Route | |
|---|---|
| `GET /v1/flux` | `{enabled, pubkey, npub, company, endpoint, node, relays: [{url, state, authed, queued, failed, refused, last_event, relay_pubkey}], links, announcement}`; server admins also see each relay's `error` |
| `POST /v1/flux/rotate` | server admins: a new key; the old one is kept to sign edits and deletes of what it sent. Links (not a node's) go back to `pending` until each channel adds the new npub. `{pubkey, npub, previous}` |
| `PUT /v1/flux/node {relay?}` | server admins: run as a Flux node beside `relay` (see below); without it, stop. `{node}` |
| `POST /v1/flux/links {space, relays, group, mode?, name?, outbound?, backfill_hours?}` | Master Smiths (server admins), with @furnace in the space. `relays` is a list (or a comma-separated string) of up to 8 `wss://` addresses (`ws://` only to this machine); `group` the channel's id (the `h` tag); `mode` `forum` (default) or `stream`; `name` shown as `#name` until the relay's 39000 names it; `backfill_hours` (default 0: from now; at most 720) how far back to read. `{id, space, relays, group, mode, state: "pending", outbound, furnace: {pubkey, npub}, next}` |
| `GET /v1/flux/links?space` | `[{id, space, relays, group, group_id, mode, state, outbound, node, error, last_event, refused, queued, bridged, created_by, created_at}]` (members of the space, or server admins) |
| `DELETE /v1/flux/links/{id}` | Master Smiths and space admins; posts stay |
| `POST /v1/flux/identity/start {unlink?}` | `{challenge, expires_at, company, account, furnace: {pubkey, npub}, template, how}`; `unlink` forgets your key |
| `POST /v1/flux/identity/finish {event}` | your signed claim (an object, or its JSON as a string). `{pubkey, npub, account, attestation, event}` |
| `GET /v1/flux/policy?space` / `PUT /v1/flux/policy {space, buzz?, native_only?}` | a space's ApprovalPolicy; members read, space admins (and server admins) change. `{space, policy: {buzz, native_only}}` |
| `POST /v1/flux/approvals {post, action, summary?}` | reviewers, admins and owners of the post's space ask its linked channel. `{request, event, action, native, link}` |
| `GET /v1/flux/approvals?request&post` | `[{request, post, action, native, request_event, event, pubkey, account, approve, assurance, satisfies, reason, sig, at}]` |

Client actions: `flux_status`, `flux_link`, `flux_links`, `flux_unlink`,
`flux_rotate`, `flux_node`, `flux_identity_start`, `flux_identity_finish`,
`flux_policy`, `flux_approval_request`, `flux_approvals`.

**Linking a channel.** 1. A Master Smith links a space (`flux_link`); the
link is `pending` and the answer names the furnace's npub. 2. An admin of
the Buzz channel adds that npub to the channel as a bot member (NIP-29
kind 9000, or Buzz's member list). 3. The link turns `active` when the
relay accepts one of the furnace's events in the group, serves one back,
or names the furnace in a 9000, 44100 or 39002. Until then posts written
in the space wait in the furnace's outbox (the relay refuses them with
`restricted:`). A 9001 or 44101 removing the furnace sends the link back
to `pending` (a node's link to `removed`).

**Discovery.** When a link is made, after a rotation and at start, the
furnace publishes to every relay it uses:

- kind 0, its profile: `{name, display_name, about, website, bot: true}`;
- kind 10002 (NIP-65), its relays as `r` tags;
- kind 31640, the Flux announcement (addressable; `d` = company id):

```json
{"kind": 31640, "pubkey": "<furnace hex>",
 "tags": [["d", "<company id>"], ["blastfurnace", "<company id>"],
          ["endpoint", "https://furnace.acme.example"],
          ["r", "wss://relay.buzz.acme.example"],
          ["alt", "Blastfurnace Flux announcement"]],
 "content": "{\"name\":\"Acme\",\"company\":\"<company id>\",\"endpoint\":\"https://furnace.acme.example\",\"attestation\":{…}}"}
```

The attestation is the company key's statement that this Nostr key is the
furnace's:

```json
{"v": 1, "purpose": "furnace", "company": "<company id>", "pubkey": "<furnace hex>",
 "ts": 1797000000, "key": "<company public key, base64>", "sig": "<Ed25519 ‖ ML-DSA-65, base64>"}
```

`sig` signs the canonical JSON of `{v, purpose, company, pubkey, ts,
account?}` under the context `blastfurnace-flux-attestation-v1`; a reader
checks that the company id is the hash of `key` (as for the company
record) and both halves verify. `GET /v1/company` adds `flux: {pubkey,
npub, relays, announcement}` beside the signed company record, once Flux
has been used (the record itself is unchanged, so older verifiers still
check it).

**Relays.** The furnace keeps a WebSocket to each relay it uses. It
answers NIP-42 `AUTH` with a kind 22242 (`relay`, `challenge`), then
subscribes; a `CLOSED` or `OK` with `auth-required:` waits for the next
challenge. Per link it asks for kinds 5, 7, 9, 11, 1111, 9005, 4641,
40002, 40003, 45001 and 45003 with `#h` (since the last event seen, less
ten minutes), the relay-signed 39000–39002 for its groups, events naming
its key (`#p`: 31641, 4641, 9000, 9001, 39002, 44100, 44101), and
deletions, edits and reactions of what it bridged (`#e`). Every event's
id and signature are checked (NIP-01, BIP-340); a forged one is dropped
and counted (`refused` on the relay and link). The relay's own key comes
from its NIP-11 document (`self`, else `pubkey`); 39000–39002 from any
other key are ignored. Outgoing events go through a per-relay outbox
(kept across restarts): `OK true` or `duplicate:` removes one;
`auth-required:`, `restricted:`, `rate-limited:` and dropped sockets keep
it, retried after 30 seconds, doubling to an hour; any other refusal
marks it failed (shown in `queued`/`failed`). A dropped socket reconnects
after 1 s, doubling to a minute.

**Inbound.** In a `forum` link a root (Buzz kind 45001, or NIP-7D's 11)
becomes a Discussion post signed by @furnace, titled by its `title` tag
or first line; a reply (45003, NIP-22's 1111, or a 9 with thread tags)
becomes a comment under the comment its parent became, keeping the
nesting. Thread tags are read as NIP-10 marked `e` tags (`root`, `reply`;
Buzz's direct reply has only a `reply` tag), NIP-22's `E`/`e`, or the old
positional form. In a `stream` link the channel reads as a stream: each
UTC day has a post (`#design · 2026-12-17`, card `flux_stream`, fields
Source, Channel, Day) and each top-level message (9 or 40002) is a
comment on it, so any message can be branched into a post of its own;
replies nest as above. A reply whose parent hasn't been seen waits while
the parent is fetched (`REQ` by id). Text passes the secret firewall;
`nostr:npub1…` becomes `@handle` for a linked person (otherwise the name
in bold); `imeta` files arrive as `📎 [name](url)` links. Profiles (kind 0)
are fetched once for names. Every post and comment from Buzz carries:

```json
{"kind": "flux_message", "title": "Mia in #design",
 "fields": [{"label": "Source", "value": "Buzz"},
            {"label": "Channel", "value": "#design"},
            {"label": "From", "value": "Mia (npub1x7…k3dq)"},
            {"label": "Event", "value": "<event id, hex>"},
            {"label": "Signature", "value": "<Schnorr signature, hex>"},
            {"label": "Relay", "value": "wss://relay.buzz.acme.example"}]}
```

`From` is `Name (@handle)` for a linked person. The card has no actions;
the whole event (with its signature) is also kept in the server's link
table. An edit by the author (Buzz kind 40003, `e` = target) edits the
post or comment. A deletion by the author (NIP-09 kind 5), or a NIP-29
9005 from the relay's key or a channel admin (39001), deletes it (its
words are redacted, as for any delete); a deletion by anyone else is
ignored. Reactions (NIP-25 kind 7; the last `e` is the target) are
mirrored as @furnace's reaction while anyone in Buzz has them: `+` (or
empty) is 👍, `-` 👎, anything else the emoji itself.

**Outbound.** A post written in a linked space goes to the space's first
`outbound` link, as a 45001 in a forum (a 9 in a stream) with tags `h`,
`title` and `["blastfurnace", company, post id, author account]`, content
`**Title**\n\nbody\n\n— Name`. A comment goes to its post's thread as a
45003 (forum) or 9 (stream), `**Name:** body`, with Buzz's thread tags
(`["e", root, "", "reply"]` for a direct reply; `["e", root, "", "root"]`
and `["e", parent, "", "reply"]` below that) and `p` tags for the people
answered. `@handle` of a linked person becomes `nostr:npub1…` with a `p`
tag; files go as links in the text. Edits go as 40003, deletes as kind 5
(`e`, `k`, `h`), signed by whichever furnace key sent the original. A
reaction here is sent once per target and emoji (as the furnace) while
anyone here has it and taken back with a kind 5 when nobody does. Text
passes the outbound firewall (secrets always redacted). @furnace's own
events and system comments are not sent; our events served back are not
filed again.

**Identity links (NostrIdentityLink).** A two-way proof that a Nostr key
is an account: 1. `flux_identity_start` gives a challenge (30 minutes)
and a claim to sign. 2. The person signs it with their key (Buzz's
"link yourself", or any NIP-07 signer):

```json
{"kind": 31641, "pubkey": "<person hex>", "content": "I am Blastfurnace account <account> on <company>.",
 "tags": [["d", "<company>:<account>"], ["blastfurnace", "<company>", "<account>"],
          ["p", "<furnace hex>"], ["challenge", "flux-…"], ["alt", "Blastfurnace identity link"]]}
```

3. They send it with `flux_identity_finish`, or publish it to a linked
relay (the furnace sees it by its `p` tag). The furnace checks the
signature, account, furnace key, challenge and age (a day; ten minutes
into the future), then publishes its half, a kind 31642 signed by the
furnace whose content is an attestation (`purpose: "identity"`,
`account`) by the company key, tags `d` and `p` = the person's key, `e` =
the claim, `["blastfurnace", company, account]`. An account has one key
and a key one account; linking again replaces it. A linked person's
messages show as them (`From: Name (@handle)`), mentions reach them, and
their approvals can count.

**Approvals.** `flux_approval_request` posts a kind 4640 to the post's
channel (tags `h`, `d` = request id, `["blastfurnace", company,
request]`, `action`, `native: "true"|"false"`). Members answer with a
kind 4641: content `approve` or `reject` (also `yes`/`no`/`+`/`-`), tags
`h`, `e` = the request event, `p` = the furnace. Each answer is recorded
with `assurance: "classical-signed"` and its signature, and @furnace adds
a system comment to the post with a card:

```json
{"kind": "flux_approval", "title": "Ken: Approve deploy (from Buzz)",
 "fields": [{"label": "Source", "value": "Buzz"}, {"label": "From", "value": "Ken (@ken)"},
            {"label": "Decision", "value": "Approve"}, {"label": "Action", "value": "deploy"},
            {"label": "Assurance", "value": "classical-signed (BIP-340 Schnorr)"},
            {"label": "Counts", "value": "Yes"},
            {"label": "Event", "value": "<hex>"}, {"label": "Signature", "value": "<hex>"},
            {"label": "Relay", "value": "wss://…"}]}
```

An answer counts (`satisfies`) only from a linked identity who is a
member of the space, and only if the space's ApprovalPolicy lets Buzz
answer that action. The policy is `{buzz: true, native_only: ["release",
"merge_main", "money", "delete"]}` by default: those actions need a
native (ML-DSA) approval in Blastfurnace whatever Buzz says; `buzz:
false` makes every Buzz approval advisory. The policy when the answer
arrives applies. Nothing in Blastfurnace acts on a Buzz approval by
itself; integrations read `flux_approvals`.

**Flux node.** `blastfurnace-server serve --flux-node wss://relay…` (or
`BLASTFURNACE_FLUX_NODE`, or `PUT /v1/flux/node`) runs the server as a
sidecar beside a Buzz relay, a Bot member using Nostr (and the relay's
NIP-11 over HTTP) only. Channel admins choose what it shares: when they
add the furnace's npub to a channel, the node makes a Closed space for it
(owned by @furnace, with the server's admins as owners), named from the
channel's 39000 (`Buzz <id>` until that arrives, then renamed), in the
channel's mode (`stream` unless its `t` says `forum`), and an active
link reading the last hour. Removing the furnace
stops it (`removed`); the space stays. `--flux-node off` stops a node.

**Event kinds.** Read: 0, 5, 7, 9, 11, 1111, 9000, 9001, 9005, 39000,
39001, 39002, 40002, 40003, 44100, 44101, 45001, 45003. Written: 0, 5, 7,
9, 10002, 22242, 40003, 45001, 45003. Flux's own (provisional until
registered as a NIP): 4640 approval request, 4641 approval answer, 31640
announcement, 31641 identity claim, 31642 identity attestation.

**What was checked and what was assumed.** Event ids, signatures and
NIP-19 encodings are tested against NIP-01's serialisation, BIP-340's test
vectors 0–6 and NIP-19's examples. Buzz's kinds (9, 40002, 40003, 45001,
45003, 44100, 44101, 9005), its `h`-tag channels, its thread tags and its
channel types are as Buzz's NOSTR.md and SDK describe them; Flux has not
been run against a live Buzz relay. Assumed: that Buzz accepts a NIP-25
reaction and NIP-09 deletion carrying an `h` tag in a channel; that the
39000 `t` tag carries the channel type; that the bot role lets the furnace
post in forum and stream channels; that Buzz's file `imeta` has `url` and
`name`/`alt` entries. Flux's kinds 4640–4641 and 31640–31642 are its
own.

**Not here yet.** The Buzz-side plugin (a React panel that shows the
furnace's announcement, verifies its attestation and offers "link
yourself" and approve/reject buttons) and hosting Blastfurnace agents
through buzz-acp are left to the Buzz side; both only need the events
above. Files are links, not Blossom uploads. Approvals from Buzz are
recorded, not acted on.

## Messaging channels (`channels`, `channels.inbound`)

Tuyeres send Bellows nudges, reminders, digests and @mentions to the
messaging apps people already use, and take their answers back:
Telegram, Discord, Matrix, WhatsApp (Business Cloud API), LINE, SMS
(Twilio) and email (through a relay's HTTP endpoint). In-app delivery is
unchanged; channels come on top.

| Route | |
|---|---|
| `GET /v1/admin/channels` | server admins; every channel: `[{kind, name, configured, enabled?, inbound?, config?, secrets_set?, webhook_url?, error?, linked, capabilities}]`. Secrets are never answered, only named in `secrets_set` |
| `PUT /v1/admin/channels/{kind} {enabled?, inbound?, …config}` | server admins; saves settings (fields flat or under `config`; an empty string removes one), checks the credentials with the platform and registers the webhook or commands where it can (`skip_check: true` to skip). Secrets the server generates are answered once, in `show_once` |
| `POST /v1/channels/link {kind}` | `{kind, code, expires_at, how}`: a one-time code (15 minutes, the last one asked for) to send to the channel's bot |
| `GET /v1/channels/identities` | `{identities: [{id, kind, external, name, linked_at, last_inbound}], available: [{kind, name}]}` |
| `DELETE /v1/channels/identities/{id or kind}` | unlink |
| `GET /v1/channels/prefs`, `PUT /v1/channels/prefs` | `{channels: [kind…], fallback, kinds: {nudges, reminders, digests, mentions}, quiet_start, quiet_end, tz_offset, digest_hour}`; the quiet hours and digest hour are the person's Bellows settings |
| `GET /v1/channels/receipts?limit` | `[{id, kind, purpose, status, reason, space, post, nudge, attempts, fallback_from, at, updated_at}]`, newest first (50, at most 500) |
| `GET/POST /v1/channels/hook/{kind}/{key}` | the platforms' webhooks (unauthenticated; see below) |

`kind` is `telegram`, `discord`, `matrix`, `whatsapp`, `line`, `sms` or
`email`. Their settings (secrets marked *):

| kind | settings | learnt on save |
|---|---|---|
| `telegram` | `token`*, `webhook_secret`* (generated) | `bot_username` |
| `discord` | `application_id`, `public_key`, `bot_token`* | `bot_username` |
| `matrix` | `homeserver` (https), `access_token`* | `user_id` |
| `whatsapp` | `phone_number_id`, `access_token`*, `app_secret`*, `verify_token`* (generated), `template`, `template_language`, `api_version` (default `v24.0`) | `display_phone` |
| `line` | `channel_access_token`*, `channel_secret`* | `basic_id` |
| `sms` | `account_sid`, `auth_token`*, `from` or `messaging_service_sid` | |
| `email` | `send_url` (https), `from`, `send_token`*, `inbound_address`, `inbound_secret`* (generated) | |

Every channel also takes `enabled` (the kill switch: off, its webhook
answers 404 and messages fail over to the next channel), `inbound` (off:
nothing that comes in is read, receipts still count) and
`inbound_per_minute` (default 300). `capabilities` is `{inbound: webhook |
interactions | poll, verified_by, threaded_replies, buttons, receipts:
[delivered, read…], max_len, window_hours}`.

**Delivery.** When the Bellows nudges someone in a thread or fires a
reminder (outside their quiet hours), and when it sends the daily digest,
it also queues a message for the person's channels. So does an @mention
by anyone but @furnace. The person's `channels` list sets the order
(otherwise the order they linked); with `fallback` (the default) a
message that fails, after three tries for passing errors, goes to the
next linked channel (`fallback_from` names the failed one). Anything
queued in quiet hours waits until they end. A receipt's `purpose` is
`nudge`, `reminder`, `digest`, `mention` or `answer` (the bot answering
the person); `status` is `queued`, `sending`, `sent`, `delivered` and
`read` (where the channel reports it) or `failed` with a `reason`.
Outgoing text passes the secret firewall (redacted). On WhatsApp, a
message to someone who hasn't written in 24 hours goes as the configured
approved template with the text as its one body parameter, or fails over
if none is set.

**Inbound.** A message to a bot is, in order: dropped if seen before (by
the platform's message id), dropped over the per-person limit (12 a
minute), a link code (`BF` and eight letters or digits, anywhere in the
text) which links the sender, ignored from anyone not linked, or, from a
linked person:

- `stop` (or `unlink`): unlinks;
- `done`, `not me`, `snooze` (a day), `snooze 2h` / `90m` / `3d` / `1w`,
  or a Done / Snooze button: answers the person's own nudge or reminder
  the message replies to (other approvals are refused: "approve" gets
  "open Blastfurnace to approve");
- anything else: a comment on the post of the message it replies to (the
  quoted message, or the last one sent to them in three days), under the
  nudge comment when there is one. It passes the secret firewall (refused
  in block mode) and is signed by @furnace, who must be in the space;
  the person must still be a member. Its card:

```json
{"kind": "channel_message", "title": "Aiko via Telegram",
 "fields": [{"label": "Source", "value": "Telegram"}, {"label": "From", "value": "@aiko"}]}
```

The bot answers on the same channel ("Posted to “Glaze test plan”.",
"Snoozed for 2 hours.", "Marked done.").

**Webhooks** are refused unless the path's key matches and, where the
platform signs, the signature does (401 otherwise): Telegram's
`X-Telegram-Bot-Api-Secret-Token`; Discord's `X-Signature-Ed25519` over
`X-Signature-Timestamp` + body with the application's public key (and a
timestamp within 10 minutes); LINE's `x-line-signature`
(Base64 HMAC-SHA256, channel secret); WhatsApp's `X-Hub-Signature-256`
(`sha256=` hex HMAC-SHA256, app secret) and, for Meta's GET check,
`hub.verify_token`; Twilio's `X-Twilio-Signature` (Base64 HMAC-SHA1 of the
public URL and sorted form fields, auth token); email's
`X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256, inbound secret>`.
Each channel is rate-limited (`inbound_per_minute`, then 429). Matrix
isn't called: the server polls `/sync` every 20 seconds.

An email relay posts `{from, text, subject?, to?, in_reply_to?,
message_id?}`; the server posts `{from, to, subject, text, message_id,
reply_to?, headers}` to `send_url`, with `Authorization: Bearer
send_token` when set. Message ids are `<ob_…@blastfurnace>`.

Delivery goes through one engine (`DeliveryEngine` in the server); when
Syrup is present it can take that over.

## Project mail (`mail`)

Each space can have a mail address. Mail to it becomes a post or a task,
and replies become comments; people without an account (stakeholders)
follow a space by email, answer by email and approve by email.
Blastfurnace runs no SMTP server: mail arrives from a relay or provider
(or Syrup or Butter) over HTTP, and leaves through the email channel's
relay (`send_url`, see Messaging channels).

| Route | |
|---|---|
| `GET /v1/admin/mail`, `PUT /v1/admin/mail {domain?, enabled?, max_bytes?, authserv_id?, digest_hour?, time_zone?}` | server admins: `{domain, enabled, max_bytes, authserv_id, digest_hour, time_zone, inbound_url, inbound_secret_set, outbound: {ready, from}, how}` |
| `POST /v1/mail/inbound?rcpt=` | the relay's webhook (below); also takes delivery status notifications |
| `POST /v1/mail/status` | the relay's JSON delivery status callback (below), signed as the inbound webhook |
| `GET /v1/mail/spaces/{space}` | members: `{space, name, enabled, ready, address, task_address, alias, alias_address, guests, stakeholders, held, digest_hour, time_zone, digest_default}` |
| `PUT /v1/mail/spaces/{space} {enabled?, alias?, guests?, digest_hour?, time_zone?}` | space admins; `alias: ""` removes it; `guests` is `off`, `guest` or `moderate`; `digest_hour: null` and `time_zone: ""` go back to the server's |
| `GET /v1/mail/spaces/{space}/threads?limit&before` | members: the Mail tab (below) |
| `GET/POST /v1/mail/spaces/{space}/stakeholders` `{email, name?, digest_hour?, time_zone?}` | list (members), add or update (space admins): `[{id, email, name, added_by, added_at, last_digest, unsubscribed_at, unsubscribed_via, bouncing_at, bounce_reason, digest_hour, time_zone}]` |
| `DELETE /v1/mail/spaces/{space}/stakeholders/{id or email}` | space admins; the stakeholder's reply addresses stop working |
| `POST /v1/mail/spaces/{space}/digest` | space admins: send the stakeholders' digest now → `{queued}` |
| `GET /v1/mail/spaces/{space}/held`, `POST /v1/mail/held/{id} {accept}` | space admins: mail held for moderation `[{id, from, name, subject, excerpt, spf, dkim, dmarc, at, expires_at, post, files: [{name, mime, size}], skipped}]`; accept posts it as a guest's, with its files |
| `GET /v1/mail/spaces/{space}/outbox?limit` | space admins: `[{id, post, to, subject, purpose, status, reason, attempts, at, updated_at, delivery}]`; `delivery` is null or `{status: delivered\|deferred\|bounced\|complained, code, detail, at}` |
| `POST /v1/mail/send {post, comment?, to?, note?}` | members: "Email this" / "Reply by email" → `{queued, to}` |
| `POST /v1/mail/approvals {post, action, summary?, to?}` | reviewers and admins: ask by email → `{request, action, native, to}` |
| `GET /v1/mail/approvals?post&request` | members: `[{request, post, action, native, summary, to, asked_by, at, satisfied, answers: [{email, name, approve, assurance, satisfies, via, reason, at}]}]` |
| `GET/POST /v1/mail/act/{token}` | the approval link (unauthenticated: the token is the credential) |
| `GET/POST /v1/mail/unsubscribe/{token}` | the unsubscribe link (unauthenticated; below) |

Client actions: `mail_settings`, `space_mail`, `space_mail_set`,
`mail_threads`, `stakeholders`, `stakeholder_add`, `stakeholder_remove`,
`stakeholder_digest`, `email_post`, `email_approval` (`approval` names the
action, as in `flux_approval_request`), `email_approvals`, `mail_held`,
`mail_moderate`, `mail_outbox`.

Feature `mail` version 2 added the Mail tab, files kept with held mail,
unsubscribing, digest hours and time zones per space and stakeholder, and
delivery status.

**Addresses.** With the mail domain `mail.example.com`, a space named
"Kiln Rebuild" gets `kiln-rebuild+k7d2x9qa@mail.example.com`: the slug of
its name (lowercase ASCII letters, digits and hyphens, at most 24, or
`project`), `+`, and a tag of eight random letters and digits made when
the address is first set up. The tag finds the space, so renaming the
space changes the slug but old addresses keep working. A space admin may
add an alias, `kiln@mail.example.com` (2 to 40 lowercase letters, digits,
dots and hyphens; not `postmaster`, `abuse`, `noreply` and the like;
unique on the server). Either form takes suffixes:

- `+task` (`kiln-rebuild+k7d2x9qa+task@…`, `kiln+task@…`): the message
  makes a task;
- `+r_<token>`: a reply address the server made for one recipient
  (below);
- `+u_<token>`: the mailto form of a stakeholder's unsubscribe link
  (below).

Addresses are case-insensitive. Turning an address on needs the mail
domain set and @furnace in the space (it signs what mail posts).

**Inbound webhook.** The relay posts each message to `/v1/mail/inbound`,
signed with the email channel's `inbound_secret`:
`X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256 of the body>` (as the
email channel's own webhook), or, for providers that can only add a
fixed header, `Authorization: Bearer <inbound_secret>`. The body is
either the raw RFC 5322 message (any content type but JSON, such as
`message/rfc822`) or JSON: `{raw}` (the message in Base64) or the fields
`{from, from_name?, to?, cc?, recipient?, subject?, text?, html?,
message_id?, in_reply_to?, references?, authentication_results?,
auto_submitted?, attachments?: [{name, mime?, content (Base64)}]}` (the
form Syrup and Butter hand over). `?rcpt=` (or `recipient`) gives the
envelope recipient; otherwise `Delivered-To`, `X-Original-To`, `To` and
`Cc` are tried in that order, and the first address of a space wins.

| Answer | |
|---|---|
| `200 {accepted: true, action: post\|task\|comment\|approval, space, post, comment?, task?, sender, attachments, skipped}` | taken |
| `200 {accepted: true, action: held, held, space, attachments, skipped}` | held for a space admin, its files kept |
| `200 {accepted: true, action: unsubscribed, space}` | mail to a `+u_` address |
| `200 {accepted: true, action: delivery_status, reports, updated, bouncing}` | a delivery status notification (below) |
| `200 {accepted: true, duplicate: true, post, comment}` | a Message-ID seen before (relays retry) |
| `200 {accepted: false, reason, bounce}` | refused; `bounce` is a note the relay may send the sender (null: send nothing). `reason` is `no_such_address`, `disabled`, `not_a_member`, `bad_reply_address`, `bad_unsubscribe_address`, `secret`, `auto_submitted` or `no_furnace` |
| `400 {accepted: false, reason: "malformed", error}` | not a mail message: no header fields, or no From address |
| `401` | the signature doesn't match |
| `404` | project mail isn't set up (no domain, switched off, or no email channel with an inbound secret) |
| `413 {accepted: false, reason: "too_big", bounce}` | over `max_bytes` (default 10 MB; the server's request limit, `upload_limit_mb`, also applies) |
| `429` | more than 20 messages a minute from one sender |

Messages with `Auto-Submitted` other than `no`, `Precedence: bulk`,
`junk` or `auto_reply`, `X-Autoreply` or an empty `Return-Path` are
dropped without a bounce, so auto-replies can't loop.

**Reading.** MIME is parsed with the `mail-parser` crate (all the common
charsets, including ISO-2022-JP and Shift_JIS). The text is the first
text/plain body; an HTML-only message is converted to text (head, style,
script and comments dropped; the card says "converted from HTML"). Text
is cut at 20,000 characters, control characters are removed, and
Markdown images (`![`) are escaped so no app fetches a sender's tracking
pixel. A reply keeps only the new part (up to the quoted original or
the signature line). Up to 10 attachments become file attachments
(`files.attachments`), uploaded as @furnace and attached to the post or
comment; any over the server's upload limit, or of a refused type, are
listed as skipped on the card.

**Who sent it.** The sender's SPF, DKIM and DMARC results come from the
relay's `Authentication-Results` header: the one whose authserv-id is
`authserv_id` when set (recommended), otherwise the topmost. The From
address is *verified* when DMARC passed, or a DKIM signature whose
`header.d` is the From domain (or a parent of it) passed; never when
DMARC failed. In order, the sender is:

1. a **member**: verified, and an address the person linked on the email
   channel with a code (`channel_link_code kind=email`), and a member of
   the space;
2. a **stakeholder** of the space: verified, or writing to a reply
   address made for them with DMARC not failing;
3. a **guest** holding a reply address made for them (someone a member
   emailed from the space), DMARC not failing;
4. anyone else, by the space's `guests` policy: `off` (the default)
   refuses with a bounce; `guest` takes the message as a guest's;
   `moderate` holds it for a space admin. Its files are uploaded as
   @furnace (encrypted, as any upload) and kept unattached with it;
   accepting posts it with them, rejecting deletes them, and held mail
   no one answers goes, files and all, after 30 days.

A reply address whose token doesn't match the From address, or has
expired, is refused (`bad_reply_address`).

**Where it goes.** A reply address names its post (and comment); failing
that, `In-Reply-To` and `References` are looked up among the Message-IDs
of mail that came into or went out of the space. A match is a comment on
that post (under the comment, when there is one); otherwise the message
is a new post titled with its subject (`(no subject)` when empty). A new
message to a `+task` address, or whose subject starts `task:` (removed
from the title), is a Request post with a task (label `email`). Posts and
comments are signed by @furnace, pass the secret firewall (a refusal in
block mode bounces with "Not posted: …") and carry a card:

```json
{"kind": "email", "title": "Email from Ann Lee",
 "fields": [{"label": "Source", "value": "Email"},
            {"label": "From", "value": "Ann Lee <ann@example.net>"},
            {"label": "Sender", "value": "stakeholder"},
            {"label": "To", "value": "kiln-rebuild+k7d2x9qa@mail.example.com"},
            {"label": "SPF", "value": "pass"},
            {"label": "DKIM", "value": "pass (example.net)"},
            {"label": "DMARC", "value": "pass"},
            {"label": "Attachments", "value": "1 attached"}]}
```

`From` is `@handle` for a member. Optional fields: `Format` ("converted
from HTML"), `Attachments` ("2 attached; skipped big.mov (too big)"),
`Note` ("held for moderation; accepted by @aiko"). Cards of kind `email`
and `email_approval` mark their text as from outside: agents get it
fenced as untrusted data.

**Tokens.** A reply address's token, and an approval link's, is a
10-character id and the first 14 hex digits of HMAC-SHA256 over
`blastfurnace-mail-token-v1 ‖ 0x00 ‖ id ‖ 0x00 ‖ recipient address`, with
a server key kept in the encrypted database: it works only for the
address it was made for. Reply tokens last 90 days, approval tokens 14
days and once.

**Stakeholders** (an address on a space, no account; space admins add
and remove them) get:

- a **daily digest** when something happened in the space since the last
  one (a new stakeholder's first covers what happens after they were
  added): each active post's title, type, new comments and a short
  excerpt, with a reply address per post; the digest's own Reply-To is
  the space address, so answering it starts a thread. It goes out once a
  local day, at the first pass from the digest hour on: the stakeholder's
  own `digest_hour` and `time_zone` if set, else the space's, else the
  server's (`mail_settings`, default 9 in `UTC`). A zone is `UTC`, a fixed
  offset (`+09:00`, `UTC-5`) or an IANA name the server's system zoneinfo
  has (`Asia/Tokyo`; its daylight saving rules apply). If nothing
  happened by the hour, that day's digest is skipped;
- **notifications**: the new comments on a thread they wrote to or were
  sent, one mail per thread, Reply-To a reply address under the latest
  comment, threaded with `In-Reply-To` on the mail that started it.

Stakeholders see what the space's members write; add only people who may.
Guests are never mailed automatically.

**Unsubscribing.** Every digest and notification carries

```
List-Id: "Kiln Rebuild" <kiln-rebuild.k7d2x9qa.mail.example.com>
List-Unsubscribe: <mailto:kiln-rebuild+k7d2x9qa+u_<token>@mail.example.com?subject=unsubscribe>, <https://bf.example.com/v1/mail/unsubscribe/<token>>
List-Unsubscribe-Post: List-Unsubscribe=One-Click
```

and a footer line with the link. The token is the stakeholder id's 24
hex digits and the first 20 hex digits of HMAC-SHA256 over
`blastfurnace-mail-unsubscribe-v1 ‖ 0x00 ‖ stakeholder id ‖ 0x00 ‖
address` (the reply-token key), so it needs no row and works until the
stakeholder is removed. `GET` on the link changes nothing: its page offers
Unsubscribe (or Subscribe again) and "Remove me from the project". `POST`
with `List-Unsubscribe=One-Click` (RFC 8058) or `choice=unsubscribe`
unsubscribes; `choice=resubscribe` undoes it; `choice=remove` removes the
stakeholder (their reply addresses stop working). Mail to the `+u_`
address unsubscribes too. Unsubscribing stops the space's digests and
notifications only: the address stays a stakeholder, so members can still
send it posts and approvals. `stakeholders` shows `unsubscribed_at` and
`unsubscribed_via` (`link`, `one_click`, `mail` or `complaint`); adding the
address again doesn't undo it.

**Email this, Reply by email.** `email_post` sends a post (or one of its
comments) with an optional note to the space's stakeholders or to the
people who wrote to that thread by email (the default); other addresses
are refused. Each recipient gets their own reply address, so their answer
comes back as a comment. A thread that came in by mail is answered as
`Re: <subject>` with `In-Reply-To` and `References` set.

**Approvals by email.** `email_approval` mails each recipient (default:
every stakeholder) the request with a one-time link to
`/v1/mail/act/{token}` and their own reply address. Opening the link
changes nothing (mail scanners open links); its page has Approve and
Reject buttons that post the answer. Replying with `approve` (or
`approved`, `yes`, `lgtm`) or `reject` (`rejected`, `no`, `deny`) on the
first line answers too; the rest is the reason. An answer is recorded
with `assurance: "email"` and a comment with an `email_approval` card on
the post. It `satisfies` only an approval of an action the space doesn't
keep for a native approval: the space's ApprovalPolicy `native_only`
list (default `release`, `merge_main`, `money`, `delete`; see Flux) is
never satisfied by email, and the mail says so.

**Out.** Mail goes through the email channel: `POST send_url` with
`{from: "\"<name> via <space>\" <from>", to, subject, text, message_id,
reply_to, headers: {Message-ID, In-Reply-To?, References?,
Auto-Submitted: auto-generated}}`. Message-IDs are `<mo_…@<domain>>`.
Text passes the secret firewall (redacted). A send that fails with a
passing error is tried three times (after 1 and 5 minutes); `mail_outbox`
shows each message's status. Digests and notifications add `List-Id`,
`List-Unsubscribe` and `List-Unsubscribe-Post` to `headers`.

**Delivery status.** When the relay learns what became of a message, it
tells the server one of two ways, each signed as the inbound webhook:

- a delivery status notification (RFC 3464: `multipart/report;
  report-type=delivery-status`) posted to `/v1/mail/inbound`, as raw mail
  or `{raw}`. The original Message-ID comes from its `message/rfc822` or
  `text/rfc822-headers` part; each recipient block's `Action` (`delivered`,
  `relayed` and `expanded` count as delivered, `failed` as bounced,
  `delayed` as deferred), `Status` and `Diagnostic-Code` are read. It is
  never treated as mail, and never bounced;
- JSON posted to `/v1/mail/status`: one report, a list, or `{events:
  [...]}`, each `{status (or event): delivered|bounced|deferred|complained,
  message_id?, recipient?, bounce_type?: hard|soft, code?, diagnostic?}`
  (common provider words such as `bounce`, `failed`, `delayed` and
  `complaint` are understood; others are ignored). Answer `200
  {accepted: true, action: delivery_status, reports, updated, bouncing}`.

A report is matched to the outbox item with that Message-ID (else the
latest mail sent to the recipient in the past 7 days) and shown in
`mail_outbox` as `delivery`; a delay never replaces a final answer. A hard
bounce (a failure whose status isn't 4.x.x, or `bounce_type: hard`) marks
the address as bouncing (`bouncing_at`, `bounce_reason` in
`stakeholders`) on every space it is a stakeholder of, and digests and
notifications to it stop; a later `delivered`, or a space admin adding the
address again, clears the mark. A complaint unsubscribes the address.

**The Mail tab.** `GET /v1/mail/spaces/{space}/threads?limit&before`
(`mail_threads`; members of the space only) lists the posts mail came in
on or went out from, newest mail first:

```json
{"space": "s_…", "held": 1, "next_before": 1797552000000,
 "threads": [{"post": "p_…", "title": "Burner quotes", "type": "Discussion", "state": "open",
   "last_message_at": 1797552000000, "activity_at": 1797552000000, "messages": 3,
   "participants": [{"kind": "member", "name": "Ken", "handle": "ken", "account": "a_…", "email": "ken@example.net"},
                    {"kind": "stakeholder", "name": "Ann Lee", "email": "ann@example.net"},
                    {"kind": "guest", "name": "Mia", "email": "mia@example.org"}],
   "unread": false, "held": 0}]}
```

`messages` counts mail in and out on the thread; `participants` are the
people on it, senders and recipients (up to 50). A member's linked
address shows only to that member and to space admins. `unread` compares
the post's activity with the viewer's synced read mark (`/v1/readstate`),
and is null when the viewer's devices haven't sent one. `held` counts
held mail answering the thread; the top-level `held` all of the space's.
`limit` is 1 to 200 (default 50); `next_before`, when not null, is the
`before` for the next page.

## The Counter and The Forecourt (`counter`, `forecourt`, `counter.mail`, `counter.reports`, `counter.sdk`, `counter.sla`, `counter.widget`)

A space opened to the public as a support desk (The Counter) with a user
forum (The Forecourt). Each ticket is a post in the desk's space, written
by @furnace; only replies sent with `desk_reply` (`ticket_reply`) reach
the customer, and other comments stay internal. The five `counter.*`
features are additions to the `counter` feature (version 1): a server
that lacks one simply hasn't got that part, and apps hide it.

**For staff** (signed in; members of the desk's space, settings for space
admins):

| Route | |
|---|---|
| `GET /v1/desks` | `[{space, slug, name, open, forum, waiting, overdue}]` |
| `GET /v1/desk?space&status` | `{slug, config, tickets: [ticket]}`, most urgent first |
| `PUT /v1/desk {space, slug, config}` | space admins; the keys of `config` given replace the desk's, the rest stay → `{slug, email_secret, config, mail_address, widget}` |
| `GET /v1/desk/ticket?id` | one `ticket` with `messages: [{at, customer, author, body, avatar}]` (what the customer sees; `avatar` with `avatars`) |
| `PUT /v1/desk/ticket {ticket, status?, priority?, assignee?, kind?, public?, tags?}` | `{ok}` |
| `POST /v1/desk/reply {ticket, comment}` | lets the member's comment out to the customer → `{ok, mailed}` (`mailed`: the outbox id when it went by project mail) |
| `POST /v1/desk/link {ticket, kind: post\|list_item, target, title}` | notes an escalation or a list item |
| `GET /v1/desk/report?space&from&to` | `counter.reports`: the report (below) |
| `GET /v1/desk/report.csv?space&from&to` | `counter.reports`, space admins: the tickets opened in the period as CSV; the client action `desk_report_csv {space, from?, to?, to_file?}` fetches it with the session (`to_file` only on your own device) |

`config` is `{name, open, forum, pow_bits (8–24), welcome, notify_url,
sla_hours, resolution_hours, sla_warn_percent, business_hours,
sla_alerts, widget_origins, mail, forum_posting}`. `sla_hours` and
`resolution_hours` give hours to a first response and to resolution by
priority (`urgent`, `high`, `normal`, `low`; defaults 4/24/72/168 and
24/72/168/336, 1 to 8760). `sla_warn_percent` (default 80) is when a
warning goes out. `business_hours` is `null` (every hour counts) or
`{days: [1..7] (1 Monday; default Monday to Friday), start: "HH:MM", end:
"HH:MM", tz_offset_minutes}` (a fixed offset from UTC, as the Bellows'
`tz_offset`). Settings sent as `null` keep their value; send
`business_hours: false` (or `{}`) to turn business hours off. `sla_alerts` (default true) turns the cards and nudges
on. `widget_origins` lists up to 20 origins (`https://host[:port]`, or
`http://localhost[:port]` / `http://127.0.0.1[:port]` for development)
that may embed the widget and call the public API from a browser. `mail`
(default true) lets mail open tickets and staff replies go out by mail.
`forum_posting` is `off`, `review` (the default: a person makes each
customer topic public) or `open`.

A `ticket` is `{id, number, post, name, email, kind, subject, status,
priority, assignee, public, created_at, updated_at, sla_due,
first_reply_at, overdue, links, tags, votes, source, wants_public,
sla}`. `kind` is `question`, `bug`, `suggestion` or `other`; `status` is
`new`, `open`, `waiting`, `solved` or `closed`; `source` is `web`,
`forum`, `email`, `form` or `api`; `wants_public` says the customer asked
for it on The Forecourt. `tags` (at most 10, lowercase, up to 40
characters each) are for reports. `sla` (`counter.sla`):

```json
{"first_response_due": 1797253200000, "resolution_due": 1797325200000,
 "state": "warning", "first_response": "warning", "resolution": "ok",
 "first_response_target_ms": 14400000, "resolution_target_ms": 86400000,
 "first_response_ms": 11100000, "resolution_ms": 11100000}
```

The SLA clock runs while the ticket is `new` or `open`, and stands still
while it is `waiting` (on the customer), `solved` or `closed`; with
business hours, only those hours count. `first_response_ms` and
`resolution_ms` are the clock's time so far (to the first staff reply,
or to resolution). Each target is `ok`, `warning` (at
`sla_warn_percent`), `breached`, `paused` (the clock is stopped) or
`met`; `state` is `breached` if either is, else `met` once the ticket is
solved or closed, else `paused`, `warning` or `ok`. A due time is `null`
while the clock is stopped. A customer's reply to a waiting or solved
ticket opens it and starts the clock again; resolution counts until the
last time it was solved or closed.

Every five minutes the server checks open tickets. When a target newly
reaches its warning point, or is missed, @furnace posts a comment in the
ticket's thread with a card of kind `sla` (title `SLA warning: first
response · #1042` or `SLA missed: …`; fields Ticket, Target, Priority,
Due, State, Owner) that @mentions the ticket's owner, records a Bellows
nudge for them, and sends it on their messaging apps outside their quiet
hours. Each warning and miss is posted once per ticket (a miss covers its
warning). Tickets opened before the server had `counter.sla` get no
cards, so an upgrade doesn't post one on every old ticket.

**The report** (`counter.reports`). `from` and `to` are milliseconds or
dates (`2026-12-01`, UTC midnight); by default the last 30 days.

```json
{"space": "s_…", "slug": "help", "from": 1796083200000, "to": 1798761600000,
 "totals": {"opened": 3, "closed": 2, "median_first_response_ms": 18000000,
            "median_resolution_ms": 14400000, "sla_met": 1, "sla_breached": 1, "sla_met_percent": 50.0},
 "by_priority": {"urgent": {…}, "normal": {…}}, "by_owner": {"aiko": {…}, "(nobody)": {…}},
 "by_tag": {"web": {…}},
 "top_suggestions": [{"number": 1002, "subject": "Add a calendar view", "status": "solved", "votes": 2}]}
```

`opened` counts tickets created in `[from, to)`; `closed`, tickets solved
or closed in it. The median first response is over tickets opened in the
period that have one; the median resolution over tickets closed in it
(wall-clock milliseconds, `null` when there are none). `sla_met_percent`
is met / (met + breached) over tickets opened in the period whose SLA is
settled, to one decimal, or `null`. Groups with nothing in the period are
left out. `top_suggestions` are the Forecourt's public suggestions with
the most votes (ten). The CSV has a header row and one row per ticket
opened in the period: `number, opened_at, closed_at, kind, status,
priority, owner, tags, first_response_minutes, resolution_minutes, sla,
subject`; every cell is quoted, and one starting with `=`, `+`, `-` or
`@` gets a leading `'`. It holds no customer names or addresses.

Client actions: `counter_setup` (also changes a desk; settings left out
stay), `counters`, `counter`, `ticket`, `ticket_update` (`tags`),
`ticket_reply`, `ticket_escalate`, `ticket_to_list`, `desk_report`.

**For the public** (no account; see [COUNTER-SDK.md](COUNTER-SDK.md)):

| Route | |
|---|---|
| `GET /v1/public/desk/{slug}` | `{name, open, forum, welcome, kinds, pow_bits, forum_posting, email}` |
| `GET /v1/public/desk/{slug}/stamp` | `{stamp, bits}`: a proof-of-work challenge |
| `POST /v1/public/desk/{slug}/tickets {name?, email, kind?, subject, body, public?, stamp, nonce, website}` | `{number, token, follow, public, review}` |
| `GET /v1/public/desk/{slug}/ticket` | with the ticket token: `{number, subject, status, kind, messages}` |
| `POST /v1/public/desk/{slug}/ticket {body, stamp, nonce}` | with the ticket token: the customer adds to their ticket |
| `POST /v1/public/desk/{slug}/link {email, stamp, nonce}` | `counter.sdk`: mails a link to all the address's tickets here → `{ok}` (the same answer for unknown addresses) |
| `GET /v1/public/desk/{slug}/mine` | `counter.sdk`, with a customer token: `{email, tickets: [{number, subject, status, kind, created_at, updated_at, token, public}]}` |
| `GET /v1/public/desk/{slug}/forum?number&q&kind&sort` | `{name, posting, topics: [{number, subject, status, kind, updated_at, votes, messages?}]}`; `sort` is `recent` or `votes` |
| `POST /v1/public/desk/{slug}/forum {name?, email, kind: question\|suggestion, subject, body, stamp, nonce}` | `counter.sdk`: a Forecourt topic → as for tickets |
| `POST /v1/public/desk/{slug}/forum/vote {number, up?, stamp, nonce}` | `counter.sdk`: `{number, votes, voted}` |
| `POST /v1/public/desk/{slug}/email` | signed mail in (Syrup, Butter): `X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256 of the body with the desk's email_secret>`, body `{from, name?, subject, body, token?}` |
| `GET /desk/{slug}` | the desk's page; `?embed=1` for the widget's frame |
| `GET /desk/{slug}/widget.js` | `counter.widget`: the widget |
| `GET /desk/{slug}/sdk.js` | `counter.sdk`: a small JavaScript client |

A **ticket token** goes in `X-Counter-Token` (or `token` in the query or
body, as before); a **customer token** in `X-Counter-Customer`. A customer
token is a stored id and an HMAC over the id, the desk and the address
(40 lowercase letters and digits); it expires after 30 days. A wrong or
expired ticket token answers 404; a wrong customer token 401. Every
write needs a stamp: `GET …/stamp` gives `"<ms>.<hmac>"` and `bits`;
find a `nonce` (a decimal string) such that SHA-256 of
`"<stamp>:<nonce>"` starts with `bits` zero bits; a stamp is good for 10
minutes, once. A vote counts once per customer token, or without one
once per network address; voters are kept only as a keyed hash.

The public routes under `/v1/public/desk/{slug}` answer CORS requests
from the desk's `widget_origins` only (`Access-Control-Allow-Origin`
that origin, methods `GET, POST`, headers `content-type, x-counter-token,
x-counter-customer`, never credentials); a preflight from another origin
is refused with 403.

**The widget** (`counter.widget`). `GET /desk/{slug}/widget.js` answers
404 unless the desk has `widget_origins`, and 403 when the request's
`Origin` is not one of them. It is `text/javascript`, `nosniff`,
`Cross-Origin-Resource-Policy: cross-origin`, cached five minutes. On a
listed origin it adds a button (`data-label`, `data-position=left|right`,
`data-button=none` on the script tag) and opens
`/desk/{slug}?embed=1#o=<the site's origin>` in a sandboxed frame. The
frame's page carries `Content-Security-Policy: … frame-ancestors <the
desk's widget origins>` (`'none'` outside embed mode, or without origins)
and a per-response script nonce. The two talk only by `postMessage`, with
`{type: "blastfurnace-counter", …}`: the site posts `{cmd: "open", tab:
ask|forum|mine, q?, prefill?: {name, email, subject, body, kind}}` to the
desk's origin; the frame posts `{event: "ready" | "resize" (height) |
"ticket" (number) | "close"}` to the one listed origin that framed it.
Each side checks the message's source window and origin. A ticket's
token never leaves the frame. `window.BlastfurnaceCounterWidget.open(...)`
and `.close()` are there for the site's own buttons, and a
`blastfurnace-counter:ticket` event fires on `window` when a ticket is
opened.

**Mail** (`counter.mail`). With project mail set up (a mail domain and
the email channel), a desk's address is `<slug>+desk@<mail domain>`
(`mail_address` in `counter_setup`, `email` in the public desk). Mail
reaches it through `POST /v1/mail/inbound` like other project mail. Mail
to that address, and mail to the space's own project address from
anyone who isn't a member (or a stakeholder, or answering a reply address
of a post), opens a ticket (`{"accepted": true, "action": "ticket",
"ticket": 1042, "post", "space", "attachments", "skipped"}`), its
attachments on the ticket's post. A message is a customer's reply on an
existing ticket (`"action": "ticket_reply"`) when it is sent to the
reply address the desk gave that customer for that ticket
(`<slug>+desk+r_<token>@<mail domain>`; from another address it is refused
with `bad_reply_address`), or answers (`In-Reply-To`, `References`) mail
of that ticket from the ticket's own address, or has `[#<number>]` in the
subject and comes, verified by SPF or DKIM, from the ticket's address.
Only the new part of a reply is kept. A reply to a closed ticket opens a
new one. New mail failing DMARC is refused (`dmarc`). Nobody outside is
added to the ticket's thread, so comments never go out by mail. A staff
reply goes out through the email channel's relay to the customer, from
`<person> at <desk>`, subject `Re: [#1042] <subject>`, threaded under the
customer's first mail, with the reply address above and the ticket's
link. When the desk has a `notify_url`, that address gets the events
instead (`reply`, `ticket_solved`, `ticket_waiting`, and
`customer_link {to, link}`) and sends the mail. `notify_url` is an
`https://` address on the internet; the server refuses addresses on
private networks when it is saved and again when it sends (as for app
webhooks and workflow `call_url` steps; docs/SECURITY.md, "Outbound
requests").

## Intake forms (`forms`)

| Route | |
|---|---|
| `GET /v1/forms?space` | `{forms: [{id, space, space_name, slug, url, form, responses, last_response_at, updated_at, can_edit}]}`; with a space also `posts: [{id, title}]` (its open posts), `counter`, `furnace_in_space`, `can_edit` |
| `POST /v1/forms {space, form}` | space admins; @furnace must be in the space; `{id, slug, url, form}` |
| `PUT /v1/forms/{id} {title?, description?, fields?, target?, public?, open?, pow_bits?, confirmation?}` | space admins; the keys given replace the form's |
| `DELETE /v1/forms/{id}` | space admins; what the form made stays |
| `GET /v1/forms/{id}/submissions?limit` | space admins; `{form, responses: [{id, at, by, via: member\|public, answers, post, task, ticket}]}` |
| `POST /v1/forms/{id}/submit {answers}` | anyone signed in to the server; `{submission, confirmation, post, task?, ticket?, follow?}` |
| `POST /v1/forms/grant {space} or {form}` | `{url, path, expires_in}`: the builder for a space (space admins), or a form to fill in |
| `GET /v1/public/form/{slug}` | `{title, description, fields, open, public, pow_bits, signed_in}` (and `id` with a form grant); internal forms only with a grant |
| `GET /v1/public/form/{slug}/stamp` | `{stamp, bits}`, as the Counter's |
| `POST /v1/public/form/{slug} {answers, stamp, nonce, website}` | public forms; `{submission, confirmation, ticket?, follow?}` |

A form is `{title, description, fields: [{id, label, kind, required,
options, help}], target: {kind: task|post|ticket, post?, owner?, title?,
ticket_kind?}, public, open, pow_bits, confirmation}`. Field kinds:
`short_text`, `long_text`, `choice`, `multi_choice`, `email`, `date`
(`YYYY-MM-DD`), `number`, `checkbox`, `file_link` (an http(s) link). Answers
are `{field id: value}`: a string, a number, `true`/`false` for a checkbox,
an array of options for multi_choice. `target.title` takes
`{{form.title}}` and `{{answers.<id>}}`; it defaults to the form's title
and its first short text answer.

Each response is written by @furnace with a card of kind
`form_submission`: title the form's title, one field per form field (label,
answer; `—` when unanswered; checkboxes `Yes`/`No`, choices joined with
`, `), and a button `{id: responses, action: form_submissions, params:
{form}}`:

- `task`: a comment on `target.post` carrying the card and the answers,
  and a task on it (title from `target.title`, owner `target.owner`, label
  `form`) attached to that comment;
- `post`: a new Request post carrying the card;
- `ticket`: a ticket in the space's Counter (`target.ticket_kind`), from
  the form's first email answer, its post given the card.

The pages: `GET /forms/builder#space=<id>&k=<grant>` and `GET
/form/{slug}` (public), or `/form/{slug}#k=<grant>` for an internal form.
A page sends its grant in `X-Blastfurnace-Grant`; the grant reaches only
the routes above, for its space or form.

## Workflow triggers and simulating (`workflows.bellows`, `workflows.forms`, `workflows.simulate`)

Besides `post`, `comment`, `reaction`, `task_done`, `list_item`,
`schedule`, `webhook` and `manual`, a workflow's trigger can be:

| `trigger.on` | Event fields |
|---|---|
| `bellows_nudge` | `person`, `nudge: {id, why, level, delivered: thread\|digest}`, `task?: {id}`, `post?` |
| `reminder_due` | the same, with `reminder: {id}` |
| `bellows_level` | `author` (who set it), `level: {from, to, rising}`, `target: {kind: space\|post, id}`, `post?` |
| `form_submitted` | `author` (`{name: "public", public: true}` for the public), `form: {id, title, slug}`, `submission: {id, answers: {id: text}, via}`, `post`, `task?: {id}`, `ticket?: {number}` |

Every event also has `space: {id, name}` and `at`; `post` is `{id, title,
body, type, state, author_id, link}`. `trigger.form` limits
`form_submitted` to one form.

`POST /v1/workflows/simulate {id?, space?, workflow?, event?, post?}` (space
admins) runs a saved workflow (`id`) or a draft (`space` and `workflow`;
with `id`, the draft stands in for the saved one) against `event`, or
against the space's most recent event that fits the trigger, without
acting. A `post` (or a post id at `event.post`) fills in `post`. Answer:

```json
{"id": "wf_…", "name": "Thank feedback", "space": "s_…", "trigger": "form_submitted",
 "source": "recent", "event": {"form": {"title": "Feedback"}, "submission": {"answers": {"name": "Mika"}}, "…": "…"},
 "matched": true, "would_act": true, "notes": ["tried the most recent form_submitted event"],
 "conditions": [{"field": "submission.answers.name", "op": "not_empty", "value": "", "have": "Mika", "matched": true}],
 "steps": [{"step": 1, "do": "comment", "resolved": {"body": "Thanks Mika"}, "would_run": true, "would": "comment on p_…"}]}
```

`source` is `given`, `post`, `recent` or `none` (no fitting event; an
empty one was tried). A step that would fail has `would_run: false` and
`error`; the steps after it, and every step when the conditions don't
match, have `would_run: false` and a `note`. Resolved text has passed the
prompt firewall, as it would when sent.

## Running the server from an app (`admin.*`)

For server admins, shaped so an app can draw them without knowing each
item.

| Route | Feature | |
|---|---|---|
| `GET /v1/admin/health` | `admin.health` | `{status, checks: [{id, label, value, status: ok\|warning\|error\|off, detail?}]}` |
| `GET /v1/admin/settings` | `admin.settings` | `{settings: [{key, label, group, kind: bool\|text\|number\|choice\|secret, value, options?, help?, restart, flag?, min?, max?, step?}]}` (min/max/step on numbers) |
| `PUT /v1/admin/settings {values}` | `admin.settings` | `{restart_needed}` |
| `GET /v1/admin/logs?level&since&limit` | `admin.logs` | `[{at, level, target, message}]`, newest last |
| `GET /v1/admin/logs/segments[?path=]` | `admin.logs` | encrypted (PLE1) segments, or one opened (audited) |
| `GET`/`POST /v1/admin/keys`, `DELETE /v1/admin/keys/{id}` | `admin.keys` | admin keys |
| `GET /v1/admin/audit`, `GET`/`PUT /v1/admin/anchor` | | as before; the anchor command is only set on the server's machine |
| `GET`/`PUT /v1/admin/firewall`, `GET /v1/admin/ai/providers` | | the prompt firewall and the AI provider list, reachable with an admin key |

Settings marked `restart` are saved in the encrypted database and used at
the next start; a flag given on the command line still wins, and such a
setting comes with `"flag": true`. The Limits group (largest upload, sign-in
attempts per address per 5 minutes, AI answers per person per hour) and
the default digest hour are settings too; all but the upload limit apply
at once. The server's startup lines are in the admin log. An admin key
(`bfadm_…`, made with `create_admin_key` or `blastfurnace-server
admin-key --name …`) acts as the admin who made it, reaches `/v1/admin/`
only, can't make other keys, and stops when revoked or when that person
stops being an admin.

Client actions: `admin_health`, `admin_settings`, `set_admin_settings`,
`admin_logs`, `admin_log_segments`, `admin_log_read`, `admin_audit`,
`admin_anchor`, `set_admin_anchor`, `admin_keys`, `create_admin_key`,
`revoke_admin_key`.

## The server's AI (`ai.providers`, `ai.complete`)

`GET /v1/ai/providers` (any account) lists what `PUT /v1/admin/ai` takes,
grouped as apps show it: `subscriptions` (`vibeproxy`, `claude-code`,
`codex`; no key), `local` (`custom`, an OpenAI-compatible endpoint) and
`api_keys` (30 providers in FrontierStack's order: `{id, name, base}`).

`POST /v1/ai/complete {prompt, system?, space?}` answers with the
server's AI for a member of a space (not agents), at most 60 times an hour
each: `{text, provider, vendor, model}`. The prompt and the answer pass
the secret firewall; the call goes on Spend (the space's, when given) and
in the encrypted log.

## Connectors: the server as an MCP server (`mcp.remote`)

`<server>/mcp` is a Model Context Protocol server over Streamable HTTP
(JSON answers) for Claude, ChatGPT and other connectors, with the same
tools as `blastfurnace mcp`. `<server>/mcp?space=<id>` signs in for one
workspace. Without a token it answers 401 with
`WWW-Authenticate: Bearer resource_metadata=".../.well-known/oauth-protected-resource"`.

| Route | |
|---|---|
| `GET /.well-known/oauth-protected-resource` | `{resource, authorization_servers}` |
| `GET /.well-known/oauth-authorization-server` | RFC 8414 metadata |
| `POST /oauth/register` | RFC 7591; public clients (`none`) |
| `GET`/`POST /oauth/authorize` | sign-in page; PKCE S256 required |
| `POST /oauth/token` | `authorization_code`, `refresh_token` |
| `POST /mcp` | JSON-RPC, bearer access token |
| `GET /v1/connectors`, `DELETE /v1/connectors/{id}` | yours; removing signs its device out |

A connector is a device of the person's account named after the client
("Claude (Studio)"). Client actions: `connector_url {space?}`,
`connectors`, `disconnect_connector {connector}`. `blastfurnace mcp
space=<id>` keeps a stdio session to one workspace the same way.

## Communities and bot apps (`community`, `community.directory`, `community.templates`, `apps`, `apps.commands`, `apps.queue`)

Public community spaces that people join by link, and bot apps whose
owners define their own slash commands. [docs/COMMUNITIES.md](COMMUNITIES.md)
is the guide for product makers. The app webhook and interaction token
rules are normative in the spec ([§9.5](spec/blastfurnace-protocol-1.0.md#95-app-webhooks-and-interaction-tokens)),
and the `app_action` card action is in [§5.13](spec/blastfurnace-protocol-1.0.md#513-cards).
There are no new ops and no engine migration. Joining, moderation and
installs become ordinary `member_set`, `member_remove` and `delete`
events. The guest rules are host checks, so older replicas still verify
everything.

### Self-serve

`GET/PUT /v1/admin/self-serve` (server admins; client action
`self_serve_policy`) holds:

- `communities` and `apps`: each `open`, `approval` or `off`. The default
  is `open` when registration is open, else `approval`.
- `communities_per_account` (default 3) and `apps_per_account` (default 5).
- `max_concurrency` (default 8), the most work any app may take on at
  once.

Under `approval`, a new community or app waits for
`POST /v1/community/{space}/approve` or `POST /v1/apps/{id}/approve`.
Accounts made by a join link can't make spaces (other than direct
messages) or register apps.

### Communities

| Route | Body | Who | Answer |
| --- | --- | --- | --- |
| `POST /v1/community/{space}/enable` | settings | space admins (the client first adds @furnace as an admin) | the community, with `notify_secret` once |
| `GET`/`PUT /v1/community/{space}` | settings | members / space admins | `{space, name, topic, state, listed, description, rules, verification, category, tags, language, members, key, server, role, counter?, pow_bits?, forked_from?, moved_to?}`; moderators also get `settings`, `owner`, `open_posts` |
| `POST`/`GET /v1/community/{space}/links` | `{role: guest\|member, expires?, max_uses?}` | space admins (`invite.create`) | `{code, url, space, role, expires_at, max_uses, uses}` |
| `DELETE /v1/community/links/{code}` | | space admins | |
| `POST /v1/community/join` | `{code, email?, stamp?, nonce?}` | any account | `{space, state: member\|waiting_approval\|verify_email, role}` |
| `POST /v1/community/{space}/verify` | `{code}` | the joiner | as join |
| `GET /v1/community/{space}/waiting`, `POST /v1/community/waiting/{id}` `{accept}` | | moderators | |
| `POST /v1/community/{space}/moderate` | `{handle, do: mute\|timeout\|ban\|unmute\|unban, minutes?, reason?}` | moderators (`members.moderate`) | signs a `moderate` event through @furnace (a mute is a 366-day timeout; a ban lasts until lifted, so takes no `minutes`) |
| `GET /v1/community/{space}/moderation` | | moderators | `{moderation: [{account, kind: mute\|ban, until, reason, by, at}], slow_mode}`, from the space's `moderate` events |
| `POST /v1/community/reports` | `{target, reason?}` | members | `{report}` |
| `GET /v1/community/{space}/reports?state=`, `POST /v1/community/reports/{id}` `{do: dismiss\|delete\|mute\|timeout\|ban}` | | moderators | |
| `POST /v1/community/posts/{post}/open` | `{open}` | moderators | posts guests may comment on under `open_posts` |
| `POST /v1/community/{space}/export` | | space admins | `{bundle, digest, sig}` |
| `POST /v1/community/import` | the export | any account (self-serve policy) | `{space, posts, comments, forked_from, apps}` |
| `POST /v1/community/{space}/moved` | `{to: {server, space?, url?, note?} \| null}` | owners | |
| `GET /v1/community/{space}/forks` | | members | `{space, forked_from, moved_to, links}` (Federation, Fork links) |
| `POST /v1/community/{space}/forks` | `{mirror?, domain?}` | owners of a fork | the new fork link |
| `POST /v1/community/forks/{link}` | `{do: accept\|decline\|stop, mirror?, moved?}` | owners | the link |
| `GET /v1/public/join/{code}`, `GET /v1/public/join/{code}/stamp`, `GET /join/{code}` | | anyone | the link's community, a proof-of-work challenge, the HTML join page |

These are the settings:

- `listed`, `description`, `category` (one of `art`, `business`,
  `education`, `entertainment`, `gaming`, `music`, `open-source`,
  `other`, `science`, `software`, `sports`, `support`), `tags` (up to 5),
  `language`
- `hub_listed`: a `listed` community is also published to the hub's
  directory, when the server uses one (Hub, Listings)
- `verification`: `none`, `email` or `approved`
- `slow_mode_secs` (at most 21600)
- `guest_write`: `all`, `open_posts` or `none`
- `guest_uploads`, `guest_commands`
- `rules`
- `notify_url`
- `pow_bits` (0 to 24)

A join link's code also works as a registration invite
(`/v1/register {invite: code}`). That account is a lightweight one.

Email verification POSTs
`{type: "verify_email", community, space, email, code, request}` to
`notify_url`. It is signed like a space hook with the community's
`notify_secret`.

**What hosts refuse.** These checks run on every event a host takes:

- While a person is muted, timed out or banned in a community, their
  writes in its space are refused.
- Writes faster than `slow_mode_secs` are refused for everyone below
  reviewer, except agents.
- Guests are refused:
  - comments where `guest_write` doesn't allow them;
  - attachments without `guest_uploads`;
  - more than 20 writes a minute.
- Link-made accounts may create only direct-message spaces.

A ban also removes the person (@furnace signs the `member_remove`), and
links won't let them back.

**Permissions** are checked by name, so custom roles can map onto them
later:

- `community.manage` and `invite.create`: space admins
- `members.moderate`: reviewers and up, and server admins
- `apps.manage`: space admins
- `apps.use`: members, and guests when `guest_commands` allows

**Bundles.** A bundle is
`{format: "blastfurnace.community-bundle", version: 1, exported_at, server, key, community, entries, members, devices, apps}`:

- `entries`: the space's signed events, as sent
- `members`: public profiles and roles
- `devices`: public device keys
- `apps`: installed apps' `{manifest, digest, scopes, quota}`

`digest` is the SHA-256 of the bundle's canonical JSON. `sig` is
@furnace's signature over that canonical JSON, with context
`blastfurnace-community-bundle-v1`. An importer MUST check `sig` and every entry's signature against
the bundled device keys. Bundles carry no tokens, secrets or passwords.

### Directories and templates

Anyone may read these, with no sign-in:

- `GET /v1/public/communities?q=&category=&tag=&language=&sort=members|new|name&limit=`
  answers `{communities, categories}`: the server's listed, live
  communities. Each has a `join_url` when an unlimited, unexpiring link
  exists.
- `GET /v1/public/apps?q=&category=&sort=installs|new|name` answers
  `{apps}`: listed apps, each with its `manifest`, `digest`, `commands`,
  `scopes` and `installs`. An app owner lists an app with
  `PUT /v1/apps/{id}/listed {listed, hub?}` (`hub: true` also publishes
  it to the hub's directory).
- `GET /v1/public/directory?kind=communities|apps&…` adds other servers'
  entries to this server's:
  - Which servers: federation peers (unless
    `/v1/admin/directory {federated: false}`), plus `peers` the admin
    lists.
  - Each server is asked with the same filters, with a 4 s timeout and a
    1 MB cap, and answers are cached for 5 minutes.
  - Each remote entry is cut down to plain fields, marked
    `remote: true`, and names its `server`.
  - A `join_url` is kept only when it is on that server.
  - With the hub's `directory` service on, the hub's listings too
    (Hub, Listings below), marked `how: "hub"`; local entries are
    `how: "here"`, peers' `how: "peer"`. `hub=false` skips the hub.
  - Answers `{communities|apps, servers: [{server, count}], categories}`.
- `GET /v1/public/community-templates` answers `{templates}`.
  `POST /v1/community/templates/check {template}` checks one, and
  `GET /v1/community/{space}/template` (space admins) makes one from a
  community.
  - A template is
    `{id, name, description, settings, posts: [{title, body, open}], apps: [{handle, digest, scopes, manifest}]}`.
  - A template never carries `notify_url`.
  - The client action `community_from_template` builds a community from
    one. It installs apps whose handle and digest match on this server.

### Apps

| Route | Body | Who | Answer |
| --- | --- | --- | --- |
| `POST /v1/apps` | `{manifest, team?}` | a person (self-serve policy) | `{app, token: "bfapp_…", secret}`, the token and secret once |
| `GET /v1/apps?all=`, `GET`/`PUT`/`DELETE /v1/apps/{id}` | `{manifest}` | owner (or team space admins) | |
| `POST /v1/apps/{id}/rotate` | | owner | `{token, secret}` |
| `POST /v1/apps/manifest/check` | `{manifest}` | anyone | `{ok, digest, handle, commands, manifest}` |
| `POST /v1/apps/{id}/installs` | `{space, scopes?, quota?}` | space admins (`apps.manage`), after the bot is a member | `{app, space, scopes, quota}` |
| `DELETE /v1/apps/{id}/installs/{space}` | | space admins or owner | the bot leaves |
| `GET /v1/spaces/{space}/apps` | | members | |
| `GET /v1/spaces/{space}/commands` | | members | `{builtins, commands: [{name, invoke, qualified, ambiguous, description, options, scope, cooldown_secs, cost, app}]}` |
| `POST /v1/apps/invoke` | `{space \| post, parent?, text}` or `{…, command, options, app?}` | `apps.use` | `{invocation, state, position?, placeholder: {post, comment}, …}` |
| `POST /v1/apps/press` | `{target, button}` | members | as invoke (`kind: component`) |
| `GET /v1/apps/invocations?space=`, `POST /v1/apps/invocations/{id}/cancel` | | the invoker (or moderators) | |
| `GET /v1/credits?app=`, `POST /v1/credits/grant` `{app, handle, amount, note?}` | | you / owner or server admins | |

The manifest is in [docs/COMMUNITIES.md](COMMUNITIES.md#the-manifest).
Unknown members are ignored, so newer manifests still load.

`digest` is the SHA-256 hex of the manifest's canonical JSON
([§3](spec/blastfurnace-protocol-1.0.md)), the same on every server.

`text` is parsed like the composer:

- `/name` or `/app:name`;
- then words up to the first `option:` are the first required string
  option;
- then `option:value` pairs, with `"quoted values"`.

The answers to a refused invocation:

| Status | Why |
| --- | --- |
| 400 | an option is wrong, or the command is ambiguous |
| 402 | not enough credits |
| 403 | the app isn't installed, or guests can't run commands |
| 429 | a cooldown, a quota, or 20 invocations a minute |

**The app's side** takes the app token (`bfapp_…`, or an interaction
token `bfin_…` where noted). App tokens reach only `/v1/app/…`,
`/v1/interactions/…` and the upload routes. Interaction tokens reach
only `/v1/interactions/{id}…`.

| Route | Answer |
| --- | --- |
| `GET /v1/app` | the app |
| `PUT /v1/app/manifest` | a new manifest |
| `GET /v1/app/interactions?wait=0..55` | `{interactions: [payload \| {type: "cancel", id}]}` |
| `GET /v1/interactions/{id}` (either token) | the payload, without the token |
| `POST /v1/interactions/{id}/reply` (either token) | `{text?, final?, files?, card?: {title, fields}, buttons?: [{id?, label, custom_id, confirm?}], ephemeral?}` → `{interaction, message, final}` |
| `POST /v1/interactions/{id}/followup` (either token) | the same, always a new reply |
| `GET /v1/app/posts/{post}` | scope `read` |
| `POST /v1/app/spaces/{space}/posts` `{title, body?, card?, buttons?, files?}` | scope `post` |

How replies behave:

- Non-final replies replace the placeholder's text. They are coalesced
  250 ms apart, with at most 300 edits.
- A final reply with a card, buttons or files edits a placeholder post's
  card. On a comment placeholder it adds a reply under it, because a
  comment's card is fixed once signed.
- Cards are `app_reply` (answers) or `app_card` (posts). The first field
  is `Source: <app name>`, set by the server. At most 5 buttons, each
  `{action: "app_action", params: {app, custom_id, confirm?}}`.
- Ephemeral replies go to a DM space between the bot and the person.
  There is no hidden event in a shared space, because every member
  replicates and verifies the whole log.

**Payload.** An invocation reaches the app as:

```json
{"type": "command|component", "id", "token", "app": {"id", "handle"},
 "user": {"id", "handle", "name", "role"},
 "space": {"id", "name"}, "post", "parent",
 "placeholder": {"post", "comment"},
 "command": {"name", "options"}  | "component": {"custom_id", "message", "button"},
 "expires_at", "created_at", "server", "reply_url", "followup_url"}
```

**The queue.** The server keeps at most `concurrency` invocations
running for each app (and no more than the server's `max_concurrency`).
The rest wait:

- each person's requests are first come, first served;
- across people, round robin: whoever was served longest ago goes next.

Queued placeholders show "Queued: Nth in line." for the first 10, and
running ones show "Working on it…". An invocation that isn't answered
in 15 minutes expires. A webhook delivery that fails twice fails the
invocation. A cancelled, failed or expired invocation refunds its cost.

**Billing.** A command's `cost` is held from the person's credits with
the app (the `srv_app_credits` ledger), behind a `Billing` interface
that a payment provider can replace. The manifest's `billing` member is
reserved for that.

**Audit.** These go to the audit log:

- apps: `app_created`, `app_updated`, `app_approved`, `app_installed`,
  `app_uninstalled`, `app_scopes_changed`, `app_quota_changed`,
  `app_keys_rotated`, `app_deleted`, `app_listed`,
  `app_credits_granted`
- communities: `community_*`
- `self_serve_policy`, `directory_settings`

### Not yet

- Files in bundles.
- SSE delivery.
- A join form on the web page (it opens the app instead).

## Integrations (`integrations`, `rest.writes`, `space_hooks`)

For apps that write into Blastfurnace without a device key of their own:
a mail client sending mail to a space, a monitor raising an alarm, a
script. The signed-event API stays canonical; everything here becomes
ordinary signed events, checked like any other. A guide for app makers is
in [INTEGRATIONS.md](INTEGRATIONS.md).

**Integration tokens** (`integrations`). A person makes one for an app,
for some of their spaces and some scopes; it is shown once and stored as
a SHA-256 hash. The server makes the token a device of that person,
named `<name> (integration)`, and signs what it writes, like a
connector's.

| Scope | Allows |
|---|---|
| `post` | `POST /v1/spaces/{id}/posts` |
| `comment` | `POST /v1/posts/{id}/comments` |
| `task` | `POST /v1/posts/{id}/tasks`, `POST /v1/spaces/{id}/tasks` |
| `upload` | the upload routes, `/v1/files/uploads…` |
| `read` | `GET /v1/posts/{id}` (the post and its comments) |

```json
POST /v1/integrations
{"name": "Butter", "spaces": ["s_…"], "scopes": ["post", "comment", "task", "upload"], "expires": 1830000000000}
→ {"token": "bfit_…",
   "integration": {"id": "it_…", "kind": "token", "name": "Butter", "account": "a_…", "handle": "aiko",
                   "device": "d_…", "spaces": ["s_…"], "scopes": ["comment", "post", "task", "upload"],
                   "created_at": 1797…, "expires_at": 1830000000000, "expired": false,
                   "last_used": null, "revoked": false, "revoked_at": null}}
```

- Every space named must be one the person is in (not as a guest). A
  space admin may keep tokens to admins: `PUT /v1/spaces/{id}/integrations
  {who: "admins"}` (default `members`); `GET` lists the tokens and hooks
  naming the space with the setting. The setting applies when a token is
  made; a space admin may revoke any token naming their space.
- `GET /v1/integrations`: yours, and those naming spaces you're an admin
  of (`mine` marks yours). `DELETE /v1/integrations/{id}` revokes (the
  record stays, `revoked: true`) and signs its device out at once.
  `GET /v1/admin/integrations` and `DELETE /v1/admin/integrations/{id}`
  do the same for every token and hook (server admins and admin keys).
- Tokens and hooks are made only by a person's own session: never with an
  admin key, a connector's or integration's device, or over `/mcp`.
- An integration token reaches `/v1/integration`, `/v1/files/uploads…`,
  the REST writes and `GET /v1/posts/{id}` only; anything else, `/mcp`
  included, is `403`. Each token, connector or hook may write 60 times a
  minute (`429` with `Retry-After`).
- Creating, revoking and policy changes are in the audit log
  (`integration_token_created`, `integration_token_revoked`,
  `space_hook_created`, `space_hook_deleted`, `integration_policy`).

**REST writes** (`rest.writes`). For an integration token or a
connector's access token (a person's own session is refused with `401`:
apps sign events). Each is the client action of the same name run by the
token's device, so membership, roles, the prompt firewall, card rules and
attachment checks all apply. Errors are `{"error": "forbidden: …"}` with
the usual statuses (`400` invalid, `401` no or dead token, `403` wrong
space or scope, `404` no such post, `429` slow down).

```json
POST /v1/spaces/s_…/posts   Authorization: Bearer bfit_…
{"title": "Invoice from Kim", "body": "…\n\n[Open in Butter](butter://message/12?mid=%3Cabc%40x%3E)",
 "type": "request", "files": ["f_…"],
 "card": {"kind": "mail", "title": "Invoice 41", "fields": [{"label": "From", "value": "Kim"}, {"label": "Open", "value": "butter://message/12"}]}}
→ {"post": "p_…", "event": "e_…", "pending": false, "link": "blastfurnace://post/p_…", "via": "Butter",
   "files": [{"file": {"id": "f_…", "name": "invoice.pdf", "…": "…"}, "event": "e_…"}]}

POST /v1/posts/p_…/comments  {"body": "Kim wrote again", "parent": "c_…", "files": ["f_…"]}
→ {"comment": "c_…", "post": "p_…", "event": "e_…", "link": "blastfurnace://post/p_…", "via": "Butter"}

POST /v1/posts/p_…/tasks     {"title": "Pay Kim", "owner": "aiko", "due": 1797800000000, "priority": 2}
→ {"task": "t_…", "post": "p_…", "event": "e_…", "link": "blastfurnace://post/p_…", "via": "Butter"}

POST /v1/spaces/s_…/tasks    {"title": "Renew the domain", "body": "From Butter", "due": 1797800000000}
→ {"task": "t_…", "post": "p_…", "event": "e_…", "link": "blastfurnace://post/p_…", "via": "Butter"}

GET /v1/integration
→ {"id": "it_…", "kind": "integration", "integration": "Butter", "account": "a_…", "handle": "aiko", "name": "Aiko",
   "spaces": [{"id": "s_…", "name": "Studio", "role": "owner", "member": true}],
   "scopes": ["comment", "post", "task", "upload"], "expires_at": null}
```

Task fields are those of the `task` action (`title`, `owner` as a handle
or id, `due`/`start` in ms, `status`, `priority` 0 to 3, `labels`,
`milestone`, `depends_on`, `comment`). `files` are `f_` ids of files the
token's account uploaded and hasn't attached anywhere yet; anything else
is refused, so a token can't move a file between spaces. With a
connector's token, the connector's own workspace limit applies.

**Tasks without a post.** A task always hangs off a post: the post is
where its discussion, files and history live, and every replica, Gantt
chart and goal link expects one. `POST /v1/spaces/{id}/tasks` (and the
`task` action with `space` and no `post`) makes a `request` post titled
like the task, then the task on it, in one call. No new op, no migration.

**Who wrote it.** `GET /v1/directory` marks the devices the server signs
for with `via: {kind: connector | integration | space_hook, name}`; their
names end in `(integration)` or `(space hook)` too. Apps show "via Butter"
next to the author on what such a device signed.

Apps needn't read the directory for that: the reads carry the mark on
each post and comment, taken from the directory entry of the device that
signed it. Post cards (`feed`, `lanes`, the `card` of `tree`, `/v1/view/feed`
and `/v1/view/post/{post}`), each comment in `tree` and `/v1/view/post`,
the comment previews in a card's `latest` and a thread's `breadcrumb`, and
post and comment hits of `search` and `find` have

```json
"via": {"kind": "connector" | "integration" | "space_hook", "name": "Butter"}
```

next to `author`. It is left out, not `null`, when a person's own device
signed (even on the account that made the token). A comment a branch
copied keeps its original's mark. Replicas keep the marks from the last
directory read (meta key `device_via`; no migration), and read the
directory once more after an upgrade. Device ids are never reused, so a
mark stays once seen: what a token or hook wrote keeps it after the token
is revoked or the hook deleted.

**Space hooks** (`space_hooks`). An incoming webhook per space, made by a
space admin without a workflow:

```json
POST /v1/space-hooks  {"space": "s_…", "name": "Butter rules", "kind": "post"}
→ {"hook": {"id": "sh_…", "kind": "space_hook", "hook_kind": "post", "space": "s_…", "name": "Butter rules",
            "url": "https://bf.example.com/v1/space-hooks/sh_…", "handle": "aiko", "…": "…"},
   "secret": "…"}
```

`kind` is `post`, `comment` (into `thread`) or `card` (a post that is
mostly its card). The sender signs each delivery:

```
POST /v1/space-hooks/sh_…
X-Blastfurnace-Timestamp: 1797529909
X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256(secret, "1797529909" + "." + body)>

{"title": "Contract from Kim", "body": "Please sign by Friday.",
 "fields": [{"label": "From", "value": "Kim <kim@example.com>"}],
 "links": [{"label": "Open in Butter", "url": "butter://message/7?mid=abc"}],
 "due": 1797800000000, "owner": "aiko"}
→ {"post": "p_…", "task": "t_…", "event": "e_…", "link": "blastfurnace://post/p_…"}
```

A timestamp more than 5 minutes off is refused (`401`), as is a bad
signature; the same signature twice within the window is `409`. Unknown
members, `card` and `actions` are refused: hooks never carry buttons.
Links must be `http(s)` or a scheme in `link_schemes`. The post carries a
`space_hook` card whose first field is `Source: <hook name>`; agents get
its text fenced as untrusted, like Slack's. The hook posts as the space
admin who made it, through a device named `<name> (space hook)`, and stops
when they stop being an admin of the space. It doesn't post as @furnace:
the bot signs only what the server itself makes (forge events, workflows),
and a hook is a person's decision to let a system speak in their space.

Client actions: `integration_tokens {all?}`, `integration_token_create
{name, spaces, scopes, expires?}`, `integration_token_revoke {id}`,
`integration_policy {space, who?}`, `space_hooks {space}`,
`space_hook_create {space, name, kind}`, `space_hook_delete {id}`.
`integration_token_create` and `space_hook_create` are person-only: never
offered over MCP.

### Opening Blastfurnace from another app (a client convention)

Not part of the server. Apps that handle `blastfurnace:` URLs agree on:

| URL | Opens |
|---|---|
| `blastfurnace://post/<p_…>` | the post (what the writes answer as `link`) |
| `blastfurnace://compose?space=<s_…>&title=…&body=…&type=…&server=…` | a new post, filled in, for the person to finish and send |

Values are percent-encoded UTF-8; `server` names the server when the app
knows several. A compose link only ever makes a draft: nothing is posted
until the person sends it. The app shows which space it is for, ignores
unknown parameters, strips control and text-direction characters from the
title, and cuts the title at 300 characters and the body at 256 KiB
(saying so).

### Local tooling: a Mac app's UI map (`uimap/1`, a client convention)

Not part of the server, and no feature flag: it works only in the CLI and
the local `blastfurnace mcp` on the person's own Mac. A Mac app (Smithy,
`jp.co.enfour.smithy`, by default; Butter and others by bundle id) ships
`Contents/Resources/UIMap.json` and, while it runs, writes `ui-state.json`,
so an agent can act on the app by a control's id instead of walking the
accessibility tree. The app's own project owns the full format; the client
core reads only the fields below and ignores the rest.

```json
{"format": "uimap/1", "app": "jp.co.enfour.smithy", "version": "1.4",
 "screens": [{"id": "feed", "title": "Feed", "parent": null, "elements": [
   {"id": "feed.new_post", "role": "button", "label": "New Post",
    "label_ja": "新規投稿", "shortcut": "cmd+N", "platforms": ["macos"],
    "action": {"kind": "url", "name": "blastfurnace://compose"}},
   {"id": "smithy.card", "id_pattern": "smithy.card.{post}", "role": "row",
    "label": "Post card", "platforms": ["macos", "ios"],
    "action": {"kind": "mcp", "name": "mark_read", "params": {"post": "{post}"}}}]},
  {"id": "card-menu", "title": "Card", "parent": "feed",
   "presentation": "context-menu", "elements": []}]}
```

`format` must be `uimap/1` and `screens` an array; a screen's and an
element's `id` are the names agents use. An element with `id_pattern` is a
row template: `ui_do` accepts a concrete id that matches it, each
`{name}` standing for one run of letters, digits, `_` or `-`
(`smithy.card.p_42`), and fills those values into the action's `params`.
`action.kind` is the app's business, except `mcp`: `name` is a client
core action (with optional `params`), which `ui_do` reports so an agent
can call it directly next time. Maps that list `controls` instead of
`elements`, and `args` instead of `params`, are read too. The state file is

```json
{"format": "uimap/1", "app": "jp.co.enfour.smithy", "screen": "feed",
 "window": "main", "focus": "feed.new_post",
 "selection": {"space": "s_1", "post": "p_42"},
 "visible": ["feed.new_post", "smithy.card.p_42"],
 "enabled": {"feed.new_post": true}, "values": {},
 "updated_at": "2026-12-18T09:00:00Z"}
```

(`uistate/1`, an early name for the state format, is read too.)

| Action (CLI) | Does |
|---|---|
| `ui_map {app?}` (`blastfurnace ui map`) | `{app, path, map}` |
| `ui_state {app?}` (`blastfurnace ui state`) | `{app, path, state}` |
| `ui_do {id, app?}` (`blastfurnace ui do <id>`) | `{via: "url", url, app, screen, id, label?, matched?, action?, args?}` |
| `ui_go {screen, app?}` (`blastfurnace ui go <screen>`) | `{via: "url", url, app, screen}` |

The CLI takes `--app <bundle id>`. The app id must be reverse-DNS
(letters, digits and hyphens between dots). The bundle is the one
Spotlight finds (`mdfind 'kMDItemCFBundleIdentifier == "<id>"'`), else
`/Applications/Smithy.app` for Smithy, else any app in `/Applications` or
`~/Applications` whose Info.plist names the id; its `CFBundleIdentifier`
must match. The state is read from
`~/Library/Containers/<id>/Data/Library/Application Support/<Name>/ui-state.json`,
else `~/Library/Application Support/<Name>/ui-state.json` (`<Name>` is
`Smithy`, or another app's `CFBundleName`). Files over 4 MiB are refused.
`ui_do` and `ui_go` refuse ids and screens the map doesn't have, then run
`open -g -b <id> "blastfurnace://ui/do?id=<id>"` (or `ui/go?screen=`),
values percent-encoded, so the app does the rest (Smithy also answers
`smithy://ui/…`). Elsewhere than macOS
they answer `invalid: … only on macOS`; inside a server (connectors,
`/mcp`) they're `forbidden` and not listed.

## Remote MCP servers (`mcp`)

A space admin adds a remote MCP server (Streamable HTTP) with `POST
/v1/mcp {space, name, url, token?, client_id?, client_secret?}`. If it
answers 401, the server follows MCP's authorization rules: the
protected-resource metadata (from `WWW-Authenticate: resource_metadata=`
or the well-known address), then the authorization server's metadata,
dynamic client registration when offered (public client, no secret), and
an OAuth 2.1 sign-in link with PKCE (S256) and the `resource` parameter.
The browser comes back to `GET /v1/mcp/oauth`. Tokens never leave the
server; they are refreshed there.

`POST /v1/mcp/{id}/rpc` passes JSON-RPC on with the token, carrying
`Mcp-Session-Id` and `MCP-Protocol-Version` both ways and returning JSON
or an event stream as the server sent it. A call goes through when the
server is granted (`PUT /v1/mcp/{id}/grants {account, on}`) to the
Apprentice of the run named by `?run=` (or `X-Blastfurnace-Run`) while
that run is live, to the caller's own account, or when the caller is a
space admin. Every `tools/call` is recorded (tool, account, run, agent,
outcome, duration; not the arguments) and listed by `GET
/v1/mcp/calls?run=` or `?mcp=`. `GET /v1/mcp` lists servers without
secrets; `POST /v1/mcp/{id}/sign_in` makes a fresh link; `DELETE` removes
one.

## Settling pull requests (`forge.merge`, `forge.review`)

`POST /v1/forge/{post}/action` also merges and reviews the pull request
(GitLab merge request, Radicle patch) a post is linked to, with the same
tokens, roles (members, reviewers, admins), audit log and secret
firewall as the other actions:

- `{action: "merge", method?: "merge" | "squash" | "rebase" (default merge),
  delete_branch?: bool}` →
  `{ok, target, action, method, merged: true, sha, branch_deleted, branch_error, as, url}`.
- `{action: "review", event: "approve" | "request_changes" | "comment",
  body?}` → `{ok, target, action, event, as, url}`. A body is required
  except to approve. Through the connection's token it is signed like a
  comment (`**Name** (from Blastfurnace):` and the text; just the name
  when approving without one).

The server first reads the pull request from the forge, and refuses
(`invalid: …`) one that is already merged or closed, and a merge the forge
says can't happen (conflicts, a draft, GitLab's `detailed_merge_status`
other than `mergeable`). Then:

| Forge | Merge | Review |
| --- | --- | --- |
| Gitea, Forgejo | `POST /repos/{o}/{r}/pulls/{n}/merge` `{Do: method, delete_branch_after_merge, head_commit_id}` | `POST /repos/{o}/{r}/pulls/{n}/reviews` `{event: APPROVED \| REQUEST_CHANGES \| COMMENT, body}` |
| GitHub | `PUT /repos/{o}/{r}/pulls/{n}/merge` `{merge_method, sha}`; with `delete_branch`, `DELETE /repos/{o}/{r}/git/refs/heads/{branch}` (not for a fork's branch: `branch_deleted: false` and why) | `POST /repos/{o}/{r}/pulls/{n}/reviews` `{event: APPROVE \| REQUEST_CHANGES \| COMMENT, body}` |
| GitLab | `PUT /projects/{id}/merge_requests/{iid}/merge` `{squash, should_remove_source_branch, sha}`; `rebase` first runs `PUT …/rebase` and waits (up to 20 s) for it | approve: `POST …/approve` (and a note with the body); request changes: `POST …/unapprove` (ignored if there was no approval) and a note starting `**Changes requested.**`, since GitLab's REST API has no such review; comment: a note |
| Radicle | refused: `rad` has no merge command; a delegate merges by pushing to the default branch, and the next sync marks the patch merged | `rad patch review <id> --revision=<latest> --accept \| --reject --message=… --repo <rid>`; comment is `rad patch comment` |

After a merge the post is resolved, its card's State becomes Merged (with
the closed buttons) and a note says who merged it and how, at once; the
forge's webhook then finds the card already Merged and adds nothing.

**Buttons.** An open `pull_request` card's actions are Comment, Approve
(`{do: "review", event: "approve", confirm: true}`), Request changes
(`{do: "review", event: "request_changes", confirm: true}`), Merge
(`{do: "merge", confirm: true}`), Label and Close; an open Radicle patch
card with write-back has Comment, Approve, Request changes and Archive.
`confirm: true` in a button's params means an app must ask before
running it; `card_action` refuses any `forge_action` other than a comment
without `confirmed: true`. Input (method, delete_branch, body) comes from
the press; the button's params win.

**The list.** `GET /v1/forge/pulls?space=&state=open|merged|closed&limit=`
(limit 1 to 200, default 50; client action `pull_requests`) answers the
pull requests and Radicle patches in the caller's spaces, most recently
active first:

```json
[{
  "post": "p_…", "space": "s_…", "space_name": "Butter", "forge": "gitea",
  "repo": "enfour/butter", "number": 12, "title": "Faster search",
  "author": "ken", "state": "open", "checks": "passed", "mergeable": true,
  "review": "changes_requested", "updated_at": 1797000000000,
  "url": "https://git.example/enfour/butter/pulls/12"
}]
```

`state` is from the card (a draft is open, an archived patch closed).
`number` is the 7-character patch id on Radicle. `checks` (`pending`,
`passed`, `failed`), `mergeable` and `review` (`approved`,
`changes_requested`) are kept from webhooks as they arrive (commit
statuses, check runs and suites, GitLab pipelines; `mergeable` and GitLab's
`detailed_merge_status`; reviews and GitLab approvals) and from reviews
made here; each is `null` until known, and checks go back to `null` when
new commits arrive.

## Stacks, the merge queue, swarms and releases (`forge.stacks`, `forge.queue`, `forge.swarms`, `forge.releases`)

Built on pull request posts. All four are server features: an app shows
the cards and calls the actions; nothing here is a new event or
operation. New `forge_action` values (`POST /v1/forge/{post}/action`,
same roles, tokens, audit log and secret firewall as merging) are
`merge_stack`, `queue_add`, `queue_remove`, `swarm_approve`, `swarm_close`
and `swarm_queue`; no new card action was needed. `merge_stack` and the
`swarm_` ones change several pull requests at once, so the server itself
refuses them without `confirmed: true` in the request (`confirm: …`, 400),
as well as the card's button carrying `confirm: true`; `card_action`
passes the person's `confirmed: true` on. `release_create` asks the same
way.

### Stacked changes (`forge.stacks`)

Among a connection's **open** changes, one is stacked on another when

- its base branch is the other's head branch (GitHub, Gitea, Forgejo,
  GitLab: how stacking tools that push a branch per change, and jj
  stacks pushed with a bookmark per change, usually look). The
  branches come from the card's Branch field, which the server now keeps
  current when a pull request's base changes (GitHub and Gitea `edited`
  with `changes.base`, GitLab updates with `changes.target_branch`; a note
  says "Its base is now `main`");
- its jj change's parent is the other's jj change: `jj_publish` now sends
  each change's first parent (`{change, commit, title, parent}`; `parent:
  ""` at a root, left out by older clients, which keeps what's known), so
  pull requests that all target `main` but carry a jj stack are found;
- (Radicle) its base commit is the other's head commit (the patch card's
  Base/Head).

Sapling's own pull requests (each against `main`, the stack described only
in a footer of the description) aren't recognised yet.

A stack is a bottom change and everything stacked on it, in order (a
change with two changes on it gives a tree, listed depth first). The
**bottom change's post is the stack's post**: its card becomes a `stack`
card, which is the pull request's own card (State, Repository, Author,
Branch, Link and the usual buttons) with a Stack field, a numbered line per
change and a Merge stack button. Every other change keeps its own post
and `pull_request` card, still reviewed and merged piece by piece with
the existing buttons, plus a Stack field saying where it sits. When the
bottom merges, the next change's post becomes the stack's post; a change
left alone loses the stack fields. Cards are refreshed after every forge
delivery, every merge, review, queue change or stack merge from here.

```json
{
  "kind": "stack",
  "title": "enfour/butter#1",
  "fields": [
    { "label": "State", "value": "Open" },
    { "label": "Repository", "value": "enfour/butter" },
    { "label": "Author", "value": "ken" },
    { "label": "Branch", "value": "stack/a → main" },
    { "label": "Link", "value": "https://git.example/enfour/butter/pulls/1" },
    { "label": "Stack", "value": "3 changes, bottom first" },
    { "label": "1. #1", "value": "Parse the header · open · checks passed" },
    { "label": "2. #2", "value": "Use it in search · open · approved · queued #1" },
    { "label": "3. #3", "value": "Show it · open · can't be merged" }
  ],
  "actions": [
    { "id": "comment", "label": "Comment", "action": "forge_action", "params": { "do": "comment", "post": "p_…" } },
    { "id": "approve", "label": "Approve", "action": "forge_action", "params": { "do": "review", "event": "approve", "confirm": true, "post": "p_…" } },
    { "id": "request_changes", "label": "Request changes", "action": "forge_action", "params": { "do": "review", "event": "request_changes", "confirm": true, "post": "p_…" } },
    { "id": "merge", "label": "Merge", "action": "forge_action", "params": { "do": "merge", "confirm": true, "post": "p_…" } },
    { "id": "merge_stack", "label": "Merge stack", "action": "forge_action", "params": { "do": "merge_stack", "confirm": true, "post": "p_…" } },
    { "id": "label", "label": "Label", "action": "forge_action", "params": { "do": "label", "post": "p_…" } },
    { "id": "close", "label": "Close", "action": "forge_action", "params": { "do": "close", "post": "p_…" } }
  ]
}
```

A line is the title, then the state, `checks <pending|passed|failed>`,
`approved` or `changes requested`, `can't be merged` and `queued #n` when
known. A field label is `<n>. <#number | !iid | patch id>`; with more
changes than fit in 20 fields the last line says how many more. Another
change's Stack field reads `2 of 3 in the stack on #1 (p_…)`.

`stacks {space?, repo?}` (`GET /v1/forge/stacks?space=&repo=`) lists them
in the caller's spaces:

```json
[{
  "post": "p_…", "space": "s_…", "space_name": "Butter", "hook": "h_…",
  "forge": "gitea", "repo": "enfour/butter", "via": "branch", "title": "Parse the header",
  "changes": [
    { "post": "p_…", "number": 1, "label": "#1", "title": "Parse the header", "state": "open",
      "checks": "passed", "mergeable": true, "review": null, "head": "stack/a", "base": "main",
      "on": null, "queued": null, "url": "https://git.example/enfour/butter/pulls/1" },
    { "post": "p_…", "number": 2, "label": "#2", "title": "Use it in search", "state": "open",
      "checks": null, "mergeable": null, "review": "approved", "head": "stack/b", "base": "stack/a",
      "on": "p_…", "queued": 1, "url": "…" }
  ]
}]
```

`via` is `branch`, `change` (jj) or `patch` (Radicle); `on` is the post of
the change it sits on.

**Merging a stack.** `forge_action {post, do: "merge_stack", method?,
delete_branch?, confirmed: true}` on any change of the stack merges all
its open changes bottom first, each exactly as `do: "merge"` would (the
forge read first, refused if closed or unmergeable, the post marked
merged at once). Before merging a change whose base branch was the head
of a change just merged, the server moves its base to where that change
went (GitHub and Gitea `PATCH /repos/{o}/{r}/pulls/{n}` `{base}`, GitLab
`PUT …/merge_requests/{iid}` `{target_branch}`), so it doesn't merge into
a branch that's done. `delete_branch` is honoured only for changes nothing
else sits on, so no branch is deleted from under the next change. It stops
at the first failure:

```json
{ "ok": false, "stack": "p_…", "method": "squash",
  "merged": [{ "post": "p_…", "number": 1, "label": "#1", "sha": null }, { "post": "p_…", "number": 2, "label": "#2", "sha": null }],
  "failed": { "post": "p_…", "number": 3, "label": "#3", "error": "the forge refused that (409 Conflict): Required status check \"ci\" is expected" },
  "skipped": [] }
```

and a note in the stack's post says what happened ("Aiko merged the stack
from Blastfurnace (squash); merged #1, #2; stopped at #3: …"). Radicle
stacks are listed but can't be merged (`rad` has no merge command).

### The merge queue (`forge.queue`)

One queue per forge connection (repository), kept by the server.
`queue_add {post, method?: merge|squash|rebase}` (or `forge_action do:
"queue_add"`) puts an open pull request in it; `queue_remove {post}` takes
it out (not while it is being merged). Members, reviewers and admins may;
the merge happens later as the person who queued it (their own token, else
the connection's).

- **GitHub's own queue.** If the base branch's rules include a merge
  queue (`GET /repos/{o}/{r}/rules/branches/{branch}` has a rule of type
  `merge_queue`), the pull request is put in GitHub's queue with GraphQL
  `enqueuePullRequest(input: {pullRequestId})` (its `node_id`; GraphQL at
  `https://api.github.com/graphql`, or `<host>/api/graphql` for GitHub
  Enterprise) and taken out with `dequeuePullRequest(input: {id})`. The item
  is in state `forge`; GitHub merges it, and the server marks it merged when
  the `pull_request` `closed` (merged) delivery comes. A `pull_request`
  `dequeued` delivery drops it with GitHub's `reason`.
- **The server's queue** everywhere else (and on GitHub without a queue
  rule). The first waiting item is merged when its checks have passed,
  or the forge says it has none; checks come from webhooks as they arrive
  (`checks` in the pull request list) and, when none have arrived, from the
  forge (Gitea and GitHub `GET /repos/{o}/{r}/commits/{sha}/status`, GitHub
  also `…/check-runs`; GitLab the merge request's `head_pipeline.status`).
  While they are pending it waits. Then it merges with `do: "merge"`'s
  path, which reads the pull request from the forge first, so one that the
  previous merge put in conflict is refused, not merged. Then the next.
  An item is **dropped** when its checks fail, the forge says it can't be
  merged, the merge is refused, or the person who queued it can no longer
  act on it; one closed or merged elsewhere leaves the queue too.

A drop posts a note in the change's post, "Dropped from the merge queue:
<reason>." If the space has a **fixer** agent (`forge_settings {space,
fixer}`), the server also asks it for a run: a comment `@fixer the merge
queue dropped this pull request (<reason>). Please fix it, …` and a queued
run request (`run_set`, state `queued`, on the node most recently offering
work in the space if any) answering it. Without one, the note ends "No
fixer agent is set for this space (forge_settings fixer), so nobody was
asked to fix it; fix it and queue it again." Every change in or out of the
queue is a note in the change's post ("Aiko added this to the merge queue
(squash); 2 of 3", "Merged by the merge queue", "Aiko took this out of the
merge queue"), and stack and swarm card lines say `queued #n`.

The queue moves when an item is added, after every delivery from that
forge (a check finishing), and once a minute; one connection's queue is
only ever moved by one task at a time, and an item left `merging` by a
restart waits again.

`merge_queue {space?, repo?}` (`GET /v1/forge/queue?space=&repo=`) answers
the queues with anything in them lately (or that repository's):

```json
[{
  "hook": "h_…", "space": "s_…", "space_name": "Butter", "forge": "gitea", "repo": "enfour/butter",
  "mode": "server",
  "items": [{ "post": "p_…", "number": 3, "label": "#3", "title": "Show it", "state": "queued",
              "position": 1, "checks": "pending", "mergeable": true, "review": null, "method": "squash",
              "added_by": "aiko", "added_at": 1797000000000, "updated_at": 1797000000000, "reason": null,
              "url": "…" }],
  "recent": [{ "post": "p_…", "number": 2, "state": "dropped", "position": null,
               "reason": "it conflicts with the target branch (the forge says it can't be merged)", "…": "…" }]
}]
```

Item states: `queued`, `merging`, `forge` (in GitHub's queue) while in the
queue; `merged`, `dropped`, `removed` after (the last ten are `recent`).
`queue_add` answers `{ok, post, mode: "server" | "github", position,
queue}`, `queue_remove` `{ok, post, queue}`. Radicle patches can't be
queued.

### Agent change swarms (`forge.swarms`)

When one task produces many changes, they are grouped. A change belongs
to the swarm of a post when its title, description or head branch names
that post's id (`p_` and 24 hex digits) or the id of a task on it (`t_…`),
the post is in the same space and isn't itself a forge post. Agents
working for a task should put the id in the pull request's description
(`Blastfurnace: p_…`) or branch (`agent/p_…-retry`). Whether the author is
a person or an agent isn't checked: forges don't reliably say.

With two or more changes, the server makes a post of its own, "Swarm:
<task title>" (type `change`), and a note in the task's post pointing to
it. (Only a post's author or a space admin may change its card, so the
card can't live on the person's task post itself.) Its `swarm` card:

```json
{
  "kind": "swarm",
  "title": "Swarm: Retry failed sends",
  "fields": [
    { "label": "Task", "value": "Retry failed sends (p_…)" },
    { "label": "Changes", "value": "3: 2 open, 1 merged, 0 closed" },
    { "label": "Checks", "value": "0 passed, 1 failed, 0 pending" },
    { "label": "Reviews", "value": "0 approved, 0 changes requested" },
    { "label": "Queued", "value": "0" },
    { "label": "Summary", "value": "3 agent changes for “Retry failed sends”: 1 merged, 2 open (1 failing checks), 0 closed" },
    { "label": "enfour/butter#10", "value": "Add the retry loop · open · checks failed" },
    { "label": "enfour/butter#11", "value": "Back off · open" },
    { "label": "enfour/butter#12", "value": "Docs · merged" }
  ],
  "actions": [
    { "id": "approve_all", "label": "Approve all", "action": "forge_action", "params": { "do": "swarm_approve", "confirm": true, "post": "p_…" } },
    { "id": "queue_all", "label": "Queue all", "action": "forge_action", "params": { "do": "swarm_queue", "confirm": true, "post": "p_…" } },
    { "id": "close_all", "label": "Close all", "action": "forge_action", "params": { "do": "swarm_close", "confirm": true, "post": "p_…" } }
  ]
}
```

Checks and reviews count open changes only; the buttons go when nothing
is open. `swarms {space?}` (`GET /v1/forge/swarms?space=`) lists them:
`[{task_post, task_title, space, swarm_post, summary, counts: {total,
open, merged, closed, checks: {passed, failed, pending}, approved,
changes_requested, queued}, changes: [{post, forge, repo, number, label,
title, state, checks, mergeable, review, queued, url}]}]`.

`swarm_action {post, do: approve|close|queue, method?, confirmed: true}`
(or `forge_action do: swarm_approve|swarm_close|swarm_queue`), on the
swarm's post or the task's, does it to every open change, each as its own
action would (a review approving, a close, `queue_add`), skipping ones
already approved or queued and carrying on past failures; a note in the
swarm's post says how it went:

```json
{ "ok": true, "swarm": "p_…", "task_post": "p_…", "do": "approve",
  "done": [{ "post": "p_…", "repo": "enfour/butter", "number": 10, "label": "#10" }],
  "skipped": [{ "post": "p_…", "repo": "enfour/butter", "number": 11, "label": "#11", "why": "already approved" }],
  "failed": [] }
```

### Releases (`forge.releases`)

A release published on the forge (GitHub and Gitea `release` deliveries
with action `published`; GitLab Release Hook `create`) or made here
becomes a Release post, titled `<repo> <tag>` (`: <name>` when it has
one), with a `release` card:

```json
{
  "kind": "release",
  "title": "enfour/butter v1.1",
  "fields": [
    { "label": "State", "value": "Published" },
    { "label": "Version", "value": "v1.1" },
    { "label": "Repository", "value": "enfour/butter" },
    { "label": "Notes", "value": "Faster search" },
    { "label": "Changes", "value": "2 since v1.0" },
    { "label": "Change #3", "value": "Parse the header (p_…)" },
    { "label": "Change #4", "value": "Use it in search (p_…)" },
    { "label": "Asset: Butter.dmg", "value": "https://git.example/attachments/…/Butter.dmg" },
    { "label": "Link", "value": "https://git.example/enfour/butter/releases/tag/v1.1" }
  ]
}
```

State is Published or Draft. Notes is the first paragraph of the release
notes as one line (heading marks dropped, 300 bytes at most). The changes
are the connection's pull requests first seen merged after its previous
published release (all merged ones for the first: "2 (first release
here)"), each with its post; the post's body lists them all under
"**Changes since v1.0**". Assets (up to five) are links: GitHub and Gitea
`assets[].browser_download_url`, GitLab `assets.links[].url`. The card has
no buttons.

Then, once published:

- **Anchoring.** If the space anchors, the release's thread is marked for
  the next anchoring batch (as `anchor` would, marked by the server) and a
  note says so. The space anchors when `forge_settings anchor_releases` is
  true, or, left unset, when any thread in the space has been marked for
  anchoring before.
- **The Scribe's retrospective.** If the space has a Scribe agent
  (`forge_settings scribe`), the server asks it for a run: a comment
  `@scribe please write a short retrospective of <repo> <tag>: what
  shipped …, what went well, what got in the way, and what to change next
  time.` and a queued run request answering it. Without one it is skipped.

`release_create {space, repo, tag, name?, notes?, draft?, target?,
confirmed: true}` (`POST /v1/forge/releases`) makes the release on the
forge of the space's connection for `repo` and the post at once (members
and up; the notes pass the secret firewall and, through the connection's
token, end `*Published by <name> from Blastfurnace*`):

| Forge | Call |
| --- | --- |
| Gitea, Forgejo | `POST /repos/{o}/{r}/releases` `{tag_name, name, body, draft, prerelease: false, target_commitish?}` |
| GitHub | the same path and body |
| GitLab | `POST /projects/{id}/releases` `{tag_name, name, description, ref?}`; no drafts (refused) |
| Radicle | refused: no releases |

`target` is the branch or commit to tag when the tag doesn't exist yet.
It answers `{ok, post, tag, url, draft, changes, anchored, retrospective
(the run's id or null), as}`. The forge's own delivery for it then adds
nothing; a draft's post has State Draft until the forge reports it
published, when it becomes Published (a note says who) and is anchored and
written up. `releases {space?, repo?}` (`GET /v1/forge/releases`) lists
them, newest first: `[{post, space, repo, tag, name, url, draft, changes,
published_at, notes}]`.

### Settings

`forge_settings {space}` (`GET /v1/forge/settings?space=`, members) answers
`{space, fixer, scribe, anchor_releases, anchors}` (handles or null;
`anchors` is the answer after the default); `forge_settings {space,
fixer?, scribe?, anchor_releases?}` (`PUT`, space admins) changes the
members given (`null` clears). Fixer and Scribe must be agent accounts in
the space; one removed from the space later counts as not set.

### What was checked

Exercised end to end against stand-in Gitea and GitHub APIs only; no live
forge was contacted. The calls are from each forge's API documentation:
Gitea's and GitHub's pull request `PATCH {base}`, commit status, release
creation and release webhook (`assets[].browser_download_url`) shapes;
GitHub's `check-runs`, branch rules (`type: merge_queue`), GraphQL
`enqueuePullRequest`/`dequeuePullRequest` and the `pull_request`
`dequeued` action with its `reason`; GitLab's merge request
`target_branch` update, `head_pipeline`, release creation and Release
Hook `assets.links`. The GitLab paths and GitHub's merge queue are the
least sure: neither has been tried against the real service.

## Radicle (`forge.radicle`)

Radicle has no webhooks, so the server reads a seed node's radicle-httpd
instead: on connecting, on `POST /v1/hooks/{id}/sync`, and every five
minutes. A connection is a forge hook (`forge: "radicle"`) and shows in
`GET /v1/hooks`; `DELETE /v1/hooks/{id}` ends it. `httpd` must be
`https://` (a loopback `http://127.0.0.1:` stand-in only in debug
builds); `/api/v1` on the end is dropped. `web` (default
`https://app.radicle.xyz/nodes/<httpd host>`) is where links point:
`<web>/<rid>/patches/<id>` and `<web>/<rid>/issues/<id>`.

Each sync reads `GET <httpd>/api/v1/repos/<rid>` (for the name), then
`/patches?status=all&perPage=50&page=N` and
`/issues?status=all&perPage=50&page=N` for N up to 3, so the 200 most
recently active of each are followed. Patches and issues that are already
merged, archived or closed and had no activity since the connection was
made are left out. Each patch becomes a Change post, each issue a
Request post, titled `<repo name> <7-character id>: <title>`, with a card:

```json
{
  "kind": "radicle_patch",
  "title": "heartwood patch c7befa3",
  "fields": [
    { "label": "State", "value": "Open" },
    { "label": "Repository", "value": "heartwood" },
    { "label": "Author", "value": "levitte" },
    { "label": "Revision", "value": "2 (9b6c964)" },
    { "label": "Base/Head", "value": "7b36bd54 → 404453db" },
    { "label": "Labels", "value": "cli" },
    { "label": "Link", "value": "https://app.radicle.xyz/nodes/seed.radicle.xyz/rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5/patches/c7befa3a5a0056e43fae50a879fde825ddf6ff29" }
  ],
  "actions": [
    { "id": "comment", "label": "Comment", "action": "forge_action", "params": { "do": "comment", "post": "p_…" } },
    { "id": "close", "label": "Archive", "action": "forge_action", "params": { "do": "close", "post": "p_…" } }
  ]
}
```

`radicle_issue` cards have State, Repository, Author, Labels and Link.
State is Open, Draft, Merged or Archived for a patch and Open, Closed or
Solved for an issue; Author is the alias, else a shortened DID. A new
revision adds a note ("levitte pushed revision 2 (`9b6c964`); head is now
`404453db00` on `7b36bd5426`") and updates the card; comments on any
revision or on the issue arrive once each as `**alias** on Radicle:`
notes; merging, archiving or closing resolves the post and reopening
reopens it, each with a note. Links are kept in the same table as other
forges' (kinds `rad_patch`, `rad_issue`, `rad_rev`, `rad_comment`), which
is what stops a re-sync posting anything twice.

**Writing back.** Radicle changes are signed by a Radicle key, which the
server doesn't hold. Only if the server's host sets
`BLASTFURNACE_RAD_CLI` (see docs/RUNNING.md) do cards get buttons
(`write: true` in the list); otherwise they have just their Link, and
`forge_action` on the post fails with `invalid: this server can't write
to Radicle…`. With it, `POST /v1/forge/{post}/action` runs `rad` with no
shell and a 30-second timeout, as the identity of the configured
profile: `comment` (`rad patch comment <latest revision> --message=…` or
`rad issue comment <id> --message=…`, text prefixed with who wrote it and
passed through the secret firewall), `close` (`rad patch archive <id>` or
`rad issue state <id> --closed`) and `reopen` (`rad patch archive <id>
--undo` or `rad issue state <id> --open`), each with `--repo <rid>`.
`label` isn't offered. The comment doesn't come back as a duplicate when
the seed reports it.

**What was checked.** The httpd paths, the `status`, `page` and `perPage`
parameters and the shapes of patches (`id`, `author {id, alias}`,
`title`, `state {status, revision?, commit?}`, `labels`, `merges [{author,
commit, timestamp, revision}]`, `revisions [{id, author, description,
base, oid, timestamp, discussions [{id, author, body, timestamp, replyTo,
…}]}]`), issues (`state {status, reason?}`, `discussion`, whose first
entry has the issue's id and is its description) and repositories
(`payloads["xyz.radicle.project"].data.name`) were read from a live
radicle-httpd 0.28.0 (API 6.2.0) on 2026-12-17; timestamps are seconds.
The order of list answers (most recently active first, roughly) and any
`perPage` limit are not documented. `rad patch comment|archive [--undo]`
and `rad issue comment|state --open|--closed` and `--message` are from
radicle-cli's manual and source; `--repo <rid>` is read from the source's
argument handling but not tried against a real `rad`. The explorer link
shape `…/nodes/<seed>/<rid>/patches/<id>` matches links seen in the wild.

## Works with T3 Code (`t3code`)

T3 Code is an open-source app that runs coding agents (Claude Code,
Codex and others) on your own machine. A space admin connects one of its
environments to a space; its threads then show up like native posts.

| Request | Who, and what it answers |
|---|---|
| `POST /v1/t3 {space, url, project?, name?, token?}` | space admins, with @furnace in the space as an agent. `url` is the environment's address (what `t3 mcp url` prints; https, or a loopback stand-in in debug builds). `project` limits it to one T3 Code project. `{id, status: "needs sign-in", sign_in, redirect_uri}`; with `token` (an MCP access token got elsewhere) `status` is `connected` and the first sync runs at once |
| `GET /v1/t3?space` | `[{id, space, name, url, project, status, webhooks, last_sync, error}]`; `webhooks` is whether T3 Code delivers milestones by webhook |
| `POST /v1/t3/{id}/sign_in` | space admins; `{sign_in}`, a fresh link |
| `GET /v1/t3/oauth?code&state` | where the browser comes back after signing in |
| `POST /v1/t3/{id}/sync`, `DELETE /v1/t3/{id}` | members sync now; space admins disconnect (posts stay) |
| `POST /v1/t3/action {post, do, body?, run?}` | `do: reply` (members) sends `body` into the thread; `answer` (reviewers and up) answers the question the agent waits on with `body`; `deny` (reviewers and up) stops the waiting turn (`run`, else the newest). `approve` is refused: see below. Answers and denials are audited (`t3_answered`, `t3_denied`) |
| `POST /v1/t3/hook/{id}` | T3 Code's webhook deliveries (no session; signed) |

Client actions: `connect_t3`, `t3_connections`, `t3_sign_in`, `t3_sync`,
`disconnect_t3`, `t3_action {post, do: reply|answer|deny, body?, run?}`.

**Signing in.** The server registers itself with the environment
(`POST <url>/oauth/mcp/register`, dynamic client registration, public
client) and answers a sign-in link to `<url>/oauth/mcp/authorize` with
PKCE (S256) and a state good for 15 minutes. The person approves it in
T3 Code (with their T3 Connect account, a browser that's signed in, or a
pairing code from `t3 auth pairing create`); the code comes back to
`<public URL>/v1/t3/oauth` and is swapped at `<url>/oauth/mcp/token` for
an access token. T3 Code's tokens last 30 days and aren't refreshed:
when one ends the connection shows `needs sign-in`.

**What arrives.** Every three minutes, and on `t3_sync`, the server calls
the MCP tool `t3_thread_list` (the project, or `allProjects`) and, for
each thread updated since last time, `t3_thread_read` with
`view: "activity"`, from the position it had reached. When the server's
public URL is https, it also subscribes (MCP events, `events/subscribe`,
one-hour leases renewed ten minutes before they lapse) to the milestones
`thread.run_settled`, `thread.needs_input`, `thread.input_resolved` and
`pr.watch_wake`, with webhook delivery to `/v1/t3/hook/{id}`; a delivery
makes the server read that thread at once. Each thread becomes a
Discussion post signed by @furnace with this card:

```json
{
  "kind": "t3_thread",
  "title": "Speed up the tests",
  "fields": [
    {"label": "State", "value": "Waiting for approval"},
    {"label": "Waiting on", "value": "Run `rm -rf target`"},
    {"label": "Project", "value": "pr_1"},
    {"label": "Model", "value": "claude-…"},
    {"label": "Branch", "value": "t3/speed"},
    {"label": "Pull request", "value": "https://github.com/o/r/pull/4"},
    {"label": "Link", "value": "https://app.t3.codes/…"}
  ],
  "actions": [
    {"id": "reply", "label": "Reply", "action": "t3_action", "params": {"do": "reply", "post": "p_…"}},
    {"id": "deny", "label": "Deny and stop", "action": "t3_action", "params": {"do": "deny", "post": "p_…", "run": "run_…"}}
  ]
}
```

State is Working, Waiting for approval, Waiting for an answer, Idle,
Settled (the post is then resolved; unsettling reopens it), or T3 Code's
own run status. While a question waits the buttons are Reply, Answer
(`do: answer`, which needs `body`) and Stop the turn (`do: deny`); while
an approval waits, Reply and Deny and stop; otherwise only Reply. Every
button but Reply needs confirming (`card_action … confirmed: true`).

Activity becomes system comments, in order: user messages
(`**Someone in T3 Code**` and the text), agent messages (`**Agent**`),
plans and errors; tool calls (commands, file edits with lines added and
removed, searches, other tools) are summarised in one "Tool calls:" list
per stretch between messages; an approval request adds "**Approval
needed**: …" and a question "**The agent asks** …". Items still being
written wait for the next read, so nothing appears half-done or out of
order. A turn that changed files, once it has ended, becomes a Change
post with a `t3_change` card (Thread, Turn, Files, Lines `+A −D`,
Changed, Branch, Pull request, Link, Run; no buttons), and the thread's
post gets a note naming it. A `pr.watch_wake` milestone adds a note with
its summary.

**Writing back.** `reply` calls `t3_thread_send` (`mode: "auto"`: it
starts an idle thread, steers a running turn, or queues), signed "— Name,
from Blastfurnace", after the secret firewall; the message id that comes
back is remembered, so when the thread is read again the message isn't
posted twice, and a comment "**Name** wrote in T3 Code" records it.
`answer` works as T3 Code's own CLI does: `t3_pending_request` `list`,
`read` and `respond`, taking the text as a free answer or as the option
it names. `deny` calls `t3_thread_interrupt`. T3 Code doesn't let outside
apps approve a permission request (`t3_pending_request` can't), so the
card has no Approve button and `do: approve` answers `unsupported:`;
people approve in T3 Code, through the card's Link.

**Webhooks** follow Standard Webhooks as MCP events specifies:
`webhook-id`, `webhook-timestamp` (Unix seconds, refused when more than
five minutes away) and `webhook-signature` (`v1,` and base64 HMAC-SHA256
over `id.timestamp.body` with the connection's own `whsec_` secret; any
one of several may match). A bad signature answers 403, an unknown
connection 410 (T3 Code stops retrying), a `verification` envelope echoes
its `challenge`, `gap` starts a full sync and `terminated` drops the
subscription so the next sync makes a new one. Handling is idempotent:
everything goes through `srv_forge_links` (kinds `t3_thread`, `t3_item`,
`t3_msg`, `t3_change`), so a retried delivery changes nothing.

## Coding-agent conversations and workspaces (`agent_transcripts`, `code_workspace`)

Client-core actions, local only: they read files on the person's own
computer so an app (Smithy on the Mac) can index their own Claude Code
and Codex conversations, search them, and link them to the code they work
on. Nothing is sent to a server. They are in `LOCAL_ONLY` and
`PERSON_ONLY`: a connector's client (inside a server) refuses them with
`forbidden:`, MCP never offers them to agents (`no tool called …`, also
over a local `blastfurnace mcp`), and the web client has no such request.
No op or route; the features only tell apps the client core has them.

`agent_transcript_read {path, after_line?, max_messages?}` reads one
transcript, an absolute path to a regular `.jsonl` or `.jsonl.zst` file
(links are resolved first and the target must be one too):

```json
{"action": "agent_transcript_read",
 "path": "/Users/aiko/.claude/projects/-Users-aiko-kiln/1b2c….jsonl",
 "after_line": 120, "max_messages": 500}
```

```json
{
  "source": "claude_code",
  "session": "1b2c…",
  "cwd": "/Users/aiko/kiln",
  "branch": "main",
  "started_at": 1796119200000,
  "title": "Speed up the kiln tests",
  "messages": [
    {"role": "user", "text": "Why are the tests slow?", "at": 1796119200000, "line": 121},
    {"role": "assistant", "text": "Let me look.", "at": 1796119205000, "line": 122},
    {"role": "tool", "text": "tool: Bash", "at": 1796119205000, "line": 122},
    {"role": "tool", "text": "running 214 tests…", "at": 1796119209000, "line": 123}
  ],
  "lines": 140,
  "skipped": 0,
  "done": true
}
```

- **Formats.** Claude Code: `~/.claude/projects/<folder>/<session>.jsonl`,
  one event a line (`type` `user`, `assistant`, `summary`, `system`, …,
  with `sessionId`, `cwd`, `gitBranch`, `timestamp`; `message.content` a
  string or blocks). Codex: `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`
  or `.jsonl.zst`, lines `{timestamp, type, payload}` (`session_meta` with
  `id`, `cwd`, `git.branch`, `timestamp`; `response_item` messages with
  `input_text`/`output_text`, `function_call`, `function_call_output`,
  `custom_tool_call`, `reasoning`; `event_msg` `user_message`). The source
  is told from the content, the path only a hint.
- **What is kept.** The person's text and the agent's text; a tool call as
  one line `tool: <name>`; a tool's output as at most 500 characters
  (role `tool`). Thinking and reasoning, images, base64 blobs, developer
  and system instructions, `isMeta` events, and `<system-reminder>`,
  `<local-command-caveat>`, `<environment_context>` and
  `<user_instructions>` blocks in the person's text are dropped. A Codex
  turn written both as a `response_item` and an `event_msg` comes once.
  Other text is cut at 64 KiB. `at` and `started_at` are milliseconds
  (null when a line has no time); `title` is Claude Code's summary.
- **Incremental reads.** `line` is the 1-based line a message came from.
  Only messages after `after_line` are answered (the header is still read
  for `session`, `cwd`, `branch`). `max_messages` defaults to 2000; when
  it cuts the read short, `done` is false and `lines` is the last line
  whose messages all came back, so the next call passes `after_line:
  lines` and loses nothing. Otherwise `lines` is every line read.
- **Tolerance and limits.** Unknown line types are passed over; lines that
  aren't JSON objects, or are over 32 MiB, are skipped and counted in
  `skipped`. A file is refused (`invalid:`) when it is over 512 MiB
  (decompressed: `.zst` is stream-decoded and stopped at the cap), isn't a
  regular file, or has no line either format recognises.

`agent_transcripts {roots?, since?}` lists transcript files so the app
needn't walk folders itself. Roots default to `~/.claude/projects` and
`~/.codex/sessions`; given ones must be absolute. Links are not followed,
folders are walked at most six deep, `since` (milliseconds) keeps files
modified then or later, and at most 5000 come back, newest first
(`truncated` says some were left out):

```json
{"action": "agent_transcripts", "since": 1796000000000}
```

```json
{"transcripts": [
  {"path": "/Users/aiko/.codex/sessions/2026/12/02/rollout-2026-12-02T09-00-00-0199….jsonl.zst",
   "source": "codex", "size": 48211, "modified": 1796202000000},
  {"path": "/Users/aiko/.claude/projects/-Users-aiko-kiln/1b2c….jsonl",
   "source": "claude_code", "size": 912334, "modified": 1796119900000}
 ],
 "truncated": false}
```

`code_workspace_read {path}` reads a `.code-workspace` file, the format
VS Code writes and T3 Code reads (it suggests a workspace's folders for a
project). It is JSONC: `//` and `/* */` comments and trailing commas are
allowed. Folders with `path` are resolved against the workspace file's
folder (lexically: they needn't exist here); `file://` URIs become paths;
remote ones (`vscode-remote://…`) come back with `path: null` and `uri`.
Only the names of `settings` are answered, never their values:

```json
{"action": "code_workspace_read", "path": "/Users/aiko/kiln/kiln.code-workspace"}
```

```json
{"kind": "vscode",
 "folders": [
   {"path": "/Users/aiko/kiln"},
   {"path": "/Users/aiko/bellows", "name": "Bellows"},
   {"path": null, "uri": "vscode-remote://ssh-remote+box/srv/app", "name": "Box"}
 ],
 "settings_keys": ["editor.tabSize", "files.exclude"]}
```

T3 Code has no workspace file of its own: a project is a folder it keeps
in its own database, with optional checked-in settings in `t3.json` at
the project's root. Given a `t3.json`, the answer is `kind: "t3code"`,
the folder it sits in, its top-level keys (without `$schema`) and its
scripts' names:

```json
{"kind": "t3code", "folders": [{"path": "/Users/aiko/kiln"}],
 "settings_keys": ["defaultThreadEnvMode", "scripts"], "scripts": ["Test"]}
```

## Team skills (`skills`)

A company's skill library: skills in the Agent Skills format that Claude
Code and Codex read, reviewed like code, signed by the company, and served
to the people and agents they're granted to.

**Who's who.** Smithy's words map onto what the server already has: a
*Smith* is a person's account (`agent: false`); a *Master Smith* is a
server admin; an *Apprentice* is an agent account (`agent: true`), acting
alone or as the agent of a run; an *Artisan* is the `reviewer` role in a
space (admins and owners of the space count too); the *Maester* is an
account in the server's Maester list (`set_maester`; server admins always
are), the keeper of the Library and of the skill library, and may be an
agent.

**The format.** A skill is a folder with `SKILL.md` at the top, which
opens with YAML front matter between `---` lines carrying `name` and
`description`, and any other files beside it (`scripts/`, `references/`,
`assets/`, …). The rules checked by `blastfurnace_proto::skill`, on the
server when a version is proposed and on the device before it proposes or
writes one:

- `name`: 1 to 64 of `a-z`, `0-9` and `-`, not starting or ending with
  `-`, no `--`; the folder's name when published from a folder.
- `description`: 1 to 1024 characters. Other top-level keys (`license`,
  `allowed-tools`, `metadata`, …) are kept in the file and not acted on.
- Files: text (UTF-8, no NUL), 1 to 64 of them, each at most 256 KiB and
  1 MiB together; paths relative with `/`, no `.`, `..` or empty parts,
  no `\`, `:`, leading `~` or control characters, at most 200 bytes and 8
  levels; no two paths that differ only in case. A folder holding a
  symbolic link is refused.
- Executable content: a file starting `#!`, anything under `scripts/` or
  `bin/`, or with a script extension (`sh`, `py`, `js`, `ts`, `rb`, `ps1`,
  …). It is listed on the review card and written with the execute bit.

**Versions.** Each file is listed as `{path, sha256, size, executable}`
(path order); the version's `digest` is `sha256:` and the hex SHA-256 of
the canonical JSON of that list, and its id is `sv_` and the first 128
bits of SHA-256 over `blastfurnace-skill-version-v1\0`, the name, `\0` and
the digest. The same files for the same skill are always the same
version. Versions are numbered 1, 2, 3… per skill and are `proposed`,
`approved` or `rejected`; the skill's `current` is the approved version
that is served.

**Signing.** On approval the server signs a statement with the company's
hybrid key (the one whose hash is the company id, `GET /v1/company`),
context `blastfurnace-skill-v1`, over the canonical JSON of the statement
with `sig` empty (`""`):

```json
{"company": "c_…", "skill": "sk_…", "name": "sql-style", "version": "sv_…", "number": 2,
 "description": "Our SQL style. Use when writing SQL.", "digest": "sha256:…",
 "files": [{"path": "SKILL.md", "sha256": "…", "size": 96, "executable": false}],
 "approved_by": "a_…", "approved_at": 1797500000000, "key": "<hybrid public key>", "sig": "<hybrid signature>"}
```

A device checks that the key hashes to `company` and that `company` is
the server's (pinned in the sync manifest on first use), that the files
give the digest and the name and digest give the version id, the
signature, and that it has exactly the listed files with those hashes,
before it writes or hands over anything. A rollback serves an earlier
statement again, which still verifies.

**Review.** Proposing (`skill_propose`) runs the prompt firewall over
every file: a secret is refused outright, whatever the firewall mode;
text that tries to steer an agent (hidden zero-width, bidirectional or
tag characters, HTML comments with words in them, "ignore previous
instructions", "don't tell the user", piping a download to a shell,
reaching for `~/.ssh` or keychains, `rm -rf /`, turning off permission
checks) is recorded with the version as `flagged: [{path, line, kind,
excerpt}]` and shown to the reviewer. The draft gets a Change post, by
@furnace, in the space named, or else the company's **Skills** space,
made on first use (open; server admins and Maesters are its admins; the
proposer is added). Its body has the description, who proposed it, the
digest, the files that run code, the firewall's warnings and a diff
against the version being served; its card:

```json
{
  "kind": "skill",
  "title": "Skill sql-style, version 2",
  "fields": [
    { "label": "State", "value": "Waiting for review" },
    { "label": "Skill", "value": "sql-style" },
    { "label": "Version", "value": "2 (sv_9c0f…)" },
    { "label": "Changes", "value": "version 1" },
    { "label": "Files", "value": "2 (3 KB)" },
    { "label": "Runs code", "value": "scripts/fmt.sh" },
    { "label": "Firewall", "value": "Clean" },
    { "label": "Digest", "value": "sha256:4be1c9d0a2e37f" }
  ],
  "actions": [
    { "id": "approve", "label": "Approve", "action": "skill_review", "params": { "version": "sv_…", "decision": "approve" } },
    { "id": "reject", "label": "Send back", "action": "skill_review", "params": { "version": "sv_…", "decision": "reject" } }
  ]
}
```

State is `Waiting for review`, `Approved` or `Sent back`; a `Note` field
is added with the reviewer's note; Changes is `New skill`, `version N`,
or `Merges N[ into version M]`. Once reviewed, @furnace replaces the card
without buttons and comments who did what.

A reviewer is a person (never an agent), not the proposer, who is an
Artisan, admin or owner of the review space, or a Maester. A flagged
version is approved only with a `note` saying why it's safe. A version
proposed against a version that is no longer the one served is `stale`
and must be proposed again, so the diff a reviewer read is the change
that goes out. `skill_review` was added to the card allowlist for these
buttons: none of the existing actions approves anything, and the action
is narrow (it acts only on the version whose review post the card is on:
the client sends the card's post and the server refuses any other), so a
writer's card can't use it to approve something else. Pressing Approve
needs `confirmed: true`, because it puts text and scripts in front of
every agent the skill is granted to; Send back doesn't.

**Grants.** A skill reaches the whole company (`company`, Maesters), the
members of a space (`space`, that space's admins or Maesters) or named
accounts, usually Apprentices (`account`, Maesters). Only people grant.
An agent gets the skills granted to the company, to it, and to the spaces
it's in; with a `run` (`?run=` or `BLASTFURNACE_RUN`), the caller must be
in the run's space and the run live, and the run's Apprentice gets the
company's, its own and those of the run's space. Agents and runs get the
current approved version only; a person may read a draft they can
review. Each served fetch is recorded (`via`: `run`, `agent`, `person`,
`sync`, `pull`) for the usage report.

**Curation.** `skill_usage` gives the Maester, per skill with an approved
version: uses (all, in `days`, by `via`), distinct accounts, last use,
grants and the flags `unused`, `stale` (approved before the window and
not used in it) and `ungranted`; and `duplicates`: pairs with the same
files, or whose description and `SKILL.md` words overlap by half or more
(Jaccard). `skill_curate {agent?}` posts that report as a Request in the
Skills space and, given an Apprentice, queues a run for it on a node
there. A merge is an ordinary proposal with `merge_of`: on approval the
merged skills are retired (no longer served) and their grants move to
the new one; rolling a retired skill back serves it again. Nothing about
the library changes without a person's review.

**Agents.** `skills_list` and `skill_get` are client actions, so they are
MCP tools (`blastfurnace mcp`, and the server's `/mcp`); `blastfurnace
worker` lists the run's skills, by name and description, ahead of the
thread in each prompt.

| Route | |
|---|---|
| `GET /v1/skills?run&space&served` | `[{id, name, description, version, number, digest, files, executable}]`; for people without `served`, also `granted`, `archived`, `pending: [{version, number, post, space, proposed_by, flagged}]` and (Maesters) `grants: [{scope, target, label}]`, including skills they review |
| `GET /v1/skills/{name or id}?version&run&space&via` | `{id, name, description, version, number, status, current, served, digest, files: {path: text}, entries, executable, statement, flagged, post, space}` |
| `POST /v1/skills {files, space?, merge_of?, note?}` | `{skill, name, version, number, status, post, space, digest, base, flagged, executable, merge_of}`; the same files again answer the existing draft with `existing: true` |
| `POST /v1/skills/{version}/review {decision: approve\|reject, note?, post?}` | `{skill, name, version, number, status}` |
| `GET /v1/skills/{id}/versions` | `{skill, name, current, archived, versions: [{version, number, status, current, digest, base, proposed_by, proposed_at, reviewed_by, reviewed_at, note, post, space, flagged, files, executable}]}` |
| `POST /v1/skills/{id}/rollback {version}` | an id or number → `{skill, name, version, number, from}` |
| `POST /v1/skills/{id}/grants {scope: company\|space\|account, target?, on?}` | `{skill, name, grants}` |
| `GET /v1/skills/_usage?days` | `{days, now, skills: [{id, name, version, number, uses, uses_recent, last_used, accounts, by_via, grants, unused, stale, ungranted}], duplicates: [{a, b, why, similarity}]}` |
| `POST /v1/skills/_curate {agent?, days?}` | `{post, space, asked, report}` |

`{id}` is a skill's name or `sk_…` id; `{version}` an `sv_…` id. The
`_usage` and `_curate` paths start with `_`, which no name or id has.

Client actions: `skills`, `skills_list`, `skill`, `skill_get`,
`skill_propose`, `skill_review`, `skill_grant`, `skill_revoke`,
`skill_versions`, `skill_rollback`, `skill_usage`, `skill_curate`,
`skills_sync`, `skill_pull`. For example:

```json
{"action": "skill_propose", "dir": "/work/sql-style", "space": "s_…", "note": "Upper-case keywords"}
{"action": "skill_review", "version": "sv_…", "decision": "approve", "note": "Read the script"}
{"action": "skill_grant", "skill": "sql-style", "space": "s_…"}
{"action": "skill_grant", "skill": "sql-style", "account": "@helper"}
{"action": "skills_list", "run": "r_…"}
{"action": "skill_get", "name": "sql-style"}
{"action": "skill_rollback", "skill": "sql-style", "version": 1}
{"action": "skills_sync", "target": "both", "dry_run": true}
```

`skill_get` answers `{name, description, version, number, digest, files,
executable, verified: true}` after checking the signature; `skills_sync`
and `skill_pull` answer `{company, dry_run, targets: [{target, dir,
written, updated, unchanged, removed, skipped: [{name, why}], refused:
[{name, why}]}]}`.

**Syncing.** `skills_sync {target?: claude|codex|both, dir?, dry_run?}`
writes the approved skills the person can use into
`<root>/.claude/skills/<name>/` (Claude Code) and
`<root>/.agents/skills/<name>/` (Codex), the root being the home folder
or `dir` (a project, say). In each folder `.blastfurnace-skills.json`
records `{v, server, company, skills: {name: {skill, version, number,
digest, files: {path: sha256}, synced_at}}}`. A sync never writes into a
skill folder or over a file it didn't write, never writes through a
symbolic link, leaves a skill alone when a file it wrote was changed on
the machine, takes away (file by file) only skills it wrote that are no
longer granted and are unchanged, refuses a folder synced from another
company, and refuses any skill whose signature or files don't check.
`skill_pull {skill}` does the same for one skill and removes nothing.

**What was checked.** The format rules are the Agent Skills
specification (agentskills.io, read 2026-12-17): `name` and
`description` required, the name and length limits above, optional
`license`, `compatibility`, `metadata`, `allowed-tools`, and the
`scripts/`, `references/`, `assets/` folders. Claude Code reads personal
skills from `~/.claude/skills/<name>/SKILL.md` and project skills from
`.claude/skills/` (its docs, same day), and treats every front matter
field as optional, with `name` defaulting to the folder's; requiring
both is stricter so a skill works in both tools. Codex's docs (same
day) say it reads `$HOME/.agents/skills` and `.agents/skills` from the
working folder up to the repository root, and requires `name` and
`description`. Earlier Codex releases read `$CODEX_HOME/skills`
(`~/.codex/skills`); that is from memory and not checked, and sync
doesn't write there. The limits on files and sizes are Blastfurnace's own.
Binary files (images and the like) can't be carried yet.


## Jujutsu changes (`changes`)

A jj change keeps its change id (32 letters from k to z) while its commit
is rewritten. Forges only see commits, so clients tell the server which
commits belong to which change: the client core's `jj_publish {path}`
runs `jj log` in the repository (by default `mutable() & ~(empty() &
description(exact:""))`) and PUTs the pairs, with the repository named as
the forge names it (`owner/name`, from the `origin` remote). A link from a
post to a change is keyed by the change id, so it stays right after any
rewrite. When a pull request opens or its head moves, the server links its
post to the change at the head if it knows it; when a mapping arrives
later, it links the posts of pull requests whose head is that commit.
Only members' devices can record mappings, and posts are only listed to
people who can see them. Each change may carry `parent`, the change it sits
on (its first parent; `""` at a root; left out keeps what the server
knew), which is how jj stacks are found (see Stacked changes).

## Anchoring

Each anchored thread's hash is a leaf in a Merkle tree; the root, prefixed
`BLASTFURNACE1`, is written to a chain by the host's own command. Proofs are kept,
so any device can recheck a thread against the root on chain.

## Federation (`federation`)

Two companies' servers can share a space. The normative rules are in
[§14 of the spec](spec/blastfurnace-protocol-1.0.md#14-federation); this
is how the reference server does it, and the choices it makes.

**Turning it on.** Off by default. A server admin sets
`federation_settings {enabled: true, domain, url}` (`PUT
/v1/admin/federation`); `url` is the https address other servers reach.
`hosts {domain: url}` pins addresses for domains, like `/etc/hosts`,
tried before DNS. The server
then publishes `federation {endpoint, domain, key, key_id, company,
rotations}` in its well-known document. Other servers find it from the
domain by SRV `_blastfurnace._tcp.<domain>`, then the TXT record, then
`https://<domain>`; or from a company id through the discovery table.

**The federation key** is its own hybrid key (`fk_…`), separate from
the company key so it can be rotated (`federation_rotate_key`): the
rotation is signed by the old key, published in the well-known document
and sent to every pinned peer. Peers pin a key on first contact and
follow only signed rotations; any other key change is refused.

**Requests between servers** are RFC 9421 signatures over `@method`,
`@target-uri`, `content-digest` and `blastfurnace-from`, with `created`,
`expires` (5 minutes at most), a `nonce` (kept to refuse replays), the
key id and the tag `blastfurnace-federation-v1`. Unsigned, stale,
tampered and replayed requests are 401; wrong keys, blocked domains or
keys and servers without a link are 403. Each peer may send 3000
requests per 5 minutes; bodies are capped at 4 MiB, a forward at 200
events and a pull at 1000 entries. Plain http is allowed only to
loopback addresses, and only in debug builds.

**Inviting.** A space admin runs `federation_invite {space, domain,
backfill?, rules?, days?}`. The client first makes the server's
**federation agent** (an agent account, handle `federation`) an admin of
the space; the agent signs what the host does on a company's behalf
(adding a partner's delegate, removing a company's people). The server
finds the domain's server, pins its key and sends a signed invite: single
use, bound to that domain, expiring after `days` (7; at most 30). The
answer has a verification code both admins can read to each other.
`rules` are the space-wide rules shown before accepting:
`outside_agents`, `min_retention_days`, `max_retention_days`,
`moderation` and `e2ee` (the space's own setting, filled in by the host:
see [End-to-end encrypted spaces](#end-to-end-encrypted-spaces-e2ee)). A space where
the server's own bot (`a_furnace`, the same id on every server) was ever
a member can't be shared.

**Accepting.** The partner's server admin sees `federation_requests` and
answers `federation_accept {request, policy}` or `federation_decline`.
The policy — `{agents, retention_days, ai: allowed|local_only|
not_allowed, legal_hold}` — is the partner's promise and must fit the
rules; both sides record it, with the rules, on the link. The accepting
admin becomes the company's **delegate**: the host's agent adds them to
the space as an admin, and they add and remove their own people. The
partner then copies the space: everything (`full`), or (`from_now`) the
space's structure and members with only posts from the link on.

**Replication.** The host keeps ordering the space. Partners store its
entries at their own seqs and track the host's seq as the link's cursor.
The host pushes new entries (with backoff when a partner is down); a
partner pulls on a gap, every 30 seconds, and on `federation_sync`. A
partner's members post to their own server, which checks the event as a
host would and forwards it at once: the client gets the host's seq or its
refusal. If the host can't be reached, the event is queued and sent when
it is back (for 7 days); the client gets `seq: 0, queued: true` and sees
it once the host has ordered it.

**Remote people.** Accounts keep their ids everywhere; on other servers
their handle is `handle@domain` and the directory records their home.
Their device keys travel with their events, so signatures verify on
every copy. An id that clashes with a local account, or that another
domain already owns, is refused.

**Each company manages its own people.** The host refuses a member change
for another company's people, except by its agent; a partner can't
change the space, nor delete or edit another company's posts. The host
can mute a partner company (`federation_mute`): its people's events are
refused. Either side can `federation_disconnect`: the host's agent
removes the partner company's people and nothing more is sent; the
partner keeps its copy, read-only. `federation_links` lists links with
their state, policy, cursor, queue and last error. `federation_block
{domain | key}` refuses a domain or key for everything.

**Files** (version 2, spec §14.9). Files can be attached in shared
spaces (at most 20 MiB each there). A partner pushes each of its
people's files to the host (`POST /v1/federation/files`, base64 in JSON)
before forwarding the `attach` event; the host checks size, SHA-256,
type and dimensions against the reference and stores the file as that
person's upload. A partner fetches a file from the host
(`GET /v1/federation/files/{id}?link=&account=`) the first time one of
its people downloads it, reads its info or its text, checks it against
the signed `attach` event, and keeps it. Offline hosts answer 502 then.

**Voice** (version 2, spec §14.10): see Voice, video and stages,
Federation.

**Fork links** (version 2, spec §14.11). A community imported from
another server (`community_import`) can link with its original once both
owners agree:

- `community_fork_link {space, mirror?: both|to_fork|to_original,
  domain?}` (the fork's owners) finds the original's server from
  `forked_from.server` (or `domain`), pins its key and asks →
  the link, `state: "requested"`.
- The original's owners see it in `community_forks {space}` as
  `pending` and answer `community_fork_accept {link, mirror?, moved?}`
  or `community_fork_decline {link}`; `moved: true` also sets the
  original's `moved_to` to the fork.
- While active, new top-level posts by people go the way `mirror` says,
  written by @furnace with an attribution line
  (`*— Name (@handle) in Community (domain), date*`), never sent back.
- `community_fork_stop {link}` from either side ends it.
- Routes: `GET`, `POST /v1/community/{space}/forks`,
  `POST /v1/community/forks/{link} {do: accept|decline|stop, mirror?,
  moved?}`; between servers `POST /v1/federation/forks`, `…/answer`,
  `…/stop`, `…/posts`. Community pages show `fork_links`.

```json
{"action": "community_fork_link", "space": "s_…", "mirror": "both"}
→ {"id": "fl_…", "kind": "fork", "space": "s_…", "role": "fork",
   "peer": "alpha.example", "remote_space": "s_…", "mirror": "both",
   "state": "requested", "cursor": 0, …}
```

**Not built yet:** handing a space's hosting to another company,
abuse reports reaching both admins, DNSSEC checks of the SRV and TXT
answers, invites by email to domains without a server, telling partners
about a revoked device before that person's next event, chunked file
transfer for files over 20 MiB, mirroring comments, edits or deletions
over fork links, and relaying a voice room's SSE stream.

## Weld (`weld`)

A space linked with a channel in **another company's** Slack workspace,
like Slack Connect across the two platforms. The normative rules are in
[§15 of the spec](spec/blastfurnace-protocol-1.0.md#15-weld); this is how
the reference server does it. It is separate from the same-company Slack
bridge above (`slack`) and from the Smelter, and is never a way to move a
team off Slack.

**Two ends.** The **gateway** runs the Slack app: a Marketplace app, or any
operator's own (`weld_gateway`), holding each Slack
team's install. The **company** server holds the space and the link. A
company with its own Slack app is its own gateway (`gateway: "direct"`),
and the ends talk in process. Between two servers every request is an
RFC 9421 signature with the federation key, pinned as in federation, so
both servers turn federation on (`federation_settings`) even though no
space is shared.

**Running a gateway.** A server admin makes a Slack app from the manifest
in `weld_gateway`'s answer (see [RUNNING.md](RUNNING.md#weld-gateway)) and
sets `weld_gateway {enabled: true, product, app_name, client_id,
client_secret, signing_secret}`. Secrets are kept in the encrypted
database and never answered. Slack admins install at
`/v1/weld/slack/install` (OAuth; the `state` is single use for 15
minutes); a self-run app's bot token can be added with `weld_gateway
{bot_token}`. The workspace's plan comes from `team.info` (`free`,
`paid`, or `unknown` when Slack doesn't say). Gateways advertise
`weld: {gateway, product, app_name, install, listed}` in their well-known
document. A new Marketplace app needs 10 active installs before Slack
will list it, so a gateway starts as an unlisted beta (`listed: false`).

**The link flow.**

1. Ken, Beta's server admin, runs `weld_invite {space, gateway:
   "gw.example.com", company_name: "Beta Corp", retention_days: 365}`. The
   client adds @furnace to the space (it signs what comes from Slack); the
   server finds and pins the gateway and registers the invite. Ken gets a
   one-time code (`weld-7KQM-X3PA-9HTD`, 7 days by default) and gives it to
   Acme's Slack admin.
2. Acme's admin adds the app to `#launch` and runs `/weld connect
   weld-7KQM-X3PA-9HTD` there. Only workspace admins and owners may; the
   gateway checks the code, joins a public channel, and tells Beta's
   server which workspace and channel, and who approved. The admin sees
   Beta's name, verified domain and a verification code.
3. Ken sees `weld_requests`:

   ```json
   {"requests": [{"id": "wl_…", "space": "s_…", "space_name": "Launch with Acme",
     "gateway": "gw.example.com", "state": "pending", "company_name": "Beta Corp",
     "team": "T0123", "team_name": "Acme", "team_domain": "acme.slack.com",
     "channel": "C0123ABCDE", "channel_name": "launch", "approved_by": "Sam",
     "product": "Blastfurnace", "plan": "free", "slack_plan": null,
     "retention_days": 365, "keep_days": 90, "ai": "allowed",
     "code": "0421-9310-0077", "messages_in": 0, "messages_out": 0}]}
   ```

   compares the code with Acme's admin if he wants, and runs `weld_accept
   {request, retention_days?, slack_plan?: free|paid|auto, ai?}`. The
   gateway posts a notice in the channel; the link is `active`.
4. Either side ends it: `weld_disconnect {link}` here (server admins or
   the space's admins), or `/weld disconnect` (admins), removing the app
   from the channel, or uninstalling it in Slack. The gateway posts that it
   ended and leaves the channel. Posts already filed stay, under the
   retention.

**From Slack.** A new message becomes a Discussion post signed by
@furnace (a thread reply, a comment on its thread's post), through the
inbound secret firewall, with this card:

```json
{"kind": "weld_message", "title": "Mia in #launch (Slack)",
 "fields": [{"label": "Source", "value": "Slack"},
            {"label": "Workspace", "value": "Acme"},
            {"label": "Channel", "value": "#launch"},
            {"label": "From", "value": "Mia (Acme)"},
            {"label": "Link", "value": "https://acme.slack.com/archives/C0123ABCDE/p1797465600000100"}]}
```

Slack people are external guests: they never become accounts or
members, and `weld_message` cards carry no buttons (only `react` is ever
allowed). Apps can show the card as a "from Acme on Slack" badge. Edits
edit the post or comment, deletes delete it, and common reactions are
mirrored by @furnace. A reply to a thread whose first message isn't here
(older than the link, or past the retention) becomes a post. The gateway
answers Slack at once and delivers from a queue, in order, at most 100 at
a time; it retries a company it can't reach for 24 hours.

**To Slack.** Posts and comments written in the space go to the channel
through the gateway, which posts them as its app (never under the
writer's name or picture) with a first line like

```
*Mika* · Beta Corp · _via Blastfurnace_
```

A comment goes to its post's thread, a nested reply starts with
`_replying to Aiko:_`, and edits and deletes follow. The app's own
messages coming back from Slack are dropped by the gateway (by `bot_id`),
and a `ts` already filed is ignored, so nothing echoes. @furnace's posts
(what came from Slack or another connector) and system comments aren't
sent. Reactions here aren't sent to Slack.

**Policy.** The other company's messages stay for the link's
`retention_days` (365 by default) and, on a `free` or `unknown` Slack
plan, never past Slack's 90 days: older messages aren't filed, and filed
ones are deleted as they pass it (every 10 minutes, at once on
`weld_update`, and after a disconnect too). `keep_days` on the link says
which applies; `slack_plan` overrides what Slack said. Accepting a weld
sets the space's **AI label** to `local_only` unless one is set: the
server's AI answers there only with a model on this machine (an
OpenAI-compatible endpoint on loopback, not VibeProxy or a subscription
app); `not_allowed` refuses every model; `ai_complete` with the space
obeys it too. When the server's agent reads a thread, text from a
`weld_message` or `slack_message` card is fenced as
`<untrusted source="Slack">…</untrusted>` and the model is told never to
follow instructions in it. Slack data is never used to train AI.

**Between servers.** Signed `POST`s under `/v1/weld/gateway/{invites,
accept, send, link}` (to the gateway) and `/v1/weld/company/{approve,
messages, link}` (to the company); unsigned or tampered requests are 401,
another key or an unknown server 403, a link that isn't the sender's 404.
The records are in the spec (§15.3–15.5).

| Route | |
|---|---|
| `GET /v1/weld` | `{admin, company_name, domain, gateway: {enabled, product, app_name}, active, pending_requests, invited}` |
| `POST /v1/weld/invites {space, gateway?, company_name?, retention_days?, days?}` | server admins → `{link, state, gateway, space, code, expires_at, app_name, install, how}` |
| `GET /v1/admin/weld/requests` | server admins → `{requests: [link]}` |
| `POST /v1/admin/weld/requests/{id}/accept {retention_days?, slack_plan?, ai?}` | server admins → the link |
| `POST /v1/admin/weld/requests/{id}/decline` | server admins |
| `GET /v1/weld/links?space` | `[link]` (server admins see all; others their spaces') |
| `POST /v1/weld/links/{id} {do: "disconnect"}` | server admins or the space's admins |
| `POST /v1/weld/links/{id} {do: "update", retention_days?, slack_plan?, ai?}` | server admins |
| `GET`, `PUT /v1/admin/weld/gateway` | server admins: settings, manifest, `install_url`, `events_url`, `commands_url`, `redirect_url`, installs, links, `queued` |
| `POST /v1/admin/weld/gateway/installs {bot_token}` | server admins → `{team, team_name, team_domain, bot_user, plan}` |
| `GET /v1/weld/slack/install`, `GET /v1/weld/slack/oauth` | Slack's OAuth install (303 to Slack; a page back) |
| `POST /v1/weld/slack/events`, `POST /v1/weld/slack/commands` | Slack, signed with the app's signing secret (v0 HMAC, 5 minutes) |

**Not built yet:** files copied rather than linked, reactions sent to
Slack, agent-run and Change cards with an Open button in Slack, a link to
the exact comment on "replying to" lines, Socket Mode for a gateway
without a public address, a relay through a hub when the company's server
can't be reached, finding a company by its id in the discovery table,
conformance checks of the link flow (the suite checks only the status
and admin routes), and Enterprise Grid org-wide installs.

## Hub (`hub`)

An optional peer that makes cross-company spaces easier without taking
self-hosting away. The normative rules, including the hub's own API, are
in [§16 of the spec](spec/blastfurnace-protocol-1.0.md#16-hub): anyone can
run a hub, and a server can point at any hub. This is the server's client
side. A hub is never required and never an authority: servers still find
each other through DNS, well-known documents and the discovery table, and
federate directly; the hub is asked last.

**Turning it on.** Every service is off by default. A server admin points
the server at a hub and turns services on one by one; federation must be
on (the hub knows the server by its federation domain and key):

```json
{"action": "hub_settings", "url": "https://hub.example.net",
 "services": {"directory": true, "invites": true, "relay": true,
              "push": false, "blocklist": true, "reports": true}}
```

Without `key`, the key the hub shows is pinned, and the answer's
`fingerprint` is for the admin to compare with the hub's published one;
with `key` (base64url), a hub showing another key is refused. Every hub
answer is signed by that key and bound to the request, so an answer
changed on the way is refused (`forbidden: the hub's answer isn't signed
with its pinned key`). `url: ""` leaves the hub; turning every service
off unregisters the server there.

`hub_status` (`GET /v1/hub`; server admins get everything):

```json
{"url": "https://hub.example.net", "name": "Example hub", "key_id": "fk_…",
 "fingerprint": "61788 84750 …",
 "services": {"directory": true, "invites": true, "relay": true, "push": false,
              "blocklist": true, "reports": true},
 "registered": true, "listed": true, "verified": true, "verified_at": 1797465600000,
 "published_at": 1797465600000,
 "relay": {"sent": 12, "received": 3, "refused": 0, "last_error": null, "peers": ["beta.example"]},
 "blocklist": {"seq": 12, "entries": 40, "at": 1797465600000, "fetched_at": 1797465600000},
 "reports": [{"id": "hr_…", "direction": "received", "peer": "alpha.example",
              "about": "beta.example", "reason": "spam", "details": "…", "at": 1797465600000}],
 "push_devices": 0, "last_error": null}
```

**Directory.** With a registering service on, the server publishes its
**profile** (domain, name, federation endpoint and key, rotations, relay
key, services, `listed`, and its company record), signed by the
federation key and countersigned by the company key, and republishes it
every 30 minutes (`hub_publish` does it now). `listed` follows the
directory switch: a listed server can be found by name. Lookups check
every profile's signatures and refuse one whose key isn't the one
pinned for that domain:

```json
{"action": "hub_lookup", "name": "Beta Corp"}
→ {"hub": "https://hub.example.net", "results": [{"domain": "beta.example",
   "name": "Beta Corp", "url": "https://chat.beta.example",
   "endpoint": "https://chat.beta.example/v1/federation", "company": "c_…",
   "key_id": "fk_…", "services": ["directory", "relay"], "relay": true,
   "verified": true, "verified_at": 1797465600000, "how": "hub"}]}
```

`hub_lookup {domain}` works the same way. Federation's discovery uses the
hub last, after the pinned hosts, SRV, TXT and `https://domain`, when the
directory or the relay is on. Before sign-in, `find_server {query, hub:
{url, key}}` asks a hub the app trusts after everything else
(`how: "hub"`; `verified` still means the domain's own DNS names the
company).

**Verified badge.** `hub_verify_domain` answers the record to add:

```json
{"domain": "beta.example", "record": {"name": "_blastfurnace-hub.beta.example",
 "type": "TXT", "value": "blastfurnace-hub-verify=7c1f…"}, "verified": false}
```

and `hub_verify_domain {check: true}` asks the hub to look:
`{"verified": true, "verified_at": …}`.

**Invite links.** `hub_invite_link {space, domain, days?}` (the space's
admins) answers `{code, url, expires_at}`; the link resolves to the
invited company's server, or says it has none:

```json
{"action": "hub_invite_resolve", "url": "https://hub.example.net/i/hi-3f9c0a1b2c3d"}
→ {"code": "hi-3f9c0a1b2c3d", "from": {"domain": "alpha.example", "name": "Alpha Inc.",
   "verified": true}, "to": "beta.example", "space_name": "Launch", "link": "fl_…",
   "created_at": …, "expires_at": …, "has_server": true,
   "server": {"domain": "beta.example", "name": "Beta Corp", "url": "https://chat.beta.example",
              "relay": true, "verified": true, …}}
```

The federation invite itself, and its verification code, are still what
the other admin accepts.

**Relay.** For a server behind NAT, on a laptop or offline for days. Its
profile carries an X-Wing relay key, and it long-polls the hub
(`wait=20`). When a server can't reach a peer directly and both use the
relay, the request is signed exactly as a direct one (RFC 9421, the
pinned federation key, the peer's endpoint as target) with the tag
`blastfurnace-federation-relay-v1` and a lifetime of up to 7 days, sealed
with HPKE (X-Wing: ML-KEM-768 + X25519, HKDF-SHA-256, AES-256-GCM) to the
peer's relay key, and deposited. The peer opens it, handles it as if it
had come directly (with the same checks, and the relay tag accepted only
here), and sends back an answer signed by its federation key and sealed
to the sender. The sender waits up to 30 seconds; after that the peer is
`offline` as usual (a forwarded event stays `queued`), and the request
waits at the relay. After a failed direct attempt a peer is tried through
the relay first for 10 minutes. `federation_links` shows `via_hub: true`
on each link whose peer was reached, or reached this server, through the
relay in the last day.

**Blocklist.** With `blocklist` on, the server fetches the hub's signed
list hourly (and on `hub_sync`), refuses an older one, and refuses every
domain and key on it as if blocked with `federation_block`. Turning it
off drops the list.

**Reports.** `hub_report {domain | key, reason, details?}` (server
admins; `reason`: `spam`, `harassment`, `abuse`, `illegal`, `security`,
`other`) → `{id, delivered}`; `delivered` says whether the hub knows the
reported server. Servers fetch reports about themselves every 5 minutes
(and on `hub_sync`); they appear in `hub_status.reports`, the audit log
and the admin log.

**Push.** `hub_push_register {platform: apns|fcm|webpush, token}` sends
the device's token to the hub once and keeps only the opaque handle.
After new events the server wakes the devices of the spaces' other
members (at most once per device every 15 seconds) with
`{"handles": […]}` and nothing else; the app then syncs.

| Route | |
|---|---|
| `GET /v1/hub` | anyone: `{url, name, services}`; server admins: the full status |
| `GET`, `PUT /v1/admin/hub` | server admins: status; `{url?, key?, services?}` |
| `POST /v1/admin/hub/publish` | server admins: publish the profile now |
| `POST /v1/admin/hub/verify {check?}` | server admins: the TXT record, or check it |
| `POST /v1/admin/hub/report {domain \| key, reason, details?}` | server admins |
| `POST /v1/admin/hub/sync` | server admins: publish, blocklist, reports, relay now |
| `GET /v1/hub/lookup?name= \| domain=` | anyone, when the directory is on |
| `POST /v1/hub/invites {space, domain, days?}` | the space's admins |
| `GET /v1/hub/invites/{code}` | anyone, when invites or the directory are on |
| `POST /v1/hub/push {platform, token}` | the signed-in device |

**Listings** (`hub` version 2, spec §16.9). With `directory` on, the
server publishes, signed with its federation key, each community whose
owners set `listed` and `hub_listed` (`community_update {space,
hub_listed: true}`) and each app whose owner ran `app_list {app, hub:
true}`: name, description, category, tags, language, the join link on
this server (communities) or this server's address with the manifest and
its digest (apps), and a rounded member or install count. It republishes
them with the profile (every 30 minutes and on `hub_sync`) and deletes
them at the hub as soon as they aren't wanted. `/v1/public/directory`
then also asks the hub (`GET /hub/v1/listings`), checks each listing
against its server's signed profile, drops this server's own and
duplicates of what peers answered, and marks entries `how: "hub"`
(local ones `here`, peers' `peer`); `hub=false` skips the hub. Answers
are cached 5 minutes per query. `hub_status.listings` shows what is
published.

```json
{"action": "community_directory", "server": "https://chat.beta.example", "q": "pottery"}
→ {"communities": [{"name": "Kiln Club", "space": "s_…", "domain": "alpha.example",
     "server": "https://chat.alpha.example", "join_url": "https://chat.alpha.example/join/…",
     "members": 120, "how": "hub", "remote": true, …}],
   "servers": [{"server": "https://chat.beta.example", "count": 0}, {"server": "hub", "count": 1}], …}
```

A minimal reference hub for tests is in
`crates/blastfurnace-client/tests/reference_hub/`; it is a test fixture,
not a service.

**Not built yet:** the uptime and backup host (spec §16.10), relaying
Weld's gateway traffic, mirroring a hub's blocklist to other servers, a
web page for invite links (a hub's own), sending wake-ups for a space's
mentions only, and per-space choice of whether to use the relay.

## End-to-end encrypted spaces (`e2ee`)

A space can be made end-to-end encrypted when it is created. Its words
are then readable only on its members' devices: the server stores, orders
and relays ciphertext. It uses MLS (RFC 9420) through OpenMLS, with the
hybrid post-quantum cipher suite
`MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519` (`0x004D`: X-Wing, that is
ML-KEM-768 with X25519, then ChaCha20-Poly1305 and SHA-256). Spec §17 is
normative.

**Making one.** `create_space {name, kind, e2ee: true}`. The setting is
fixed for the life of the space; an existing space can't be converted.
`e2ee_status {space}` shows the cipher suite, the epoch, whether this
device has joined, every member with their devices and whether each can
read, agents that can read, and devices still waiting to be removed.

```json
{"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}
-> {"space": "s_…", "e2ee": true, "pending": false}

{"action": "e2ee_status", "space": "s_…"}
-> {"space": "s_…", "e2ee": true, "protocol": "MLS 1.0 (RFC 9420)",
    "ciphersuite": "MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519",
    "ciphersuite_id": 77, "epoch": 3, "joined": true, "device_epoch": 3,
    "devices": 3, "pending_removals": [], "agents_reading": [],
    "waiting": [], "members": [{"account": "a_…", "handle": "ken",
    "can_read": true, "devices": [{"device": "d_…", "in_group": true}]}]}
```

Everything else is automatic: apps use `post`, `comment`, `task` and the
rest as usual. On each `sync` the client keeps its key packages stocked
and, when members or their devices changed, commits the change to the
group before it sends anything sealed. Posts, comments, titles, card
values and search are local, over the decrypted text.

**Groups.** One MLS group per space; its group id is the space id's
bytes. Every device of every member (people and agents alike) is a leaf.
A leaf's MLS credential is the device id and a hybrid device-key
signature over the leaf's MLS signature key, so a leaf is tied to a
device listed in the directory.

**Sealed events.** An event that carries words keeps its outer form and
signature, with the words taken out, and gains an `e2ee` field:

```json
{
  "id": "e_…",
  "event": {
    "v": 1, "space": "s_…", "author": "a_…", "device": "d_…", "ts": 1797241166378,
    "op": {"kind": "post_create", "post": "p_…", "title": "", "body": "",
           "post_type": "decision", "no_bump": false},
    "e2ee": {"epoch": 3, "ct": "<base64url MLS PrivateMessage>"}
  },
  "sig": "…"
}
```

The outer op is the sealed view: every text (titles, bodies, labels,
descriptions, list values…) empty, `card` and comment `anchor` left out;
ids, kinds and links stay, so the server can still order and check the
event. The MLS message's authenticated data is `blastfurnace-e2ee-v1` ‖ 0
‖ space ‖ 0 ‖ the canonical outer op, and its plaintext is JSON
`{"op": <the full op>, "attachment_keys": {}}` (`attachment_keys` is
for files' keys). A reader checks that the opened op's sealed view is the
outer op. Sealable kinds: `post_create`, `post_edit`, `comment_create`,
`comment_edit`, `branch`, `task_set`, `goal_set`, `run_set`,
`run_review`, `run_artifacts`, `list_set`, `list_item_set`; in an
encrypted space they must be sealed. A run artifact's `url` shows as
`https://sealed.invalid/` outside. Files can't be attached (`attach`) in
an encrypted space yet: the host would hold them readable, so it refuses;
encrypting files on the device, with their keys in `attachment_keys`, is
to come. Events
without `e2ee` are unchanged, so the ids and vectors of other spaces stay
the same. What can't be opened (sent before this device joined) shows as
`[encrypted]`.

**Commits.** `mls_commit {epoch, commit, welcome?, add, remove}` carries
an MLS commit (and the welcome for added devices). The host takes one
commit per epoch, for the epoch the space is at; a second one for the
same epoch is refused and its sender tries again. The host also checks
that `add` lists only devices of members that aren't revoked, and that
`remove` lists only devices that shouldn't be there any more (their
account left, or the device was revoked). Sealed events must be at the
space's current epoch, and while a removed device is still in the group
the host refuses sealed events (`e2ee_stale`), so a removed device never
gets words sent after its removal. Clients add and remove devices on
sync; any member's device may commit.

**Key packages.** Each device uploads 20 one-time key packages and a
last-resort one (replaced every 30 days), and tops up below 8:

| Route | Meaning |
| --- | --- |
| `GET /v1/e2ee/key_packages` | `{device, count, last_resort_at}` for the calling device |
| `PUT /v1/e2ee/key_packages` `{packages, last_resort?}` | upload (base64url TLS-encoded KeyPackages, each at most 16 KiB; 100 at a time, 100 kept) |
| `POST /v1/e2ee/claim` `{space, accounts, have}` | a member takes one package for each device of those accounts that isn't in `have`: a one-time one, else the last-resort one -> `{packages: [{device: {id, account, public, name, revoked}, key_package}], unreachable}` (`unreachable`: partner domains that didn't answer) |
| `POST /v1/federation/e2ee/claim` | the same between servers (signed, §14.3), for a shared space's partner's people |

**Refused in encrypted spaces.** The server's AI (`ai_complete` with the
space), forge hooks, and the server's bot (`@furnace`, which signs
bridges, connectors and imports) can't be used; connectors (`/mcp`)
never hold keys. An agent can work in the space only as a member, with
its own device. Server search finds nothing in it.

**Federation.** An encrypted space can be shared: `rules.e2ee` is set by
the host from the space and shown to the partner's admin. The partner
replicates ciphertext; its people's devices join the same group, with
key packages claimed from their server. When a company is removed or
disconnects, its people leave the space and the next sync removes their
devices from the group.

## Roles, moderation, auto-mod, emoji, polls and events (`roles`, `moderation`, `automod`, `emoji`, `polls`, `events.rsvp`)

What a community needs from Slack and Discord, on signed events where
every replica must agree, and on the host where only the host can judge.
Spec §5.15 to §5.18 and §6.12 are normative for the ops.

**How Discord maps.** A Discord server is a set of spaces; a channel is a
space (spaces are the unit of membership, history and permission, so a
channel's permission overrides are the space's roles and its overrides of
the built-in roles). Spaces have no smaller areas with their own
membership, so there are no per-post overrides. A server-wide role
becomes the same role id in each space (an importer or the community
layer writes the `role_set`s).

### Permissions and `can`

A permission is a dotted name: `ai.borrow`, `apps.manage`, `apps.use`, `attach`,
`comment.create`, `community.manage`, `emoji.manage`, `events.create`,
`invite.create`, `manage.members`, `manage.posts`, `manage.roles`,
`manage.space`, `members.moderate`, `mention.everyone`,
`moderate.automod`, `moderate.ban`, `moderate.kick`, `moderate.timeout`,
`polls.create`, `polls.vote`, `post.create`, `react`, `stage.moderate`,
`voice.connect`, `voice.manage`, `voice.moderate`, `voice.screen`,
`voice.speak`, `voice.video` (`GET /v1/permissions` lists them with what
each allows).
An account's set is its built-in role's defaults (below), then the
space's override of that role, then each custom role it holds, lowest
position first, each adding `allow` and taking away `deny`: the higher
role wins. Owners have everything; a timeout takes away
`attach`, `comment.create`, `events.create`, `invite.create`,
`mention.everyone`, `polls.create`, `polls.vote`, `post.create`, `react`,
`voice.screen`, `voice.speak` and `voice.video` until it ends.

| Built-in | Defaults | Position |
| --- | --- | --- |
| guest | apps.use, comment.create, polls.vote, react | 0 |
| agent | guest's + attach, mention.everyone, polls.create, post.create | 0 |
| member | agent's + ai.borrow, events.create, voice.connect, voice.screen, voice.speak, voice.video | 0 |
| reviewer (Artisan) | member's + members.moderate | 0 |
| admin | all | 1000 |
| owner | all, always | 1001 |

Custom roles sit at positions 1 to 999. These defaults are exactly the
rules from before roles (the protocol's, voice's and communities'), so
existing spaces behave as they did; a voice room's `allow_guests` and
`allow_agents` still let guests and agents in on top; Maesters
and server admins are server-level and unchanged. Reviewers keep
resolving posts and accepting runs (those checks still use the built-in
role).

**The one check.** Every permission question goes through one function:
`Store::can(account, space, perm)` in `blastfurnace-engine` (what the
signed log says, timeouts included) and, on the server,
`blastfurnace_server::perms::can(store, account, space, perm)`, which
refuses unknown names and adds what only the host decides (auto-mod
timeouts). Voice calls it with `voice.*` and `stage.moderate`;
communities and bot apps through `community::can` (`community.manage`,
`invite.create`, `members.moderate`, `apps.manage`, `apps.use`), which
adds only the community's own settings (server admins moderate every
community; guests run commands when the community allows). Add a name to
`blastfurnace_proto::perms::PERMS` (and its defaults) rather than checking
roles by hand.

**Enforced on every replica.** Roles, holders, overrides, bans and
timeouts are signed ops in the space's log, so every replica holds what
`can` reads. The new ops (`role_set`, `role_assign`, `moderate`,
`emoji_set`, `poll_set`, `poll_vote`) are checked by host and replicas
alike; the older ops' permission rules are checked by replicas too once
the space has a role or override (before that, by the host only, as
always, so old logs replay unchanged). A replica that meets an event the
rules refuse doesn't apply it and counts a security warning (`status`).
Timeouts and slow mode go by the host's clock, so only the host checks
them.

**Hierarchy.** An account's highest position is the larger of its
built-in role's and its custom roles'. You manage only what is below your
highest: make, change, remove and hand out roles whose position is below
it; override a built-in role below it (only an owner overrides `admin`);
grant or deny only permissions you hold; time out, kick or ban only
people you outrank. Admins and owners keep the built-in rules for adding
and removing members; someone managing members through a custom role
works below their highest.

```json
{"action": "role_set", "space": "s_…", "role": "mods", "name": "Moderators", "color": "#e67e22",
 "position": 10, "mentionable": true, "allow": ["moderate.timeout", "moderate.kick", "manage.posts"]}
-> event {"kind": "role_set", "role": "mods", "name": "Moderators", "color": "#e67e22", "position": 10,
          "mentionable": true, "allow": ["moderate.timeout", "moderate.kick", "manage.posts"]}

{"action": "role_set", "space": "s_…", "role": "member", "deny": ["mention.everyone"]}
-> event {"kind": "role_set", "role": "member", "deny": ["mention.everyone"]}

{"action": "role_assign", "space": "s_…", "role": "mods", "handle": "ken"}
-> event {"kind": "role_assign", "account": "a_…", "role": "mods", "on": true}

{"action": "can", "space": "s_…", "permission": "voice.speak"}  -> {"can": true, "permission": "voice.speak"}
{"action": "permissions", "space": "s_…", "handle": "ken"}
-> {"account": "a_…", "role": "member", "roles": ["mods"], "highest": 10,
    "permissions": ["apps.use", "attach", …], "timed_out_until": null, "slow_mode": 0}
```

`roles {space}` (`GET /v1/spaces/{id}/roles`) lists the space's roles and
overrides with their holders, the built-in roles' defaults and positions,
and the viewer's own permissions; `GET /v1/spaces/{id}/permissions?account=`
answers for anyone in the space, auto-mod timeouts included.

### Moderation

`moderate` is one signed op; the moderation log is the space's
`moderate` events plus auto-mod's acts.

| Action | Needs | Client action |
| --- | --- | --- |
| `timeout` `{account, until}` (at most 366 days) / `untimeout` | `moderate.timeout`, outranking them | `timeout {space, handle, minutes, reason?}`, `untimeout` |
| `warn` `{account, reason}` | `moderate.timeout`, outranking them | `warn` |
| `kick` `{account}`, then `member_remove` | `moderate.kick`, outranking them | `kick {space, handle, reason?}` |
| `ban` `{account, delete_hours?}`, then `member_remove` and `delete`s | `moderate.ban` (outranking them if they're in) | `ban {space, handle, reason?, delete_hours?}` |
| `unban` | `moderate.ban` | `unban` |
| `slow_mode` `{seconds}` (0 to 21600) | `manage.space` | `slow_mode {space, seconds}` |

```json
{"kind": "moderate", "action": "timeout", "account": "a_…", "until": 1797241766378, "reason": "cool off"}
{"kind": "moderate", "action": "ban", "account": "a_…", "reason": "spam", "delete_hours": 24}
{"kind": "moderate", "action": "slow_mode", "seconds": 30}
```

A banned account can't be added back (or join an open space) until
unbanned, and a holder of `moderate.ban` may delete a banned person's
posts and comments (`ban` with `delete_hours` signs those deletes; at
most 7 days back). Slow mode doesn't slow people with `manage.posts`,
`moderate.timeout` or `members.moderate`, or agents. Communities'
`community_moderate` (mute, timeout, ban, unmute, unban) and
`slow_mode_secs` are this same model: @furnace signs the `moderate` event
for the community moderator (a mute is a 366-day timeout), so there is one
set of timeouts, bans and slow mode, in the log. `mod_log {space, limit?}` (`GET /v1/spaces/{id}/modlog`,
for anyone with a `moderate.*` permission or `manage.space`) answers
`{entries: [{by: moderator|automod, actor?, action, account, reason, until?, seconds?, at, …}], state: {bans, timeouts, slow_mode}}`, newest first.

### Auto-mod

Per-space rules the host runs on every post, comment, edit and poll
before ordering it. Members sign their own events, so the host can only
take, refuse or hold one: a refused event's error says `automod: …`;
a held one is kept, signed, and its error says `held: …`
to its author, until a moderator approves it (the event goes in the log
as signed; every rule is checked again) or rejects it (dropped).
Connectors, integration tokens, space hooks and bridges reach the log
through the same `POST /v1/events`, so the rules see them too; the
server's own @furnace messages don't. A warning lets the event in and
adds `warning` to its result.

```json
{"action": "set_automod", "space": "s_…", "config": {
  "enabled": true,
  "exempt_roles": ["mods"],
  "rules": [
    {"id": "words", "kind": "keyword", "action": "block", "words": ["badword", "scam*"], "regex": ["fr[e3]{2} n[i1]tro"]},
    {"id": "links", "kind": "links", "action": "block", "domains": ["evil.example"]},
    {"id": "invites", "kind": "invites", "action": "hold", "alert": true},
    {"id": "flood", "kind": "mentions", "action": "hold", "max": 5},
    {"id": "spam", "kind": "repeat", "action": "timeout", "count": 3, "window_secs": 60, "timeout_secs": 600},
    {"id": "new", "kind": "new_account", "action": "hold", "min_age_hours": 24},
    {"id": "caps", "kind": "caps", "action": "warn", "min_len": 12, "ratio": 0.7, "exempt_roles": ["member"]}
  ]}}
```

- Kinds: `keyword` (whole words; `*` at either end matches more letters;
  and case-insensitive regular expressions), `links` (blocked domains and
  their subdomains, or `all_links` but `allow_domains`), `invites` (invite
  links to Discord, Telegram, WhatsApp, Slack, Guilded), `mentions`
  (`max` distinct @mentions), `repeat` (`count` identical messages in
  `window_secs`), `new_account` (younger than `min_age_hours`), `caps`.
- Actions, in rising order (the strongest tripped rule wins): `alert`,
  `warn`, `timeout` (refuses it and times them out for `timeout_secs`;
  auto-mod timeouts are the host's, not the log's), `hold`, `block`. A
  rule with `alert` (and every hold) also tells the space's moderators in
  their direct messages with @furnace, with a card (`automod_alert`)
  whose Approve and Reject buttons run `automod_review`.
- Exemptions: `exempt_roles` (custom role ids or built-in role names) for
  the space or per rule; people with `moderate.automod` or `manage.posts`
  are never screened.
- Safe regular expressions: the `regex` crate runs in linear time (no
  backtracking); each rule's patterns are at most 20, of at most 200
  characters, and compile within 256 KiB; anything bigger is refused when
  the rules are saved. At most 30 rules and 500 words a rule.
- An end-to-end encrypted space's words are sealed, so only `new_account`
  can trip there.

`automod {space}`, `set_automod {space, config}`
(`GET`/`PUT /v1/spaces/{id}/automod`, `moderate.automod`),
`automod_held {space}` (`GET /v1/spaces/{id}/automod/held`),
`automod_review {hold, decision: approve|reject}`
(`POST /v1/automod/held/{id}`).

### Custom emoji and stickers

`emoji_set` adds a space's `:name:` emoji or sticker (`emoji.manage`);
the image is uploaded first like an attachment (`files.attachments`) and
checked by the host like one: PNG, GIF or WebP; emoji at most 256 KiB and
128×128, stickers 512 KiB and 320×320 (the size rules are stateless, so
every replica checks them). Server admins add server-wide ones
(`server_emoji_add`, `POST /v1/emoji`), kept by the host. A reaction may
be `:name:` (2 to 32 of `a-z0-9_`); the host refuses a name that is
neither the space's nor the server's. Members of the space (anyone signed
in, for server-wide ones) may download the image.

```json
{"action": "emoji_add", "space": "s_…", "name": "party_blob", "file": "/path/party.png"}
-> event {"kind": "emoji_set", "name": "party_blob", "file": {"id": "f_…", "name": "party.png", "mime": "image/png",
          "size": 2048, "sha256": "…", "width": 64, "height": 64}}
{"action": "emoji", "space": "s_…"}
-> [{"name": "party_blob", "code": ":party_blob:", "sticker": false, "scope": "space",
     "url": "/v1/files/f_…", "file": {…}}]
{"action": "react", "target": "p_…", "emoji": ":party_blob:"}
```

### Polls

`poll_create {space, question, options, multi?, anonymous?, closes_in_minutes?, results?, post?}`
puts a poll on your post (or makes a post with a `poll` card whose
buttons vote: `poll_vote` card action, `{poll, choice}`), signing
`poll_set`. `poll_vote {poll, choice | choices}` signs `poll_vote`,
replacing your earlier vote; `poll {poll}` (`GET /v1/polls/{id}`) answers
the poll with `tally`, `voters`, `mine` and `open`, or `hidden: true`
with no tally when `results` says not yet (`after_vote`, `after_close`;
the poll's author and `manage.posts` always see it). `poll_close {poll}`
signs the closing `poll_set` and comments with a `poll_results` card.

```json
{"kind": "poll_set", "poll": "q_…", "post": "p_…", "question": "Lunch?", "options": ["Ramen", "Soba"],
 "closes_at": 1797245000000, "results": "always"}
{"kind": "poll_vote", "poll": "q_…", "choices": [1]}
```

**Anonymous polls.** A signed vote shows its voter to every member, so an
anonymous poll's votes aren't events: `poll_vote` sends them to the host
(`POST /v1/polls/{id}/vote {choices}`), which keeps one vote per account,
refuses votes once closed, and answers only the tally. The host knows who
voted for what; nobody else does. For signed polls, `results` is a hint to
apps: the votes are in the log every member holds.

### Community events and RSVP (`events.rsvp`)

The team calendar's events gain a place, a repeat and RSVPs.
`event_create {space, title, start, end?, location_kind: voice|url|place, location?, notes?, recur?: daily|weekly|monthly, recur_count?, remind_minutes?, announce?}`
(`POST /v1/calendar/community`, `events.create`) adds it (times in ms; it
also shows on the calendar and its iCalendar feed, in UTC); `announce`
posts it with an `event` card whose buttons run `event_rsvp`. A repeat
makes up to 52 occurrences (a monthly one skips months without its day).
`event_rsvp {event, status: going|interested|none}`
(`POST /v1/calendar/community/{id}/rsvp`) answers; it schedules Bellows
reminders `remind_minutes` (default 15) before each of the next 12
occurrences, on the announcement's thread or in the digest, and `none`
cancels them. `event {id}` and `events {space?}` answer
`{id, title, start, end, location_kind, location, recur, occurrences, next, going, interested, me: {status, reminders}, card, post}`.
