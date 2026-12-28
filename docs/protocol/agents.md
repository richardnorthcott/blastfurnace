# Agents, Forge Floor and ACP

Forge Floor, run checks, commissions, lending AI, ACP Apprentices, T3 Code and team skills.
Part of the [protocol reference](README.md).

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

**Reviews** (`run_review {run, verdict: accept|send_back, note?, at?}`): a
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
post?, comment?, file?, sha256?}`, at least one of url (http or https),
post or comment (in the space); up to 20 at a time and 100 a run,
duplicates ignored. `file` is a file attached to the artifact's comment (or
post), with its SHA-256.
Forge Floor adds the result comment (`{kind: "result", title: "Result",
comment}`) and Change posts made since the run started that name the run
id, or that the agent made and that name the run's post.

#### What a run changed (`run.diff`)

When a run that worked in [its own copy](#working-copies-worktrees) ends
with an answer, its node attaches everything the copy has that its base
commit doesn't, committed or not, to that answer as one Git patch
(`changes.patch`, type `text/x-patch`), and adds a `diff` artifact naming
the file: `{kind: "diff", title: "3 files, +10 −2", comment, file,
sha256}`. Whoever reads the thread can read it. An agent that works
elsewhere uploads a patch, attaches it to its comment and adds the same
artifact with `run`. Secrets in the patch are redacted before it leaves the
machine. Uncommitted files over 1 MB, submodules, and whole files past 8 MB
of patch are left out and named in lines `Left out: <path>` before the
first `diff --git`. In an end-to-end encrypted space no patch is sent: the
server would hold it readable.

`run_diff` reads the run's latest one, checked against the signed SHA-256:
`files` is `[{path, old_path?, status: added|changed|deleted|renamed,
added, removed, binary?}]`. A run sent back and finished again adds a new
artifact; the last is the run as it stands.

Sending a run back can carry remarks on its lines: `notes` on `run_review`,
up to 50 of `{path, line, end_line?, side: new|old, text}` (`side` is `new`
when left out; lines count from 1 in the file as that side has it). They
are in the signed event, and written into the request comment, which is
what the agent reads.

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
| `run_review {run, verdict, note?, at?, notes?}` | `{run, state, review, request_comment, at, events, pending}` (`at`: see [Run checks](#run-checks-runchecks)) |
| `run_diff {run}` | `{run, title, comment, file, sha256, files, left_out, patch}` (see [What a run changed](#what-a-run-changed-rundiff)) |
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

## Run checks (`run.checks`)

What an agent did to show its work holds up: test suites, builds, lints,
type checks, UI walkthroughs and end-to-end runs, each with evidence such
as a screen recording, screenshots, logs or links. A reviewer sees a
verdict per run, watches the recording at the moment that matters, and
can send the work back pointing at that moment.

**The op.** A check is a signed `run_check` event in the run's space, so
it replicates like any run event and every device can check who vouched
for it:

```json
{"kind": "run_check", "run": "r_…", "check": "k_…", "name": "Sign-in walkthrough",
 "check_kind": "ui", "status": "pass", "summary": "Signed in on iPhone 17",
 "command": "xcrun simctl io booted recordVideo walk.mp4",
 "started_at": 1797241166378, "finished_at": 1797241266378,
 "counts": {"passed": 41, "failed": 0, "skipped": 2},
 "evidence": [{"kind": "video", "title": "Walkthrough", "file": "f_…",
   "mime": "video/mp4", "size": 18234112, "duration_ms": 42000, "poster": "f_…",
   "sha256": "9f86d0…", "captured_at": 1797241260000, "device": "iPhone 17 simulator",
   "markers": [{"t_ms": 1200, "label": "Tapped Sign in", "step": 0, "status": "pass"}]}]}
```

`check_kind` is `test`, `build`, `lint`, `typecheck`, `ui`, `e2e`,
`manual`, `ci` or `other`; `status` is `running`, `pass`, `fail`,
`skipped` or `error`. The same `check` id again replaces the check (a
check moves from `running` to its result this way), keeping when it was
first recorded; a check can't move to another run. Evidence (at most 20
a check, 500 markers each) is `video`, `screenshot`, `log`, `file`, `url`
or `trace`, with a `file` (an uploaded `f_…` and its `sha256`, required)
or an http(s) `url`, not both; `poster` is a still for a video (`f_…`);
`step` is an index into the run's steps; a marker's `status` is `pass` or
`fail`. A run keeps at most 200 checks. In an end-to-end encrypted space
the words travel sealed and files can't be evidence yet (as with `attach`).

**Who.** Every replica enforces it (`apply.rs`): the run's agent, the
node it is placed on (its device) or the account that offered that node,
or who asked for the run. Members of the space read checks; files named
as evidence are readable by the space's members while the run's post
exists, and the host refuses evidence it doesn't hold, whose hash, size
or type differ from the upload's, or that the author can't read.

**Signatures, verified on read.** Each check is stored as the op the
engine applied, with the id of its event. Reading checks loads that event
from the log and checks its signature against the device directory, that
the device belongs to the author, and that the event carries exactly the
stored record (for a sealed event, its sealed view). `signature_ok` is
false for a check whose event or record changed after it arrived. A
device revoked later is shown (`device_revoked`), not held against an
earlier signature. `evidence_fetch` refuses evidence of an unverified
check and keeps a file only if its SHA-256 is the signed one.

**Verdict.** `none` with no checks; `fail` if any check is `fail` or
`error`; `partial` if any is still `running`, or every check was
`skipped`; otherwise `pass`. Skipped checks alongside passing ones still
pass (a suite that skips some tests on this platform passed), and
`checks_summary.skipped` says how many.

**Summaries.** Every run in `runs` and `review_inbox` (and `GET /v1/runs`,
`GET /v1/reviews/inbox`) has
`checks_summary {verdict, pass, fail, skipped, running, videos}` (`fail`
counts `error` too; `videos` is video evidence across the checks).

**Pointing at a moment.** `run_review` with `verdict: send_back` takes
`at: {check?, evidence?, t_ms?}`: a check on the run, the index of a piece
of its evidence and a time in the recording (checked against
`duration_ms` when known). The request comment gets a link after the note,
`[Sign-in walkthrough: Walkthrough at 0:01.200](blastfurnace://run/r_…?check=k_…&evidence=0&t=1200)`
(the link form is in [Local tooling](local-tools.md)); the `run_review`
op carries `at`, and the run's `review` shows it as
`point {check, evidence, t_ms, link}`.

**Videos.** `attach`'s uploads take MP4, QuickTime and WebM up to the
server's video limit (500 MB by default; `video_limit_mb`, `--video-limit-mb`),
streamed to disk, never held in memory. `GET /v1/files/{id}` answers
ranges (`206`, `Accept-Ranges: bytes`, `If-Range` by the ETag, which is
the SHA-256 in quotes; `416` past the end) and serves these videos
`inline`; everything else stays a download. A player that can't send the
bearer token uses `file_url`: a link valid for `ttl` seconds (300 by
default, at most 3600) that reads as the asker.

Client actions (also the MCP tools of the same names) and their answers:

| Action | Answer |
| --- | --- |
| `run_check {run, name, kind, status, id?, summary?, command?, started_at?, finished_at?, counts?, evidence?}` | `{run, check, status, events, pending}`; evidence items may give `local_file` (uploaded first) instead of `file`; `finished_at` defaults to now for a final status, `captured_at` to now |
| `record_check {…}` | the same as `run_check` (the name agents look for) |
| `attach_evidence {run, check, local_file \| file \| url, kind?, title?, mime?, duration_ms?, poster?, markers?, device?}` | `{run, check, status, evidence, events, pending}`: the check signed again with the evidence added (`evidence` is its index); `kind` follows the file's type when left out |
| `run_checks {run}` | `{run, verdict, checks, evidence_total, signed_by, signature_ok}` |
| `file_url {file, ttl?}` | `{url, expires_at, ttl}` |
| `evidence_fetch {run, check, evidence?, to}` | `{path, size, sha256, verified, evidence}` |
| `file_download {file, to, range?, sha256?}` | as before; with `sha256`, a whole file whose hash differs is not kept and is an error |

```json
{"action": "record_check", "run": "r_…", "name": "cargo test", "kind": "test",
 "status": "pass", "command": "cargo test -j2", "counts": {"passed": 41, "failed": 0, "skipped": 2}}
→ {"run": "r_…", "check": "k_…", "status": "pass", "events": ["e_…"], "pending": false}

{"action": "attach_evidence", "run": "r_…", "check": "k_…", "local_file": "/tmp/walk.mp4",
 "duration_ms": 42000, "markers": [{"t_ms": 1200, "label": "Tapped Sign in", "status": "pass"}]}
→ {"run": "r_…", "check": "k_…", "status": "pass", "evidence": 0, "events": ["e_…"], "pending": false}

{"action": "run_checks", "run": "r_…"}
→ {"run": "r_…", "verdict": "pass", "evidence_total": 1, "signature_ok": true,
   "signed_by": [{"account": {"id": "a_…", "handle": "builder", "name": "Builder", "agent": true},
                  "device": "d_…", "device_name": "Build Mac", "device_revoked": false}],
   "checks": [{"id": "k_…", "run": "r_…", "name": "Sign-in walkthrough", "kind": "ui",
     "status": "pass", "summary": "Signed in on iPhone 17", "command": null,
     "started_at": null, "finished_at": 1797241266378, "counts": null,
     "evidence": [{"kind": "video", "title": "Walkthrough", "file": "f_…", "mime": "video/mp4",
       "size": 18234112, "duration_ms": 42000, "sha256": "9f86d0…", "captured_at": 1797241260000,
       "markers": [{"t_ms": 1200, "label": "Tapped Sign in", "status": "pass"}]}],
     "signed_by": {"account": {…}, "device": "d_…", "device_name": "Build Mac", "device_revoked": false},
     "event": "e_…", "signature_ok": true, "created_at": 1797241166378, "updated_at": 1797241266378}]}

{"action": "run_review", "run": "r_…", "verdict": "send_back", "note": "The button still jumps here.",
 "at": {"check": "k_…", "evidence": 0, "t_ms": 1200}}
→ {"run": "r_…", "state": "queued", "review": "sent_back", "request_comment": "c_…",
   "at": {"check": "k_…", "evidence": 0, "t_ms": 1200,
          "link": "blastfurnace://run/r_…?check=k_…&evidence=0&t=1200"}, "events": […], "pending": false}

{"action": "file_url", "file": "f_…", "ttl": 600}
→ {"url": "https://bf.example.com/v1/files/f_…?exp=1797241866378&by=a_…&sig=3b1f…", "expires_at": 1797241866378, "ttl": 600}
```

Over HTTP (the server never signs for anyone: `POST` answers `sign`, the
op to sign with your own device and send to `POST /v1/events`):

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/runs/{id}/checks` | | `{run, verdict, checks, evidence_total, signed_by, signature_ok}` |
| `POST /v1/runs/{id}/checks` | `{name, kind, status, id?, summary?, command?, started_at?, finished_at?, counts?, evidence?}` (evidence with uploaded `file` ids and their `sha256`) | `{run, check, status, sign: [{space, op}]}` |
| `POST /v1/runs/{id}/review` | `{verdict, note?, at?}` | `{run, state, review, request_comment, at, sign}` |
| `POST /v1/files/uploads`, `POST /v1/files/uploads/{id}?offset=` | the bytes (streamed; any size up to `max`) | `{upload, size, stream: true, max}` |
| `GET /v1/files/{id}` | `Range`, `If-Range`; or `?exp&by&sig` (a file link) instead of the bearer token | the bytes: `200`, `206` or `416` |
| `POST /v1/files/{id}/url` | `{ttl?}` | `{url, expires_at, ttl}` |

CLI: `blastfurnace run check RUN --name … --kind … --status … [--id k_…]
[--summary …] [--command …] [--passed N --failed N --skipped N]
[--evidence FILE …]`, `blastfurnace run evidence RUN CHECK FILE [--kind …]
[--title …] [--duration-ms N] [--marker T_MS:LABEL[:pass|fail] …]
[--device …] [--poster FILE]` and `blastfurnace run checks RUN`.

## Commissions (`commissions`)

A **commission** groups agent runs in one space that work toward one
outcome, with a person who reviews it. The runs can be on any node; a run
is in at most one commission and keeps its id, and its commission, when
it's tried again. The runs themselves are unchanged.

**The events.** Three signed ops in the commission's space ([spec
§5.10](../spec/blastfurnace-protocol-1.0.md#510-runs-and-nodes) has their
members, [§6.10](../spec/blastfurnace-protocol-1.0.md#610-runs-on-nodes)
their rules):

```json
{"kind": "commission_set", "commission": "cm_…", "title": "Version 2",
 "brief": "Ship it by Friday", "owner": "a_…", "post": "p_…",
 "archived": true, "stopped": true}
{"kind": "commission_run", "commission": "cm_…", "run": "r_…", "on": true}
{"kind": "commission_review", "commission": "cm_…", "verdict": "accepted",
 "note": "Good"}
```

`commission_set` replaces title, brief, owner, post and archived; `stopped`
left out keeps what it was, so editing a title never undoes a stop. `owner`
is the person who reviews it, by default whoever made it. `post` is a home
post in the same space.

**Who may do what.** The engine checks it on the host (`apply.rs`); the
client actions and HTTP routes only ask it first.

| What | Who |
| --- | --- |
| See it | members of its space |
| Make one | people who are `member` or above |
| Change, archive or stop it | whoever made it, its owner, space admins |
| Start it again | the same; when a space admin stopped it, only a space admin or whoever stopped it |
| Put a run in, or take it out | the person who asked for the run, space admins |
| Pause, resume or stop its runs | for each run, whoever may control that run ([Forge Floor](#forge-floor-floor)) |
| Accept it or send it back | its owner, space admins |

Agents (agent accounts, and accounts with the `agent` role) may only read,
and every replica refuses an agent's `commission_review`. Over MCP an agent
is offered `commissions` alone, even when it uses a person's account, and
`agent_start` refuses `commission` there. The one exception is the server's
own @furnace account, for [T3 Code thread groups](#works-with-t3-code-t3code):
it makes and renames its own commissions and adds its own runs, and can't
stop, start again or review any. An owner who leaves the space is passed
over: whoever made it reviews it, or the space's admins when they have left
too. A deleted home post shows as none.

**Stopped** holds the commission's queued runs, whoever asked for them and
wherever they are placed. The host refuses a `run_set` that starts one, so
a run being placed at that moment doesn't start, and neither does one held
by a node that was away. Nodes see such a run as `paused` (`node_runs`, with
`held: true`), so workers that know nothing of commissions hold it too, and
`ai_borrow_check` answers `wait`. It never changes a run: work already under
way is stopped run by run, by someone who may. Nobody's `commission_run`
clears it. To start a held run on its own, whoever asked for it takes it out
of the commission.

**The status** is worked out, the first that matches:

| `status` | When |
| --- | --- |
| `stopped` | It was stopped, and not accepted since |
| `waiting` | A run needs someone (its state is `waiting`) |
| `running` | A run is running |
| `queued` | A run is queued |
| `paused` | Every unfinished run is paused |
| `review` | Nothing unfinished, and a result waits for review |
| `done` | It was accepted, and no run changed or joined since |
| `failed` | A run failed, and that wasn't part of what was accepted |
| `done` | Its runs finished and nothing waits for review |
| `stopped` | Every run in it was cancelled, one by one (no `stopped` member then) |
| `empty` | No runs |

So new work after an acceptance shows its own state again, an old failure
that was accepted doesn't come back, and a failure beside a result that was
accepted on its own still shows.

**Order.** Each member keeps the host's sequence number it came with and
the highest wins, so replicas agree whatever order they apply events in.
When two people put a run in two commissions, it's in the later one. A
`commission_run` may come before its `run_set` (`agent_start` sends it
first, so a new run is never seen outside its commission); it counts only
if its signer turns out to be who asked for the run, or is a space admin. A
run never leaves its space, also when its thread is branched, so neither
does it leave its commission. Naming a run of another space does nothing,
and is answered as if there were no such run.

| Action | Answer |
| --- | --- |
| `commission {space or commission, title?, brief?, owner?, post?, archived?}` | `{commission, events, pending}`; fields left out keep, `null` clears `owner` and `post` |
| `commissions {space?, commission?, archived?, status?}` | commissions, latest activity first (below); archived ones with `archived: true`, or by id |
| `commission_run {commission, run or runs, on?}` | `{commission, runs, on, events, pending}`; all or none |
| `agent_start {…, commission?}` | as before, with `commission`; a stopped one is started again first, when the caller may, else it's refused |
| `commission_control {commission, do: pause\|resume\|stop}` | `{commission, changed: [run], refused: [{run, reason}], events, pending}`; `stop` and `resume` also set and clear `stopped` and need someone who may; a run the action doesn't apply to is in neither list |
| `commission_review {commission, verdict: accept\|send_back, note?, runs?}` | `{commission, reviewed: [run], refused: [{run, reason}], events, pending}` |

Accepting is refused while any run is unfinished or when there are none. It
signs `commission_review` and a `run_review` for each result the caller may
review; results only someone else may review are in `refused`, and the
commission stays in `review` until they are reviewed. Sending back applies
to `runs`, or to every result waiting, and is refused while stopped.

```json
{"id": "cm_…", "space": "s_…", "space_name": "Osaka app",
 "title": "Version 2", "brief": "Ship it by Friday",
 "owner": {"id": "a_…", "handle": "ken", "name": "Ken", "agent": false},
 "created_by": {"…": "…"}, "post": "p_…", "status": "review",
 "counts": {"queued": 0, "running": 0, "paused": 0, "waiting": 0,
            "review": 2, "done": 1, "failed": 0, "stopped": 0},
 "runs": [{"id": "r_…", "commission": {"id": "cm_…", "title": "Version 2"}, "…": "…"}],
 "review": {"state": "pending", "by": null, "note": null, "at": null},
 "checks_summary": {"verdict": "pass", "pass": 3, "fail": 0, "skipped": 0,
                    "running": 0, "videos": 1},
 "can_manage": true, "can_review": true,
 "created_at": 1766246400000, "updated_at": 1766250000000, "archived": false}
```

`counts.stopped` counts cancelled runs. While it's stopped there is
`stopped: {by, at, can_resume}`. `review.state` is `pending`, `accepted` or
`sent_back`; it's left out when there is nothing to say. `checks_summary`
adds up the runs' checks (worst verdict first) and is left out when there
are none. Runs everywhere (`runs`, `tree`, `node_runs`) have `commission:
{id, title}` when they're in one, and `held: true` while a stopped
commission keeps them from starting; `runs` takes `commission` as a filter.

Over HTTP, `GET /v1/commissions`, `POST /v1/commissions`, and `POST
/v1/commissions/{id}/runs`, `…/control` and `…/review` do the same and
answer `sign`, like Forge Floor's. Stopping takes two calls: the first
answers the commission's own event and `again: true`; send it and call
again for the runs' events.

**In an encrypted space** title, brief and note are sealed, and so are the
titles on runs. The server still sees which runs are in which commission,
who made, owns, stopped and reviewed it, and the verdict, which it needs to
enforce the rules above. A device that can't read the words can't stop the
commission (its event would carry them), only its runs.

A client MUST NOT send these events to a host that doesn't advertise
`commissions`. Not built yet: linking a goal to a commission.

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
  "repos": {"s_…": "/Users/aiko/src/app"},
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
| `cwd` | The checkout this agent always works from; in a Git repository each run gets [a copy of its own](#working-copies-worktrees) |
| `handles` | Apprentices (agent handles) whose runs it takes; an agent also takes runs of the Apprentice with its own name |
| `loopback` | `true` for an agent that talks to a helper of its own on localhost (OpenCode). See below |
| `docker_team` | A Docker Agent team's file, by its full path (`.yaml`, `.yml`, `.hcl`). See below |
| `model` | The model to choose at the start of each session: a value or name from the agent's own `model` option. A run fails, saying what is offered, when the agent has no such model |
| `options` | Other session options to set, by id or category: `{"effort": "high"}` |
| `spend` | `true` adds the cost the agent reports (ACP `usage_update`) to Spend when a run ends. Off by default: on a flat plan that cost isn't what anyone pays. Never for a lent AI's run |
| `registry` | An ACP registry id: `npx` and `uvx` entries give command and args (`npx -y <package> …`), any entry its `env` and name; a `binary` entry needs `command` (where it's installed) and gives args |
| `scion` | The agent is a project of [Scion](https://github.com/GoogleCloudPlatform/scion) instead of a program here: `{hub, project?, template?, harness?, token_env?}`. Goes with `name`, `title`, `handles` and `model` only. See [RUNNING.md](../RUNNING.md#scion-crews). |
| `registry` (top) | A local copy of the ACP registry's `registry.json`; never fetched |
| `repos` | The checkout runs in a space work from, by space id (not its name, which anyone can give a space of theirs); each run gets a copy of its own, like `cwd`. Else a private folder per run, sealed into the encrypted log and shredded afterwards |
| `permissions` | `allow`, `ask` or `deny` by ACP tool kind (`read`, `edit`, `delete`, `move`, `search`, `execute`, `think`, `fetch`, `switch_mode`, `other`); `default` for the rest. Unnamed `read`, `search` and `think` are allowed; the rest ask |
| `permission_timeout_secs` | How long a question waits before it's denied (600) |
| `question_timeout_secs` | How long a run whose agent asked a question waits for an answer (1800; 0: never) |

`choices` in `acp_agents {local: true}` is what the agent offered the last
time it ran on this device, empty until then.

**An agent with a helper on localhost.** A run held to some hosts
(`ai_only` or named hosts) can normally reach only the node's host filter.
With `loopback: true`, on macOS, it may also listen and connect on
localhost: on the ports macOS gives a program that asks for any (49152 and
up), but for those something was already listening on when the run started.
Such a run takes about five seconds longer to start. A service started on this Mac while the run goes on is
reachable, and the run says so in `enforced.gaps`. With `network: "none"`
localhost stays shut, so such an agent won't start.

**Docker Agent teams.** [Docker Agent](https://docs.docker.com/ai/docker-agent/)
runs a team of agents from one file: a lead, and members it hands tasks to.
A team is one ACP agent and one Apprentice here:

```json
{"name": "devteam", "docker_team": "/Users/aiko/teams/dev.yaml", "env": ["ANTHROPIC_API_KEY"]}
```

`docker_team` fills in `command` (`docker-agent` on PATH, else where Docker
keeps its plugins), `args` (`serve acp <file>`, then any of your own), the
title (the file's name) and `TELEMETRY_ENABLED=false`. A kept-apart run may
read that file and the program, nothing beside them.

For any agent that names itself `docker agent` in `agentInfo`:

- a `transfer_task` call is the step `▸ builder: Write hello.txt`, and tool
  calls until it ends are `▸ builder · Write: hello.txt`; after a `handoff`
  (`▸ Over to writer`) they are the new holder's; `run_background_agent` is
  `▸ builder (in the background): …`;
- a permission card has the field `While at work`, the member's name;
- what a member says when its task ends goes to its lead, not into the
  run's answer.

Docker Agent doesn't say which member makes a call. With several at work at
once no name is shown, and a call its lead makes in the same moment as it
hands out a task shows the member's name: read the name as when, not as
proof of who.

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

**Talking to it while it works (feature `run.chat`).** `run_say {run,
text, now?}` (who asked for the run or a reviewer; on a borrowed run the
lender; never an agent account; the run queued, running, waiting or
paused) posts the text as a comment on the run's post, a reply to the
ask, with this card:

```json
{"kind": "run_message", "title": "For the agent",
 "fields": [{"label": "Run", "value": "r_…"}, {"label": "Now", "value": "no"}]}
```

The node reads such comments every two seconds (anyone else's are
ignored). When the agent's turn ends it sends them, oldest first, as its
next `session/prompt` ("Messages from your team while you worked …",
each as "<name> says:"), in the same session, instead of finishing; with
`now` it sends `session/cancel` first, so the message is the next turn
at once. The run's answer is the last turn's.

A turn that ends (`end_turn`) with a question, its last line ending in
`?`, posts that text as a comment with a `run_question` card (fields
`Run`, `Waits`) and signs the run `needs_approval` ("Waiting for your
answer to its question"; Forge Floor: `waiting`). A `run_say` answers
it: the agent gets it as its next turn. With no answer in
`question_timeout_secs` (`acp.json`, default 1800; 0 never waits) the
run finishes with the question as its answer. Borrowed runs don't wait
on questions. `run_say` answers `{run, comment, now, waiting_question}`.
Runs on `blastfurnace worker` command nodes take no messages.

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
| `acp_agents {local: true}` | this device's `acp.json`: `{config, exists, agents: [{name, title, runner, command, args, env, cwd, handles, registry, loopback, docker_team, model, options, spend, choices: [{id, name, category, current, values: [{value, name}]}]}], permissions: {kind: allow\|ask\|deny}, permission_timeout_secs, fs, terminal, repos}` (refused inside a server) |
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

## Works with T3 Code (`t3code`)

T3 Code is an open-source app that runs coding agents (Claude Code,
Codex and others) on your own machine. A space admin connects one of its
environments to a space; its threads then show up like native posts.

| Request | Who, and what it answers |
|---|---|
| `POST /v1/t3 {space, url, project?, name?, token?}` | space admins, with @furnace in the space as an agent. `url` is the environment's address (what `t3 mcp url` prints; https, or a loopback stand-in in debug builds). `project` limits it to one T3 Code project. `{id, status: "needs sign-in", sign_in, redirect_uri}`; with `token` (an MCP access token got elsewhere) `status` is `connected` and the first sync runs at once |
| `GET /v1/t3?space` | `[{id, space, name, url, project, status, webhooks, last_sync, error, groups}]`; `webhooks` is whether T3 Code delivers milestones by webhook; `groups` is its thread groups, `[{id, name, commission, runs}]` |
| `POST /v1/t3/{id}/sign_in` | space admins; `{sign_in}`, a fresh link. `{code}`, the code the browser showed, finishes it (whoever started it; `signin.code` in ai-mcp.md) |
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

**Thread groups** (an experimental T3 Code feature: Settings, Labs,
Thread groups) become [commissions](#commissions-commissions). While it's
on, `t3_thread_list` gives each grouped thread a `group: {id, name}`; there
is no separate list of groups. Each group becomes one commission in the
connected space, the same one for every T3 Code environment connected to
that space, named after the group (through the secret firewall) and owned
by the person who connected T3 Code. Each of its threads gets a run on the
thread's post, signed by @furnace, that follows the thread: `waiting` while
it wants input, `running` while it works, `failed`, `cancelled` after an
interrupted turn, else `done`. These runs have no result to review and
can't be controlled from here (`commission_control` lists them in
`refused`); stop the turn from the thread's post. A stop of the commission
doesn't reach T3 Code. A rename there follows here unless someone gave the
commission a title of their own, and a thread that leaves its group leaves
the commission. Because a list without any group may only mean that the
feature was switched off, nothing is taken out then. Groups are read with
the list, so every three minutes and on `t3_sync`, from the 50 threads the
list gives. An archived commission is left alone. Disconnecting ends the
runs still under way.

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



## Isolation (`isolation`)

Every run is kept apart from the rest of its node by the operating system,
at a **level**, weakest first: `none` (the node's own account), `account`
(a dedicated account), `process` (macOS `sandbox-exec`), `container`
(Linux bubblewrap with seccomp; Docker sandboxes), `vm` (Apple's
`container`; Windows Sandbox, configuration only), `cloud` (Boat).

**The setting** (`isolation_settings`, `isolation_set`, server admins in
person): `{default: level|null, minimum: level, allow_none: bool,
allow_scion: bool}`. A new server: `{default: null, minimum: account,
allow_none: false, allow_scion: false}`, which is the strongest level the
node can enforce and never none. `none` needs `allow_none`, and every such
run carries a warning in its gaps. Scion crews (backend `scion`) need
`allow_scion`: a node refuses their runs without it, since only Scion
vouches for its containers. A server that doesn't send `allow_scion`
counts as false.

**A policy per agent**, `{isolation_min?, files?: {read?, write?},
network?: none|ai_only|open|[hosts], credentials?: [names], max_minutes?,
cpus?, memory_gb?, disk_gb?, processes?}`. Paths are inside the run's
checkout (`.` is all of it); home folders, keys, keychains and other
repositories are never given. In a space it's the event below; server-wide
it's kept by the server (`agent_policy_set` without `space`, for one agent
or `*`). What a run gets is the stricter of the two, limit by limit:
lists intersect, numbers take the smaller, network the narrower
(`none` < hosts < `ai_only` < `open`), the level the higher, and at least
the server's minimum. Left out means no limit from there; a network left
out everywhere is `ai_only`; credentials left out everywhere are none
(an ACP agent then gets those its `acp.json` names).

`agent_policy_set {agent, policy}` (space event, not sealable: the host
enforces it). Rules, on every replica: the author is not an agent, and not
the agent named. On the host: the author is a space admin, and the agent
is one in the space. The latest by sequence number stands.

**Nodes** add `isolation: [{level, backend, ready, reason?, gaps:
[{text, reason?}]}]` to `node_set`: what the node can enforce, ready or
not and why, and what each level leaves open. When no level a node has
meets a run's minimum, the refusal gives the reasons of those that would
once they are ready (on Linux: install bubblewrap).

A node that starts no programs for a run (it sends the thread to its AI and
posts the answer, as an app can) offers one level: `none` by backend
`no_programs` (`offer_node {runs_programs: false}`). There is nothing to
isolate, so it meets every minimum except a policy of no network at all,
since it still asks its AI. Its runs get an `enforced` with that backend,
`ai_only`, and no files, credentials or caps. The node signs this claim and
nobody else checks it, which its gaps say. Show the backend, not "no
isolation".

**Enforcement** is the node's: before a run it fetches the setting and the
effective policy (`agent_policy`), picks the level (the setting's default
if it has it, else its strongest, never below the minimum), and refuses
the run with the reason when it can't. It then signs a `run_sandbox` for
the run (sandbox `iso_…`, `local: true`, state `running`, then `gone`)
with `enforced`:

```json
{"isolation": {"level": "process", "backend": "sandbox-exec"},
 "network": "ai_only",
 "files": {"read": ["."], "write": ["src"]},
 "limits": {"max_minutes": 60},
 "credentials": ["ANTHROPIC_API_KEY"],
 "gaps": [{"text": "cpus, memory, disk, processes: not capped", "reason": "sandbox-exec can't cap them"}]}
```

A limit is left out of `limits` when it isn't enforced, and whatever isn't
enforced is always in `gaps`, whether or not the policy asked for it: each
of `cpus`, `memory`, `disk` and `processes` that has no cap, and an open
network, named before the colon. Sandboxes (below) sign `enforced` too:
`container`/`vm` for local ones, `cloud` for Boat. Their gaps always say
that a container reaches the node's local network and that Boat's outbound
is open. `runs` rows show it as `enforced`; an `iso_…` run has no `sandbox`
there, and `sandboxes` doesn't list it. `sandbox_check` answers for any start, sandbox or not:
`{isolation, enforced_preview, gaps: [{text, reason?}], can_start,
reason?}` from the nodes' offers and the effective policy; the gaps are the ones the
run will be signed with.

A node that can't read the policy from a server with the feature refuses
the run. Starting or extending a sandbox is refused when it doesn't fit the
policy: a weaker level, more `max_minutes`, `cpus` or `memory_gb`, a
network where the policy says `none`, or, in the cloud, `credentials` that
don't name the AI's key. With no `minutes` given, a sandbox gets the
default or the policy's `max_minutes`, whichever is less.

Not yet tried on a real machine: the `account` level, bubblewrap and
Windows Sandbox (their configuration is checked by unit tests). macOS
`sandbox-exec` is tested for real: a write outside the checkout fails, a
neighbouring file can't be read, and with `network: "none"` nothing
connects.

## Working copies (`worktrees`)

When a node's checkout (`cwd` or `repos` in `acp.json`, or `repos` in
`worktrees.json` for a worker with `command=`) is in a Git repository, each
run works in a **copy** of its own on a **branch** of its own, never in the
checkout. Two runs share no file and no branch. A folder that isn't in a
repository, or a folder of one that its base commit doesn't have, is used
itself, as before; a repository with no commits fails the run. A node that
starts no programs (`no_programs`) has no copies, and its runs no
`worktree`.

- **What it starts from.** The commit the checkout is at (`HEAD`), without
  changes that aren't committed; or, when the node's owner says so, the
  repository's default branch, or a branch or tag. Whoever asks for a run
  can't choose: it would let them read the owner's other branches.
- **The branch** is `blastfurnace/<words of the post's title>-<8 hex
  digits>`; in an encrypted space the words are the agent's handle, since
  a branch may be pushed.
- **`kind`.** A run at isolation level `none` gets `worktree` (`git
  worktree`). Any other gets `clone`: a repository of its own with its own
  copy of the objects and no remote, because a worktree shares the
  checkout's settings and hooks, which later run as the node's owner. When
  the agent has ended, the node fetches the run's branch into the
  checkout's repository, as data: nothing in the clone's settings, hooks,
  attributes or submodules is used, and unsound objects are refused. If
  that branch was moved there meanwhile it's left alone.
- No hook runs while a copy is made, and no filter, so Git LFS files stay
  pointers. Submodules are left empty.
- A run tried again goes on in its copy. Copies stay until they're removed.

The run's `run_sandbox` event says it (`running` when it starts, `gone`
when the agent has ended, before the run is done), and rows (`runs`,
`node_runs`, `review_inbox`) have it:

```json
"worktree": {"kind": "clone", "branch": "blastfurnace/fix-the-login-test-5f0c1a2b", "base": "main",
             "dirty": 2, "ahead": 1,
             "path": "/Users/aiko/…/work/trees/osaka-5f0c1a2b3c"}
```

| Member | Meaning |
| --- | --- |
| `kind` | `worktree` or `clone` |
| `branch`, `base` | The run's branch, and what it was made from (a branch or tag's name, or the start of a commit id) |
| `dirty` | Files changed or new and not committed (ignored files aren't counted), when the run last ended |
| `ahead` | Commits the base doesn't have, when the run last ended |
| `removed` | `true` once the copy was removed |
| `path` | Where it is. Only on the node itself, for its owner: it's in no event, the server never has it, and it's left out of what agents are told over MCP |
| `include` | On the node only: `{copied: [path], skipped: [{path, reason}]}`, what `.worktreeinclude` did |
| `note` | On the node only: why the work couldn't be looked at or brought back |

`branch` and `base` are sealed in encrypted spaces with the rest of the
event. A node sends `worktree` only to a server with the feature.

**Removing one** (`worktree_remove {run, discard?}`): the node's owner, in
person, on the node itself; not an agent account, and never offered over
MCP. Refused while the run is queued, running, paused or waiting, while
something works in the copy, and when its folder isn't the one the node
made. It's also refused when work would be lost: files not committed, or
commits on no other branch, tag or remote of the checkout's repository
(the run's own branch doesn't count). The answer then says what:

```json
{"ok": false, "code": "invalid",
 "error": "conflict: removing this copy would lose 1 file changed and not committed (a.txt); …",
 "lost": {"uncommitted": {"count": 1, "files": ["a.txt"]},
          "untracked": {"count": 0, "files": []},
          "unpushed": {"count": 1, "branch": "blastfurnace/…", "commits": [{"id": "…", "title": "Add one"}]}}}
```

At most 50 files and commits are named; `count` has them all. `unknown`
is there, with the reason, when the copy couldn't be looked at. `discard:
true` removes it all the same. It answers `{run, removed: true, branch,
branch_deleted, discarded?}`: the run's branch goes too when its commits
are elsewhere or `discard` is given, unless someone went on with it.

**`worktrees.json`**, in the worker's own folder (beside `acp.json`), is
the only place for the choices below; nothing in a repository, a space or
on the server can make them:

```json
{
  "repos": {"Osaka app": "/Users/aiko/src/osaka"},
  "base": "HEAD",
  "tidy_after_days": 14,
  "by_repo": {
    "/Users/aiko/src/osaka": {"base": "main", "include": true,
                              "setup": {"command": "npm ci", "timeout_secs": 600}}
  }
}
```

| Member | Meaning |
| --- | --- |
| `repos` | Checkouts for a worker with `command=`, by space id; without one, such runs get a private folder as before |
| `base` | `HEAD` (default), `default` (the repository's default branch), or a branch or tag |
| `include` | `true` turns `.worktreeinclude` on (default off) |
| `setup` | A command for `/bin/sh -c`, run once in a new copy before the agent, inside the run's isolation and with its variables only; past `timeout_secs` (600) or with an exit code other than 0 the run fails. Its output goes into the node's encrypted log |
| `tidy_after_days` | The worker removes copies this long after their run ended, only those with nothing to lose (default never) |
| `by_repo` | `base`, `include` and `setup` for one checkout, by its path |

**`.worktreeinclude`**, at the top of the repository, lists files Git
ignores that a copy should have too: one literal path a line, relative to
the top; blank lines and lines starting with `#` are skipped. It does
nothing until the node's owner turns it on, since anyone who can commit
could list `.env`. It's read from the base commit, never from the
checkout's files. Skipped, and reported in `include`: absolute paths,
`..`, `.git`, anything through a symbolic link, folders and special files,
files Git doesn't ignore, files over 1 MB, more than 10 MB in all, and
anything after the first 100. The agent can read what's copied.

Sandboxes (below) have copies of their own and don't use any of this:
`.worktreeinclude` isn't supported there, and nothing it lists is ever
sent to one, on a node or in the cloud.

## Terminals (`terminals`)

A shell on one of your own machines, drawn by an app anywhere. The program
runs on the machine, under `blastfurnace worker terminals=on` (macOS and
Linux); the server passes bytes between the two in memory, writes nothing
to disk, and forgets a terminal 10 minutes after it ends. A terminal is
not a sandbox: it does what the worker's account can. Opened for a `run`,
it starts in that run's working copy on the machine (`worktrees`);
otherwise in the account's home folder. `isolated` is `false`.

**Who.** Only the account that owns the machine (the node's device is one
of its own), never an agent account. The first terminal from each of the
account's devices must be allowed at the machine: the open answers
`{state: "needs_approval", code}`, the worker prints the same 8 digits,
and the person runs `blastfurnace terminal_allow code=…` there (codes
work for 10 minutes). The machine keeps the allowed devices in
`terminals.json` in its Blastfurnace folder; `terminal_revoke {device}`
takes one back and `terminal_devices` lists them. At most 16 open
terminals per account.

**Nodes** add `terminals: {on, reason?}` to `node_set`: on, or off and why
("Start its worker with terminals=on", or not on this system). A worker
started only with `terminals=on` offers itself without taking runs.

| Method and path | Who | Purpose |
| --- | --- | --- |
| `POST /v1/terminals` | app | `{node, run?, cols?, rows?}` → `{id, state: "open", isolated, can_write, title}` or `{state: "needs_approval", code}`. 409 when the machine isn't polling, 504 when it didn't answer |
| `GET /v1/terminals?node=` | app | Your terminals: `[{id, node, title, run, running, isolated, can_write, cols, rows}]` |
| `GET /v1/terminals/{id}/output?after=&wait=` | app | `{data (base64), next, truncated, running, exit}`; waits up to `wait` seconds (20 at most) for output after byte `after`. The last 1 MB is kept; older output answers `truncated` |
| `POST /v1/terminals/{id}/input` | app | `{data}` (base64, 64 KB at most; 1 MB may wait for the machine) |
| `POST /v1/terminals/{id}/resize` | app | `{cols, rows}` |
| `DELETE /v1/terminals/{id}` | app | Hangs up the shell and what it started |
| `GET /v1/terminals/node?wait=` | machine | `{open: [{id, from_device, from_name, run, cols, rows}], input: [{id, data}], resize: [{id, cols, rows}], close: [id]}`; a machine that hasn't asked for a minute isn't taking terminals, and its terminals end |
| `POST /v1/terminals/{id}/answer` | machine | `{state: open \| needs_approval \| refused, code?, reason?, isolated?, can_write?, title?}` |
| `POST /v1/terminals/{id}/output` | machine | `{data, running?, exit?}`; `running: false` ends it |

Client actions: `terminals {node?}`, `terminal_open`, `terminal_read
{terminal, after?, wait?}`, `terminal_write {terminal, data | text}`,
`terminal_resize`, `terminal_close`; on the machine `terminal_allow`,
`terminal_revoke`, `terminal_devices`.

## Searching your other machines (`machines.search`)

The server answers `find` for what it and your devices hold: posts, tasks,
runs, the Library. This is for what it doesn't have: **files in folders you
share** on your other machines, and **your conversations with coding
agents** (Claude Code, Codex) there. Your own machines only, never another
member's.

**Turning it on.** A machine shares nothing until a person says so, at the
machine:

```sh
blastfurnace machine_search_set on=true name="Studio" folders='["/Users/aiko/src/osaka"]' conversations=true jobs=own
blastfurnace worker          # answers searches; so can an app
```

| Setting | Meaning |
| --- | --- |
| `on` | Whether it answers at all (default off) |
| `name` | What the others call it (default the device's name) |
| `folders` | The folders whose files may be searched |
| `conversations` | Also conversations with coding agents that were held in those folders (default off) |
| `all_conversations` | Those held anywhere on the machine (default off) |
| `jobs` | Which agent runs may search it: `none` (default), `own` (runs you asked for, on your own machines) or `server` (also runs you asked for that the server's own AI answers) |

Left out of every search: hidden files, what `.gitignore` names, what
symbolic links point to, files over 2 MB, binary files, and files that hold
keys or passwords by their name (`.pem`, `.key`, `id_…`, `credential`, …).
Secrets the firewall knows are redacted from what is answered.

**Allowing a device.** The first search from each of your devices gets
`needs_approval` and a code of 16 digits; the machine shows the same code
(`machine_search_status`, and in the worker's output). Allow it there with
`machine_search_allow code=…`; `machine_search_revoke device=…` takes it
back. `machine_search {device_name}` says what the asking device calls
itself (such as "Aiko's iPhone"), shown there in `pending`; without it, the
name it signed in with. The asking device chose that name, so it is a label
and not proof: the code is what to compare. Each side makes the code from both device ids, which are hashes of
their keys, so a server that put a device of its own in between would show
another code.

The asking side checks the other way too: where you keep a device log
(`devices.log`, [onboarding.md](onboarding.md)), a machine it doesn't
approve is not sent the question, and its row is `refused` with the reason.
So a device the server added to your account on its own never learns what
you searched for. A machine signed in with only the password is unapproved
until you pair it from a trusted device.

**Searching.** `machine_search {query, kinds?, machines?, any?, limit?,
wait?}`; every word must be there, or with `any` at least two of a
sentence's telling words:

```json
{"hits": [{"machine": "d_…", "machine_name": "Studio", "kind": "code", "title": "thermostat.rs",
           "path": "osaka/src/thermostat.rs", "line": 3, "snippet": "…", "at": 1798000000000, "score": 1.0}],
 "machines": [
   {"machine": "d_…", "name": "Studio", "state": "answered", "hits": 1, "partial": false, "seen_at": 1798000000000},
   {"machine": "d_…", "name": "Mini", "state": "asleep", "hits": 0, "seen_at": 1797990000000}]}
```

A `conversation` hit has `source` (`claude_code` or `codex`), `session`,
`branch?`, and the folder it was held in as `path`. Each machine that shares
its search has a row, so an app can say why one is missing:

| `state` | Meaning |
| --- | --- |
| `answered` | With `hits`; `partial` when it didn't look everywhere: it stopped after 6 seconds, or a shared folder couldn't be read |
| `asleep` | It hasn't been heard from for 45 seconds (asleep, off, or nothing is answering there); not waited for. `seen_at` says when it last was |
| `no_answer` | It took the question but gave no answer within `wait` seconds (10; 30 at most) |
| `needs_approval` | This device must be allowed there; `code` to compare |
| `refused` | `reason` says why |

Nothing wakes a sleeping machine, and nothing is queued for it: search
again when it's up.

**Agents' jobs.** Three ways, each only for a run its machine's owner asked
for that is still under way, and only machines whose `jobs` allows it:

- A run that starts on one of your nodes (`blastfurnace worker`, a command
  or an ACP agent) has the ask searched for on your other machines, and up
  to 5 hits put in its prompt, fenced as untrusted text.
- So does a run the server's own AI answers, on machines with `jobs:
  server`. **The server reads those hits** (and its AI provider, if it isn't
  local): that is why it's a choice of its own.
- An agent on your computer can call `machine_search` itself: in its run, or
  over `blastfurnace mcp grant=read_files`.

Runs asked for by someone else, borrowed runs (`ai.lend`), runs asked for by
an agent account and cloud sandboxes get nothing. A run's answer is
posted where the run is, so others there may read what it quotes.

**An app that answers itself** (Smithy, with its own index) calls
`machine_search_next {wait?}` in a loop and `machine_search_answer {search,
hits, partial?}` for each; the checks above are done before it sees a
search. `machine_search_here` runs the built-in search, to merge with. The
app may add hits of its own; conversations held outside the shared folders
(by `path`), or any when conversations aren't shared, are dropped and
counted in `dropped`. It answers only while it runs; run no worker with
sharing on beside it on the same library, or either may take a search.

**In a sandbox** (a Mac app) the built-in search reads a folder only while
the app holds it open, and says `partial` when it can't; it finds no
conversations, because the agents' own folders are out of reach, so those
come from the app's index. It reads the files under `folders` and follows no
link out of them. For what to ignore it also reads the `.gitignore` files
above a shared folder, where it can: share a whole repository rather than a
folder inside one.

**Asking.** `find` never asks other machines: only `machine_search` does,
once each time an app or agent calls it. There is no cancel: drop the answer.
On a phone or tablet `machine_search` refuses a call with `agent: true`, as
MCP always sets it; an app with an agent of its own must set it too.

**On the wire.** Everything between two machines is signed by the device
that sends it (Ed25519 and ML-DSA-65) and sealed to the other (HPKE:
X-Wing, HKDF-SHA-256, AES-256-GCM), so the server passes on what it can't
read. A machine's offer `{v, device, name, key, jobs, at, sig}` carries the
key questions are sealed to, new every day. A question holds `{v, id, from,
to, question, reply_key, at, sig}`; its answer is sealed to `reply_key`,
made for that question. A machine refuses a question more than 5 minutes
off its clock, and one it has seen. Signatures cover the canonical JSON with
`sig` empty; the seal's associated data is `{from, id, to}`. The server
keeps the offers and when each machine last asked, and holds questions and
answers in memory for 2 minutes at most.

| Method and path | Who | Purpose |
| --- | --- | --- |
| `GET /v1/machines` | device | `[{device, name, offer, online, seen_at}]`, your own |
| `POST /v1/machines/node` | machine | `{offer, wait?}` → `{asks: [{id, from, enc, ct}]}`; waits up to 20 seconds |
| `DELETE /v1/machines/node` | machine | Stops sharing |
| `POST /v1/machines/search` | device | `{id: ms_…, to: [{device, enc, ct}]}` → `{sent: [device]}` |
| `GET /v1/machines/search/{id}?wait=` | device | `{answers: [{device, enc, ct}], waiting: [device]}`; each answer once |
| `POST /v1/machines/search/{id}/answer` | machine | `{enc, ct}`, 1 MB at most |

## Jobs to yourself (`machines.jobs`)

You write an ask for an agent on one device, usually a phone, and one of
your own machines starts it: as soon as it's awake, after you have looked
at it again, or at once. Until it starts it is private: no event, no post,
and nobody else sees it (the server's operator could, as with ordinary
spaces). Agent accounts have none, and no MCP connection reaches them.

**Turning it on.** A machine takes no jobs until a person says so there:

```sh
blastfurnace jobs_here on=true name="Laptop"
blastfurnace worker acp=all     # starts them; so can an app, with jobs_take
```

**Writing one** (`job_add {text, when, machine?, agent?, title?, space?}`):

| `when` | |
| --- | --- |
| `wake` | `machine` starts it as soon as it's awake; at once if it is now. For 30 days, then it waits for your look |
| `review` | It starts nowhere until you answer it |
| `now` | `machine` starts it at once. Refused with `asleep:` when it isn't awake, and if it doesn't take it within two minutes the job waits for your look: it never starts hours later |
| `note` | Kept as words for yourself |

**Answering** (`job_answer {job, do: run|now|note|drop}`, from any of your
devices, with other words, agent or machine if you like): `run` makes it a
`wake` job, `note` keeps it as a note, which can still be run later, and
`drop` deletes it. A job that has started is a run: stop it there.

**States** (`jobs {state?}`): `held` (written offline, still on the device;
sent by its next sync; offline, the rest shows as last seen), `waiting`, `taken` (starting), `sent` (with `run`,
`post` and `started_in`), `review`, `note` and `failed` (with `error`; answer
it to try again). `why` says how a job came to `review` by itself:

| `why` | |
| --- | --- |
| `asleep` | A `now` job its machine didn't take in time |
| `machine_off` | Its machine stopped taking jobs |
| `too_old` | It waited longer than it may |
| `unsure` | The machine stopped while it was starting the job: look whether a thread is there before running it again |

**Starting.** The machine asks for its jobs (`POST /v1/jobs/machine`, a long
poll); one that is asleep doesn't, and gets them when it does again. For
each, it checks that a device of its owner signed exactly this job for
exactly this machine, that the device is one their device log approves
(where they keep one), and that it may start now. Then it runs `agent_start`
on itself: a Request post, the ask and a queued run, in `space` or else in
its owner's direct message with the agent. From there on it's an ordinary
run, with the same isolation, permission questions and review. A job starts
once: the machine keeps what it started, and says so again if its report was
lost. An app shows `review` (how many wait for a look) when `jobs_take`
answers, so its person is asked when they are back.

**From a device you haven't approved** (signed in with a password while you
keep a device log), `wake` and `now` are refused when written, and by the
machine if they get that far. `review` and `note` work: the device that
answers one signs it again. `jobs_here` answers `approved` on any device, so
an app can say so before someone writes.

**An account limited to areas** ([admin.md](admin.md#accounts-limited-to-areas-accessareas))
has no jobs: every request below answers `outside_areas`, its machines get
none, and its devices delete the ones they kept. What was waiting when the
limit was set goes to `review`, so if the account gets everything back,
nothing starts by itself.

**While tools are down** ([admin.md](admin.md#tools-down-tools_down)) no job
is handed out. Waiting ones start once the order is lifted; a `now` job goes
to `review`.

**Which machine.** `job_machines` lists yours, with `online` (it asked in the
last 45 seconds) and `claude`. A machine with Claude Code asks it which
account it is signed in to (`claude auth status`) and reports a tag made from
the address, the account's organisation id and your Blastfurnace account;
`same_as` names your machines with the same tag. The tag names nobody. It is
what the machine says about Claude Code, not proof: an ACP agent given an API
key of its own uses that instead, and `signed_in: false` means only that it
isn't known (another AI, an API key, or an app that may not start programs).
So the person picks the machine; `same_as` helps them.

**The signature** covers the canonical JSON of `{v: 1, id, account, device,
text, title?, agent?, space?, when, machine?, at, sig: ""}` with context
`blastfurnace-machine-job-v1`, by the device's key (Ed25519 and ML-DSA-65).
A changed job keeps its `id` with a later `at` and is signed again. So a
server can hold a job back or offer again one that was called off, but can't
make one up, change it, or let through one that waits for its owner's look.

| Method and path | Who | Purpose |
| --- | --- | --- |
| `GET /v1/jobs?state=` | person | Your jobs and notes |
| `PUT /v1/jobs` | device | `{job}`, signed; also a changed one that hasn't started |
| `DELETE /v1/jobs/{id}` | person | Deletes one that isn't starting this moment |
| `GET /v1/jobs/machines` | person | `[{device, name, runners, ai: [{ai, tag}], online, seen_at}]` |
| `POST /v1/jobs/machine` | machine | `{name, runners, ai, wait?}` → `{jobs: [signed job], review}`; waits up to 20 seconds |
| `DELETE /v1/jobs/machine` | machine | Takes no more; what waited for it goes to `review` |
| `POST /v1/jobs/{id}/report` | machine | `{state: sent\|failed\|review, why?, error?, run?, post?, space?}` |

## Asking for secrets (`agents.secret_requests`)

An agent often finds out half way that it needs a key or a password. This
lets it ask the person its run works for, who answers in a private form on
their own device. The value is sealed there to the machine that runs the
agent: the server passes on what it can't read, and it is in no post, step,
log or export. [SECURITY.md](../SECURITY.md#secrets-agents-ask-for) says what
this does and doesn't protect.

**Who is asked.** The person who asked for the run. For a run of automatic
routing (`routing`), the person who wrote the message it answers. A run that
an agent or a workflow started has no one to ask and is refused. Nobody else
sees a request or answers it, the space's admins included. A request is
refused too when the agent's policy names `credentials` and this isn't one
of them, in an end-to-end encrypted space, and when the person is on another
company's server (a shared space).

**The agent's side.** Its worker gives each run a private folder outside its
working copy, named by the variable `BLASTFURNACE_SECRETS`, and tells the
agent about it. It works inside every kind of isolation, since the agent
needs neither the network nor `blastfurnace`:

| File | Who writes it | What it is |
| --- | --- | --- |
| `NAME.ask` | agent | What the secret is for, in one line |
| `NAME.state` | worker | `pending`, `granted`, `declined`, `expired`, or `refused: ` and why |
| `NAME` | worker | The value, once granted |

```sh
printf '%s' 'To deploy the site' > "$BLASTFURNACE_SECRETS/DEPLOY_KEY.ask"
# or, where the blastfurnace command is there:
blastfurnace secret_request name=DEPLOY_KEY purpose="To deploy the site" wait=600
```

A name is 1 to 64 capitals, digits and `_`, starting with a letter, and not
one that changes how programs run (`PATH`, `LD_…`, `GIT_…`,
`BLASTFURNACE_…`, …). The value is always a file. When the person chose
`env`, terminals an ACP agent opens afterwards have it as a variable too; a
program that is already running can't be given one. An ACP agent that ends
its turn while it waits is told the answer as its next turn. While a run
waits, its state is `needs_approval` and its step says "Waiting for a
private answer", without the name or purpose.

An agent that works from its own device, with no worker, uses
`secret_request {run, name, purpose, wait?}` and `secret_status {request,
wait?}`, which answer the path of the file.

The files are removed when the run ends, fails or is stopped. After a
restart the worker can't open an answer to an earlier request, because the
key was only in its memory; the agent asks again.

**The person's side.** They get a nudge that says only that an agent needs a
private answer.

| Action | |
| --- | --- |
| `secret_requests {state?}` | Your requests: `[{id, run, post, space, agent: {id, handle, name}, name, purpose, node, node_name, node_owner: {id, handle, name}, yours, node_key, node_key_fingerprint, state, problem?, created_at, expires_at}]` |
| `secret_answer {request, value, as?: env \| file, node_key?}` | Seals and sends the value (6 characters to 64 KB) → `{request, state: "granted"}` |
| `secret_decline {request}` | → `{request, state: "declined"}` |

`state` is `pending`, `granted`, `declined` or `expired`. `yours: false`
means that someone else runs that machine and could read the value: say so
before the person answers. With `problem`, the device found that the request
isn't what it says (another device signed it, or one its owner hasn't approved);
show the text and offer no answer. Pass back the `node_key` that was on
screen, so that the request answered is the one that was read; a different
one is refused. Keep `value` out of anything the app stores, and clear
the field once it's sent.

These work only on a person's own device: not over MCP, and not with an
integration token, app token or admin key. On the command line,
`secret_answer` without `value` reads it from standard input.

**On the wire.** The machine makes an HPKE key for that one request (X-Wing:
ML-KEM-768 and X25519; HKDF-SHA-256; AES-256-GCM), and keeps its private
part in memory. It signs the request (Ed25519 and ML-DSA-65):
`{v: 1, id: "sr_" + 24 hex digits, run, space, post, agent, node, name, purpose, key, at, expires_at, sig}`.
It expires 24 hours after `at` at the latest. The person's device checks the
signature, that the device is approved in its owner's device log as pinned
here (an account without a log can't be checked), and that
the run in its own copy of the space is on that device and works for them.
It signs `{v, ask (SHA-256 of the canonical request), as, from, value, at, sig}`
and seals that to `key`, with the canonical JSON of `{request, run, agent,
node, name, as, expires_at}` as associated data: with any of them changed it
doesn't open. The machine opens it only when it was signed by a device of the
person its own copy of the space says the run works for. Signatures cover
the canonical JSON with `sig` empty.

| Method and path | Who | Purpose |
| --- | --- | --- |
| `GET /v1/secrets?state=` | person | `[{request, state, node_name, node_public, node_owner, agent}]`, those you are asked |
| `POST /v1/secrets` | machine | `{request}` → `{request, state, expires_at}`. At most 8 waiting and 40 in all for a run, and one waiting for a name |
| `POST /v1/secrets/{id}/answer` | person | `{as, enc, ct}` |
| `POST /v1/secrets/{id}/decline` | person | |
| `POST /v1/secrets/{id}/take` | machine | `{request, state}`; when granted, also `{as, enc, ct, from}`, once |

A request closes as `expired` when its run ends, moves to another machine or
the time is up. The server deletes the sealed value when it is taken and the
row a day after it closed.

## Sandboxes (`sandboxes`)

An agent run can work in a **sandbox**: a machine of its own for that one
run, deleted at the end. It comes from a **provider**:

- `local`: a container on a node of the space whose worker offers them
  (`blastfurnace worker sandbox=docker|container|auto sandbox_image=…`;
  Docker, or Apple's `container` tool). Free, and the default. Its node
  runs it and signs how it goes.
- `boat`: a cloud Ubuntu machine on [Boat](https://boat.dev), paid by the
  second, through the API key a server admin connected. The server runs
  it as @furnace, which must be a member of the space.

Other cloud providers fit beside Boat (the `Provider` trait in
`blastfurnace-client/src/sandbox/`); none are built yet.

**Starting one.** `agent_start` takes `sandbox` in place of `node`:

```json
{"action": "agent_start", "space": "s_…", "ask": "Fix the login page",
 "agents": ["@builder"], "repo": "team/app",
 "sandbox": {"provider": "sbp_…", "size": "default", "minutes": 60,
             "skills": ["deploy-checklist"], "network": "none"}}
```

`provider` is a row id from `sandbox_providers` (`local`, `local:<device>`
or a cloud provider's id); `minutes` defaults to 60 and may not pass the
provider's `minutes_per_run` (240 on a node); `skills` must each be
approved and granted to every agent named, or nothing starts; the agent's
other granted skills go in too. `network: "none"` is only offered where
it is enforced: on a node with Docker whose worker says its agent works
offline (`sandbox_offline=true`). A cloud agent needs its AI over the
network, so it is refused there. It works the same with `commission`.

The client plans the start, then asks the server to reserve it
(`POST /v1/sandboxes/reserve`, which never gets the ask): the server
checks everything below inside one database transaction, records a
sandbox for each run, and answers the node to place the runs on and their
run ids. The client signs the runs with those ids. A reservation whose run
doesn't arrive within two minutes is dropped. `sandbox_check` takes the
same input, starts nothing and says what would go out and what it would
cost: `{sends: [{kind, name?}], usd_estimate?, can_start, reason?}`.

**Refused before anything starts**, with the reason:

- a cloud provider in an end-to-end encrypted space (its code and words
  would leave the space's promise); a local one there only on a node of
  the person's own;
- a space whose AI label keeps it from cloud AI;
- a skill named in `skills` that isn't approved and granted to the agent;
- past the provider's monthly limit, or its count of running sandboxes,
  or a size whose price isn't known when there is a monthly limit;
- an agent, unless the provider has `agents_may_start`; and then only
  while it works on a run a person asked for, who becomes `asked_by`;
- the server's AI key for a cloud agent, unless a server admin set the
  provider's `allow_ai_key` (`sandbox_connect`, `sandbox_update`; false
  until then): the agent in the sandbox can read the key. Cloud rows of
  `sandbox_providers` show `allow_ai_key`; the row's own `can_start` stays
  true;
- no AI for a cloud agent (the server's AI set to an Anthropic or OpenAI
  key), or a space without @furnace.

Over MCP, an agent asking for a sandbox is treated as an agent even on a
person's account.

**Money.** The cost of each cloud sandbox to the end of its time is
reserved against the provider's monthly limit (UTC months; time past the
month's end counts in the next) before the provider is asked for
anything. `used.usd_month` is what finished sandboxes cost plus what
running ones have cost so far, since the month started; one whose
deletion keeps failing counts as running. Each cloud sandbox is an
ordinary spend line (`spend_lines`): kind `sandbox`, vendor the provider,
item the size, with person (`asked_by`, else who started it), space and
run, `estimated: true` from its start until the provider says what it
charged, when the same line is replaced. Budgets count it. Local
sandboxes add none. What the agent's AI costs inside the sandbox isn't
metered.

**Its life.** `starting` → `preparing` (code, skills and the thread go in)
→ `running` → `stopping` (its work is taken out) → `gone` once the
provider confirmed the deletion; `failed` with `still_running: true`
while a deletion keeps failing (it's tried again, waiting up to ten
minutes between tries). `paused` is reserved. A paused run's sandbox is
closed (its work saved); resuming, trying again or sending a run back
starts a new one with the same settings, from its branch when the work was
pushed. Stopping a commission stops its sandboxes.

The server keeps each sandbox's state in its database and labels each
machine with its own id and the sandbox's id, so after a restart or crash
it carries on, adopts one it was making, and deletes any of its own it
doesn't know. A create that timed out is never repeated blindly: the
provider is searched for it first. Boat's own auto-stop is set ten
minutes past our time limit as a backstop.

**What goes in.** The thread (text from outside the company fenced as
data), the team memory, the approved skills (signatures checked as
`skills_sync` checks them, written to `~/.claude/skills` and
`~/.agents/skills`), the code, and for a cloud sandbox the server's AI
key, by name in each command's environment, never in a command line. The
code is an archive of the run's repository (`repo`, or the space's only
connected repository) at one commit, fetched by the server with the
connection's token or the person's own; **no forge credential goes into
a sandbox**.

**What comes out** is untrusted. The changed files come back as data:
paths are checked (no `..`, no absolute paths, nothing of git's own;
links and submodules are never pushed), sizes are capped (500 files,
1 MB a file, 3 MB in all on a branch, 4 MB of patch), and nothing from the sandbox runs outside it. The server
puts the changes on a new branch, `blastfurnace/<sandbox>`, through the
forge's API (Gitea, Forgejo, GitHub, GitLab), as one commit on the commit
the code was fetched at; CI files (`.github/workflows/` and the like) and
mode changes Gitea can't make are never pushed: the work is then a patch
attached to the agent's reply. The reply and the result wait for review
as other runs do. Output passes the secret firewall, and the AI key is
removed from it.

**The run says where it worked**, in a signed op from the device of the
node the run is placed on (the server's, for a cloud sandbox):

```json
{"kind": "run_sandbox", "run": "r_…", "sandbox": "sb_…", "name": "Boat",
 "local": false, "state": "gone", "ends_at": 1766300000000,
 "skills": ["deploy-checklist"],
 "left": {"branch": "blastfurnace/abc", "pushed": true,
          "uncommitted": false, "patch": "f_…"}}
```

Runs (`runs`, `node_runs`) gain `sandbox: {id, provider_name, local,
state, ends_at, skills}` and `left: {branch?, pushed, uncommitted,
patch?}`. `left` tells the truth: `pushed: false, uncommitted: true` when
the push failed, with a patch when one could be kept. In an encrypted
space (local sandboxes only) the patch goes in the sealed reply instead of
an attachment. `run_sandbox` is sealed in encrypted spaces; the latest
`seq` wins, and `left` stays until another sandbox replaces it.

**Actions.** `sandbox_providers {space?}`, `sandbox_check`,
`sandboxes {space?, run?}`, `sandbox_stop {id}` and
`sandbox_extend {id, minutes}` (the run's requester, who started it, a
space admin or a server admin; within the provider's limits; agents can't
change sandboxes on a provider that doesn't let them start one);
`sandbox_connect`, `sandbox_update` and `sandbox_disconnect` (server
admins, in person: not agents, connectors or admin keys). The key is
stored in the server's encrypted database, never answered or logged, and
forgotten once a disconnected provider's last sandbox is deleted and paid
for. `commissions` rows gain `usd_estimate` when a run had a cloud
sandbox.

**Boat.** Facts from Boat's public documentation, read on 2026-12-21:

| What | Page |
| --- | --- |
| API at `https://boat.dev/api/v1`, bearer key; errors `{ok: false, code, message}` | `api/v1.md` |
| `POST /sandboxes` with `type`, `ttlSeconds`, `labels`, `noEnv`, `snapshots`, `monitoring`, `network`; `Idempotency-Key` kept 24 hours | `api-reference/sandboxes/create-sandbox.md` |
| Sizes and prices: small $0.018/h (2 CPU, 4 GB), default $0.036 (4, 8), large $0.072 (8, 16), xlarge $0.200 (16, 32), by the second while running; large and xlarge need larger plans | `pricing.md`, `machines.md` |
| Starts past a plan's included number cost $0.03 to $0.07 each | `limits.md` |
| A stopped sandbox's disk is kept at least 14 days, so ours are deleted | `pricing.md` |
| `PATCH /sandboxes/{id}` `ttlSeconds` sets its auto-stop | `auto-stop.md` |
| `DELETE /sandboxes/{id}` with `X-Ascii-Confirm-Delete`, then `GET /deletion-operations/{id}` until `completed` | `api-reference/sandboxes/delete-sandbox.md` |
| Commands (detached ones polled), files up to 5 MiB under `/home/user` | `api-reference/agent/*` |
| `network.inbound: boat-only` needs a plan with network controls and a key allowed `network.write` | `network-policy/*`, `api-keys/scopes.md` |
| `GET /sandboxes/{id}/usage` gives dollars, also after deletion | `api-reference/sandboxes/get-sandbox-usage.md` |
| `noEnv` keeps the account's stored keys off the machine | `integrated-agents/keys.md` |

Boat has no pause. Its outbound network is left open (agents need their
AI and package registries); inbound is closed to all but Boat when the
plan and key allow, else `sandbox_providers` warns that it couldn't be.
