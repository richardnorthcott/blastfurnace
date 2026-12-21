# Client actions reference

The client core (`blastfurnace-client`) has one JSON API for every app:
send `{"action": "<name>", …parameters}` and get back
`{"ok": true, "result": …}` or `{"ok": false, "code": …, "error": …}`.
The same actions are

- the `blastfurnace` command line client's commands
  (`blastfurnace post space=s_… title="…"`; `blastfurnace help` lists them),
- `blastfurnace_call` in the C interface (`crates/blastfurnace-ffi`), and
- the [MCP tools](mcp.md) of `blastfurnace mcp` and the server's `/mcp`,
  less those marked `PERSON_ONLY`.

Parameters ending in `?` are optional; `a | b` means one of them.

Fencing:

- **PERSON_ONLY**: only a person at the app does it; it is never offered
  to an agent over MCP.
- **LOCAL_ONLY**: it reads or writes files on the machine the client runs
  on. A client running inside a server (a connector's `/mcp`, an
  integration) refuses it; "with `x`" means only calls that give `x` are
  refused.

The table is generated from `ACTIONS` (`crates/blastfurnace-client/src/actions.rs`)
by `BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-client --lib generated_docs`;
don't edit it by hand.

<!-- generated:actions begin -->
| Action | Parameters | What it does | Fencing |
| --- | --- | --- | --- |
| `status` |  | Who is signed in, sync state, items that need a newer version, device fingerprint |  |
| `server_info` | `{server}` | what a server is: its protocol versions, software version and features |  |
| `capabilities` |  | What this app and its server can use together: protocol version, shared features, and features only one side has |  |
| `sign_in` | `{server, handle?, password, ticket?, link?}` | handle may be left out with a ticket (email_verify, git_verify) that leads to one account; the password is always needed (or pair the device). link: true links the ticket's address or Git account to the account | PERSON_ONLY |
| `register` | `{server, handle, name, password, invite?, ticket?, setup_token?}` | an invite, or a ticket from email_verify or git_verify whose answer said may_register; the new account keeps the ticket's address or Git account and joins the spaces of its invites. On a server whose server_info says setup.needed, only setup_token (bfsetup_…, from the file setup-token in its data folder or its console) registers, and makes the first server admin; refused otherwise with code setup_required -> {account, handle, name, server, admin, spaces, session} | PERSON_ONLY |
| `reauthenticate` | `{password}` | type the password again for sensitive admin changes in the next few minutes (admin keys, sign-up, federation, secrets, whole-space exports), after an error with code reauth_required -> {ok, session} | PERSON_ONLY |
| `session_info` |  | This device's session: {kind: web\|app\|agent\|internal, created_at, last_used, idle_minutes, expires_at, absolute_expires_at, reauth_at, fresh, fresh_until, rotate_after?, expires_soon?} |  |
| `email_start` | `{server, email}` | mail a sign-in code to an address (server feature signin.email); the same answer whether or not it has an account -> {sent, digits, expires_at} | PERSON_ONLY |
| `email_verify` | `{server, email, code}` | trade the code for a ticket, on the device that asked -> {ticket, expires_at, email, accounts: [{handle, name}], invites: [{id, spaces: [{id, name}], from, role, expires_at}], may_register}. Then sign_in or register with the ticket | PERSON_ONLY |
| `git_verify` | `{server, host, token}` | trade a token of yours for one of the server's Git hosts (server_info.onboarding.git has each one's scopes and token_url) for a ticket; the token is used once and never kept -> {ticket, expires_at, git: {host, login, name}, accounts, invites: [], may_register} | PERSON_ONLY |
| `pair_start` |  | Let a new device into your account from this one (server feature pairing) -> {pair, code, url (show it as a QR code), server, expires_at, state}; then pair_status and pair_approve | PERSON_ONLY |
| `pair_claim` | `{url \| server + code}` | on the new device, signed out: take the code with this device's own key -> {pair, state, account, server, expires_at}; then pair_status until state is done | PERSON_ONLY |
| `pair_status` | `{wait?}` | how the pairing on this device stands, waiting up to wait seconds for a change -> {side: old\|new, state: waiting\|claimed\|answered\|ready\|approved\|done\|rejected\|expired, number? (123 456: both devices must show the same), device?, account?}. On the new device, done means it is signed in | PERSON_ONLY |
| `pair_approve` | `{number}` | let the new device in, with the number a person compared on both screens; signed by this device | PERSON_ONLY |
| `pair_reject` |  | Turn the new device away (the numbers differed, or it isn't yours) | PERSON_ONLY |
| `identity` |  | Your linked email address and Git accounts, which only you and server admins see -> {email: {email, verified_at} \| null, git: [{host, login, linked_at}]} | PERSON_ONLY |
| `identity_link` | `{ticket}` | link the address or Git account a ticket proves to your account, so a later ticket finds it | PERSON_ONLY |
| `identity_unlink` | `{host?}` | unlink your address, or the Git account at host | PERSON_ONLY |
| `sign_out` | `{erase?}` | end the session; erase deletes the local library | PERSON_ONLY |
| `sync` | `{wait?}` | send queued changes and fetch new ones |  |
| `outbox` |  | Changes waiting to be sent, and ones the server refused |  |
| `discard` | `{id}` | drop a refused change from the outbox | PERSON_ONLY |
| `retry` |  | Try refused changes again |  |
| `spaces` |  | Your spaces with unread counts; muted: true for spaces you muted, folder and folder_name for your own folders |  |
| `joinable` |  | Open spaces you could join |  |
| `join` | `{space}` |  |  |
| `leave` | `{space}` |  |  |
| `create_space` | `{name, topic?, kind?: open\|closed\|secret\|dm, project?, e2ee?}` | e2ee makes it end-to-end encrypted (MLS); fixed for the space's life |  |
| `e2ee_status` | `{space}` | an encrypted space's group: epoch, cipher suite, whether this device has joined, which members and agents can read it, who is waiting, removals still to commit |  |
| `update_space` | `{space, name?, topic?, archived?}` |  |  |
| `members` | `{space}` |  |  |
| `add_member` | `{space, handle, role?: member\|admin\|guest\|agent}` |  |  |
| `remove_member` | `{space, handle}` |  |  |
| `people` |  | Everyone on the server, each with avatar {url, hash} when they have a picture |  |
| `avatar` | `{account?}` | someone's picture (yours without account): {account, handle, name, avatar: {url, hash} \| null} |  |
| `avatar_set` | `{file \| data, account?}` | set your picture, or an agent's you manage (account): file is a path on this device, an f_ id or a file object; data is the image in base64. PNG, JPEG, GIF (first frame) or WebP, at most 2 MiB and 1024×1024; metadata is removed on this device before it is sent |  |
| `avatar_clear` | `{account?}` | take your picture down, or an agent's you manage (server admins: anyone's) |  |
| `avatar_fetch` | `{account? \| hash?, size?, save_to?}` | download a picture and check it against its hash: {hash, mime, size, verified, data (base64) \| path} |  |
| `feed` | `{space?, before?, limit?, unread_only?}` |  |  |
| `lanes` |  | Home: needs you, agent reports, following, everything else, my tasks |  |
| `tree` | `{post, focus?, max_depth?}` | a post with its comment tree |  |
| `post` | `{space, title, body?, type?, no_bump?, card?, files?}` | card is {kind, title, fields?: [{label, value}], actions?: [{id, label, action, params?}]}, shown with the post; files are file objects from file_upload, f_ ids or paths on this device (uploaded first), attached after the post |  |
| `comment` | `{post, parent?, body, kind?, anchor?, card?, files?}` | files as for post |  |
| `edit_post` | `{post, title?, body?, card?}` | card replaces the post's card |  |
| `edit_comment` | `{comment, body}` |  |  |
| `delete` | `{target}` | a post or comment |  |
| `resolve` | `{post, answer?, reopen?}` |  |  |
| `branch` | `{post, comment, title, space?, move?}` |  |  |
| `task` | `{post? or space?, title, body?, comment?, task?, owner?, due?, start?, milestone?, depends_on?, status?, priority?, labels?, estimate_minutes?, sprint?, fields?, kind?: task\|epic, parent?, repeat?: {every: day\|week\|month\|weekday, interval?, until?}}` | with space and no post, a request post titled like the task (body its text) is made for it first and answered as post; due and start in ms (start null clears it); depends_on is [task id or {task, lag_days?}], [] clears, left out keeps; a milestone has no start and sits on its due date; estimate_minutes (1-100000) is how long it should take, left out keeps, null clears |  |
| `task_status` | `{task, status}` | a built-in status (todo, doing, done, cancelled) or a custom status's id, whose category the task takes; marking a repeating task done makes its next occurrence (answered as next) |  |
| `task_update` | `{task, sprint?, status?, fields?, kind?: task\|epic, parent?, repeat?}` | change a task's project members; each left out keeps, null clears (sprint: back to the backlog); fields replaces all its values |  |
| `task_fields_set` | `{task, values}` | set some of a task's custom field values ({field id: value}; null removes one), checked against the space's fields |  |
| `field_defs` | `{space, archived?}` | the space's custom task fields: [{id, name, type, options, archived}] |  |
| `field_def_save` | `{space, id?, name, type: text\|number\|date\|select\|multi\|person\|url, options?, archived?}` | make or change a custom field (its type can't change); space admins |  |
| `field_def_delete` | `{id}` | remove a custom field and its values from every task; space admins |  |
| `status_defs` | `{space, archived?}` | the space's statuses: [{id, name, category: todo\|doing\|done\|cancelled, color, position, archived, builtin}]; a built-in one stands in for each category with no custom status |  |
| `status_def_save` | `{space, id?, name, category, color?, position?, archived?}` | make or change a custom status; its category is what done-ness goes by; space admins |  |
| `sprints` | `{space, archived?}` | the space's sprints, earliest first: [{id, name, start, end, goal, state: planned\|active\|closed, closed_at, velocity: {planned, done, planned_minutes, done_minutes, carried}}] |  |
| `sprint_save` | `{id?, space, name, start, end, goal?, archived?}` | make a sprint (space, name, start and end in ms) or change one (id; left out keeps); space admins |  |
| `sprint_close` | `{id, move_open_to?, reopen?}` | close a sprint; its open tasks move to move_open_to (another sprint) or the backlog; reopen: true opens it again |  |
| `tasks` | `{space?, mine?, status?, include_closed?}` | each with start, milestone, depends_on, goals, estimate_minutes and assignees, and sprint, status_id, status_name, fields, kind, parent, rollup (epics), repeat, repeat_of and occurrence |  |
| `task_depend` | `{task, waits_for, lag_days?, remove?}` | make a task wait for another one in its space to finish (lag in days), or stop waiting (remove); loops are refused |  |
| `gantt` | `{space}` | what a Gantt chart needs: tasks (cancelled left out) with start, due, milestone, depends_on, owner, status, late and waiting, and the space's goals |  |
| `time_start` | `{task or post, note?}` | start a timer on a task or post; you have one running at a time, so a running one is stopped first (answered as stopped) |  |
| `time_stop` |  | Stop your running timer; answers {entry, minutes} (rounded, 1 to 1440) |  |
| `time_log` | `{task or post, minutes, at?, note?}` | log time by hand: minutes 1-1440, at (ms) when it began, by default minutes ago |  |
| `time_entries` | `{space?, person?, since?, until?}` | time entries in your spaces, newest first: [{id, person, task, task_title, post, post_title, space, space_name, started_at, minutes, note, running}]; since and until (ms) bound started_at; a running timer counts the minutes so far |  |
| `time_delete` | `{id}` | delete a time entry: your own, or anyone's with manage.posts in its space |  |
| `time_report` | `{space?, by: person\|task\|space\|day, since, until, utc_offset?}` | minutes logged in the range, [{key, label, minutes}]; by task, time on a post without a task is keyed by the post; by day keys are YYYY-MM-DD, utc_offset minutes east of UTC |  |
| `workload` | `{space?, since, until}` | per person, [{person, tasks: [{task, title, space, status, due, start, estimate_minutes, planned_minutes, logged_minutes}], planned_minutes, logged_minutes, capacity_minutes}]: each open task's estimate is spread evenly from start to due (only a due date or only a start: all on that day; neither: left out) and the part in the range is planned; logged is time entries in the range; capacity is the weekly capacity scaled to the range, null if unset or offline |  |
| `workload_capacity_set` | `{person?, minutes_per_week}` | how many minutes a week someone can work (0-10080, null clears); yourself, or anyone if you're a server admin |  |
| `goal` | `{space or goal, title?, description?, target?, owner?, status?: on_track\|at_risk\|off_track\|done, progress?, archived?}` | make a goal (space and title) or change one (goal; fields left out keep); target in ms; progress 0-100 sets it by hand, null works it out from linked tasks |  |
| `goals` | `{space?, goal?, archived?}` | goals with progress, tasks done of total, owner and linked tasks and posts |  |
| `goal_link` | `{goal, target, on?}` | link a task or post in the goal's space to it (a post brings its tasks); on false unlinks |  |
| `portfolios` |  | Portfolios you made or that are shared with everyone, with the spaces you can see in each |  |
| `portfolio` | `{portfolio}` | each project you can see in it, with open, done and overdue tasks, milestones in the next 30 days, goals by status, heat (hot\|warm\|cooling\|cold) and risk (on_track\|at_risk\|off_track) with reasons, and totals |  |
| `set_portfolio` | `{portfolio?, name?, spaces?, shared?, remove?}` | make a portfolio (name and spaces: space ids you're in) or change yours (fields left out keep); shared shows it to everyone; remove deletes it |  |
| `react` | `{target, emoji, on?}` |  |  |
| `card_action` | `{target, id, confirmed?, ...input}` | press button id of the card on post or comment target. Buttons may run only ai_borrow_answer, app_action, basecamp_action, forge_action, form_submissions, meeting_tasks, react, resolve, run_permission, skill_review, t3_action, tool_action or voice_join (the huddle the card is for), always on that post; one that changes an issue or to-do outside (anything but a comment), answers or denies an agent's request, allows an ACP agent's tool, approves a skill, or approves a run on your lent AI, needs confirmed: true, else the error starts "confirm:". Other members are input, such as body |  |
| `run` | `{post, agent, state, run?, steps?, summary?, request_comment?, result_comment?, node?, artifacts?}` | node is a device id or "here"; artifacts [{kind: plan\|screenshot\|walkthrough\|diff\|change_post\|file, title, url\|post\|comment}] adds what the run made |  |
| `runs` | `{space?, state?: active\|queued\|running\|paused\|waiting\|done\|failed\|cancelled\|review, agent?, mine?, node?, commission?, limit?, before?}` | Forge Floor: agent runs in every space you're in, newest activity first, with steps, node, runner, review and artifacts; before is the last run's seq, for the next page |  |
| `run_control` | `{run, do: pause\|resume\|stop\|retry, node?}` | control a run (who asked, space admins, or the node's owner); retry queues it again on the same node, on node (a device id or "here"), or on "any" node taking work |  |
| `agent_start` | `{space, ask, agents: [id or @handle], node?: device id\|"here"\|"any", sandbox?: {provider: row id from sandbox_providers, size?, minutes?, skills?: [names], network?: "none"}, title?, post?, commission?, on?: @lender, repo?, branch?}` | ask several agents at once: a new Request post (unless post), one comment mentioning them all, one queued run each -> {post, comment, runs}; with commission, the runs start in that commission (a stopped one is resumed first, if you may); with on, one agent on that teammate's lent AI (as ai_borrow_request); with sandbox (in place of node), each run works in a machine of its own that is deleted at the end: refused before anything starts past the provider's limits, when a named skill isn't approved and granted to the agent, or for a cloud provider in an encrypted space (see sandbox_check) |  |
| `worktree_remove` | `{run, discard?}` | the node's owner, in person, on the node itself: remove the working copy a run was given (feature worktrees; runs show it as worktree: {kind: worktree\|clone, branch, base, dirty, ahead, path? (only on the node)}). Refused while the run is at work, and when files aren't committed or commits are on no other branch or remote; the answer then has lost: {uncommitted: {count, files}, untracked: {count, files}, unpushed: {count, branch, commits: [{id, title}]}, unknown?}. discard: true removes it all the same, with the run's branch -> {run, removed, branch, branch_deleted, discarded?} | PERSON_ONLY<br>LOCAL_ONLY |
| `sandbox_providers` | `{space?}` | the ways to get a sandbox for agent runs (feature sandboxes): containers on nodes, and cloud providers a server admin connected: [{id, provider: local\|boat, name, paid, local, status: ready\|sign_in\|limit_reached\|error, error?, can_start, reason?, limit?: {kind: usd_month\|running, resets_at?}, sends: [{kind: code\|thread\|ai_key\|skills, name?}], sizes: [{id, label, cpus, memory_gb, usd_per_hour?}], limits, used: {usd_month, usd_running, running, estimated, month_start}, warnings?, allow_ai_key? (cloud rows)}]; usd_per_hour absent means unknown, 0 free |  |
| `sandbox_connect` | `{provider: "boat", name?, api_key, spaces?: [space ids] (none: every space), limits: {usd_month: number\|null, minutes_per_run?, running?, agents_may_start?}, allow_ai_key?: bool}` | server admins, in person: connect a cloud provider for agent sandboxes; allow_ai_key (default false) lets its sandboxes hold the server's AI key, which the agent can read, and runs that need it are refused without it; the key is checked, stored encrypted and never shown again -> the provider's row | PERSON_ONLY |
| `sandbox_update` | `{id, name?, api_key?, spaces?, limits?, allow_ai_key?}` | server admins, in person: change a sandbox provider's key, spaces or limits, or whether its sandboxes may hold the server's AI key | PERSON_ONLY |
| `sandbox_disconnect` | `{id}` | server admins, in person: disconnect a sandbox provider; its running sandboxes are stopped and deleted, and its key forgotten once they are gone | PERSON_ONLY |
| `sandbox_check` | `{space, agents, sandbox?: {provider, size?, minutes?, skills?, network?}, node?, ask?, repo?, branch?, commission?}` | what agent_start would do, without starting anything: what a sandbox would send out and cost, and for every start the isolation runs would get (feature isolation) -> {sends: [{kind, name?}], usd_estimate?, isolation: level\|null, enforced_preview: {isolation: {level, backend}, network, files, limits, credentials}\|null, gaps: [{text, reason?}], can_start, reason?} |  |
| `sandboxes` | `{space?, run?}` | sandboxes of agent runs in your spaces, newest first: [{id, provider, provider_name, local, run, post, space, agent, started_by, asked_by?, state: starting\|preparing\|running\|stopping\|paused\|gone\|failed, started_at, ends_at, ending_soon, usd_estimate?, usd_at_end?, usd?, estimated, still_running, error?, skills, left?}] |  |
| `sandbox_stop` | `{id}` | who asked for the run, or an admin: save the run's work (a branch, else a patch) and delete its sandbox |  |
| `sandbox_extend` | `{id, minutes}` | who asked for the run, or an admin: give a sandbox more time, within the provider's limits |  |
| `isolation_settings` | `{}` | the server's isolation setting (feature isolation): which level runs get when several are possible (null: the strongest a node can enforce), the minimum, and whether none is allowed at all -> {default, minimum, allow_none, can_change, warning?}; levels, weakest first: none, account, process, container, vm, cloud |  |
| `isolation_set` | `{default?: level\|null, minimum?: level, allow_none?}` | server admins, in person: change the isolation setting; none needs allow_none, and a node that can't meet a run's minimum refuses the run -> as isolation_settings | PERSON_ONLY |
| `agent_policy` | `{agent: id or @handle (or * for every agent, server-wide), space?}` | an agent's policy (feature isolation): the one set in the space (or server-wide, without space), the floor's level, credentials it may be given, and the policy its runs get with the server's floor -> {agent, space, policy, floor: level, floor_policy, credentials_available: [names], effective, set_by?, updated_at?} |  |
| `agent_policy_set` | `{agent, space?, isolation_min?, files?: {read?: [paths], write?: [paths]} (inside the run's checkout), network?: none\|ai_only\|open\|[hosts], credentials?: [variable names], max_minutes?, cpus?, memory_gb?, disk_gb?, processes?}` | set an agent's policy: in a space, its admins (a signed event every member sees); without space, server admins in person for the server-wide floor that spaces can tighten but never loosen; never an agent, nor anyone for themselves -> {agent, space, ok} or as agent_policy | PERSON_ONLY |
| `commission` | `{space or commission, title?, brief?, owner?: @handle, post?, archived?}` | make a commission, agent runs in one space working toward one outcome (space and title), or change one (commission; fields left out keep, null clears owner and post). owner is the person who reviews it, by default whoever made it; post is its home post -> {commission} | PERSON_ONLY |
| `commissions` | `{space?, commission?, archived?, status?: stopped\|waiting\|running\|paused\|queued\|review\|failed\|done\|empty}` | commissions in your spaces, latest activity first: [{id, space, space_name, title, brief, owner, post, status, counts, runs, stopped?, review?, checks_summary?, can_manage, can_review, created_at, updated_at, archived}] |  |
| `commission_run` | `{commission, run or runs: [ids], on?}` | put runs in a commission, or take them out with on false (runs you asked for, or any as a space admin); a run is in one commission at a time, the last it was put in | PERSON_ONLY |
| `commission_control` | `{commission, do: pause\|resume\|stop}` | run_control on each of its runs you may control -> {commission, changed: [run], refused: [{run, reason}]}. stop also keeps its queued runs from starting, wherever they are placed, until it's resumed (who made it, its owner, a space admin; what a space admin stopped, only one resumes) | PERSON_ONLY |
| `commission_review` | `{commission, verdict: accept\|send_back, note?, runs?: [ids]}` | its owner or a space admin accepts the outcome and every result waiting for review (not while a run is unfinished), or sends back the runs named (else all waiting) with the note -> {commission, reviewed: [run], refused: [{run, reason}]} | PERSON_ONLY |
| `run_review` | `{run, verdict: accept\|send_back, note?, at?}` | accept a finished run's result, or send it back: the note becomes a new request comment and the run is queued again; at (an object of check?, evidence?, t_ms?) points at a check, a piece of its evidence and a moment in a recording, added to the comment as a blastfurnace://run/… link |  |
| `review_inbox` |  | Finished runs you asked for that wait for your review |  |
| `run_check` | `{run, name, kind: test\|build\|lint\|typecheck\|ui\|e2e\|manual\|ci\|other, status: running\|pass\|fail\|skipped\|error, id?, summary?, command?, started_at?, finished_at?, counts?, evidence?}` | record a check on a run you're the agent, node or asker of, as a signed event; the same id again changes it (running, then pass). counts is [passed, failed, skipped] as an object; evidence is a list of [kind?: video\|screenshot\|log\|file\|url\|trace, title?, local_file or file (f_ id) or url, mime?, duration_ms?, poster?, markers?: list of t_ms, label, step?, status?: pass\|fail; captured_at?, device?]; a local_file is uploaded first and its sha256 signed -> {run, check, status, events} |  |
| `record_check` | `{run, name, kind, status, id?, summary?, command?, counts?, evidence?}` | the same as run_check: record test results, a build or a UI walkthrough on your run, with evidence (local_file paths are uploaded) -> {run, check, status, events} |  |
| `attach_evidence` | `{run, check, local_file?, file?, url?, kind?: video\|screenshot\|log\|file\|url\|trace, title?, mime?, duration_ms?, poster?, markers?, device?}` | add a screen recording, screenshot, log or link to a check already recorded (one of local_file, file as an f_ id, or url); the check is signed again with it. markers: [t_ms, label, step?, status?] objects -> {run, check, evidence (its index), events} |  |
| `run_checks` | `{run}` | a run's checks, each verified against its signed event -> {run, verdict: pass\|fail\|partial\|none, checks: [id, name, kind, status, summary, command, started_at, finished_at, counts, evidence, signed_by, event, signature_ok], evidence_total, signed_by, signature_ok} |  |
| `file_url` | `{file, ttl?}` | a short-lived link to a file you may read that works without signing in (for a video player); ttl in seconds, 300 by default, at most 3600 -> {url, expires_at, ttl} |  |
| `evidence_fetch` | `{run, check, to, evidence?}` | save a check's evidence file (evidence: its index, 0 by default) to a path or folder on this device; its SHA-256 must be the one the signed check states, else nothing is kept -> {path, size, sha256, verified, evidence} | LOCAL_ONLY with `to` |
| `ai_offer_set` | `{offer?, node?: device id\|"here", runner?, label?, to?: {people: [@handle\|id], groups: [@group], spaces: [space id]}, limits?: {runs_per_day?, max_concurrent?, max_minutes?, spend_cap_usd?, spaces?, repos?, tools?: ask_lender\|read_only\|allow_edits}, approve?: auto\|ask, agent?, expires_at?, paused?, exclusive?}` | lend the AI on one of your nodes (feature ai.lend); fields left out keep (new: ask, 10 a day, 1 at a time, 30 minutes); secrets stay on the node -> the offer | PERSON_ONLY |
| `ai_offers` |  | Offers of AI: {mine: your offers with who they're for and today's usage, available: live offers you may borrow, each with the spaces you can use it in} |  |
| `ai_offer_revoke` | `{offer, pause?, running?: stop\|finish}` | withdraw an offer (or pause it: resume with ai_offer_set paused: false); waiting requests are cancelled; runs under way stop or finish (default finish) -> {offer, status, cancelled, events} |  |
| `ai_borrow_request` | `{lender, space, prompt, offer?, post?, agent?, repo?, branch?, title?}` | ask for an agent run on a teammate's lent AI: a Request post (unless post), your ask with a card "Agent of @you, on @lender's AI", and a run placed on their node, queued (auto) or waiting for their approval (they get a card and a nudge) -> {request, status: approved\|pending, run, post, comment, attribution} |  |
| `ai_borrow_requests` | `{dir?: incoming\|outgoing, status?: pending\|approved\|declined\|cancelled}` | requests to use your AI (incoming) and yours to others' (outgoing), with run state, minutes and cost |  |
| `ai_borrow_answer` | `{request, approve: true\|false, limits?: {max_minutes?}}` | the lender approves (queues the run on their node) or declines (stops it) a waiting request; also the card's buttons | PERSON_ONLY |
| `ai_usage` | `{as?: lender\|borrower, with?: @handle}` | usage of lent AI: lent (what others ran on yours, per borrower and offer) and borrowed (what you ran on others'): runs today, minutes, cost |  |
| `ai_borrow_check` | `{run}` | (a lender's worker) may this run placed on this device start? -> {allowed, borrowed, wait?, reason?, max_minutes?, attribution?}; records the start of a borrowed run |  |
| `ai_borrow_tool_ask` | `{run, tool?}` | (a lender's worker) an ACP agent on a borrowed run asks to use a tool: nudge the lender, who answers on the run's post |  |
| `ai_borrow_done` | `{run, ok, outcome?: done\|failed\|stopped\|timed_out, cost_usd?, tokens_in?, tokens_out?}` | (a lender's worker) a borrowed run finished, with its cost when the runner can tell |  |
| `memory` | `{scope?: mine\|team}` | notes kept in memory (yours on this device, or the team's on the server) |  |
| `memory_read` | `{path, scope?}` |  |  |
| `memory_write` | `{path, body, scope?}` | add or replace a note (Markdown) |  |
| `memory_delete` | `{path, scope?}` |  |  |
| `memory_folder` | `{folder?}` | keep your notes as files in this folder (an Obsidian vault); null puts them back in the encrypted library | PERSON_ONLY<br>LOCAL_ONLY |
| `library` |  | The team's Library: specs, manuals, past jobs (written up by the Scribe) and logs |  |
| `library_read` | `{path}` |  |  |
| `library_write` | `{path, body}` | add or fix a document (jobs and logs are the Scribe's) |  |
| `library_delete` | `{path}` | Maesters only |  |
| `maesters` |  | Who looks after the Library |  |
| `set_maester` | `{handle, on}` | server admins only | PERSON_ONLY |
| `calendar` | `{from?: 2026-12-14, days?: 14, space?}` | the team's events and the calendars it brought in |  |
| `calendar_add` | `{title, start: 2026-12-14T09:00, end?, tz?: Asia/Tokyo, all_day?, kind?: gathering\|guildhall\|council\|huddle\|event\|deadline, space?, location?, notes?}` |  |  |
| `calendar_delete` | `{id}` |  |  |
| `calendars` |  | Calendars brought in from Google, Outlook, iCloud or a CalDAV server |  |
| `calendar_connect` | `{name, kind: ics\|caldav, url, username?, password?, space?}` | Master Smiths |  |
| `calendar_disconnect` | `{id}` |  |  |
| `calendar_link` |  | Your private link to subscribe to the team's calendar from Apple, Google or Outlook Calendar |  |
| `firewall` |  | The team's prompt firewall policy (mode: block\|redact\|warn\|off; exempt_dms) |  |
| `set_firewall` | `{mode, exempt_dms?}` | server admins only | PERSON_ONLY |
| `firewall_scan` | `{text}` | the secrets in a text, and the text with them redacted |  |
| `memory_context` |  | Your and the team's memory index, for an agent's prompt |  |
| `nodes` | `{space?}` | machines offering to run agents |  |
| `share` | `{file \| text+name, start?, end?, post? \| space?, title?, note?}` | send code from a file (lines start..end) to a thread; with neither post nor space, to the last thread shared to | LOCAL_ONLY with `file` |
| `offer_node` | `{name, runners?, accepting?, runs_programs?, space?}` | this device runs agents (in one space, or all of yours); runs_programs false: it only asks its AI and posts the answer, so there is no program to isolate |  |
| `hand_off` | `{run, node}` | move a run to another node (a device id, or "here") |  |
| `node_runs` |  | Runs placed on this device that are waiting, under way, paused or waiting for approval |  |
| `acp_agents` | `{space?, node?, local?}` | ACP agents (Claude Code, Codex, Goose, … through their ACP adapters) that nodes offer: [{agent, runner: "acp:&lt;name>", node, node_name, space, account, accepting, active_runs}]; node is a device id or "here"; local reads this device's acp.json instead: {config, exists, agents, permissions, permission_timeout_secs, fs, terminal, repos} | LOCAL_ONLY with `local` |
| `run_permission` | `{run, option, kind?}` | answer the permission request an ACP agent's run waits on (who asked for the run, or a reviewer): option is an optionId from the request's acp_permission card; signs an acp_permission_answer comment and sets the run running -> {run, option, outcome: allowed\|denied, comment} | PERSON_ONLY |
| `search` | `{query, space?, limit?}` |  |  |
| `find` | `{query, space?, limit?, team?}` | search everything: posts, comments, code, tasks, runs, my memory, and (team) the Library, the team's memory and the calendar. Operators: kind:post\|comment\|code\|task\|run\|list\|library\|memory\|event, from:handle, in:space-id, in:#space-name, in:@handle (a direct message), before:/after:/on:YYYY-MM-DD, during:YYYY-MM or YYYY, has:file\|link\|image\|poll\|task\|pin, is:unread\|saved\|pinned\|thread\|mine, mentions:@handle (or me), "phrases", -word and -"phrase" (leave out), any: (match any word). Filters run on this device, so they work in encrypted spaces too (feature search 2) |  |
| `reindex` |  | Rebuild this device's search index |  |
| `lists` | `{space?, pinned?: a post id, event id or "space", archived?}` | lists (trackers) you can see |  |
| `list` | `{list}` | a list's columns and items |  |
| `list_create` | `{space, name, columns?: [{id, name, ty: text\|status\|select\|person\|date\|number\|check\|link, options?}], view?: table\|list\|board, group_by?, pinned?: [ids]}` |  |  |
| `list_update` | `{list, name?, columns?, view?, group_by?, pinned?, archived?}` |  |  |
| `list_pin` | `{list, target: post id, event id or "space", on?}` | pin a list to a post, a meeting or the space |  |
| `list_item` | `{list or item, item?, values: {column id or name: value}, position?}` | add or change an item; people by handle |  |
| `list_item_remove` | `{item}` |  |  |
| `list_import_tasks` | `{list}` | add the space's open tasks to a list, linked |  |
| `counter_setup` | `{space, slug, name?, open?, forecourt?, welcome?, pow_bits?, sla_hours?, resolution_hours?, sla_warn_percent?, business_hours?: {days, start, end, tz_offset_minutes}, sla_alerts?, widget_origins?, mail?, forum_posting?: off\|review\|open, notify_url?}` | open a space to the public as The Counter (support) with The Forecourt (forum), or change its settings (those left out stay); space admins |  |
| `lock_setup` | `{passcode, touch_id?}` | set the second lock's passcode; returns a 12-word recovery phrase, shown once |  |
| `lock` | `{space or post}` | hide it on this device until unlocked |  |
| `lock_remove` | `{space or post}` | stop locking it (unlock first) |  |
| `unlock` | `{passcode or phrase}` | open locked spaces and posts until idle |  |
| `relock` |  | Lock again now |  |
| `lock_status` |  | What's locked, and whether it's open |  |
| `lock_settings` | `{relock_minutes?, touch_id?}` |  |  |
| `logs` |  | This device's encrypted logs (PLE1): agent runs in full, with their working files | LOCAL_ONLY |
| `log_read` | `{path}` | open one log with this device's key | LOCAL_ONLY |
| `logs_wipe` | `{keep_days?}` | shred logs older than that (0 for all) | LOCAL_ONLY |
| `log_retention` | `{days?}` | how long logs are kept before they're shredded; without days, the current setting -> {days} | LOCAL_ONLY |
| `log_escrow` | `{cert?, remove?: fingerprint}` | add a FrontierStack escrow holder's certificate (JSON), remove one by fingerprint, or list them [{holder, fingerprint}] | LOCAL_ONLY |
| `bellows` | `{space?}` | the Bellows: your setting, each project's level and heat (hot, warm, cooling, cold), charges, today's nudges with why, your reminders |  |
| `bellows_set` | `{space or post, level: off\|gentle\|steady\|full}` | how hard Blastfurnace drives a project or a charge (Artisans and space admins; a post's author for their post) |  |
| `bellows_me` | `{level?, quiet_start?: HH:MM, quiet_end?, digest_hour?, tz_offset?}` | your own Bellows, which caps how hard you're nudged |  |
| `remind` | `{text, at? (time) or in_minutes?, post?, comment?, for?: handle, kind?: at\|repeat\|no_reply\|until_resolved\|when_build, every_minutes?, ref?}` | a reminder; no_reply fires only if nobody else has replied by then; when_build (on a pull request's post) fires when its CI turns green or red, for ref: the PR (owner/repo#12), a branch or a commit sha |  |
| `remind_cancel` | `{id}` |  |  |
| `nudge` | `{id, snooze_hours?, not_me?, done?}` | answer a nudge |  |
| `bellows_tick` |  | Run the Bellows now (server admins) |  |
| `channel_adapters` |  | Messaging channels (Tuyeres) for server admins: [{kind: discord\|email\|line\|matrix\|sms\|telegram\|whatsapp, name, configured, enabled?, inbound?, config?, secrets_set?, webhook_url?, error?, linked, capabilities: {inbound, verified_by, threaded_replies, buttons, receipts, max_len, window_hours}}]; never the secrets |  |
| `set_channel_adapter` | `{kind, enabled?, inbound?, ...config}` | set up a messaging channel (server admins). Telegram {token}; Discord {application_id, public_key, bot_token}; Matrix {homeserver, access_token}; WhatsApp {phone_number_id, access_token, app_secret, template?, template_language?, api_version?}; LINE {channel_access_token, channel_secret}; SMS (Twilio) {account_sid, auth_token, from or messaging_service_sid}; Email {send_url, from, send_token?, inbound_address?}. Checks the credentials and registers the webhook where the platform allows; enabled: false is the kill switch, inbound: false stops what comes in. Secrets the server makes are in show_once |  |
| `channel_link_code` | `{kind}` | a one-time code (15 minutes) to send to the channel's bot, which links your account there -> {kind, code, expires_at, how} |  |
| `channel_identities` |  | Your linked messaging accounts, and the channels you can link: {identities: [{id, kind, external, name, linked_at, last_inbound}], available: [{kind, name}]} |  |
| `channel_unlink` | `{id or kind}` | unlink a messaging account |  |
| `delivery_prefs` |  | How Blastfurnace reaches you off the app: {channels: [kind…] in order, fallback, kinds: {nudges, reminders, digests, mentions}, quiet_start, quiet_end, tz_offset, digest_hour} (quiet hours are your Bellows ones) |  |
| `set_delivery_prefs` | `{channels?: [kind…], fallback?, kinds?: {nudges?, reminders?, digests?, mentions?}, quiet_start?: HH:MM, quiet_end?, tz_offset?, digest_hour?}` |  |  |
| `delivery_receipts` | `{limit?}` | messages sent to your channels, newest first: [{id, kind, purpose: nudge\|reminder\|digest\|mention\|answer, status: queued\|sending\|sent\|delivered\|read\|failed, reason, post, nudge, attempts, fallback_from, at, updated_at}] |  |
| `mail_settings` | `{domain?, enabled?, max_bytes?, authserv_id?, digest_hour?, time_zone?}` | project mail for server admins; with any field, set it -> {domain, enabled, max_bytes, authserv_id, digest_hour, time_zone (the default for spaces: UTC, an offset such as +09:00, or a zone name), inbound_url, inbound_secret_set, outbound: {ready, from}, how}. Mail comes in from a relay posting to inbound_url, signed with the email channel's inbound secret, and goes out through its send_url; delivery reports go to inbound_url (DSN) or /v1/mail/status (JSON) |  |
| `space_mail` | `{space}` | a space's mail address -> {space, name, enabled, ready, address (slug+tag@domain), task_address, alias, alias_address, guests: off\|guest\|moderate, stakeholders, held, digest_hour, time_zone, digest_default} |  |
| `space_mail_set` | `{space, enabled?, alias? ("" removes), guests?: off\|guest\|moderate, digest_hour? (0-23, null: the server's), time_zone? ("": the server's)}` | turn a space's address on or off, give it an alias, say what happens to mail from people who aren't members, and when stakeholders' digests go out (space admins; @furnace must be in the space) |  |
| `mail_threads` | `{space, limit?, before?}` | the space's email threads for a Mail tab, newest mail first (members) -> {space, threads: [{post, title, type, state, last_message_at, activity_at, messages, participants: [{kind: member\|stakeholder\|guest, name, email?, handle?}], unread (null when read state isn't known), held}], held, next_before}; pass next_before as before for more. A member's address shows only to them and space admins |  |
| `stakeholders` | `{space}` | people without an account who follow the space by email: [{id, email, name, added_by, added_at, last_digest, unsubscribed_at, unsubscribed_via: link\|one_click\|mail\|complaint, bouncing_at, bounce_reason, digest_hour, time_zone}]; unsubscribed people get no digest or notifications, bouncing addresses no automatic mail |  |
| `stakeholder_add` | `{space, email, name?, digest_hour?, time_zone?}` | add a stakeholder or update one (space admins); they get a daily digest and the comments on threads they write to, and can answer by email. digest_hour and time_zone are their own (null or "": the space's). Adding an address again clears a bounce mark, never an unsubscribe |  |
| `stakeholder_remove` | `{space, email or id}` | remove a stakeholder; their reply addresses stop working |  |
| `stakeholder_digest` | `{space}` | send the stakeholders their digest now (space admins) -> {queued} |  |
| `email_post` | `{post, comment?, to?: [email], note?}` | Email this / Reply by email: send a post or comment to the space's stakeholders or people who wrote to the thread by email (default: the people on the thread), each with a reply address -> {queued, to} |  |
| `email_approval` | `{post, approval, summary?, to?: [email]}` | ask stakeholders for an approval by email (reviewers and admins; default: every stakeholder); approval names the action (deploy, release, merge_main, money, delete, …); they answer with a one-time link or by replying approve or reject -> {request, action, native, to} |  |
| `email_approvals` | `{post?, request?}` | approval requests sent by email and their answers: [{request, post, action, native, summary, to, asked_by, at, satisfied, answers: [{email, name, approve, assurance: email, satisfies, via: link\|reply, reason, at}]}]; satisfies is never true for actions that need a native approval |  |
| `mail_held` | `{space}` | mail held for moderation (space admins): [{id, from, name, subject, excerpt, spf, dkim, dmarc, at, expires_at, post (the thread it answers), files: [{name, mime, size}], skipped}]; held mail and its files go after 30 days |  |
| `mail_moderate` | `{id, accept}` | post held mail as a guest's, with its files (accept: true), or drop it and delete its files |  |
| `mail_outbox` | `{space, limit?}` | mail the space sent, newest first (space admins): [{id, post, to, subject, purpose: digest\|notification\|email_post\|approval, status: queued\|sent\|failed, reason, attempts, at, updated_at, delivery: null\|{status: delivered\|deferred\|bounced\|complained, code, detail, at}}]; delivery is what the relay reported |  |
| `slag` | `{space?}` | the Slag list: what was cut, and why |  |
| `slag_add` | `{space or post, title, reason}` |  |  |
| `slag_remove` | `{id}` |  |  |
| `skills` | `{run?, space?, served?}` | the team's skill library: skills you can use, review or keep [{id, name, description, version, number, digest, files, executable, granted, archived, pending: [{version, number, post, space, proposed_by, flagged}], grants?}]; with served (or for agents and runs) only approved versions granted to you |  |
| `skills_list` | `{space?, run?}` | the approved skills granted to you, or to the Apprentice of run (BLASTFURNACE_RUN by default): [{name, description, version, number}] |  |
| `skill` | `{skill (a name or id), version?, run?, space?}` | one skill with its files {id, name, description, version, number, status, current, served, digest, files: {path: text}, entries, executable, statement, flagged, post, space}; a draft only for its reviewers |  |
| `skill_get` | `{name, space?, run?}` | an approved skill granted to you (or the run's Apprentice), its company signature and files checked: {name, description, version, number, digest, files: {path: text}, executable, verified}. Counted as a use |  |
| `skill_propose` | `{dir? (a skill folder with SKILL.md) or files?: {path: text}, space?, merge_of?: [skill…], note?}` | propose a new skill or a change; makes a draft version and a review post with the diff (in space, or the Skills space). Secrets are refused; prompt-injection text is flagged. -> {skill, name, version, number, status, post, space, digest, flagged, executable} | LOCAL_ONLY with `dir`<br>LOCAL_ONLY with `folder` |
| `skill_review` | `{version, decision: approve\|reject, note?}` | an Artisan of the review space or a Maester (a person, not the proposer) approves or sends back a draft; a flagged version needs a note |  |
| `skill_grant` | `{skill, company?: true \| space? \| account?}` | let the whole company (Maesters), a space (its admins) or a named Apprentice (Maesters) use a skill |  |
| `skill_revoke` | `{skill, company?: true \| space? \| account?}` | take a grant away |  |
| `skill_versions` | `{skill}` | every version: [{version, number, status: proposed\|approved\|rejected, current, digest, base, proposed_by, reviewed_by, note, post, flagged}] |  |
| `skill_rollback` | `{skill, version (an id or number)}` | serve an earlier approved version again (Maesters, Artisans of its review space) |  |
| `skill_usage` | `{days?}` | for the Maester: per skill uses (all, recent, by via), accounts, unused, stale, ungranted; and possible duplicates |  |
| `skill_curate` | `{agent?, days?}` | ask for the library to be tidied: a Request post with the usage report in the Skills space, and a run for agent (an Apprentice) on a node there |  |
| `skills_sync` | `{target?: claude\|codex\|both, dir?, dry_run?}` | write the approved skills you can see into ~/.claude/skills and ~/.agents/skills (or under dir), signatures checked; never touches skills it didn't write | PERSON_ONLY<br>LOCAL_ONLY |
| `skill_pull` | `{skill, target?, dir?, dry_run?}` | write one approved skill the same way | PERSON_ONLY<br>LOCAL_ONLY |
| `tools` | `{id?}` | tools asked for, built, approved and on the server's shelf (with an id: its files) |  |
| `tool_request` | `{space, name, kind?: cli\|skill\|mcp\|memory, description, agent?}` | make me a tool; with agent, an Apprentice is asked to build it |  |
| `tool_submit` | `{id, files?: {path: text}, dir?}` | send the built files (an agent's working folder by default); secrets are refused | LOCAL_ONLY with `dir` |
| `tool_review` | `{id, approve, note?}` | an Artisan (reviewer) approves or sends back; not the builder |  |
| `tool_publish` | `{id}` | a Master Smith puts an approved tool on the server's shelf (Tools/&lt;name>.md in the Library) |  |
| `tool_install` | `{id, dest?}` | install an approved tool on this device: CLIs and MCP servers to ~/.blastfurnace/tools/&lt;name>, skills to ~/.claude/skills/&lt;name>, memory into your notes | LOCAL_ONLY |
| `files` | `{space?}` | file stores connected to spaces (Google Drive, OneDrive and SharePoint, Dropbox, Box, Notion, Confluence); their files are cards in the Library under Files/ |  |
| `files_connect` | `{space, provider: google\|microsoft\|dropbox\|box\|notion\|confluence, name, client_id?, client_secret?, token?, api_token?, email?, base_url?, folder?, tenant?, access?: sharepoint\|selected\|onedrive, drive?}` | connect one (space admins); returns a sign-in address for OAuth providers. A microsoft one follows nothing until files_choose |  |
| `files_sign_in` | `{id}` | a fresh sign-in address |  |
| `files_browse` | `{id, site?, drive?, folder?, query?, url?, next?}` | look around SharePoint and your own OneDrive to choose what a microsoft file store follows (space admins): sites and "My files" first, a site's libraries with site, a library's folders and files with drive (and folder); query searches there; url is a pasted SharePoint address, answered as one row -> {items: [{id, name, kind: site\|library\|folder\|file, url, drive?, size?, modified?, by?}], next?} | PERSON_ONLY |
| `files_choose` | `{id, drive, folder? \| url, confirm?}` | what following a library or folder would let the space's members read -> {signed_in_as, files, truncated?, readers, warning}; with confirm: true follow it from now on, instead of what it followed before (space admins) | PERSON_ONLY |
| `files_search` | `{query?, space?, source?, limit?}` | files in the connected OneDrive and SharePoint libraries of your spaces, newest first, each with a card to put on a post or comment -> {files: [{file, source, name, kind, url, folder, size, modified, by, card}]} |  |
| `files_attach` | `{target \| post \| comment, source, file, body?, copy?}` | put a file from files_search on a post or comment, as a comment with a link card; copy: true also copies the file itself into Blastfurnace (people who aren't guests, under the upload limit) |  |
| `files_sync` | `{id}` | fetch changes now |  |
| `files_disconnect` | `{id}` | disconnect and take its cards out of the Library |  |
| `workflows` | `{space?}` | workflows you can see, with their webhook secret if you run the space |  |
| `workflow_save` | `{id?, space, name, workflow: {trigger: {on: post\|comment\|reaction\|task_done\|list_item\|schedule\|webhook\|manual\|bellows_nudge\|reminder_due\|bellows_level\|form_submitted, every_minutes?, at?, form?}, when?: [{field, op, value}], steps: [{do: comment\|react\|resolve\|reopen\|create_post\|add_list_item\|assign_task\|ask_agent\|call_url, ...}]}, enabled?}` | make or change a workflow (space admins); text takes {{post.title}} and other event fields |  |
| `workflow_remove` | `{id}` |  |  |
| `workflow_runs` | `{id}` | the last 50 runs and what each step did |  |
| `workflow_run` | `{id, post?, input?}` | run it now (space admins) |  |
| `workflow_simulate` | `{id?, space?, workflow?, event?, post?}` | try a saved workflow (id) or a draft (space and workflow) without acting: which conditions match and which steps would run, with their text filled in; without an event, the space's most recent one that fits the trigger (space admins) |  |
| `forms` | `{space?}` | intake forms in your spaces, with their links and how many responses; with a space, also its open posts (for a task form) and whether it's a Counter |  |
| `form_create` | `{space, title, description?, fields: [{id?, label, kind: short_text\|long_text\|choice\|multi_choice\|email\|date\|number\|checkbox\|file_link, required?, options?, help?}], target: {kind: task\|post\|ticket, post?, owner?, title?, ticket_kind?}, public?, open?, pow_bits?, confirmation?}` | make an intake form (space admins); each response becomes a task on a post, a Request post or a Counter ticket, written by @furnace with a form_submission card |  |
| `form_update` | `{form, title?, description?, fields?, target?, public?, open?, pow_bits?, confirmation?}` | change a form (space admins); open false stops responses |  |
| `form_delete` | `{form}` | remove a form and its list of responses; the posts, tasks and tickets it made stay |  |
| `form_submissions` | `{form, limit?}` | a form's responses, newest first (space admins) |  |
| `form_submit` | `{form, answers}` | answer a form as yourself; answers are {field id: value} |  |
| `form_builder` | `{space}` | a link to the form builder page for a space (space admins), for a web panel; good for 12 hours |  |
| `form_open` | `{form}` | a link to fill in a form as yourself, for a web panel; good for 12 hours |  |
| `spend` | `{by?: person\|space\|vendor\|kind\|item\|month, days?}` | AI and SaaS spend you can see, with what's missing |  |
| `spend_lines` | `{limit?}` | the latest spend lines |  |
| `budget` | `{space}` | the space's budget against its spend: {amount, currency, period, period_start, period_end, spent, forecast, remaining, over, forecast_over, other_currencies}; amount null when it has none |  |
| `budget_set` | `{space, amount, currency?, period?: month\|quarter\|year\|total}` | set the space's budget (space admins); amount null removes it |  |
| `spend_add` | `{vendor, item?, kind?: ai\|saas\|seat\|infra\|other, amount?, currency?, tokens_in?, tokens_out?, person?, space?, note?}` | record spend; AI usage is priced from the model |  |
| `spend_import` | `{file or csv, source?}` | CSV of date,person,space,vendor,item,kind,amount,currency,note (invoices, seats, KeyRotate or FrontierStack exports) | LOCAL_ONLY with `file` |
| `spend_prices` |  | Prices per million tokens for each model |  |
| `spend_price` | `{model, input?, output?, currency?}` | set a model's price per million tokens (Master Smiths); leave the prices out to remove |  |
| `counters` |  | The Counters you work, with how many tickets wait and how many are past their SLA |  |
| `counter` | `{space, status?}` | The Counter's tickets, most urgent first, each with sla {first_response_due, resolution_due, state: ok\|warning\|breached\|paused\|met}, tags and votes |  |
| `ticket` | `{ticket}` | one ticket, its SLA, and what the customer has seen |  |
| `ticket_update` | `{ticket, status?, priority?, assignee?, kind?, public?, tags?}` | status new/open/waiting/solved/closed (waiting, solved and closed stop the SLA clock); public puts it on The Forecourt |  |
| `desk_report` | `{space, from?, to?}` | The Counter's report for a period (ms or YYYY-MM-DD; the last 30 days by default): opened, closed, median first-response and resolution times, SLA met %, by priority, owner and tag, and the Forecourt's top suggestions by votes |  |
| `desk_report_csv` | `{space, from?, to?, to_file?}` | the Counter's report for a period as a CSV, one row per ticket, no customer names or addresses; space admins. With to_file (a path on this device) it is saved there -> {path, bytes, rows}; else -> {csv, rows} | LOCAL_ONLY with `to_file` |
| `ticket_reply` | `{ticket, body}` | answer the customer (also posted in the ticket's thread); other comments stay internal |  |
| `ticket_escalate` | `{ticket, space, title?, note?, type?}` | turn a report into a work post in a team space, linked both ways |  |
| `ticket_to_list` | `{ticket, list, values?}` | add a suggestion to a list, linked back to the ticket |  |
| `company` |  | This server's company id (a hash of its post-quantum key) and its signed record |  |
| `find_company` | `{id: c_…}` | find a company's servers through Blastfurnace's discovery table, checked against its key |  |
| `anchor` | `{post}` | snapshot an important thread for anchoring on the host's blockchain (space admins and checkers) |  |
| `anchors` | `{post}` | a thread's anchors: batch, Merkle proof, chain and transaction |  |
| `anchor_verify` | `{post}` | check the anchored snapshots against this device's own copy of the thread |  |
| `mark_read` | `{post}` |  |  |
| `mark_unread` | `{post}` |  |  |
| `mark_space_read` | `{space}` |  |  |
| `follow` | `{post, on?}` |  |  |
| `snooze` | `{post, until?}` | until is ms since 1970, null to wake |  |
| `versions` | `{target}` | earlier versions of a post or comment |  |
| `pin` | `{target, on?}` | pin a post or comment in its space (members), or unpin it with on: false (feature pins) |  |
| `pins` | `{space}` | the space's pinned posts and comments, newest first: [{target, post, kind, title, snippet, author, pinned_by, pinned_at}] |  |
| `save` | `{target, on?, note?, done?, remind_at? (ms or RFC 3339; null takes it away) \| remind_in_minutes?}` | save a post or comment for later (only you see it), or take it off with on: false; remind_at sets a Bellows reminder about it then (feature saved) |  |
| `saved` | `{done?}` | your saved items, newest first; done ones too with done: true |  |
| `set_status` | `{emoji?, text?, until? (ms) \| in_minutes?, clear?, dnd_minutes? \| dnd_until?}` | your custom status, and do not disturb (quiet like quiet hours until it ends; dnd_minutes: 0 ends it) (feature status) |  |
| `presence` | `{handles?}` | status and presence of people (all, or these handles): [{handle, emoji, text, until, dnd_until, presence: active\|away\|dnd, last_active}] |  |
| `usergroups` |  | User groups (@team handles): [{handle, name, description, members, mine}]; also updates which groups count as mentioning you (feature usergroups) |  |
| `usergroup` | `{handle, name?, description?, members?: [handles], add?, remove?}` | make a user group, or change one you made (server admins: any); mentioning @handle reaches its members in the space |  |
| `usergroup_delete` | `{handle}` | delete a user group you made (server admins: any) |  |
| `keywords` |  | Your notification keywords (feature keywords) |  |
| `set_keywords` | `{keywords: [words or phrases]}` | new posts and comments with any of them show in Needs you |  |
| `schedule` | `{space, title, body?, type? \| post, body, parent?; at (ms or RFC 3339) \| in_minutes}` | sign a post or comment now to go out later; the server sends it then. In an encrypted space this device holds it and sends it, sealed, at its first sync after the time ({on_device: true}) (feature scheduled) |  |
| `scheduled` |  | Your scheduled messages: waiting, and sent or failed in the last week, and those held on this device for encrypted spaces: [{id, kind, space, post?, title?, body, at, state: pending\|held\|sent\|failed, error, on_device?}] |  |
| `schedule_cancel` | `{id}` | cancel a scheduled message that hasn't gone out |  |
| `mute` | `{target: space or post, until? (ms) \| in_minutes?, mentions?: true}` | mute a space or post for yourself, the same on every device: it raises nothing in Needs you or off the app, except direct mentions of you unless mentions: false (feature mute) |  |
| `unmute` | `{target}` | end a mute |  |
| `noise_get` |  | Reduce noise: your setting, the same on every device -> {level: all\|less\|essential, until?, previous?, agents?, bots?, reactions?, threads_i_follow_only?, rules: {source id: mute\|digest\|results_only}, effective: {level, agents, bots, reactions, threads_i_follow_only}, expired, bot_accounts} (feature noise) |  |
| `noise_set` | `{level?: all\|less\|essential, until? (ms; after it, back to the level before) \| in_minutes?, agents?: all\|results\|failures, bots?: all\|digest\|off, reactions?: bool, threads_i_follow_only?: bool}` | how much reaches you in Needs you, push and email; less folds agent progress, bots and reactions; essential keeps only direct mentions, work given to you, approvals and reviews waiting on you, failures of your runs and SLA breaches. Giving level resets the parts not given |  |
| `noise_suggestions` | `{days?: 14}` | what to quiet, ranked by how much it posts against how often you open or reply (only your own reads count; only you see yours) -> [{target, kind: space\|post\|agent\|bot\|person\|workflow, name, volume, opened, replied, score, suggest: mute\|digest\|results_only\|unfollow, reason}] |  |
| `noise_apply` | `{items: [{target, kind, action}]}` | apply suggestions in one batch (mutes, follows, or rules per agent, bot, person or workflow) -> {id, applied}; noise_undo reverts it | PERSON_ONLY |
| `noise_undo` | `{id}` | revert a noise_apply batch exactly -> {id, undone} | PERSON_ONLY |
| `noise_digest` | `{since? (ms; default a day ago)}` | what you missed: what your noise setting folded or hidden, by kind and by space with its top posts -> {since, until, total, groups: [{kind: agent_progress\|bot\|reaction\|hidden, count}], spaces: [{space, name, count, top: [{post, title, count}]}]} |  |
| `mutes` |  | Your mutes in force: [{target, kind: space\|post, name, until, mentions, muted_at}] |  |
| `folders` |  | Your own folders of spaces, in order (only you see them): [{id, name, position, spaces}] (feature folders) |  |
| `folder` | `{id?, name?, spaces?: [space ids, in order], position?}` | make a folder of yours (no id) or change one; a space is in one folder at a time |  |
| `folder_delete` | `{id}` | delete a folder of yours (its spaces stay) |  |
| `personal` |  | Your mutes, folders and settings as the server keeps them for all your devices: {rev, mutes, folders, prefs: {read_receipts, translate_to, auto_translate}} |  |
| `personal_prefs` | `{read_receipts?: bool (null: the default, on), translate_to?: language tag, auto_translate?: bool}` | your own settings; turning read receipts off also hides others' from you |  |
| `categories` |  | The server's categories of spaces, in order, each with the spaces in it you can see: [{id, name, position, spaces: [{space, name, kind, position}]}] (feature categories) |  |
| `category` | `{id?, name?, position?, delete?}` | make, rename, move or delete a server category (server admins) |  |
| `space_category` | `{space, category: id \| null, position?}` | put a space in a category or take it out (manage.space in that space, or a server admin) |  |
| `receipts` | `{post \| space}` | who in the space has read a post and how far down its comments: {shown, why?, readers: [{handle, name, upto, upto_kind, all, seen_at}], unread: [handles]}; with space, whether receipts show there (feature receipts) |  |
| `receipts_set` | `{space, on}` | turn read receipts on or off for a space (manage.space; in a direct message, anyone in it). Off by default, direct messages too; in an encrypted space they show only when every member turned theirs on |  |
| `translate` | `{target, to?: language tag (default: your translate_to)}` | a post or comment translated by the server's AI, kept per language -> {text, to, cached, model}; in an encrypted space it isn't asked ({skipped: "e2ee"}); refused where the space turned it off (feature translate) |  |
| `translate_set` | `{space, on}` | let the server's AI translate in this space or not (manage.space) |  |
| `space_export` | `{space, scope?: space \| mine}` | start an export: the whole space (manage.space) or your own posts, comments and files (any member) as a ZIP with Markdown, HTML, JSON, the files and a signed bundle -> {export, state} (feature space_export) |  |
| `space_exports` | `{export?}` | your exports (or one): [{export, space, scope, state: queued\|running\|done\|failed\|expired, size, digest, download, expires_at}] |  |
| `space_export_download` | `{export, save_to: a path or folder on this device}` | download a finished export -> {path, size, sha256} |  |
| `unfurl` | `{url, space?}` | a link's preview: {url, title, description, site_name, image, kind: page\|oembed, card}; the server fetches it safely; in an encrypted space it isn't asked ({skipped: "e2ee"}) (feature unfurl) |  |
| `dm` | `{handles: [..], name?}` | the direct message with exactly these people (a group one with several), made if there isn't one -> {space, created} |  |
| `forward` | `{target, space \| post, note?, title?}` | share a post or comment in another space (a new post) or thread (a comment), quoted, with a forwarded card; never out of an encrypted space into one that isn't |  |
| `templates` |  | Built-in space templates: community, incident, project, support, team |  |
| `space_template` | `{space}` | a template from a space: topic, kind, pinned posts and lists' columns (no conversation) |  |
| `create_from_template` | `{template: id or template, name, topic?, kind?}` | make a space from a template, with its posts (pinned as marked) and lists |  |
| `find_server` | `{query?, repo?, path?, via?: [server urls], hub?: {url, key}}` | find a team's server by domain, address, company name or Git repository (an address such as https://git.example.com/team/app or git@host:team/app; repo says it is one, path is a checkout on this computer), before signing in; a repository names its server in .blastfurnace.json, {"server": "https://..."}, which is never verified: show the note and ask; an empty query lists servers on the local network (Bonjour) and your Tailscale network; [{name, url, company, software, how: dns\|well_known\|tailnet\|local\|dht_name\|hub\|repo, verified, note?}], best first. verified means the domain's _blastfurnace DNS record names the server's company. With hub (an optional hub you trust and its pinned key), the hub's directory is asked last | LOCAL_ONLY with `path` |
| `connect_forge` | `{space, forge: gitea\|forgejo\|github\|gitlab\|gitcafe, repo_url?}` | webhook URL and secret, and where to paste them. gitcafe needs repo_url (https://git.cafe/owner/repo) and answers needs_secret: true with no secret: make the webhook on GitCafe (new_hook_page, then Webhooks) with the URL and events, and give the signing secret GitCafe shows once to forge_hook_secret; until then its deliveries are refused |  |
| `forge_hook_secret` | `{hook, secret}` | the signing secret GitCafe showed for a connection's webhook, or a new one after rotating it there (space admins, in person; GitCafe connections only, whose needs_secret in forges says it is missing). It is never shown again; {ok, hook, secret_set, replaced} | PERSON_ONLY |
| `disconnect_forge` | `{hook}` | stop a forge posting into a space (space admins) |  |
| `connect_radicle` | `{space, rid, httpd, web?}` | follow a Radicle repository (rid, rad:z…) through a seed node's radicle-httpd (https://…) in a space (space admins); patches become Change posts, issues Request posts, read every few minutes -> {hook, events, error?}. Writing back needs the server's host to set BLASTFURNACE_RAD_CLI |  |
| `radicle_connections` | `{space?}` | the Radicle repositories followed in your spaces: [{hook, space, rid, name, httpd, url, write, last_sync, error, can_manage}] |  |
| `forge_sync` | `{hook}` | read a polled forge connection (Radicle) now -> {events} |  |
| `server_ai` |  | The server's own AI (admins): {provider, model, endpoint, has_key} |  |
| `set_server_ai` | `{provider, model?, endpoint?, key?}` | set the server's AI (admins). provider: off; a subscription with no API key: vibeproxy (VibeProxy on the server's machine, default http://127.0.0.1:8317/v1), claude-code or codex (the app signed in on the server's machine, used as a model with no tools); custom (any OpenAI-compatible endpoint, such as Ollama); or an API-key provider id from server_ai_providers (openai, anthropic, google, xai, …; endpoint overrides its address, say for a region). key "" forgets a stored key |  |
| `server_ai_models` |  | The models the server's AI provider offers: {provider, models} |  |
| `mcp_add` | `{space, name, url, token?, client_id?, client_secret?}` | add a remote MCP server (Cloudflare's, say) for the space's agents (space admins). When it wants a sign-in the answer has sign_in, a link to open in a browser; tokens stay on the server |  |
| `mcp_servers` | `{space?}` | the MCP servers you can see: [{id, space, name, url, status: connected\|needs sign-in, granted_to}] |  |
| `mcp_sign_in` | `{mcp}` | a fresh sign-in link for an MCP server (space admins) |  |
| `mcp_grant` | `{mcp, account, on?}` | let an Apprentice (or person) use an MCP server, or stop (on=false). account is an id or @handle |  |
| `mcp_remove` | `{mcp}` | remove an MCP server (space admins) |  |
| `mcp_tools` | `{mcp, run?}` | the tools an MCP server offers |  |
| `mcp_call` | `{mcp, tool, arguments?, run?}` | call one tool of an MCP server through the server, for the run's Apprentice when run is given; {content, structured?, is_error}. Recorded in the run's log |  |
| `mcp_calls` | `{run}` | \| {mcp}: the MCP tool calls made for a run, or through a server: [{tool, server, agent, ok, ms, error, at}] |  |
| `mcp_config` | `{run?, space?}` | an MCP configuration for Claude Code or Codex ({mcpServers: {name: {type: http, url, headers}}}) that reaches this space's servers through Blastfurnace, as this device; give run so calls count for the run's Apprentice |  |
| `connect_basecamp` | `{space, client_id, client_secret, account?, name?}` | connect Basecamp to a space (space admins). Register an app at launchpad.37signals.com/integrations with redirect_uri as answered; open sign_in in a browser. To-dos become Request posts, messages Discussion posts, comments arrive as comments |  |
| `basecamps` | `{space?}` | Basecamp connections: [{id, space, name, status, last_sync, error}] |  |
| `basecamp_sign_in` | `{basecamp}` | a fresh sign-in link (space admins) |  |
| `basecamp_sync` | `{basecamp}` | read what changed in Basecamp now |  |
| `disconnect_basecamp` | `{basecamp}` | stop following a Basecamp account (space admins) |  |
| `basecamp_action` | `{post, do: comment\|complete\|reopen, body?}` | act in Basecamp on the to-do or message a post came from; comments go through the secret firewall |  |
| `tool_projects` | `{space, tool, token, email?, site?, key?}` | what a project tool's token can follow, to pick from (space admins); nothing is kept: [{id, name, extra?}]. tool is linear, jira, asana, trello, monday, clickup or kintone; Jira also needs email and site (acme.atlassian.net), Trello key. Kintone needs site (acme.cybozu.com) and project, the app's number (12 in https://acme.cybozu.com/k/12/, guest/5/12 in guest space 5), as a token is one app's: [{id, name, fields: [{code, label, type}], statuses: [name], suggested: {title_field, body_field?, assignee_field?, due_field?}, status_map: {status: todo\|doing\|done\|cancelled}, readers, agents, open, warnings}]; readers is how many people in the space could read the records |  |
| `connect_tool` | `{space, tool, token, project, email?, site?, key?, name?, fields?, status_map?}` | follow a Linear team, Jira project, Asana project, Trello board, monday.com board, ClickUp list or Kintone app in a space (space admins). project is an id, key or name from tool_projects. For Kintone, fields {title_field, body_field?, assignee_field?, due_field?} and status_map {status: todo\|doing\|done\|cancelled} say what its fields and statuses are; left out, they're guessed. Items become Request posts with a card, comments arrive as comments; the first sync starts at once. -> {id, tool, project: {id, name}, status} |  |
| `tool_connections` | `{space?}` | project tool connections: [{id, space, tool, name, project: {id, name}, status, last_sync, error, site?, fields?, status_map? (Kintone's)}]; never their tokens |  |
| `tool_update` | `{connection, fields?, status_map?, name?, token?}` | change a Kintone connection's mapping, name or token (space admins); posts that are here are written again when the mapping changed. With only connection it changes nothing and reads the app's form again -> as tool_projects' row, with the mapping in use in mapping and status_map |  |
| `tool_sync` | `{connection}` | read what changed in the tool now -> {events} |  |
| `disconnect_tool` | `{connection}` | stop following a project tool (space admins); its posts stay |  |
| `connect_t3` | `{space, url, project?, name?, token?}` | connect a T3 Code environment (works with T3 Code) to a space (space admins); url is what `t3 mcp url` prints. Open sign_in in a browser to sign in (OAuth). Adds @furnace as an agent. Threads become Discussion posts with a t3_thread card, messages comments, turns that changed files Change posts |  |
| `t3_connections` | `{space?}` | T3 Code connections: [{id, space, name, url, project, status, webhooks, last_sync, error, groups: [{id, name, commission, runs}]}]; groups are T3 Code thread groups, each a commission in the space |  |
| `t3_sign_in` | `{t3}` | a fresh T3 Code sign-in link (space admins) |  |
| `t3_sync` | `{t3}` | read what changed in T3 Code now |  |
| `disconnect_t3` | `{t3}` | stop following a T3 Code environment (space admins) |  |
| `t3_action` | `{post, do: reply\|answer\|deny, body?, run?}` | act in the T3 Code thread a post came from: reply sends body into the thread (members); answer answers the question the agent waits on, deny stops the waiting turn (reviewers and up, audited). T3 Code doesn't let other apps approve; approve in T3 Code |  |
| `tool_action` | `{post, do: comment\|status\|close\|reopen\|assign\|due, body?, status?, assignee?, due?}` | act in the tool on the item a post came from, with the connection's token. status is an id or name from tool_statuses, assignee an id, email or name from tool_people (empty unassigns), due YYYY-MM-DD (empty clears); with a Kintone status, assignee is who takes the record next, where the app asks. An error starting conflict: means the Kintone record changed meanwhile and nothing was written; comments go through the secret firewall |  |
| `tool_statuses` | `{post}` | the statuses the item behind a post can move to: [{id, name, done}] |  |
| `tool_people` | `{post}` | the people the item behind a post can be assigned to: [{id, name, extra?}] (extra is an email or username) |  |
| `slack_connect` | `{bot_token, signing_secret?, app_token?}` | connect the server to a Slack app (server admins). bot_token is xoxb-…; signing_secret checks the Events API (point it at events_url); app_token (xapp-…) turns on Socket Mode for servers without a public address. Tokens stay in the server's encrypted database -> {id, team, team_name, bot_user, status, socket_mode, events_url} |  |
| `slack_status` | `{}` | Slack connections: {connected, connections: [{id, team, team_name, bot_user, status, socket_mode, socket, last_event, links, error?, events_url?}]}; never tokens |  |
| `slack_disconnect` | `{connection?}` | disconnect Slack and unlink its channels (server admins); posts stay |  |
| `slack_link` | `{space, channel, connection?, outbound?}` | link a Slack channel (id or #name) to a space (space admins); adds @furnace as an agent. Messages become Discussion posts and thread replies comments, with a slack_message card; posts and comments written in the space go to Slack (posts to the space's first outbound channel) -> {id, space, channel, channel_name, outbound, note?} |  |
| `slack_links` | `{space?}` | linked Slack channels: [{id, connection, space, channel, channel_name, outbound, team_name, created_at}] |  |
| `slack_unlink` | `{link}` | stop bridging a channel (space admins); posts stay |  |
| `slack_backfill` | `{link, limit?, replies?}` | import a linked channel's recent history, oldest first (space admins): limit top-level messages (default 100, at most 1000) and, unless replies is false, up to 50 threads -> {posts, comments, read, threads} |  |
| `slack_link_me` | `{unlink?}` | a one-time code (15 minutes) to send the Slack app in a direct message, so your Slack messages show as you and @mentions reach you -> {code, expires_at, how}; with unlink, forget your Slack identity |  |
| `slack_people` | `{connection?}` | Slack people seen, for matching to accounts (server admins): [{connection, user, name, avatar, email, account, handle}] |  |
| `slack_confirm` | `{user, account?, connection?}` | link a Slack person (U…) to an account (id or @handle), say after checking their email matches; without account, unlink (server admins) |  |
| `teams_connect` | `{tenant, client_id, client_secret}` | connect the server to your organisation's Microsoft Teams (server admins), with a single-tenant app from Entra that has an Azure Bot. tenant is its Directory (tenant) ID or a domain of it. The secret is checked, kept in the server's encrypted database and never answered -> {id, tenant, tenant_name, status, events_url (the bot's messaging endpoint), consent_url: null (no organisation-wide consent is needed), manifest (the Teams app to upload), how} | PERSON_ONLY |
| `teams_manifest` | `{connection?}` | the Teams app's manifest.json again, to zip with its icons and upload (server admins) -> {manifest, events_url, how} |  |
| `teams_status` | `{}` | Microsoft Teams connections: {connected, connections: [{id, tenant, tenant_name, status: connected\|sign_in, links, teams (how many the app is in), last_event, error?, events_url?, consent_url?}], events_url?}; never secrets |  |
| `teams_disconnect` | `{connection?}` | disconnect Microsoft Teams and unlink its channels (server admins); posts stay |  |
| `teams_channels` | `{connection?, query?}` | channels of the teams the app was added to, to pick one to link (space admins): [{connection, team, team_name, channel, channel_name, kind: standard\|private\|shared, available, reason? (why it can't be linked), linked}]; query matches team and channel names |  |
| `teams_link` | `{space, team, channel, connection?, outbound?}` | link a Teams channel (both ids from teams_channels) to a space (space admins); adds @furnace as an agent. Messages become Discussion posts and replies comments, with a teams_message card; posts and comments written in the space go to Teams under the writer's name (posts to the space's first outbound channel) -> {id, connection, space, team, team_name, channel, channel_name, outbound, note?} |  |
| `teams_links` | `{space?}` | linked Teams channels: [{id, connection, space, team, team_name, channel, channel_name, outbound, error, created_at}] |  |
| `teams_unlink` | `{link}` | stop bridging a Teams channel (space admins); posts stay |  |
| `teams_backfill` | `{link, limit?, replies?}` | import a linked Teams channel's recent history, oldest first (space admins): limit top-level messages (default 100, at most 1000) and, unless replies is false, up to 50 threads -> {posts, comments, read, threads} |  |
| `teams_link_me` | `{unlink?}` | a one-time code (15 minutes) to send the app in a Teams chat, so your Teams messages show as you and @mentions reach you -> {code, expires_at, how}; with unlink, forget your Teams identity | PERSON_ONLY |
| `teams_people` | `{connection?}` | Teams people seen, for matching to accounts (server admins): [{connection, user, name, account, handle}] |  |
| `teams_confirm` | `{user, account?, connection?}` | link a Teams person (user from teams_people) to an account (id or @handle), once you know who they are; without account, unlink (server admins) | PERSON_ONLY |
| `flux_status` | `{}` | Flux, the Buzz/Nostr link: {enabled, pubkey, npub, company, endpoint, node, relays: [{url, state, authed, queued, failed, refused, last_event, relay_pubkey, error?}], links, announcement} |  |
| `flux_link` | `{space, relays, group, mode?, name?, outbound?, backfill_hours?}` | link a space to a Buzz channel (Master Smiths): relays are wss:// addresses (a list or comma-separated), group the channel's NIP-29 id (h tag), mode forum (roots become posts, replies comments) or stream (a chat: each day's messages on one post). Adds @furnace as an agent. The link is pending until the channel's admin adds the furnace's npub -> {id, space, relays, group, mode, state, furnace: {pubkey, npub}, next} |  |
| `flux_links` | `{space?}` | Buzz links: [{id, space, relays, group, group_id, mode, state, outbound, node, error, last_event, refused, queued, bridged, created_by, created_at}] |  |
| `flux_unlink` | `{link}` | stop bridging a Buzz channel (Master Smiths and space admins); posts stay |  |
| `flux_rotate` | `{}` | give the furnace a new Nostr key (server admins); links go back to pending until each channel's admin adds the new npub -> {pubkey, npub, previous} |  |
| `flux_node` | `{relay?}` | run as a Flux node beside this Buzz relay (server admins): every channel whose admins add the furnace becomes a space of its own; without relay, stop -> {node} |  |
| `flux_identity_start` | `{unlink?}` | link your Nostr key: a one-time challenge (30 minutes) and the kind 31641 claim to sign with your key, in Buzz say -> {challenge, expires_at, company, account, furnace, template, how}; with unlink, forget your Nostr key |  |
| `flux_identity_finish` | `{event}` | finish linking with your signed claim (a Nostr event, as JSON or a string); the furnace answers with an ML-DSA attestation of your key (kind 31642) -> {pubkey, npub, account, attestation, event} |  |
| `flux_policy` | `{space, buzz?, native_only?}` | a space's approval policy for Buzz; with buzz or native_only, set it (space admins). Buzz approvals are classical-signed; actions in native_only (default release, merge_main, money, delete) need an approval in Blastfurnace -> {space, policy: {buzz, native_only}} |  |
| `flux_approval_request` | `{post, approval, summary?}` | ask the post's linked Buzz channel to approve an action (reviewers and up); approval names the action (release, merge_main, money, delete, deploy, …) -> {request, event, action, native, link} |  |
| `flux_approvals` | `{request?, post?}` | answers from Buzz: [{request, post, action, native, request_event, event, pubkey, account, approve, assurance, satisfies, reason, sig, at}]; satisfies is false for unlinked people and for actions that need a native approval |  |
| `server_ai_providers` | `{}` | every provider the server's AI can use, grouped as the apps show them: subscriptions (vibeproxy, claude-code, codex), local (custom OpenAI-compatible), api_keys (in FrontierStack's order, ids as KeyRotate's) |  |
| `ai_complete` | `{prompt, system?, space?}` | one answer from the server's AI, for members (60 an hour). Lets an app with no AI of its own use the plan or key the server's admin set; prompt and answer pass the secret firewall. -> {text, provider, vendor, model} |  |
| `connectors` |  | Claude, ChatGPT and other MCP connectors signed in as you through &lt;server>/mcp: [{id, space?, name, device, live, created_at, last_used}] |  |
| `disconnect_connector` | `{connector}` | sign a connector out for good (its device too) |  |
| `connector_url` | `{space?}` | the address to add as a connector in Claude or ChatGPT (one workspace with space) |  |
| `integration_tokens` | `{all?}` | integration tokens (bfit_…) for apps such as Butter: yours and those naming spaces you're an admin of; all: true lists every token and space hook on the server (server admins): [{id, kind, name, account, handle, spaces, scopes, device, created_at, expires_at, last_used, revoked}] |  |
| `integration_token_create` | `{name, spaces, scopes, expires?}` | a token an app posts with as you, through a device of its own: spaces a list of space ids, scopes from post, comment, task, upload, read; expires in ms since 1970. The token is shown once: {token, integration} | PERSON_ONLY |
| `integration_token_rotate` | `{id}` | a new token in place of an integration token (yours, one naming a space you're an admin of, or any as a server admin), lasting the server's automation lifetime; the old one keeps working for the overlap (an hour unless changed). The new token is shown once: {token, integration, old_ends_at} | PERSON_ONLY |
| `integration_token_revoke` | `{id}` | revoke an integration token (yours, one naming a space you're an admin of, or any as a server admin) or delete a space hook; its device is signed out at once |  |
| `integration_policy` | `{space, who?: members\|admins}` | who may make integration tokens for the space, and the tokens and hooks that name it (space admins) |  |
| `space_hooks` | `{space}` | the space's incoming hooks, without secrets (space admins): [{id, name, hook_kind, url, handle, created_at, last_used}] |  |
| `space_hook_create` | `{space, name, kind: post\|comment\|card}` | an incoming hook URL that posts JSON {title, body, fields, links, due, owner, thread} as you, via the hook; HMAC-SHA256 signed (space admins). The secret is shown once: {hook, secret} | PERSON_ONLY |
| `space_hook_delete` | `{id}` | delete a space hook |  |
| `communities` | `{server?}` | the server's listed communities, for anyone (no sign-in needed with server): [{space, name, topic, description, members, verification, join_url?, counter?, forked_from?, moved_to?}] |  |
| `community` | `{space}` | a community's settings and state; moderators also get settings, owner and open_posts |  |
| `community_enable` | `{space, listed?, description?, verification?: none\|email\|approved, slow_mode_secs?, guest_write?: all\|open_posts\|none, guest_uploads?, guest_commands?, rules?, notify_url?, pow_bits?}` | make a space a public community (space admins): adds @furnace as an admin, then -> the community, with notify_secret once. Waits for a server admin when the server's policy is approval |  |
| `community_update` | `{space, ...settings}` | change a community's settings (space admins); settings left out stay; hub_listed: true also publishes a listed community to the hub's directory |  |
| `community_approve` | `{space}` | let a waiting community go live (server admins) |  |
| `community_link_create` | `{space, role?: guest\|member, expires?, max_uses?}` | a join link /join/{code} (space admins) -> {code, url, role, expires_at, max_uses, uses} |  |
| `community_links` | `{space}` | the community's join links (space admins) |  |
| `community_link_revoke` | `{code}` | stop a join link |  |
| `community_join` | `{url \| server + code, handle?, name?, password?, email?, stamp?, nonce?}` | join a community from its link; without an account, makes one with handle and password first -> {space, state: member\|waiting_approval\|verify_email, role} | PERSON_ONLY |
| `community_verify` | `{space, code}` | the code a community mailed you (verification email) |  |
| `community_waiting` | `{space}` | people waiting to be let in (moderators) |  |
| `community_admit` | `{id, accept?}` | let someone in, or not (moderators) |  |
| `community_moderate` | `{space, handle, do: mute\|timeout\|ban\|unmute\|unban, minutes?, reason?}` | moderators (reviewers, admins, owners); a timeout is a mute that ends (10 minutes unless minutes); a ban removes them and keeps join links from letting them back |  |
| `community_moderation` | `{space}` | who is muted, timed out or banned (moderators) |  |
| `community_report` | `{target, reason?}` | report a post or comment to the community's moderators -> {report} |  |
| `community_reports` | `{space, state?: open\|resolved\|all}` | the moderator queue |  |
| `community_report_resolve` | `{id, do: dismiss\|delete\|mute\|timeout\|ban, minutes?}` | settle a report (moderators) |  |
| `community_post_open` | `{post, open?}` | let guests comment on a post when guest_write is open_posts (moderators) |  |
| `community_export` | `{space}` | the community as a signed bundle (its signed events, members' public profiles and keys, installed apps' manifests; no secrets) to fork it onto another server (space admins) -> {bundle, digest, sig} |  |
| `community_import` | `{bundle}` | a bundle from community_export becomes a new community here, marked forked_from -> {space, posts, comments, forked_from, apps} |  |
| `community_forks` | `{space}` | the community's fork links, forked_from and moved_to (members) |  |
| `community_fork_link` | `{space, mirror?: both\|to_fork\|to_original, domain?}` | ask the original's server to link this fork with it (owners of a community made by community_import); the original's owners accept or decline. domain when forked_from's server can't be reached -> the link, state requested |  |
| `community_fork_accept` | `{link, mirror?, moved?}` | accept a fork's request to link (the original's owners): new posts are mirrored as mirror says (both, to_fork or to_original); moved: true also marks the original moved_to the fork |  |
| `community_fork_decline` | `{link}` | decline a fork's request to link (the original's owners) |  |
| `community_fork_stop` | `{link}` | stop a fork link, from either side; nothing more is mirrored |  |
| `community_moved` | `{space, to: {server, space?, url?, note?} \| null}` | mark a community as moved (owners); clients show where it went |  |
| `self_serve_policy` | `{communities?, apps?: open\|approval\|off, communities_per_account?, apps_per_account?, max_concurrency?}` | who may make communities and apps without an admin; with values, change it (server admins) |  |
| `apps` | `{all?}` | bot apps: yours in full, others' active ones in brief; all lists every app (server admins) |  |
| `app` | `{app}` | one app (id or @handle) |  |
| `app_create` | `{manifest, team?}` | register a bot app from its manifest {name, handle?, description, delivery: {mode: webhook\|poll, url?}, concurrency?, quota?, scopes, commands: [{name, description, options: [{name, type: string\|int\|number\|bool\|user\|file\|choice, required, choices?, description}], scope: space\|dm, cooldown_secs?, cost?}]} -> {app, token (bfapp_…), secret}, shown once | PERSON_ONLY |
| `app_update` | `{app, manifest}` | a new manifest (the handle stays) |  |
| `app_rotate` | `{app}` | a new app token and webhook secret (the old ones stop) -> {token, secret} | PERSON_ONLY |
| `app_approve` | `{app}` | let a waiting app go live (server admins) |  |
| `app_delete` | `{app}` | delete an app; its bot leaves every space |  |
| `app_manifest_check` | `{manifest}` | what a conforming server makes of a manifest -> {ok, digest, handle, commands} |  |
| `app_install` | `{app, space, scopes?: [commands, post, read], quota?: {per_hour?, per_day?}}` | install an app in a space (space admins): adds its bot as an agent, then records the install |  |
| `app_uninstall` | `{app, space}` | uninstall an app; its bot leaves |  |
| `space_apps` | `{space}` | the apps installed in a space, with their scopes and quotas |  |
| `commands` | `{space}` | the slash commands you can run in a space, for autocomplete: {builtins, commands: [{name, invoke, qualified, ambiguous, description, options, scope, cooldown_secs, cost, app}]}; invoke is /app:name when two apps define the name |  |
| `command_run` | `{space \| post, parent?, text: "/imagine a red kiln" \| command + options, app?}` | run an app's slash command -> {invocation, state: queued\|running, position?, placeholder: {post, comment}}; refusals (quota, cooldown, credits, bad options) are answered only to you |  |
| `command_cancel` | `{invocation}` | cancel your queued or running command (or, as a moderator, anyone's) |  |
| `command_invocations` | `{space?}` | your recent commands and their state and queue position |  |
| `app_action` | `{target, button}` | press an app's button (what card_action runs for app_action buttons): the app gets the button's custom_id as a new interaction |  |
| `credits` | `{app}` | your credits with an app, and the ledger |  |
| `community_directory` | `{server?, q?, category?, tag?, language?, sort?: members\|new\|name, across?}` | find communities: this server's listed ones and, unless across is false, those of the servers it federates with or its admin added, and those published to the hub's directory when the server uses one (each marked with its server and how: here\|peer\|hub; hub: false skips the hub); works signed out with server -> {communities, servers, categories} |  |
| `app_directory` | `{server?, q?, category?, sort?: installs\|new\|name, across?, hub?}` | find bot apps to install, with their commands, scopes and portable manifest: this server's, its peers' and the hub directory's (how: here\|peer\|hub; a hub entry names its home server and manifest digest) -> {apps, servers, categories} |  |
| `app_list` | `{app, listed?, hub?}` | show (or hide, listed: false) your app in the app directory; hub: true also publishes it, signed by this server, to the hub's directory so any server can find it (when this server uses a hub's directory) |  |
| `community_templates` | `{server?}` | templates to start a community from: [{id, name, description, settings, posts, apps}] |  |
| `community_template` | `{space}` | a template made from a community: its settings (no notify_url), starter posts and apps by handle and manifest digest (space admins) |  |
| `community_from_template` | `{name, template: id \| template}` | a new community from a template: the space, its settings, starter posts (opened to guests where the template says) and its apps where this server has the same manifest -> {space, community, posts, apps_installed, apps_missing} |  |
| `directory_settings` | `{federated?, peers?: [url]}` | which other servers the directory asks: those this one federates with (federated) and peers; with values, change it (server admins) |  |
| `credits_grant` | `{app, handle, amount, note?}` | give (or take, negative) credits (the app's owner or server admins) |  |
| `admin_health` |  | Server admins: the server's health, {status: ok\|warning\|error, checks: [{id, label, value, status: ok\|warning\|error\|off, detail?}]} |  |
| `admin_dashboard` | `{history?: false}` | the server's state in one document, to draw a dashboard from: {state: ok\|warn\|critical, alerts: [{level, code, message, link}], server, storage, network, counts, events, runs, queues, connectors, federation, ai, audit, problems, history: {step_ms, samples}} (server admins); null is what the server can't measure; history: false leaves the week of samples out |  |
| `dashboard_link` | `{embed?}` | a link that opens the server's dashboard page read-only in a web view or browser, without signing in: works once, for a minute -> {url, path, expires_in, read_only}; embed: true hides the page's own header (server admins) | PERSON_ONLY |
| `admin_settings` |  | Server admins: every server setting, {settings: [{key, label, group, kind: bool\|text\|number\|choice\|secret, value, options?: [{value, label}], help?, restart}]} |  |
| `set_admin_settings` | `{values: {key: value}}` | change server settings (server admins); -> {restart_needed}. Settings marked restart take effect at the next start |  |
| `admin_logs` | `{level?: info\|warning\|error, since?, limit?}` | the server's recent log lines, [{at, level, target, message}] (server admins) |  |
| `admin_log_segments` |  | The server's encrypted (PLE1) log segments: [path] (server admins) |  |
| `admin_log_read` | `{path}` | open one encrypted log segment, {source, opened, ending, records} (server admins; audited) |  |
| `admin_audit` |  | The audit log, {verified_entries, entries} (server admins) |  |
| `admin_anchor` |  | Where important threads are anchored: {chain, command, every_minutes, explorer} (server admins) |  |
| `set_admin_anchor` | `{chain?, every_minutes?, explorer?}` | change anchoring (server admins; the command is set on the server's machine) |  |
| `admin_keys` |  | Admin keys held by supervisors: [{id, name, account, created_at, last_used, expires_at, expires_soon, rotate_by}] (server admins) |  |
| `create_admin_key` | `{name, expires?}` | an admin key for a supervisor such as Syrup's agent; reaches /v1/admin/ only; ends at expires (ms since 1970) or after the server's automation lifetime, never past its maximum; shown once: {id, name, key, expires_at} | PERSON_ONLY |
| `rotate_admin_key` | `{key}` | a new admin key in place of the one with this id, for a full lifetime; the old one works for the overlap (an hour unless changed); shown once: {id, name, key, expires_at, old_ends_at} | PERSON_ONLY |
| `revoke_admin_key` | `{key}` | revoke an admin key by id |  |
| `connect_meetings` | `{space, provider: granola\|fireflies, api_key, name?}` | bring a meeting-notes tool's minutes into a space (space admins). Each meeting becomes a post with a meeting card (When, Attendees, Source, Link, Action items) and a Make to-dos button |  |
| `meeting_sources` | `{space?}` | meeting-notes connections: [{id, space, provider, name, last_sync, error}] |  |
| `meetings_sync` | `{meetings}` | read new meetings now |  |
| `disconnect_meetings` | `{meetings}` | stop reading a meeting-notes tool (space admins) |  |
| `meeting_import` | `{space, title, minutes, source?, url?, when?, attendees?, id?}` | bring in minutes from anywhere (Otter, Fathom, Zoom, Google Meet, Teams, a Gathering) as a meeting post; action items are found in them -> {post, action_items} |  |
| `voice_rooms` | `{space?}` | voice and stage rooms and live huddles in your spaces, each with who is in it (live: participants, speakers, audience, queue) and what you may do there (you) |  |
| `voice_room` | `{room}` | one room: settings, media (mesh or sfu), live state, recordings |  |
| `voice_room_create` | `{space, name, kind?: voice\|stage, max?, locked?, allow_agents?, allow_guests?, recording_consent?}` | a persistent voice or stage room (space admins) |  |
| `voice_room_update` | `{room, name?, max?, locked?, allow_agents?, allow_guests?, recording_consent?}` | change a room; people no longer allowed are let go |  |
| `voice_room_delete` | `{room}` | delete a voice or stage room; everyone in it is let go |  |
| `huddle_start` | `{space? \| post?, name?}` | start a huddle on a space or a post (or get the one already live); @furnace posts a card that is updated with duration and participants when it ends |  |
| `huddle_end` | `{room}` | end a huddle (its starter or a space admin) |  |
| `voice_join` | `{room, consent?, muted?, as?: speaker}` | join a room -> {session, participant, media, peers, ice, sfu?: {url, token}, room}; in a mesh, the joiner sends offers to peers |  |
| `voice_leave` | `{room}` | leave a room; the last one out of a huddle ends it |  |
| `voice_state` | `{room, muted?, deafened?, video?, screen?, speaking?, hand?}` | your flags, seen by everyone in the room |  |
| `voice_signal` | `{room, to, type: offer\|answer\|ice\|bye\|restart, data}` | a WebRTC signalling message to one participant |  |
| `voice_poll` | `{room, after?, wait?}` | wait up to 25 s for signalling messages and room changes -> {messages, next, reset, room}; remembers where it got to |  |
| `voice_token` | `{room}` | a fresh SFU access token for a room on the SFU |  |
| `voice_ice` |  | ICE servers with time-limited TURN credentials |  |
| `voice_moderate` | `{room, do: mute\|unmute\|kick\|ban\|unban\|invite\|audience, account}` | moderators: server-mute, remove, ban, invite to speak or move to the audience |  |
| `voice_stage` | `{room, do: request\|cancel\|accept\|decline\|audience}` | on a stage, ask to speak, take up an invitation or step down |  |
| `voice_settings` | `{mesh_max?, signal_rate?, sfu_url?, sfu_api_key?, sfu_api_secret?, stun?, turn?, turn_secret?, turn_ttl?, token_ttl?}` | server admins: the SFU, STUN and TURN; no fields reads them |  |
| `file_upload` | `{local_file, name?, mime?, post? \| comment?}` | send a file on this device to the server in pieces (the whole at most the server's upload limit) and check its SHA-256 -> {file: {id, name, mime, size, sha256, width?, height?}}; with post or comment it is attached too. Unattached files go after a day |  |
| `attach` | `{target \| post \| comment, file \| files, off?}` | attach files (objects from file_upload, f_ ids or local paths) to your post or comment with a signed event; off takes one off (the author or a space admin) -> {target, files: [{file, event}]} |  |
| `file_download` | `{file, to, range?, text?}` | save a file you may read to a path or folder on this device (range: "bytes=0-99"), checking its SHA-256 -> {path, size, sha256, mime, verified}; text: true answers the start of a text file instead, secrets redacted -> {file, text, truncated, untrusted} | LOCAL_ONLY with `to` |
| `attachments` | `{space?, post?}` | files on posts and comments in your spaces, newest first -> {files: [{file, space, target, post, by, at}], unattached: [{file, created_at}]} |  |
| `file_info` | `{file}` | a file you may read -> {file, uploader, created_at, on: [{space, target, post, by, at}], library: [path]} |  |
| `library_file` | `{file \| local_file, path, note?}` | put a file in the Library as a document at path that links to it; whoever may read the document may read the file -> {file, path} |  |
| `smelter_upload` | `{local_file}` | send a file on this device (a Slack export ZIP, a Discord export, a Trello JSON, a CSV) to the server for an import, in pieces under the upload limit; kept a day -> {upload, size} |  |
| `smelter_preview` | `{source, space?, file? \| local_file?, token?, project?, connection?, email?, site?, key?, account?, team_url?, mapping?}` | read a Slack export, a Discord export (DiscordChatExporter JSON, one file or a ZIP), or a Jira, Asana, Trello, monday.com, Linear, ClickUp, Kintone or Basecamp project (by API token or connection, or an export file), and say what an import would do, writing nothing -> {source, counts, spaces: [{container, target}], people: [{id, name, email, account, handle, matched_by}], statuses: [{status, task, items}], roles (Discord's, with members, kept for mapping later), warnings, problems, ready}. file is an upload id, or a path on the server (server admins); local_file is uploaded first. mapping is {spaces: {container: space id\|new\|skip}, people: {person: handle\|""}, statuses: {status: todo\|doing\|done\|cancelled}, add_members?, fields? (Kintone's, as connect_tool)}. Kintone needs site and project, for its CSV export too (UTF-8 or Shift_JIS; with the comments' CSV in one ZIP), and also answers fields: [{code, label, type}], suggested, mapped and each space's readers |  |
| `smelter_import` | `{...as smelter_preview}` | start importing in the background (space admins into their spaces; server admins may make spaces) -> {job, state}. Running it again skips what was imported |  |
| `smelter_jobs` |  | Your imports, newest first: [{id, source, state: queued\|running\|done\|failed\|cancelled, counts, errors, notes (what was left out and why), error, request, created_at, finished_at}] |  |
| `smelter_job` | `{id}` | one import's progress, counts and errors |  |
| `smelter_cancel` | `{id}` | stop an import; what it wrote stays, and running it again carries on |  |
| `meeting_tasks` | `{post, items?: [{text, who?, owner?, due?}]}` | make a meeting's action items to-dos on its post. Without items, all the ones found; owner is a handle (a person or an Apprentice), else who is matched to a member's name -> {tasks: [{task, title, owner?}]} |  |
| `ui_map` | `{app?}` | the Mac app's UI map (uimap/1; Smithy unless app is another bundle id): its screens and their controls, each with an id, label, role and action. macOS, on your own computer only -> {app, path, map} | LOCAL_ONLY |
| `ui_state` | `{app?}` | what the Mac app shows now, from its ui-state.json (uistate/1) -> {app, path, state: {screen, visible: [control ids], focused?, at}} | LOCAL_ONLY |
| `ui_do` | `{id, app?}` | press a control of the Mac app by its id from ui_map (unknown ids are refused), through the app's blastfurnace://ui/do URL -> {via: url, url, screen, id, label?, action?: the core action it runs, which you may call directly instead} | LOCAL_ONLY |
| `ui_go` | `{screen, app?}` | show one of the Mac app's screens by its id from ui_map, through its blastfurnace://ui/go URL -> {via: url, url, screen} | LOCAL_ONLY |
| `jj_changes` | `{path, revset?, repo?}` | the Jujutsu changes in a local jj repository (default: those not yet in trunk), each with its current Git commit and the change it sits on; {repo, changes: [{change, commit, title, parent}]}. Reads only | LOCAL_ONLY |
| `agent_transcript_read` | `{path, after_line?, max_messages?}` | read one of your own coding-agent conversations on this computer (Claude Code .jsonl, Codex rollout .jsonl or .jsonl.zst) as plain messages, from after_line on; {source: claude_code\|codex, session, cwd, branch?, started_at, title?, messages: [{role: user\|assistant\|tool, text, at, line}], lines, skipped, done}. This computer only; never offered to agents | PERSON_ONLY<br>LOCAL_ONLY |
| `agent_transcripts` | `{roots?, since?}` | your coding-agent conversation files on this computer (default roots ~/.claude/projects and ~/.codex/sessions), newest first, at most 5000; {transcripts: [{path, source, size, modified}], truncated}. This computer only; never offered to agents | PERSON_ONLY<br>LOCAL_ONLY |
| `code_workspace_read` | `{path}` | read a VS Code or T3 Code .code-workspace file (comments and trailing commas allowed) or a T3 Code t3.json; {kind: vscode\|t3code, folders: [{path, name?, uri?}], settings_keys, scripts?}. This computer only; never offered to agents | PERSON_ONLY<br>LOCAL_ONLY |
| `jj_publish` | `{path, revset?, repo?}` | tell the server which commits belong to which jj changes (and which change each sits on, for stacks), so pull request posts link to their change and keep it across rewrites; {repo, recorded, linked} | LOCAL_ONLY |
| `link_change` | `{post, repo, change}` | link a post to a jj change (repo is owner/name as the forge names it); the link survives every rewrite of the change |  |
| `changes` | `{post}` | \| {repo, change} \| {repo, commit}: the jj changes linked to a post, or one change: {change, commit (latest), title, history: [{commit, title, by, at}], posts} |  |
| `forge_action` | `{post, do: comment\|close\|reopen\|label\|merge\|review\|merge_stack\|queue_add\|queue_remove\|swarm_approve\|swarm_close\|swarm_queue, body?, labels?, method?: merge\|squash\|rebase, delete_branch?, event?: approve\|request_changes\|comment, head?, base?, confirmed?}` | act on the pull request or issue a post is linked to, on its forge (Gitea, Forgejo, GitHub, GitLab, GitCafe; Radicle through the server's rad command: comment, close = archive a patch, reopen, review; no merge). merge and review only on an open pull request; merge also when the forge says it can be merged; request_changes and comment reviews need a body. On GitCafe merge and approving are refused if the pull request moved since the thread showed it, or isn't at head and base (commits, from pull_requests) when given; method may also be fast_forward, delete_branch is refused (it is a repository setting there), a label must exist there, and a merge may answer merged: false, merging: true, operation: it goes on there and the thread says how it ended. merge_stack merges the stack the post is in, bottom first, and the swarm_ ones act on every open change of the swarm the post is (or whose task post it is): both need confirmed: true, else the error starts "confirm:". Comments and reviews go through the secret firewall |  |
| `stacks` | `{space?, repo?}` | stacked changes in your spaces (a pull request whose base is another's head branch, a jj change on another's change, a Radicle patch on another's head): [{post (the stack's post: the bottom change's), space, space_name, hook, forge, repo, via: branch\|change\|patch, title, changes: [{post, number, label, title, state, checks, mergeable, review, head, base, on, queued, url}] bottom first}] |  |
| `merge_queue` | `{space?, repo?}` | the merge queues of your spaces' forge connections (those with anything queued lately, or the one repo): [{hook, space, space_name, forge, repo, mode: server\|github, items: [{post, number, label, title, state: queued\|merging\|forge, position, checks, mergeable, review, method, added_by, added_at, updated_at, reason, url}], recent: [the last 10 merged, dropped or removed, with reason]}] |  |
| `queue_add` | `{post, method?: merge\|squash\|rebase}` | put an open pull request in its repository's merge queue: GitHub's own when the base branch has one, else the server's, which merges queued pull requests one at a time once checks pass, dropping (with a note, and a run asked of the space's fixer agent if set) any that fail or conflict; {ok, post, mode, position, queue} |  |
| `queue_remove` | `{post}` | take a pull request out of the merge queue; {ok, post, queue} |  |
| `swarms` | `{space?}` | agent change swarms (two or more changes naming the same post or task id) in your spaces: [{task_post, task_title, space, swarm_post, summary, counts: {total, open, merged, closed, checks: {passed, failed, pending}, approved, changes_requested, queued}, changes: [{post, forge, repo, number, label, title, state, checks, mergeable, review, queued, url}]}] |  |
| `swarm_action` | `{post, do: approve\|close\|queue, method?, confirmed}` | approve, close or queue every open change of the swarm (post: the swarm's post or its task's); needs confirmed: true, else the error starts "confirm:"; carries on past failures: {ok, swarm, task_post, do, done, skipped: [{…, why}], failed: [{…, error}]} |  |
| `release_create` | `{space, repo, tag, name?, notes?, draft?, target?, confirmed}` | publish (or draft) a release of a connected repository on its forge (Gitea, Forgejo, GitHub; GitLab without drafts) and make its Release post with a release card (changes since the last release, notes summary); anchored if the space anchors, and a retrospective asked of the space's Scribe agent if set. Needs confirmed: true, else the error starts "confirm:"; {ok, post, tag, url, draft, changes, anchored, retrospective (run id or null), as} |  |
| `releases` | `{space?, repo?}` | releases in your spaces, newest first: [{post, space, repo, tag, name, url, draft, changes, published_at, notes}] |  |
| `forge_settings` | `{space, fixer?, scribe?, anchor_releases?}` | the space's forge settings: the agent asked to fix pull requests the merge queue drops, the Scribe agent asked for release retrospectives (handles; null clears), and whether releases are anchored (null: when the space anchors anything). Reading needs membership, changing needs a space admin; {space, fixer, scribe, anchor_releases, anchors} |  |
| `pull_requests` | `{space?, state?: open\|merged\|closed, sort?: updated\|heat, limit?}` | pull requests (and Radicle patches) in your spaces, newest activity first or hottest first: [{post, space, space_name, forge, repo, number, title, author, state, checks?: pending\|passed\|failed, mergeable?, review?: approved\|changes_requested, updated_at, url, heat: {score, level: spark\|flame\|wildfire\|none, label}}]; GitCafe rows add head, base (commits), draft and merging |  |
| `forge_token` | `{host, token?}` | link your own token for a forge (such as github.com), so your forge actions show as you; no token unlinks it |  |
| `forge_tokens` |  | The forges you've linked a token for |  |
| `forge_connection_token` | `{hook, token?}` | the token a forge connection uses for people without their own (space admins); no token clears it |  |
| `activity` |  | A feel for what's moving: pulse, who's active, agents at work, hottest posts, latest happenings |  |
| `heat_map` | `{range?: day\|week\|month}` | activity per space and per person over time |  |
| `forges` |  | The forges on this Mac, the repositories connected to your spaces, and their settings pages |  |
| `add_forge` | `{kind: gitea\|forgejo\|github\|gitcafe, url?, name?}` |  |  |
| `remove_forge` | `{forge}` | forget a forge on this device (connections stay) |  |
| `federation_status` |  | Cross-company federation on this server: {enabled, domain, url, key_id, fingerprint, agent, admin, pending_requests}; agent is the federation agent's account, which a space admin makes an admin of a space before inviting |  |
| `federation_settings` | `{enabled?, domain?, url?, hosts?: {domain: url}, rate_per_5min?}` | turn federation on or off and set this server's domain and public address (server admins); hosts pins addresses for domains, tried before DNS. Federation is off until turned on, and then accepts only invites and peers it has a link with -> the settings, key id, fingerprint, pinned peers and blocks |  |
| `federation_invite` | `{space, domain, backfill?: full\|from_now, rules?: {outside_agents?, min_retention_days?, max_retention_days?, moderation?}, days?}` | share a space you host with another company (space admins): finds its server from the domain (DNS SRV _blastfurnace._tcp, then https://domain/.well-known/blastfurnace) or a company id, pins its key and sends a signed invite bound to that domain (single use, expires in days, default 7). Makes the federation agent a space admin first. -> {link, state, domain, code}: read code to the other admin to check |  |
| `federation_requests` |  | Invites from other companies waiting for this server's admin: [{id, space, space_name, topic, host, rules, backfill, code, expires_at, peer_key_id}] (server admins) |  |
| `federation_accept` | `{request, policy?: {agents?, retention_days?, ai?: allowed\|local_only\|not_allowed, legal_hold?}}` | accept an invite (server admins): you become your company's delegate in the space (you add and remove your own people), both servers pin each other's keys and this server copies the space -> the link |  |
| `federation_decline` | `{request}` | decline an invite (server admins) |  |
| `federation_links` | `{space?}` | shared-space links: with space, that space's host, companies and links; without, every link on the server (server admins). Each {id, space, role: host\|partner, peer, state: invited\|pending\|active\|declined\|disconnected\|removed\|cancelled\|expired, muted, rules, policy, backfill, code, cursor, queued, partner_members, error} |  |
| `federation_disconnect` | `{link}` | end a link. The host removes the partner company's people and stops sending; a partner keeps its copy as it is and receives nothing new (host: space admins or server admins; partner: server admins) |  |
| `federation_mute` | `{link, on?}` | mute a partner company in a space you host (its people read but can't post), or unmute (on false) |  |
| `federation_block` | `{domain \| key, on?}` | refuse a domain or a federation key (key id fk_… or public key) for every request and link; on false unblocks (server admins) |  |
| `federation_rotate_key` |  | Replace this server's federation key; the change is signed by the old key and announced to every pinned peer (server admins) |  |
| `federation_sync` |  | Push, forward and pull shared spaces now instead of waiting (server admins) -> {pushed, forwarded, pulled, errors} |  |
| `hub_status` |  | The optional hub this server uses (spec §16): {url, name, services: {directory, invites, relay, push, blocklist, reports}}; server admins also get {key_id, fingerprint, registered, listed, verified, verified_at, relay: {sent, received, refused, last_error, peers}, blocklist: {seq, entries}, reports, push_devices, last_error}. Every service is off until an admin turns it on |  |
| `hub_settings` | `{url?, key?, services?: {directory?, invites?, relay?, push?, blocklist?, reports?}}` | point this server at a hub and turn its services on or off (server admins). Without key, the key the hub shows is pinned (compare the fingerprint); with key, a hub showing another is refused. An empty url leaves the hub. -> hub_status |  |
| `hub_publish` |  | Publish this server's signed profile (domain, name, federation key, company record, relay key) to the hub now; it is refreshed every 30 minutes while a service is on (server admins) -> hub_status |  |
| `hub_lookup` | `{name \| domain}` | find a company through the hub's directory (needs the directory service) -> {results: [{domain, name, url, endpoint, company, key_id, services, relay, verified, verified_at, how: hub}], hub}; every profile is checked against its own signatures and any pinned key. verified means the hub saw the domain's TXT proof |  |
| `hub_verify_domain` | `{check?}` | get the verified badge (server admins): without check -> {domain, record: {name, type: TXT, value}, verified}; add that record to DNS, then call with check true -> {verified, verified_at} |  |
| `hub_invite_link` | `{space, domain, days?}` | a hub link for inviting a company to a space you admin (needs the invites service) -> {code, url, expires_at}; the link resolves to that company's server, or says it has none yet |  |
| `hub_invite_resolve` | `{code \| url}` | what a hub invite link leads to -> {code, from: {domain, name, verified}, to, space_name, link, expires_at, has_server, server: {domain, name, url, relay, verified} \| null} |  |
| `hub_report` | `{domain \| key, reason?: spam\|harassment\|abuse\|illegal\|security\|other, details?}` | send an abuse report through the hub to that server's admin (server admins; needs the reports service) -> {id, delivered} |  |
| `hub_push_register` | `{platform: apns\|fcm\|webpush, token}` | register this device for content-free wake-ups through the hub (needs the push service); the server keeps only the hub's opaque handle -> {registered, platform} |  |
| `hub_sync` |  | Publish, fetch the blocklist and reports, and take relayed messages now instead of waiting (server admins) -> hub_status with sync: {published, blocklist, reports, relayed} |  |
| `weld_status` |  | Weld (a space linked with another company's Slack channel): {admin, company_name, domain, gateway: {enabled, product, app_name}, active, pending_requests, invited} |  |
| `weld_gateway` | `{enabled?, product?, app_name?, client_id?, client_secret?, signing_secret?, listed?, bot_token?}` | run this server as a Weld gateway, the Slack-facing end (server admins). With no settings, shows them (never secrets) with the Slack app manifest, the install, events, commands and redirect addresses, installs and links; bot_token adds a Slack workspace's install by hand (a self-run app) -> {enabled, product, app_name, manifest, install_url, events_url, commands_url, installs, links, queued} |  |
| `weld_invite` | `{space, gateway?, company_name?, retention_days?, days?}` | weld a space with a channel in another company's Slack (server admins): gateway is the domain of the server running the Slack app, or direct for this server's own; adds @furnace to the space. company_name is how you're named in Slack; retention_days how long their messages stay (365). -> {link, code, expires_at, app_name, install, how}: give code to the Slack workspace's admin, who runs /weld connect &lt;code> in the channel |  |
| `weld_requests` |  | Welds the Slack side approved, waiting for this server's admin: {requests: [{id, space, space_name, team_name, team_domain, channel_name, approved_by, plan, code, …}]} (server admins); compare code with the Slack admin |  |
| `weld_accept` | `{request, retention_days?, slack_plan?: free\|paid\|auto, ai?: allowed\|local_only\|not_allowed}` | accept a weld (server admins): the gateway posts a notice in the channel and new messages flow both ways. The space's AI label becomes local_only unless set -> the link |  |
| `weld_decline` | `{request}` | decline a weld (server admins) |  |
| `weld_links` | `{space?}` | welds: [{id, space, space_name, gateway, state: invited\|pending\|active\|declined\|disconnected\|expired, company_name, team, team_name, team_domain, channel, channel_name, approved_by, product, plan, slack_plan, retention_days, keep_days, ai, code (the verification code), invite_code (while invited; server admins), error, messages_in, messages_out}] |  |
| `weld_update` | `{link, retention_days?, slack_plan?: free\|paid\|auto, ai?}` | change a weld's retention, the Slack plan its history limit follows (free keeps 90 days at most) or the space's AI label (server admins); older Slack messages are removed at once |  |
| `weld_disconnect` | `{link}` | end a weld (server admins or the space's admins); the gateway posts a notice and the app leaves the channel. Posts already here stay, under the link's retention |  |
| `invite` |  | Make a one-time invite code (server admins) | PERSON_ONLY |
| `invites_send` | `{people: [{email, name?}], spaces?, role?: guest\|member, note?, days?, add_furnace?}` | invite up to 300 people by email, into spaces if given (server admins; in a community, whoever may make join links). note is plain text. add_furnace: true makes @furnace an admin of the spaces, which signs people in when they accept -> {people: [{email, state: queued\|link\|suppressed\|limited\|invalid, link, app_link, invite, expires_at}], queued, mail}. Anything but queued: hand the link over yourself | PERSON_ONLY |
| `invite_link` | `{spaces?, role?: guest\|member, days?, uses?, add_furnace?}` | an invite link to hand round (as invites_send; 7 days and one use unless given) -> {invite, link, app_link, spaces, role, uses, expires_at} | PERSON_ONLY |
| `invites` | `{all?}` | your invites, or everyone's (server admins) -> {invites: [{id, email, name, spaces, role, state: open\|queued\|sent\|failed\|bounced\|accepted\|expired\|revoked, uses, max_uses, from, created_at, expires_at}]} | PERSON_ONLY |
| `invite_revoke` | `{invite}` | end an invite; its link stops working and its mail isn't sent if it hasn't gone | PERSON_ONLY |
| `invite_accept` | `{url \| server + code \| invite, handle?, name?, password?, ticket?}` | use an invite link (or a community's join link, or the id of an invite mailed to your linked address); signed out, makes the account with handle and password first -> {account, handle, name, server, spaces} | PERSON_ONLY |
| `git_people` | `{repo: https://host/owner/repo, token?}` | a repository's collaborators, to invite (server admins, and admins of a space connected to it); asks with token, else your linked forge token or the connection's -> {repo, people: [{login, name, email?}]} | PERSON_ONLY |
| `signup_settings` | `{domains?: [example.com], git?: [{host \| url, kind: github\|gitea\|forgejo\|gitlab\|gitcafe, orgs?, repos?}]}` | who may register without an invite (server admins): addresses at these mail domains, and people in these organizations or with write access to these repositories. Each list given replaces the old one; with neither, shows them | PERSON_ONLY |
| `account_emails` |  | The linked addresses of everyone's accounts (server admins) -> {emails: [{account, handle, email, verified_at}]} | PERSON_ONLY |
| `devices` |  | Your devices | PERSON_ONLY |
| `revoke_device` | `{device}` |  | PERSON_ONLY |
| `change_password` | `{old, new}` |  | PERSON_ONLY |
| `needs_you_count` |  | Number of posts that need you |  |
| `help` |  | This list | PERSON_ONLY |
| `automod` | `{space}` | the space's auto-mod rules (moderators) |  |
| `automod_held` | `{space}` | what auto-mod is holding for a moderator |  |
| `automod_review` | `{hold, decision: approve\|reject}` | let a held post or comment in, as its author signed it, or drop it |  |
| `ban` | `{space, handle, reason?, delete_hours?}` | bar someone below your highest role from the space, remove them, and delete their posts and comments from the last delete_hours (at most 168) |  |
| `can` | `{space, permission, handle?}` | whether you (or someone) may do it there now, from this device's copy |  |
| `emoji` | `{space?}` | custom emoji and stickers (the space's and the server's), each with :code: and the url of its image |  |
| `emoji_add` | `{space, name, file, sticker?}` | add a custom emoji :name: (PNG, GIF or WebP; emoji up to 256 KiB and 128 px, stickers 512 KiB and 320 px); file as for post |  |
| `emoji_remove` | `{space, name}` |  |  |
| `event` | `{id}` | a community event: when, where, who's going or interested, your answer and reminders, and its card |  |
| `event_create` | `{space, title, start, end?, location_kind: voice\|url\|place, location?, notes?, recur?: daily\|weekly\|monthly, recur_count?, remind_minutes?, announce?}` | times in ms; announce posts it with an RSVP card |  |
| `event_rsvp` | `{event, status: going\|interested\|none}` | answer; reminders come before each of the next occurrences |  |
| `events` | `{space?}` | upcoming community events |  |
| `kick` | `{space, handle, reason?}` | remove someone below your highest role, on the moderation log |  |
| `mod_log` | `{space, limit?}` | who moderated what, when and why, auto-mod included, and who is banned or timed out now |  |
| `permissions` | `{space, handle?}` | everything you (or someone) may do in the space, their roles and place in the hierarchy, from this device's copy |  |
| `poll` | `{poll}` | a poll and its results, when you may see them |  |
| `poll_close` | `{poll}` | close a poll and post its results card |  |
| `poll_create` | `{space, question, options, multi?, anonymous?, closes_in_minutes?, results?: always\|after_vote\|after_close, post?}` | a poll on your post, or on a new one with voting buttons; anonymous votes go to the server, which never says who voted for what |  |
| `poll_vote` | `{poll, choices?: [0, 2] \| choice?: 1}` | vote, or change your vote; no choices takes it back |  |
| `role_assign` | `{space, role, handle, on?}` | give someone a custom role below your highest, or take it away |  |
| `role_set` | `{space, role, name?, color?, position?, mentionable?, allow?, deny?, removed?}` | make or change a custom role (position 1 to 999), or override a built-in role's permissions with allow and deny |  |
| `roles` | `{space}` | the space's roles, overrides and who holds them, and every permission name |  |
| `server_emoji_add` | `{name, file, sticker?, removed?}` | a server-wide custom emoji (server admins) |  |
| `set_automod` | `{space, config: {enabled, rules: [{id, kind: keyword\|links\|invites\|mentions\|repeat\|new_account\|caps, action: block\|hold\|warn\|timeout\|alert, words?, regex?, domains?, all_links?, allow_domains?, max?, count?, window_secs?, min_age_hours?, min_len?, ratio?, timeout_secs?, exempt_roles?, alert?}], exempt_roles?}}` |  |  |
| `slow_mode` | `{space, seconds}` | each person may post or comment once every so many seconds (0: off) |  |
| `timeout` | `{space, handle, minutes, reason?}` | mute someone below your highest role (at most 366 days) |  |
| `unban` | `{space, handle, reason?}` |  |  |
| `untimeout` | `{space, handle, reason?}` |  |  |
| `warn` | `{space, handle, reason}` | a warning on the moderation log |  |
<!-- generated:actions end -->
