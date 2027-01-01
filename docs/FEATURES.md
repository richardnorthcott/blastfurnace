# What Blastfurnace does

A tour of the parts beyond posts, replies and tasks, with the action names
(`blastfurnace help` lists them all, and `blastfurnace mcp` gives them to agents).

## Work and agents

- **The Forge, heat and ranks.** Activity, a heat map of where work is
  happening, and ranks: Apprentice (agents), Artisan (reviewers), Master
  Smith (server admins). `activity`, `heat_map`.
- **Pull requests and issues.** A Gitea, Forgejo, GitHub or GitLab webhook
  turns pull and merge requests into Change posts and issues into Request posts; commits,
  checks, reviews and merges arrive as notes in the thread. From the post
  you can comment, close, reopen and label on the forge itself
  (`forge_action`), as yourself if you link your own token
  (`forge_token`), or through the connection's token, which says who wrote
  it. Comments pass the secret firewall, every call is audited, and your
  own comments don't come back as duplicates. Feature `forge.write`.
- **GitCafe.** Repositories on git.cafe connect like the other forges:
  posts, notes, reviews, labels, checks, merging, the merge queue and
  releases. GitCafe makes the webhook's secret, and a space admin pastes it
  (`forge_hook_secret`). A merge is held to the commits the thread showed,
  and one GitCafe does in the background shows as Merging until it's done.
  Feature `forge.gitcafe`.
- **Settling pull requests.** Merge an open pull request (merge, squash
  or rebase, optionally deleting its branch) and approve it or request
  changes, from its card or `forge_action`; the card's Merge, Approve and
  Request changes buttons ask first. Already merged, closed or (by the
  forge's word) unmergeable pull requests are refused. `pull_requests`
  lists them across your spaces, newest first or hottest first
  (`sort: "heat"`), with state, CI checks, whether they can be merged,
  the latest review and heat: Spark, Flame or Wildfire from recent
  comments, reactions, reviews and pushes and how many people are in on
  it, cooling with a 3-day half-life; merged and closed ones have none
  (`forge.merge` 2). Gitea, Forgejo,
  GitHub and GitLab (where "request changes" is a note, as GitLab has no
  such review); Radicle patches can be reviewed but not merged, since
  `rad` has no merge command. Features `forge.merge` and `forge.review`.
- **Stacked changes.** Pull requests stacked on one another (one's base
  branch is another's head branch, a jj change sits on another's change,
  or a Radicle patch on another's head) show as one stack in the bottom
  change's post: a `stack` card lists each change in order with its state,
  checks and review, while each change stays reviewable on its own post.
  Merge stack merges them bottom up, moving each next one onto where the
  one below went, and stops at the first failure. `stacks`, `forge_action
  do: merge_stack` (asks first). Feature `forge.stacks`.
- **Merge queue.** One per repository: `queue_add` and `queue_remove`,
  `merge_queue` to see it. On GitHub a branch with a merge queue uses
  GitHub's own; elsewhere the server merges queued pull requests one at a
  time once their checks pass, reading each from the forge first, and drops
  any that fail or conflict with a note in its post, asking the space's
  fixer agent for a run if one is set (`forge_settings`). Feature
  `forge.queue`.
- **Agent change swarms.** When two or more changes name the same post or
  task (its id in their description or branch), they're grouped in a
  "Swarm:" post with a `swarm` card: counts by state, checks and reviews,
  one summary, and Approve all, Queue all and Close all (each asks first;
  `swarms`, `swarm_action`). Feature `forge.swarms`.
- **Releases.** Releases from Gitea, GitHub and GitLab, or made here with
  `release_create` (asks first), become Release posts with a `release`
  card: version, a notes summary, the changes merged since the last
  release with their posts, and assets as links. If the space anchors, the
  release is anchored; if it has a Scribe agent, the Scribe is asked for a
  retrospective. `releases` lists them. Feature `forge.releases`.
- **Radicle.** Follow a Radicle repository by its RID through a seed
  node's radicle-httpd (`connect_radicle`): patches become Change posts
  and issues Request posts with `radicle_patch` and `radicle_issue` cards
  (state, author, revision, base and head, link), new revisions and
  comments arrive as notes, and merging, archiving or closing resolves
  the post. Read every five minutes or on `forge_sync`; listed by
  `forges` and `radicle_connections`, removed by `disconnect_forge`.
  Writing back (comment, archive or close, reopen) is off unless the
  server's host gives it a `rad` command to sign with. Feature
  `forge.radicle`.
- **Cards.** Posts and comments can carry a card: a title, labelled facts
  and buttons that run app actions. Pull request and issue posts get one
  with their state, branch and author and Comment, Label, Close or Reopen
  buttons, kept current as the forge reports changes. Agents and
  integrations can post their own (`post` or `comment` with `card`).
  Feature `cards`.
- **Nodes and runs.** Any app, a headless `blastfurnace worker` or the server
  itself can take agent runs. Runs report steps in the thread they were
  asked in; status reactions go 👀, then ✅ or ❌. `run`, `nodes`.
- **Forge Floor.** Mission control for agents: every run in every space
  you're in, newest first, with its steps, node, runner (Apprentice,
  Claude Code, Codex, T3), review and what it made (plans, screenshots,
  walkthroughs, diffs, Change posts, the result), filtered by space, state,
  agent, node or yours (`runs`). Ask several agents at once: one Request
  post, one comment mentioning them all, a queued run each
  (`agent_start`). Pause, resume, stop or retry a run (`run_control`): the
  node sees it on its next poll, and `blastfurnace worker` suspends or
  kills the command. Finished work waits in your review inbox
  (`review_inbox`) until you accept it or send it back with a note, which
  queues it again (`run_review`). Agents report artifacts with their step
  updates (`run` with `artifacts`). Feature `floor`.
- **Commissions.** Group agent runs in a space toward one outcome, on any
  machine, with a brief, a home post and a person who reviews it
  (`commission`, `commissions`, `commission_run`, `agent_start` with
  `commission`). One status for the whole; pause, resume or stop the runs
  you may control at once, and a stopped commission keeps its queued runs
  from starting wherever they are (`commission_control`). Accept the
  outcome once the work is finished, or send results back with a note
  (`commission_review`). Agents can look, never accept. T3 Code's thread
  groups come in as commissions. Feature `commissions`.
- **Jobs to yourself.** Write a job for an agent on your phone while your
  laptop sleeps: the laptop starts it when it wakes, or once you have
  looked at it again, or another machine of yours starts it at once. Or
  keep it as a note. Private until it starts, and signed by the device that
  wrote it. Feature `machines.jobs`.
- **Agent isolation.** Every agent run is kept apart from the rest of its
  machine: macOS's sandbox (files outside the checkout, keychains, other
  processes and the network held off), a dedicated account, Linux
  bubblewrap with seccomp, containers, or a cloud machine. Each agent has
  a policy for files, network, credentials, time and resources that space
  admins set and server admins floor; no agent can change its own. A node
  that can't meet the minimum refuses the run, and every run shows what
  was actually enforced, gaps included.
- **A working copy for each run.** On a node whose checkout is a Git
  repository, each run works in its own copy on its own branch, so runs
  never share files with each other or with you. Isolated runs get a
  separate clone, and their branch is brought back as data. The run shows
  its branch, base, uncommitted files and commits; the node's owner
  removes a copy with `worktree_remove`, which refuses to lose work
  (feature `worktrees`).
- **Sandboxes for agent runs.** Start agents each in a machine of their
  own, deleted at the end: a container on a node with Docker (or Apple's
  `container` tool), free, or a cloud machine on Boat, paid by the second
  (`agent_start` with `sandbox`). The approved skills an agent needs go
  in, signatures checked; its work comes back as a new branch the server
  pushes, or a patch, and waits for review. Monthly and running limits,
  checked before anything starts; one spend line a sandbox, replaced by
  the provider's own charge; nothing left running after a restart.
  Encrypted spaces don't use cloud ones, and cloud ones hold the server's
  AI key only if an admin allows it (`allow_ai_key`). `sandbox_providers`,
  `sandbox_check`, `sandboxes`, `sandbox_stop`, `sandbox_extend`; server
  admins connect providers (`sandbox_connect`). Feature `sandboxes`.
- **Lend your AI.** Offer the Claude Code, Codex, ACP agent or provider
  key on one of your machines to teammates: named people, user groups or a
  space's members, with limits (runs a day, at a time, minutes a run, a
  daily spend cap where the runner can measure, spaces, repositories), an
  expiry, and approval each time or automatic (`ai_offer_set`,
  `ai_offers`). A teammate asks for an agent run on it
  (`ai_borrow_request`, or `agent_start` with `on`); you get a card and a
  Bellows nudge to approve or decline (`ai_borrow_answer`). The run is an
  ordinary Forge Floor run on your node, marked "Agent of @them, on
  @you's AI", reviewable by them and stoppable by you; pause or withdraw
  the offer any time (`ai_offer_revoke`), and both see usage
  (`ai_usage`, `ai_borrow_requests`). An ACP agent's requests to use
  tools on a borrowed run come to you, never the borrower, unless the
  offer answers them (`limits.tools`: read only, or file edits too); the
  borrower hears when you approve, decline or stop. Keys and sign-ins
  never leave your machine. Feature `ai.lend`.
- **ACP Apprentices.** Coding agents that speak the Agent Client Protocol
  (Claude Code and Codex through their ACP adapters, Goose, Gemini CLI,
  OpenCode and anything in the ACP registry) run a node's runs:
  `blastfurnace worker acp=all` offers each agent in `acp.json` as runner
  `acp:<name>` (`acp_agents` lists them). The agent works in the space's
  checkout or a private folder; its plan and tool calls become the run's
  steps, its plan an artifact and its last message the result. It reads,
  writes and runs commands only inside the run's folder. Read-only tools
  go ahead; for edits and commands it asks on the run's post (a card with
  the agent's options; the run waits) until who asked or a reviewer
  answers (`run_permission`, or the card's buttons), or denies after ten
  minutes. Pause, resume and stop reach it like any worker. A Docker Agent
  team is one such agent, and the steps say which member was at work.
  Feature `acp`.
- **Agent machines.** `blastfurnace machine setup <invite link>` makes a
  [t3os](https://github.com/pingdotgg/t3os) PC, or another Linux PC, a node
  that offers its Claude Code and Codex after every restart
  ([RUNNING.md](RUNNING.md#a-t3os-pc-as-an-agent-machine)).
- **Scion crews.** A project of Google's Scion (teams of coding agents in
  containers) can be an Apprentice: its agents show as steps, ask and
  answer on the post, and stop with the run. They can read and post through
  `/mcp` too.
- **Workflows.** When something happens in a space (a post, comment,
  reaction, task done, list item, schedule, a signed webhook, by hand, a
  Bellows nudge, a reminder coming due, a Bellows level changing, or a
  form's response), if it matches the conditions, do the steps: comment,
  react, resolve or reopen, start a post, add to a list, make a task, ask
  an Apprentice, or call an https address. Text takes `{{post.title}}`-style
  fields. They run on the server as @furnace; @furnace's own events never
  trigger them, so they can't loop; 60 runs an hour at most. Simulate one
  before switching it on: against the space's latest fitting event, or one
  you give, it shows which conditions match and which steps would run with
  their text filled in, and does nothing. `workflows`, `workflow_save`,
  `workflow_runs`, `workflow_run`, `workflow_simulate`
  (`workflows.simulate`, `workflows.bellows`, `workflows.forms`).
- **Standing work.** Recurring work a space hands to an agent
  (`workflows.standing`), in three tracks, each off until a space admin
  turns it on: **triage** (a new task is sorted), **projects** (a status
  update on chosen days, in local time) and **pull requests** (failed checks,
  conflicts and requested changes are fixed; ready ones are put up for
  merging). A space chooses whether it works by itself, asking only before
  it reaches outside the space, or asks before every step. Merging always
  waits for a person's yes. One switch stops every workflow in the space and the runs they asked for; a
  track runs 20 times a day at most and tries a pull request twice before
  leaving it to people. Workflows can also start on a new task or on what a
  pull request needs, and run weekly or monthly. `standing`,
  `standing_set`, `standing_track`, `workflow_approvals`,
  `workflow_answer`.
- **Daily reports.** A space asks its people on chosen days what they did
  (`daily_reports`), and each finds a draft ready, made by the server's AI
  (or as a list without one) from their tasks, posts and logged time and
  from what agents did for them. Only they see it; they change it and send
  it, or say they have none. Someone can choose to have theirs sent by
  itself, unless the space's admins forbid it; it then says that AI wrote it
  and that they may not have read it, and they can take it back. Direct
  messages and encrypted spaces are never read. Tied to one of Basecamp's
  Automatic Check-ins (`daily_reports.basecamp`), one answer serves both:
  answers there appear here, and the report of each person who signed in to
  Basecamp is their own answer there. `daily_reports_basecamp`,
  `daily_reports_basecamp_set`, `daily_reports_basecamp_sign_in`,
  `daily_reports`,
  `daily_reports_set`, `daily_reports_me`, `daily_reports_ask`,
  `daily_report_draft`, `daily_report_send`, `daily_report_none`,
  `daily_report_withdraw`.
- **Tools down.** In an emergency a server admin stops all agent and
  automated work on the server at once (`tools_down`): runs are paused,
  workflows, bots and integrations held back, and everyone gets a notice the
  admin can reword while it holds. It outlives a restart, and only a person
  lifts it; the paused runs then go on, or wait to be resumed one by one.
  `tools_down`, `tools_down_order`, `tools_down_notice`, `tools_down_lift`.
- **Hidden admins.** A server admin can hide their own account from the
  team (`accounts.hidden`): it is in no list, its online status isn't
  shown, and what it wrote says "Server admin". Everyone can still see that
  an admin isn't listed, and reach them as `@server-admin`; other server
  admins see who it is. `account_hidden`, `account_hide`.
- **Hidden servers** (`server.hidden`). One setting, off by default, keeps
  a server from being announced or listed anywhere, so people need its
  address or an invite. A team on a shared server sets its own.
- **Open sign-up.** Off by default: an admin can let anyone who reaches the
  server make an account, with no invite and nobody's OK ("New accounts").
- **Who needs updating** (`needs`). When an app is older than what the
  server offers, it can say which features an update brings. When the
  server is the older one, its admins get one message from @furnace with
  what's missing and how to update, whoever ran into it first.
- **Intake forms.** A space admin builds a form (in the server's form
  builder page, or with actions): title, description, up to 20 fields
  (short or long text, choice, multiple choice, email, date, number,
  checkbox, file link), required or not. Each response becomes a task on a
  chosen post, a new Request post, or a ticket in the space's Counter,
  written by @furnace with a `form_submission` card of the answers, and can
  start a workflow. Internal forms are for anyone signed in to the server;
  public ones for anyone with the link, behind the Counter's spam guards.
  `forms`, `form_create`, `form_update`, `form_delete`, `form_submissions`,
  `form_submit`, `form_builder`, `form_open` (`forms`).
- **Plans, goals and portfolios.** Tasks can have a start date, be a
  milestone, and wait for other tasks in their space (finish-to-start, with
  a lag in days); loops are refused. `gantt` gives an app everything it
  needs to draw a Gantt chart. Goals are outcomes a space works toward,
  with a target date, owner, status (on track, at risk, off track, done)
  and progress worked out from the tasks, posts and versions linked to them, or set
  by hand. A portfolio is a named set of projects with each one's open,
  done and overdue tasks, milestones coming, goals, heat and risk; share
  one and everyone sees the projects they're in. `task`, `task_depend`,
  `gantt`, `goal`, `goals`, `goal_link`, `portfolios`, `portfolio`,
  `set_portfolio`. Features `tasks.dependencies`, `goals`, `portfolios`.
- **Sprints.** Time boxes a space plans its tasks in, with a goal;
  closing one hands its open tasks to the next sprint or the backlog, and
  each sprint's velocity counts what was planned, done and carried, with
  their estimates. Space admins manage them; members plan their tasks.
  `sprints`, `sprint_save`, `sprint_close`, `task_update` (`sprints`).
- **Versions, and putting tasks off.** A project has versions (milestones)
  such as 1.0, 1.0.1, 1.1 and 2.0, sorted by their numbers, for a whole
  space or for one epic. A task put off until a later one leaves everyone's
  lists, isn't late, and comes back by itself when that version's turn
  comes; parts of an epic follow it. Releasing a version hands what is
  still open to the next one, or wherever you say. A goal can gather whole
  versions. Linear's milestones and Jira's versions come along with their
  issues. `project_versions`, `version_save`, `version_release`,
  `task_put_off` (`tasks.versions`).
- **Custom fields and statuses.** Each space defines its own task fields
  (text, number, date, select, multi-select, person, link), checked on
  every replica, and its own statuses, each in a category (to do, in
  progress, done, cancelled) that decides whether a task counts as done
  everywhere: Gantt charts, goals, portfolios and digests. `field_defs`,
  `field_def_save`, `field_def_delete`, `task_fields_set`, `status_defs`,
  `status_def_save` (`fields`).
- **Epics.** A task can be an epic, and any task can belong to one in its
  space (loops are refused); an epic's row rolls up the work under it:
  done and total tasks, estimates and progress. `task_update {task,
  parent}` (`epics`).
- **Repeating tasks.** A task can come back every day, week, month or
  working day, until a date; marking it done makes the next one, once,
  however many devices mark it done (`recurring`).
- **Budgets.** A space admin gives a project a budget for the month,
  quarter, year or in all; `budget` sets it against the space's recorded
  spend with a straight-line forecast to the period's end. `budget`,
  `budget_set` (`budgets`).
- **Make me a tool.** Ask for a CLI, an agent skill, an MCP server or a
  memory note. It becomes a Request thread; an Apprentice builds it and
  sends the files (`tool_submit`); an Artisan who isn't the builder
  approves it; members install it on their devices; a Master Smith can put
  it on the server's shelf (`Tools/` in the Library). Files with secrets
  are refused. `tool_request`, `tool_review`, `tool_publish`, `tool_install`.
- **Team skills.** A company-wide library of agent skills in the format
  Claude Code and Codex read (a folder with `SKILL.md`). Anyone proposes
  a skill or a change from its folder (`skill_propose`, or `blastfurnace
  skills publish`); it becomes a review post with the diff and Approve /
  Send back buttons, in the Skills space unless another is named. An
  Artisan or Maester who didn't propose it approves; the server signs the
  approved version with the company key. Skills are granted to the
  company, to spaces or to named Apprentices (`skill_grant`,
  `skill_revoke`); agents get the approved ones granted to them through
  `skills_list` and `skill_get` (also MCP tools, and listed in each
  worker run's prompt); people sync them into `~/.claude/skills` and
  `~/.agents/skills` (`blastfurnace skills sync`), signatures checked,
  never touching skills they didn't write. Versions roll back
  (`skill_rollback`). Secrets are refused and prompt-injection text and
  scripts are flagged for the reviewer. For the Maester: usage counts,
  unused, stale and duplicate skills (`skill_usage`), a tidy-up request
  that can hand the job to an Apprentice (`skill_curate`), and merges
  through the same review (`merge_of`). In Smithy's words: Smiths are
  people, Apprentices agents, Artisans reviewers, the Maester the
  library's keeper. Feature `skills`.

- **Time tracking and workload.** Start and stop a timer on a task or
  post, or log time after the fact (signed, so it works offline), and see
  what each person has on over the next days from task estimates.
  `time_start`, `time_stop`, `time_log`, `time_report`, `workload`. Time
  can also be logged for a day, on the project as a whole and for a
  colleague (`time_edit`).
- **How a project is going.** A hill chart of what is still being worked
  out and what is being done, a gauge from 0 to 100 with on track, at risk
  or off track, both with notes, a history and a post to talk about each
  update; and every project's on one list. `hill_move`, `hills`,
  `gauge_move`, `gauges`.
- **Task lists.** Lists with a name, a note, a colour and an order, and
  groups inside them. `task_lists`, `task_list_save`, `task_place`.
- **Client approvals.** A client without an account approves a post, or
  says not yet and why, from a link in a mail; the answer lands on the post
  and each round is kept. `client_approval_ask`, `client_approvals`.
- **Boosts.** Up to 16 characters of thanks under a post or comment, that
  notify nobody. `boost`, `boosts_received`.
- **Your coding-agent conversations.** On your own computer, read and
  search your Claude Code and Codex conversations and link them to the
  code they worked on; nothing is sent to the server, and agents can't
  call it. `agent_transcripts`, `agent_transcript_read`, `code_workspace_read`.
- **Search your other machines.** For what the server doesn't have: files
  in folders you share, and those conversations, on your own other
  machines, for you and for agent runs you asked for. Off until you turn it
  on at each machine; sealed between them, so the server can't read it.
  `machine_search`, `machine_search_set`, `machines`.

## Knowledge

- **The Ledger** (memory): your notes encrypted on the device or in an
  Obsidian vault, and the team's on the server. `memory`, `memory_write`.
- **The Library**: specs and manuals anyone can edit, past jobs and daily
  logs the Scribe writes, and cards for files in connected stores. Maesters
  look after it. `library`, `library_read`, `library_write`.
- **File stores.** Google Drive, OneDrive and SharePoint, Dropbox, Box,
  Notion and Confluence, connected to a space. Every 30 minutes the server
  keeps a card per file in the Library (link, who changed it, and the text
  of documents), readable by the space's members and searchable. Blastfurnace
  only reads. `files`, `files_connect`, `files_sync`.
- **OneDrive and SharePoint**: pick a site, library or folder by name or by
  pasting its address, after seeing how many people will be able to read
  it. The whole of it is followed, with subfolders, renames, moves and
  deletions, and the text of Word, Excel, PowerPoint, Markdown, CSV and
  text files is searchable (not PDFs). Put a file on a post as a link, or as a copy when
  you ask. `files_browse`, `files_choose`, `files_search`, `files_attach`.
- **Attachments**: any file on a post, a comment or a Library document,
  sent in pieces and checked by its SHA-256, kept encrypted on the server,
  readable only by the space's members, and gone when the post is.
  `file_upload`, `attach` (or `files` on `post` and `comment`),
  `file_download`, `attachments`, `library_file`; `blastfurnace upload <path>
  --post p_…` from a terminal.
- **Docs & Files**: a space's files in folders, each with its earlier
  versions (who, when, why; open one or bring it back), and links to
  documents in Google Docs, Dropbox, OneDrive, SharePoint, Box, iCloud,
  Notion and others, shown with their service. Links are never opened by
  the server or the app for a title or preview. `docs`, `doc`, `doc_add`,
  `doc_edit`, `doc_version_add`, `doc_restore`, `doc_delete`, `doc_link`.
- **Search everything**: posts, comments, code, the Library, memory and
  the calendar; CJK text; `kind:`, `from:`, `in:`. `find`.
- **Lists**: your own columns, as table, list or board, pinned to a post,
  meeting or space. `lists`, `list_item`.
- **Calendar**: team events, Apple Calendar, CalDAV, ICS links; Gathering,
  Guildhall, Council and Huddle.

## Customers

- **The Counter** (support desk) and **The Forecourt** (user forum): a
  public page per space with proof-of-work stamps, rate limits and a
  honeypot; tickets with number, status, priority, owner, tags and SLA;
  customer replies kept apart from internal talk; escalate a ticket to a
  work post or put a suggestion on a list; mail in from Syrup or Butter
  (signed). `counter_setup`, `ticket`, `ticket_update`, `ticket_reply`,
  `ticket_escalate`, `ticket_to_list`.
  - **SLAs** (`counter.sla`): first-response and resolution targets per
    priority, optional business hours with a time zone; the clock stops
    while a ticket waits on the customer. Each ticket shows
    `sla: {first_response_due, resolution_due, state}` (ok, warning,
    breached, paused, met); warnings and misses are posted as a card in
    the ticket's thread and nudge its owner through the Bellows and their
    messaging apps.
  - **Reports** (`counter.reports`): opened and closed, median
    first-response and resolution times, SLA met %, by priority, owner and
    tag, and the Forecourt's most-voted suggestions; CSV export for space
    admins. `desk_report`.
  - **Widget** (`counter.widget`): one script tag puts the desk on a
    customer's site, in a frame, on the origins a space admin lists; no
    cookies or third-party code.
  - **Public API** (`counter.sdk`): open, read and answer tickets with the
    ticket's token, list all of a customer's tickets with a link mailed to
    them, start Forecourt topics and vote; a small JavaScript client. See
    [COUNTER-SDK.md](COUNTER-SDK.md).
  - **Mail** (`counter.mail`): with project mail, `<desk>+desk@` the mail
    domain (and outsiders writing to the space's address) opens tickets;
    customers' replies land on their ticket; staff replies go back by mail
    with a reply address.

- **Communities** (`community`): make a space a public community with
  join links (`/join/{code}`, a web page that opens the app and makes a
  lightweight account for people without one), guests who comment and
  react where allowed, verification (none, email code, or a moderator's
  yes), slow mode, proof-of-work stamps, mute, timeout and ban, and a
  report queue. Anyone may start one on a server that allows it (open,
  approval or off; capped per person). A community with a Counter desk
  links to it. `community_enable`, `community_link_create`,
  `community_join`, `community_moderate`, `community_report`.
  - **Directory** (`community.directory`): listed communities and apps,
    searchable by words, category, tag and language, from this server
    and the servers it federates with or its admin adds, and from a
    hub's directory where communities and apps opt in with signed
    listings (`hub_listed`, `app_list {hub: true}`); no sign-in.
    `community_directory`, `app_directory`, `app_list`.
  - **Fork links**: a fork made with `community_import` links with its
    original once both owners agree, mirroring new posts one way or both
    (`community_fork_link`, `community_fork_accept`, `community_fork_stop`).
  - **Templates** (`community.templates`): start a community from a
    template (product launch, support, open source, creator, gaming) or
    from another community's. `community_from_template`.
  - **Forks**: export a community as a signed bundle and import it on
    another server; `forked_from` and `moved_to` show where it went.
    `community_export`, `community_import`, `community_moved`.
- **Bot apps** (`apps`, `apps.commands`, `apps.mentions`, `apps.queue`): register an app
  from a manifest with its own slash commands and typed options; install
  it in a space with scopes; people run `/imagine …` (or `/kiln:imagine`
  when two apps clash) with autocomplete. The app gets each command by a
  signed webhook or by polling, answers with streamed edits, files, cards
  and buttons whose presses come back to it, follow-ups and DM-only
  answers. A fair queue (round robin between people) with concurrency,
  quotas per hour and day, cancel, and credits for paid commands. See
  [COMMUNITIES.md](COMMUNITIES.md). `app_create`, `app_install`,
  `commands`, `command_run`, `command_cancel`, `credits_grant`.

- **Project mail**: each space can have its own address
  (`kiln-rebuild+k7d2x9qa@mail.example.com`, or an alias such as
  `kiln@mail.example.com`). Mail to it becomes a post, or a task when
  sent to `+task` or with a subject starting `task:`; replies become
  comments on the right post. Members are recognised by an address they
  linked and that passes SPF, DKIM and DMARC; others are refused by
  default, or taken as guests, or held for a space admin (with their
  attachments, kept until the admin decides). HTML mail is turned into
  text and attachments become files. Stakeholders, people without an
  account, get a daily digest (at the hour and time zone the space, or
  they, choose) and the answers on their threads, and reply or approve by
  email (email approvals never count for releases, merges to main, money
  or deletes). Digests and notifications have one-click unsubscribe;
  members see who unsubscribed and whose address bounces, and the relay's
  delivery reports show on each sent message. A Mail tab lists the
  space's email threads with the people on them, unread and held mail.
  "Email this" and "Reply by email" send a post or comment out with a
  reply address. Mail comes from your relay or provider (or Syrup or
  Butter) and leaves through the email channel; Blastfurnace runs no mail
  server. `space_mail`, `space_mail_set`, `mail_threads`, `stakeholders`,
  `stakeholder_add`, `email_post`, `email_approval`, `mail_outbox`,
  `mail_settings`. Feature `mail` (version 2).

## Communities

- **Custom roles and permissions** (Discord-style). Per-space roles with a
  name, colour, position and permissions (`post.create`, `react`,
  `manage.posts`, `moderate.ban`, `voice.speak`, …), handed to members;
  overrides of the built-in roles per space. Higher roles win, and you
  only manage what is below your own highest role. Enforced from the
  signed log, so every replica agrees. `roles`, `role_set`,
  `role_assign`, `permissions`, `can`. Feature `roles`.
- **Moderation.** Timeouts, kicks, bans (deleting up to a week of the
  person's words), warnings and slow mode, all on a moderation log with
  who did it and why. `timeout`, `kick`, `ban`, `unban`, `warn`,
  `slow_mode`, `mod_log`. Feature `moderation`.
- **Auto-mod.** Keyword and pattern lists, blocked links and domains,
  invite-link spam, mention floods, repeated messages, new accounts and
  shouting; block, hold for a moderator, warn, time out or alert, with
  roles exempted. Moderators get a card from @furnace with Approve and
  Reject. `set_automod`, `automod_held`, `automod_review`. Feature
  `automod`.
- **Custom emoji and stickers** for a space or the whole server, in
  reactions and text as `:name:`. `emoji`, `emoji_add`. Feature `emoji`.
- **Polls** on a post: one or several choices, a closing time, results
  always, after voting or after closing, and anonymous polls the server
  tallies without saying who voted for what. `poll_create`, `poll_vote`,
  `poll_close`. Feature `polls`.
- **Sign-offs** on a post: named people, a user group, the whole space, or
  anyone in a role (one Artisan or Master Smith, say) approve it as it
  stands, all of them, any one or a number, with several rules at once.
  Each answer is signed over the exact words and files; an edit asks
  everyone again and keeps the earlier answers. A date, reminders, and
  rules saved per space for each kind of task. Agents can ask, never
  answer. `signoff_request`, `signoff_answer`, `signoffs`,
  `signoff_change`, `signoff_policy`. Feature `signoffs`.
- **Community events.** Events in a voice room, at a link or a place,
  repeating daily, weekly or monthly, with going/interested RSVPs, Bellows
  reminders and an event card. `event_create`, `event_rsvp`, `events`.
  Feature `events.rsvp`.

## Money

- **Spend**: AI and SaaS costs per person, space, vendor, kind or month.
  The server's own AI calls are priced automatically; the rest comes from
  people, agents and CSV imports. Says what's missing. `spend`, `spend_add`,
  `spend_import`.

## Trust

- **Prompt firewall**: keys, secrets and passwords caught in posts, code,
  agent prompts and output, the Library, memory and AI calls; block, redact
  or warn.
- **Encrypted logs (PLE1)**: agent runs and the server's AI calls, logged
  in full and sealed; working files shredded after. Same format as Butter,
  Syrup and FrontierStack. `logs`, `log_read`.
- **End-to-end encrypted spaces** (preview in 1.0; MLS, post-quantum X-Wing): the server
  stores and relays only ciphertext; members' devices read, search and
  run agents locally. Works across companies. `create_space {e2ee: true}`,
  `e2ee_status`.
- **Second lock**: chosen spaces and posts hidden on a device until opened
  with Touch ID, a passcode or the recovery phrase. `lock_setup`, `lock`, `unlock`.
- **Anchoring**: Merkle roots of important threads written to a blockchain
  (BCH by default). `anchor`, `anchor_verify`. Proofs can be off, on for
  marked threads or on for every thread, for each space or project and for
  The Counter and The Forecourt alone; each change is signed.
  `anchor_settings`, `anchor_set`.
- **Discovery**: company ids from post-quantum keys, signed records in
  Blastfurnace's own DHT. `company`, `find_company`. A server can also
  publish a signpost on BitTorrent's public DHT (`--signpost`, off by
  default) so others find Blastfurnace nodes through it.
- **Spaces shared between companies (federation).** Two companies'
  servers share a space: each keeps its own people and copy, both sign
  what they send, and the partner's admin accepts a written policy
  (agents, retention, AI) first. Files and voice work across the link;
  either side can mute, block or disconnect. `federation_settings`,
  `federation_invite`, `federation_accept`, `federation_links`.

## Getting around

- **Profile pictures.** People, agents and Counter customers may have a
  picture; it is cleaned on the device (no location or other metadata
  leaves it) and again on the server. `avatar_set`, `avatar_clear`, `avatar`.
- **Everyday chat.** Pin posts and comments to a space (`pin`, `pins`);
  save things for later with a note (`save`, `saved`); a custom status
  and do not disturb (`set_status`, `presence`; while it's on, the
  Bellows stay quiet); user groups you can mention like a person
  (`usergroup`, `usergroups`: `@design` reaches its members, and `@here`,
  `@channel` and `@everyone` the whole space); keywords that put new posts
  in Needs you (`set_keywords`); messages scheduled for later, signed now
  and sent by the server at their time (`schedule`, `scheduled`,
  `schedule_cancel`); link previews the server fetches safely, never in
  encrypted spaces (`unfurl`); group direct messages (`dm`); forwarding a
  post or comment with where it came from (`forward`); and spaces from
  templates (`templates`, `create_from_template`, `space_template`).
  Features `pins`, `saved`, `status`, `usergroups`, `keywords`,
  `scheduled`, `unfurl`. How these line up with Slack and Discord is in
  [PARITY.md](PARITY.md).

- **Messages that repeat.** "Every weekday at 9:00", "the first Monday of
  the month", a birthday each year: a post, reply or direct message the
  server sends at that local time with every app closed
  (`schedule_repeat`). Fill-in words such as `{{month}}` or `{{due.day}}`
  are written for the day each goes out, in eight languages, and
  `schedule_preview` shows the next ones first. Change, skip, pause and end
  them (`schedule_change`, `schedule_skip`, `schedule_pause`,
  `schedule_cancel`), and see everything that waits in one list
  (`scheduled`). If nobody hears from their author for three months, they
  are asked, and then it pauses. Admins see what repeats in their spaces
  and can pause or take over what others rely on (`schedule_space`,
  `schedule_take_over`, `schedule_pause_person`). Apps on the server can do
  the same. Features `scheduled` 3, `scheduled.repeat`.

- **Quieter and tidier.** Mute a space or a thread for yourself, for a
  while or for good; direct mentions still reach you unless you say not
  (`mute`, `unmute`, `mutes`). Your own folders of spaces (`folder`,
  `folders`) and the server's categories (`categories`, `category`,
  `space_category`). Mutes, folders and your settings are the same on all
  your devices. Features `mute`, `folders`, `categories`.

- **Who has read it.** Read receipts a space admin turns on, per space
  (`receipts_set`, `receipts`): who has read a post and how far down its
  comments. Off by default, direct messages too; turn yours off and you
  see no one's (`personal_prefs read_receipts: false`). Feature `receipts`.

- **Search that narrows.** `has:file|link|image|poll|task|pin`,
  `is:unread|saved|pinned|thread|mine`, `mentions:@x`, `in:#name`,
  `in:@person`, `on:`, `during:`, quoted phrases and `-word`, on the device,
  so in encrypted spaces too. Feature `search` 2.

- **Translate, export, remind.** Translate a post or comment with the
  server's AI, kept per language, with your own default language
  (`translate`, `personal_prefs translate_to`); space admins can turn it
  off (`translate_set`). Translating has an AI setting of its own, by
  default the provider's small, cheap model (`translate_ai`,
  `set_translate_ai`), and works on words you haven't sent yet
  (`translate_text`). Export a whole space (admins) or your own posts
  and comments (anyone) as a ZIP of Markdown, HTML, JSON and files with a
  signed bundle (`space_export`, `space_exports`,
  `space_export_download`). Saved items with a reminder (`save
  remind_at`). Scheduled messages in encrypted spaces wait on your device.
  Features `translate` 2, `space_export`, `saved` 2, `scheduled` 2.

- **Find your team's server.** Type a domain, an address or a company
  name when creating an account (`find_server`). A domain is checked
  against its `_blastfurnace` DNS record and the server's signed company
  record; a name is looked up through the discovery table, and marked
  unverified unless DNS confirms it, since anyone can claim a name.
  Feature `discovery.names`.
  A Git repository can name the server too, in `.blastfurnace.json`:
  give its address, or the path of your checkout. That is always shown as
  unverified.
- **Start with your email address.** Type it, then the code you are mailed,
  and see your accounts here and the invites waiting for you
  (`email_start`, `email_verify`). Admins can let their own mail domains
  register (`signup_settings`). The code says who you are; an existing
  account still asks for its password. Feature `signin.email`.
- **Invite people.** Up to 300 at once by mail, with a note and the spaces
  they join (`invites_send`), or a link to hand round (`invite_link`); see
  who accepted and revoke (`invites`, `invite_revoke`). Server admins
  invite to the server, community admins to their community. Feature
  `invites` 2.
- **Pair a new device.** Scan a code from a device that is signed in,
  compare the number on both screens, approve. The new device makes its own
  key (`pair_start`, `pair_claim`, `pair_status`, `pair_approve`). Feature
  `pairing`.
- **Sign up with Git.** A token from GitHub, GitLab, Gitea, Forgejo or
  GitCafe shows
  you are in an organization, or may write to a repository, that the admin
  listed (`git_verify`); admins can list a repository's people to invite
  (`git_people`). Feature `signup.git`.
- **Web client.** Everyday work from a browser at `/web`, no app needed, on
  Windows, Linux, Android or a borrowed computer: what needs you, spaces
  and direct messages, threads, search, files and pictures, reactions,
  mentions, tasks, notifications while the page is open, and agents: start
  one, watch its steps, answer what it asks, accept its work or send it
  back. Not encrypted spaces, whose keys only the apps hold, and no calls.
  The browser is one more device: it makes its own key and signs what you
  post, so the server still can't post as you.
- **Read state on every device.** What you've read, follow and snoozed is
  the same on your Mac and phone; the latest change wins, so marking a
  post unread on one device leaves it unread on the others. Feature
  `readstate`.
- **Meeting notes.** Connect Granola or Fireflies to a space: each
  meeting becomes a post with its summary and a card listing its action
  items, and "Make to-dos" turns them into tasks assigned by name to
  people or Apprentices. Minutes from Otter, Fathom, Zoom, Google Meet,
  Teams or a Gathering come in through `meeting_import`. Feature
  `meetings`.
- **Running the server from an app.** Health, every setting (marked when
  it needs a restart), logs and admin keys for a supervisor, for Smithy's
  Server tab and Syrup. Features `admin.health`,
  `admin.settings`, `admin.logs`, `admin.keys`.
- **Dashboard.** The server draws its own status page at `/dashboard` for
  server admins: alerts, people, agents and their runs, queues,
  connectors, federation, certificates, storage, AI spend, the audit log
  and charts of the last 7 days, in light and dark and on a phone, with a
  few admin actions. Apps read the same numbers in one document
  (`admin_dashboard`) or open the page through a link that works once and
  only reads (`dashboard_link`). Feature `dashboard`.
- **Claude and ChatGPT projects.** Add `<server>/mcp?space=<id>` as a
  connector in a Claude or ChatGPT project and sign in once: the project
  reads, searches, posts and takes runs in that workspace as you, through
  its own revocable device. Feature `mcp.remote`.
- **Other apps writing in.** A person makes an integration token
  (`bfit_…`) for an app such as Butter, for some spaces and scopes (post,
  comment, task, upload, read); the app then posts, comments, adds tasks
  and uploads files over plain REST, through a device of its own that
  apps show as "via Butter". Space admins can keep tokens to admins, see
  and revoke the tokens naming their space, and make incoming hooks: a
  signed URL an outside system posts cards, links and due dates to.
  `integration_tokens`, `integration_token_create`,
  `integration_token_revoke`, `integration_policy`, `space_hooks`,
  `space_hook_create`, `space_hook_delete`. A task given only a space gets
  a request post of its own (`task {space, title}`). Card fields may link
  to apps (`butter:`, `mailto:`; the admin's list), never to
  `javascript:`, `data:` or `file:`. Features `integrations`,
  `rest.writes`, `space_hooks`, `space_hooks.dash0` (Dash0 alerts, one
  post per issue), `space_hooks.frontierstack` (FrontierStack alerts, one
  post per problem from several Macs), `cards.links`; guide in
  [INTEGRATIONS.md](INTEGRATIONS.md).
- **Automations with n8n and Zapier.** An integration token with the
  `events` scope hears of new posts, replies, tasks, finished tasks,
  resolved posts, reactions, form answers and list items in its spaces, at
  a signed address or by asking, and can set a task's status. An n8n node
  and a Zapier app built on it are in
  [integrations/](../integrations/README.md). Feature `integrations.events`.
- **The server's AI, any way you pay.** Your Claude or ChatGPT plan
  through Claude Code or Codex signed in on the server's machine; an AI
  on that machine by its port alone, or any OpenAI-compatible server; or
  an API key for any of 30
  providers in FrontierStack's order. Members can ask it directly
  (`ai_complete`), so apps without their own AI use it. Features
  `ai.providers`, `ai.complete`.
- **Basecamp.** Connect a Basecamp account to a space: to-dos become
  Request posts with a card (project, list, assignees, due date), messages
  become Discussion posts, comments follow, and completing a to-do in
  Basecamp resolves the post. Comment, Complete and Reopen buttons write
  back (`basecamp_action`). Feature `basecamp`.
- **Tongs: project tools.** Connect Linear, Jira Cloud, Asana, Trello,
  monday.com or ClickUp to a space with an API token and pick a team,
  project, board or list. Its issues, tasks and cards become Request posts
  with a card (key, status, assignee, priority, due date, labels, link)
  and their comments follow; finishing one in the tool resolves the post.
  From the post, members comment, change the status (to one of the tool's
  own), assign and set the due date, written back with the connection's
  token (`tool_action`, `tool_statuses`, `tool_people`). Jira and Linear
  issues are also tasks: Jira's sprints and Linear's cycles become sprints,
  epics and Linear projects epics, sub-issues children, and fields,
  estimates and workflow states the space's own fields and statuses.
  Feature `tongs`.
- **Kintone.** Connect a Kintone app and choose which field is the title,
  text, assignee and due date. Records become posts with a task, their
  process statuses the space's own, other fields kept, tables readable.
  Comment, move along the process, assign and set the due date from here;
  a record someone changed meanwhile isn't overwritten. Or import a whole
  app, over its API (with comments and attachments) or from its CSV in
  UTF-8 or Shift_JIS, and connect it later without doubles. Feature
  `tongs.kintone`.
- **Works with T3 Code.** Connect a T3 Code environment (the app that
  runs coding agents on your own machine) to a space and sign in once.
  Each thread becomes a post with a card (state, model, branch, pull
  requests, link); user and agent messages arrive as comments, tool calls
  summarised; when the agent waits on an approval or a question the card
  says so, and reviewers can answer it or deny it and stop the turn (after
  confirming). Approving stays in T3 Code, which doesn't let other apps
  approve. A turn that changed files becomes a Change post with the files
  and lines added and removed. Reply writes into the thread
  (`t3_action`). Feature `t3code`.
- **Slack bridge.** Run Blastfurnace alongside Slack and move over: a
  server admin connects a Slack app (Events API, or Socket Mode for a
  server without a public address), space admins link channels to spaces.
  Messages become posts and thread replies comments, with a
  `slack_message` card (Source, Channel, From, Link); edits, deletes,
  reactions and files follow. Posts and comments written in the space go
  back to the channel and thread under the writer's name, without echoes.
  People link their Slack identity with a one-time code; recent history
  can be imported (`slack_connect`, `slack_link`, `slack_backfill`,
  `slack_link_me`). Feature `slack`.
- **Microsoft Teams bridge.** The same for your organisation's Microsoft
  Teams: a server admin connects an app registered in your own Entra, team
  owners add it to their teams, and space admins link channels to spaces.
  Messages become posts and replies comments with a `teams_message` card;
  posts and comments go back under the writer's name; edits and deletes
  follow both ways and reactions come in. The app reads only teams it was
  added to, with no organisation-wide permission. People link themselves
  with a one-time code; recent history can be imported (`teams_connect`,
  `teams_channels`, `teams_link`, `teams_backfill`, `teams_link_me`).
  Feature `teams`.
- **Weld: work with another company's Slack team.** Link a space with
  one channel in another company's Slack workspace, like Slack Connect
  across the two platforms. A server admin makes an invite code; the
  Slack admin runs `/weld connect <code>` in the channel; both see the
  other company's name and verified identity and approve. New messages
  flow both ways: Slack's become posts and comments with a
  `weld_message` card (Source, Workspace, Channel, From, Link), and the
  space's posts arrive in Slack from the Weld app labelled "*Name* ·
  Company · via Blastfurnace", never as the person. A notice goes up in
  the channel; no history is shared; the other company's messages stay
  only for the link's retention (never past 90 days on a free Slack
  workspace); welded spaces default to no cloud AI, and agents read
  Slack text as untrusted. Through any operator's gateway app or the
  company's own Slack app (`weld_gateway`, `weld_invite`,
  `weld_requests`, `weld_accept`, `weld_links`, `weld_disconnect`).
  Feature `weld`.
- **An optional hub.** Point the server at any hub that speaks the open
  hub protocol and turn on only what you want (everything is off by
  default): be found by name or domain, with a verified badge after a
  DNS check (`hub_publish`, `hub_lookup`, `hub_verify_domain`); invite
  links that find the other company's server, or say it has none
  (`hub_invite_link`, `hub_invite_resolve`); a relay so a server behind
  NAT, on a laptop or offline for days still shares spaces, with every
  request signed and sealed so the hub can't read or forge it; push
  wake-ups without your own APNs or FCM keys (`hub_push_register`); and
  the hub's shared blocklist and abuse reports (`hub_report`). Each shared
  space shows whether its traffic goes through the hub. Communities and
  apps can be listed in the hub's directory so any server finds them.
  Servers still find each other and federate directly without one.
  Feature `hub`.
- **Shared spaces without the internet.** When two companies' servers can't
  reach each other, posts and other small events go over another network:
  Reticulum on a local network or radio such as LoRa, or whatever someone
  writes a carrier for, such as a satellite service. Everything is sealed
  with post-quantum keys first, and files wait for a direct connection. Off
  by default; uses the Reticulum you install (`carriers`,
  `carrier_settings`, `carrier_card`, `carrier_peer`). Feature `carriers`.
- **The Smelter: bring your history.** Import a Slack workspace export
  (channels to spaces, messages to posts, thread replies to comments,
  reactions, files as links, people matched to accounts), a Discord
  server's DiscordChatExporter JSON (channels and forums to spaces,
  replies and threads to comments, pins, embeds and reactions, media in
  the export attached; roles kept as a mapping), anyone's own Discord data
  package (their direct and group messages, as direct messages here), or
  Jira, Asana,
  Trello, monday.com, Linear, ClickUp and Basecamp projects through their
  API or an export file (Trello JSON; Jira, Asana, Linear, ClickUp and
  monday.com CSV): issues become Request posts with a task (status,
  assignee, due date, priority, labels), comments follow. A preview shows
  the counts, which space each channel or project goes to, who matched
  and how statuses map, and can be changed before importing. Imported
  posts are signed by @furnace with an `imported` card (source, original
  author, date, link). Imports run in the background, can be cancelled,
  and are safe to run again; connecting the live tool afterwards carries
  on with the imported posts instead of posting them twice
  (`smelter_preview`, `smelter_import`, `smelter_jobs`). Feature `smelter`.
- **Buzz (Flux).** Link spaces with Buzz channels over Nostr: a Master
  Smith links a space, the channel's admin adds the furnace's key. Forum
  posts and replies become posts and nested comments, a stream channel a
  post per day; edits, deletes, reactions, mentions and file links go
  both ways, and every bridged item keeps its Nostr event id and
  signature on a `flux_message` card. The furnace announces itself with
  an ML-DSA attestation of its key; people link their Nostr keys with a
  two-way proof. Approvals from Buzz are recorded as classical-signed and
  never satisfy actions kept for native approvals. A server can also run
  as a Flux node beside a Buzz relay (`flux_link`, `flux_identity_start`,
  `flux_policy`, `--flux-node`). Feature `flux`.
- **Remote MCP servers.** Add Cloudflare's MCP servers, or any remote MCP
  server, once per space and sign in with OAuth; grant each to the
  Apprentices that may use it. Calls go through the server, which holds
  the tokens, and every tool call is in the run's log. `mcp_config` gives
  Claude Code or Codex workers a configuration that goes through
  Blastfurnace. Feature `mcp`. Each server is read-only for agents, asks
  the person whose sign-in it uses before each change, or allows
  everything (`mcp_changes`, feature `mcp.changes`). ACP Apprentices get
  the servers granted to them when a run starts.
- **Jujutsu changes.** Posts link to a jj change rather than a commit, so
  the link survives every amend and rebase. `jj_publish` tells the server
  which commits belong to which change; a pull request's post then links
  to the change at its head and names it in "pushed new commits" notes.
  `changes` shows a change's latest commit, history and posts. Feature
  `changes`.
- **Nearby servers.** Servers announce themselves on the local network
  (Bonjour/mDNS) and serve HTTPS on a Tailscale network with a real
  certificate; the server search lists both.
- The `blastfurnace` CLI takes every action an app can, so scripts, bots and
  agents need no app.
- Favourite editor (open code at the line) and favourite terminal (shell
  commands from posts open there on the clipboard; never run for you).
- Tool palette, Open in… buttons and Control-click menus everywhere.

## Calls: voice, video and stages

- **Voice rooms.** Persistent voice channels in a space, like Discord's:
  join, leave, mute, deafen, camera, screen share, speaking lights and a
  raised hand, all seen by everyone in the room. Who is in which room
  shows in the space's sidebar and feed. `voice_room_create`,
  `voice_rooms`, `voice_join`, `voice_state`, `voice_leave`. Feature
  `voice`.
- **Huddles.** A quick call on a space or on a post, like Slack's:
  `huddle_start`. @furnace posts a card with a Join button, and when it
  ends updates it with how long it lasted and who was there, so it can be
  found later. A Scribe agent may listen in (if the room allows agents)
  and post the notes through meeting notes.
- **Stages.** Talks and town halls, like Discord's Stage channels:
  speakers and an audience, a request-to-speak queue, moderators who
  invite people up, move them back to the audience and mute them, and an
  optional recording notice everyone agrees to before joining.
  `voice_stage`, `voice_moderate`. Feature `voice.stage`.
- **Moderation.** Server mute, kick, ban, lock a room, a size limit, and
  rooms that let guests talk or agents listen only when asked to. Who may
  connect, speak, share video or the screen, and moderate comes from the
  space's roles through one permissions function.
- **Bring your own media.** Small calls (up to 6 people) are a direct
  WebRTC mesh the server only introduces. For larger rooms and stages the
  server admin runs an SFU (LiveKit), and Blastfurnace hands out its room
  tokens and keeps its recording links; STUN and TURN servers (coturn)
  with short-lived credentials help people behind strict networks.
  `voice_settings`, `voice_ice`, `voice_token`. Feature `voice.sfu`.
- **For app makers.** `voice_join` then a `voice_poll` loop (or the
  server's event stream) carries the offers, answers and ICE candidates;
  `voice_signal` sends them. The apps do the audio and video.

## The Bellows

Blastfurnace drives a project ahead for you, as hard as you set it. Each project
(space) and each charge (a post being driven) has a level: Off, Gentle,
Steady or Full blast. Your own level, in Settings, always caps how hard
you're nudged. The server, as @furnace, looks every 5 minutes for work going
cold: overdue tasks, tasks nobody has touched, charges with no tasks. It
nudges whoever can move it, and every nudge says why. Gentle nudges, and
anything in your quiet hours, go to your daily digest; Steady and Full blast
ones are @mentions in the thread. Snooze a nudge or say "not me".

The daily digest arrives at your digest hour (your local time, set with
`bellows_me digest_hour`) as a direct message from @furnace: one post
listing what's waiting, each with why and a link to its thread. It comes
at most once a day, and only when something is waiting. Servers that send
it list `bellows.digest` in their features.

Reminders go off at a time, on a repeat, only if nobody replies by a time,
every day until a post is resolved, or when a pull request's build turns
green or red (`when_build`, with the PR, a branch or a commit as its ref;
feature `bellows.when_build`). A failing check turns it red at once; green
waits for the whole check suite on GitHub, a passing status on Gitea, or
a finished pipeline on GitLab. Cut scope goes on the Slag list with
its reason. Heat (hot, warm, cooling, cold) shows on each project, and an
optional menu-bar flame shows when something's waiting on you.
### On your messaging apps (Tuyeres)

Nudges, reminders, your digest and @mentions can also reach you on
Telegram, Discord, Matrix, WhatsApp, LINE, SMS or email, once a server
admin has set the channel up. Ask for a link code (`channel_link_code
kind=telegram`) and send it to the bot; that links your account. Choose
the order of your channels, whether to fall back to the next when one
fails, and what you want sent (`set_delivery_prefs`); your quiet hours
hold everything until morning. Reply to a message to comment on its
thread (it arrives with a card saying it came from Telegram, and from
you), or answer `done`, `snooze 2h` or `not me`. Say `stop` to unlink.
`delivery_receipts` shows what was sent, delivered and read, or why it
failed. Features `channels`, `channels.inbound`.

CLI and agents: `bellows`, `bellows_set`, `bellows_me`, `remind`, `nudge`,
`slag`, `slag_add`. Routes: `/v1/bellows…`, `/v1/slag…`.
