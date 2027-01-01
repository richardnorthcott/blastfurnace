# Changelog

All notable changes are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html) as described in
[docs/RELEASING.md](docs/RELEASING.md).

## [Unreleased]

## [1.1.0] - 2026-12-31

### Added
- **Docs & Files** (feature `docs`): every space has a place for its files
  and for links to documents kept in Google Docs, Google Drive, Dropbox,
  OneDrive, SharePoint, Box, iCloud, Notion and the like, in folders. A
  file keeps its earlier versions, with who made each and when; any of
  them can be opened, or brought back as a new version. A link shows the
  service its address belongs to, and nothing ever opens the link to find
  a title or a preview. Encrypted spaces take links, not files. Ops
  `doc_set` and `doc_version`; actions `docs`, `doc`, `doc_link`,
  `doc_add`, `doc_edit`, `doc_version_add`, `doc_restore` and `doc_delete`.
- **A cheaper AI for translation** (feature `translate` 2): the server
  translates with an AI of its own setting, apart from the one it uses for
  everything else. Unless an admin chooses otherwise it is the same
  provider's small, cheap model where one is known. It can also be another
  provider with its own key, a model on the server itself, or off. Words can
  be translated before they are sent (`translate_text`), and apps can ask
  where translation is on (`translate_status`). Code, links and @mentions
  are never given to the AI, so they come back unchanged; a message with
  nothing else asks nobody. People who open a thread together pay for one
  translation, translations have an hourly limit of their own (ten for each
  AI answer allowed), and one that was cut off for length is an error, not
  kept. Actions `translate_ai` and `set_translate_ai` for admins.
- **Hill charts and gauges** (features `hills`, `gauges`): where each piece
  of a project is, from working out what to do to doing it, and how the
  whole is going. Updates carry a note, keep their history and can have a
  post. Guests see the gauge and not the hill.
- **Task lists** (`tasks.lists`): lists and groups with a name, a note, a
  colour and an order.
- **Client approvals** (`approvals.clients`): someone without an account
  approves a post, or says not yet, from a link in a mail.
- **Boosts** (`boosts`): up to 16 characters under a post or comment.
- **Timesheets** (`time` 2): time for a day, on the space itself and for a
  colleague; entries can be changed. Guests now see only their own time.
- **Calendar events that repeat** (`calendar.events`), are for some people
  and have a post, and can be changed, the whole or one time. Repeating
  community events now show every time on the team calendar, not only the
  first.
- **Work brought from another tool** says whose it was and when (`from`),
  on time, boosts, hill and gauge updates, signed by the integration.
- **Email through your own mail app** (feature `mail.asks`): from a post or
  task, ask your mail app for a draft, or for an email to send now
  or at a set time. An agent's run can ask the person it works for. The
  server passes the request on and shows what became of it; nothing is sent
  until the person approves it in the mail app. Only the asker and that
  person see the addresses and the text, which are erased a week after the
  request closes. Actions `mail_ask`, `mail_asks` and `mail_ask_withdraw`;
  the mail app reads them with an integration token's new `mail` scope, or a
  connector sign-in allowed to act outside. Not in encrypted spaces.
- **Repeating messages** (feature `scheduled.repeat`): a post or comment
  the server sends again and again at a local time, with every app closed:
  by day, week, month or year, with intervals, weekdays, "the first
  Monday", and an end. The author's devices sign each one ahead; the server
  still never writes for anyone. Fill-in words such as `{{month}}` are
  written for the day of each, in eight languages. Times can be skipped and
  a series paused. Without a sign of life from its author for 90 days it
  asks, tells the admins and pauses. Space admins can pause and take over;
  server admins can pause everything of one person. Actions
  `schedule_repeat`, `schedule_preview`, `schedule_skip`, `schedule_pause`,
  `schedule_space`, `schedule_take_over`, `schedule_pause_person` and
  `still_here`. Apps can schedule and repeat posts too.
- **Changing scheduled messages** (`scheduled` 3): `schedule_change` gives a
  waiting or failed message other words or another time in one step.
  Messages can wait ten years; for more than 90 days ahead the author says
  whether it goes out even if they can't be reached. @furnace tells the
  author about one that failed or went out late.
- **Reminders by the calendar** (`reminders` 2): `remind` takes the same
  `repeat` rule, and `remind_change` changes one.
- **Hidden servers** (feature `server.hidden`): the admin setting "Hidden
  server" (or `--hidden`), off by default, stops a server from being
  announced or listed anywhere: the discovery table, the signpost, the local
  network, the hub, Nostr relays, its own public lists, the list of teams on
  one machine, and search engines. People need its address or an invite. It
  applies at once, and takes back what was announced before. Each team on a
  shared server decides for itself. [SECURITY.md](docs/SECURITY.md#hidden-servers)
  says what it can't hide.
- **Open sign-up applies at once.** Changing "New accounts" between "With an
  invite" (the default) and "Anyone" needs no restart, and the dashboard says
  first which workspaces anyone could then read and join.
- **Texts from apps through more providers** (feature `sms.send` 2): besides
  Twilio, `POST /v1/channels/sms/messages` can go through Vonage, Plivo,
  Amazon (AWS End User Messaging SMS) and SOLAPI (Korea), each with the
  customer's own account, and through NTT CPaaS for ordinary texts when an
  admin allows it. A channel's `countries` (`["+82"]`) picks it for those
  numbers; an app can name one with `provider`. The answer's `provider`
  says which carried it. These providers only send: nobody links to them.
  Amazon's own opt-out list is honoured (403); Vonage, Plivo and SOLAPI
  carry app texts only after an admin sets `opt_out: "provider"`, since
  STOP replies to them never reach the server.
- **STOP is kept by the server**: a number that texts STOP (or UNSUBSCRIBE,
  停止, 수신거부 and the like) to any SMS channel gets no texts from apps,
  by any provider, until it texts START; the send is refused with 403.
- **Hidden admins** (feature `accounts.hidden`): a server admin can hide
  their own account from the rest of the team. It leaves the lists of people
  and members, and its online status, and what it wrote is shown as written
  by "Server admin". The server itself holds the name back, so older apps
  don't get it either. Everyone can see that an admin isn't listed, other
  server admins still see who it is, and direct messages and encrypted
  spaces go on listing everyone in them. Actions `account_hidden` and
  `account_hide`.
- **Apps and servers say which of them needs updating** (feature `needs`):
  every feature after 1.0.5 declares the first server and app release with
  it. A server lists what its new features need of an app, so an older app
  can say which update brings what. An app tells a server that is too old
  once, and each admin gets one message from @furnace with what is missing
  and the steps to update; it changes when more is asked for and never
  repeats for the same server version. Actions a server is too old for are
  refused before they are sent (`server_too_old`). A test fails when a new
  feature, action, op or route doesn't declare its versions.
- **What agents may change through an MCP server** (`mcp.changes`): each
  remote MCP server has a rule, set with `mcp_changes` or when it is added.
  `read` passes only tools the MCP server marks as reading, `ask` also
  others, each call once the person whose sign-in it uses allows it on the
  post, and `allow` everything, as before. Servers added earlier stay on
  `allow`.
- **MCP servers reach ACP Apprentices**: an agent that takes MCP servers
  over HTTP gets the ones granted to its Apprentice when a run starts,
  through an address on the node that is good for that run. It is given no
  token, and a run whose policy allows no network gets none.
- **Alerts from FrontierStack** (`space_hooks.frontierstack`): a space hook
  of kind `frontierstack` keeps one post per problem, however many Macs
  report it, and resolves it when none does any more.
- **A run that Claude Code couldn't sign in to says why**: a worker's runs
  don't reach the machine's own sign-in, and the thread now says so and how to
  give runs one, instead of "Please run /login".
- **Jobs to yourself**: write a job for an agent on your phone while your
  laptop sleeps. The laptop starts it when it wakes, or after you have
  looked at it again (then run it, keep it as a note or delete it), or
  another machine of yours that is awake starts it at once. A machine takes
  jobs only once turned on there (`jobs_here`), and only ones a device of
  yours signed for it. `job_add`, `jobs`, `job_answer`, `job_machines`;
  feature `machines.jobs`.
- **Daily reports** (feature `daily_reports`): a space asks its people on
  chosen days what they did, and the server drafts each answer from the
  record, agents' work included. A person checks and sends their own, or
  chooses to have it sent by itself, which a space can forbid; a report AI
  wrote says so. Direct messages and encrypted spaces are never read. Tied
  to a check-in question in Basecamp (`daily_reports.basecamp`), one answer
  serves both, each under its person's own Basecamp sign-in. An account
  limited to areas has them only in its own support desks and communities. See
  [docs/protocol/bellows.md](docs/protocol/bellows.md#daily-reports-daily_reports).
- **Pyrometer** ([apps/pyrometer](apps/pyrometer/README.md)), a first version
  of the admin app on the roadmap: watches several servers side by side,
  notifies about trouble while its window is closed, and tests a server on
  demand. Where a server offers it, settings go back to their defaults, new
  versions are announced, and hosted teams and members' areas are managed.
  It shows the server's warning before sign-up is opened to anyone, and sets
  the AI for translation and the providers for texts from apps.
  macOS, Windows and Linux.

### Changed

- An AI on the server's own machine is set by its port alone (`custom`
  with `port`, kept as `http://127.0.0.1:<port>/v1`; `--port` on
  `blastfurnace-server ai`), for the server's AI and for translation
  (feature `ai.providers` 2).
  `relays` marks one that passes prompts on to the internet, so spaces
  that allow only models on the machine don't use it. The provider list no
  longer names a proxy app; a server set to one keeps working, as `custom`
  at its address with `relays`.
- "Back up" for the main team on the dashboard is offered only when both
  `BLASTFURNACE_BACKUP_DIR` and `BLASTFURNACE_BACKUP_KEY_PLACE` are set, so
  its key is never kept beside the backups. In 1.0.7 it failed with only the
  first set. The command-line backups and a default Homebrew install are
  unchanged ([RUNNING.md](docs/RUNNING.md)).

### Fixed
- What the server sends one person on Telegram or Matrix (reminders, nudges,
  digests, mentions and answers) goes only to their private chat with the
  bot. A message they wrote in a group the bot was also in could redirect
  it. On Telegram this puts itself right with this update. On Matrix the
  server now checks that only the bot and the person are in the room before
  it reads or sends anything; if others are there, the message goes to the
  person's next channel, and writing to the bot in a room of their own
  starts it again.
- The translations kept for a post or comment are deleted when it is edited
  or deleted. Until now they stayed in the server's database, where nobody
  could ask for them any more.
- A remote MCP server that answers the first questions to anyone and wants a
  sign-in only when a tool is used, as FrontierStack's does, said
  "connected" with nobody signed in, and Sign In couldn't work afterwards.
  Its published metadata is read now, so it asks for the sign-in when it is
  added; signing in repairs one that was added before.
- The server tries all of a site's addresses when it connects out, for
  webhooks, MCP servers, link previews and the like. It used the first one
  only, so on a network where IPv6 is offered but doesn't work it reached
  nothing that has an IPv6 address.
- An @name straight after Japanese, Chinese, Korean or Thai, as in
  明日@aikoに, mentions that person now. Before, only one after a space or
  punctuation did, and nobody was told.
- The web client's links end where the address ends when such text follows it
  without a space.

## [1.0.7] - 2026-12-29

### Added
- **Several teams on one server** (feature `hosting`): an admin adds a team
  on the dashboard, in an app or through the API, and sends its first
  admin a link. Each team is a server process of its own, with its own
  database, key, accounts, admins, settings and address (a port, or a web
  name that shares the HTTPS port), so nothing of one team can show in
  another. The main server starts and stops them with itself, starts one
  again if it fails, shows each one's health, size and memory, and backs
  up, pauses and removes them; removing keeps a checked backup. People
  choosing a team to sign in to see the ones that are shown
  (`GET /v1/public/teams`). New actions `hosting_teams`, `hosting_list`,
  `hosting_new`, `hosting_do` and `hosting_remove`. Guide in
  [docs/RUNNING.md](docs/RUNNING.md#several-teams-on-one-server).
- `blastfurnace-server setup-token --days`: a setup token that lasts up to
  30 days. A link with one (`/join/bfsetup_…`) opens a page, and apps
  accept it as an invite.
- **Accounts limited to areas** (feature `access.areas`): a server admin
  chooses what a member can use, such as "Support staff": calendars,
  support desks with their user forums, and public communities. The rest
  of the server is closed to them on every way in, at once, and their
  devices delete what they kept from it. Existing members keep the access
  they have. In the dashboard under People, in invites, and in
  [docs/protocol/admin.md](docs/protocol/admin.md#accounts-limited-to-areas-accessareas).

## [1.0.6] - 2026-12-28

### Added
- `blastfurnace-server settings list` and `settings reset <key>`: see the
  settings an admin saved from an app, and put one back to its default
  while the server is stopped. Recorded in the audit log.

### Fixed
- A saved "Also serve HTTPS at" (`https_listen`) without a certificate
  given at start no longer stops the server from starting: it serves
  without that address and says why. The flag `--https-listen` still
  needs a certificate.
- The server's public URL and its Bonjour announcement no longer name an
  HTTPS address it can't open (a port below 1024 without the right to
  it, or one in use); it uses its Tailscale address, or `--listen`, then.
  Apps searching the local network were offered an address that didn't
  answer.
- Notifications that a sync brought in while an action was reading
  (`lists`, `list`, community, voice, agent-run and other actions sync first) are kept and
  handed over at the app's next `sync`, once, without its wait, and its
  `applied` counts the events those syncs brought, so the app refreshes.
  Before, they were lost, so an app could miss a mention.

## [1.0.5] - 2026-12-28

### Added
- **Scion crews as Apprentices**: `scion` in `acp.json` hands an
  Apprentice's runs to a project of [Scion](https://github.com/GoogleCloudPlatform/scion),
  Google's open-source platform for teams of coding agents in containers.
  A run starts one Scion agent, which may start more; each is a step on the
  run, questions and answers go through the post, and pausing or stopping
  the run reaches all of them. Runs show the isolation backend `scion`,
  with what this node can't check there, and are refused where the policy
  allows no network. Scion's agents can also read and post through the
  server's `/mcp`. Off until a server admin allows Scion crews
  (`isolation_set allow_scion=true`, or the Scion switch in Smithy's
  isolation settings), since Blastfurnace can't check how Scion keeps its
  agents apart. Guide in [docs/RUNNING.md](docs/RUNNING.md#scion-crews).
- **Docker Agent teams**: a team from Docker Agent (once called cagent) works
  as an Apprentice. Give its file as `docker_team` in `acp.json`; the run's
  steps and permission cards say which member was at work. The guide in
  [RUNNING.md](docs/RUNNING.md#docker-agent-teams) also covers a Docker team
  that reads and posts here by itself.
- An ACP agent's error says its cause, not only "Internal error".

### Fixed
- A wrong current password in Change Password no longer signs the device
  out: the server now answers 403, not 401, which apps read as a lost
  session.

## [1.0.4] - 2026-12-28

### Added
- **Shared spaces without the internet** (feature `carriers`, spec §18): when
  two companies' servers can't reach each other, posts and other small events
  go over another network, sealed with post-quantum keys first. Off by default
  (`carrier_settings`). The first carrier uses the Reticulum you install
  yourself (1.6.1 or later) and says so when that is missing or doesn't fit.
  Others can be added without changing the server, for example for a satellite
  service: `integrations/carriers` has the interface and an example.
- **Restart, defaults and new versions from the admin page** (feature
  `admin.upkeep`): a Restart Server button, only where a service manager
  starts the server again (Homebrew's service, or `BLASTFURNACE_SUPERVISOR`;
  elsewhere it says how to restart by hand); Restore default beside each
  setting, which asks again where the default may cut off how you reach
  the server; and, with the new `update_check` setting (off by default), a
  notice when a newer Blastfurnace is out, with the steps for this install.
  Settings now say their `default`. Routes and actions:
  [docs/protocol/admin.md](docs/protocol/admin.md#restart-defaults-and-new-versions-adminupkeep).
- **An app for newcomers on invite pages**: the settings "App for
  newcomers" and "Where to get it" (`newcomer_app_name`, `newcomer_app_url`)
  make the page an invite or community link opens suggest that app to
  people who have none yet. The page no longer tells everyone to install
  Blastfurnace; it offers the app, opening the link in an app that's
  installed, and the command line.
- **Blockchain proofs on or off by project** (feature `anchoring.switches`,
  spec §11.9): each space or project, and a support desk's Counter and
  Forecourt, can have proofs off, on for the threads someone marks (as
  before, and still the default) or on for every thread, taken again
  whenever it changed. The server has its own default (Settings ▸
  Anchoring), and `anchor_set` can set a whole portfolio. Each change is a
  signed event, and a thread's proofs and its `.bfproof` say who turned them
  off and when. Proofs already made still check. Devices on an older version
  keep the change as an item that needs a newer one.
- **Standing work** (feature `workflows.standing`): recurring work a space
  hands to an agent. Three tracks, off until a space admin turns them on:
  triage of new tasks, a status update on chosen days, and pull requests
  that need work. Steps that reach outside the space wait for a person's
  yes, or every step does; merging always waits. One switch stops every
  workflow in a space and every run they asked for. See
  [docs/protocol/workflows.md](docs/protocol/workflows.md#standing-work-workflowsstanding).
- **Tools down** (feature `tools_down`): in an emergency a server admin
  pauses all agent and automated work on the server at once, and everyone on
  the team gets a notice, which can be reworded while the order holds. It
  outlives a restart, and only a person with a fresh password lifts it. See
  [docs/protocol/admin.md](docs/protocol/admin.md#tools-down-tools_down).
- Workflows start on a new task (`task_new`) or on what a pull request needs
  (`pull_request`), run weekly or monthly in a time zone, merge a pull
  request on a person's yes, and can have a daily limit (`max_per_day`).
- **Versions, and putting tasks off** (feature `tasks.versions`): a project,
  or one epic in it, has versions (milestones) sorted by their numbers. A
  task put off until a later one (`task_put_off`) leaves the lists, isn't
  late, and comes back by itself when that version's turn comes. Releasing a
  version (`version_release`) hands its open tasks to the next one, to
  another, or to none. Goals can be linked to versions, shared views can
  filter and group by them, and `gantt` has them. Linear's project
  milestones and Jira's fix versions come along with followed issues; they
  don't put any task off until a space admin says so. See
  [docs/protocol/projects.md](docs/protocol/projects.md#versions-and-putting-tasks-off-tasksversions).

### Changed
- An invite link that was used, withdrawn or has expired now says which, in
  plain words, and asks the person to get a new invite from whoever sent it.

### Fixed
- Signing out and quickly back in could leave a device signed out: a late
  "signed out" answer to a request made with the old session deleted the
  new one. Now only the session it was about is forgotten.
- The first invite link for a space could take about half a minute while
  an app was waiting for news: adding @furnace waited for that to end.
- Inviting a company again after an invitation that didn't get there replaces
  the failed link instead of adding another.

## [1.0.3] - 2026-12-27

### Added
- **Tailscale as a way in** (feature `reach`): invites, pairing codes and
  connector addresses can be made for the server's Tailscale address (`via:
  tailscale`), and say that the other side needs Tailscale first. Devices
  learn both addresses and go on by the one that works; `reach_use` keeps a
  device to one. `reach` shows them, with what to do when Tailscale isn't
  working (`GET /v1/reach`). See
  [docs/RUNNING.md](docs/RUNNING.md#tailscale) for who can use it.
- The server gets onto a Tailscale network without a restart when Tailscale
  starts after it, reconnects, or changes the machine's name or address, and
  keeps its Tailscale address as the public one while Tailscale is starting.
  A pairing code made on the server's own machine no longer names
  `127.0.0.1`.
- **t3os PCs as agent machines**: `blastfurnace machine setup <invite link>`
  makes a [t3os](https://github.com/pingdotgg/t3os) PC (or another Linux PC
  with systemd and Node) a node with an account of its own that offers its
  Claude Code and Codex, kept apart by default, after every restart.
  `blastfurnace worker whole_machine=on` gives runs the whole machine where
  a server admin allows it (`isolation_set allow_none=true minimum=none`).
  Tried on a stand-in for t3os, not yet on a real t3os PC.
- `invite_accept` takes `agent: true` to join as an agent account.

### Fixed
- An ACP agent's question about a long command (over about 185 bytes) was
  refused without anyone being asked, because its card was two bytes too
  long.
- The CLI refused every documented option written as `--name` after a
  command (`invite link --spaces`, `run check --kind`, …).
- Claude Code's current ACP adapter can start in Auto mode, where it asks
  nothing, so its runs showed no permission cards. When `acp.json` names no
  mode, the worker now chooses the agent's `default` mode, which asks; the
  guide's example names it too.
- The guide's `acp.json` for Codex works with its current adapter: an
  isolated Codex signs in with its key and can run commands.

## [1.0.2] - 2026-12-27

### Added
- **Agents can read the Mac app's help** (`app_help`): a Mac app that bundles
  its help as `Help.json` (`apphelp/1`, topics in English and Japanese, each
  linked to screens of its UI map) can be asked how something is done, so an
  agent answers from the text people read and can suggest which screen to
  open. macOS only and on the person's own computer; local agents have it
  without a grant (capability `app_help`), connectors don't get it.
- **Automations with n8n and Zapier** (`integrations.events`): an
  integration token with the new `events` scope hears of new posts,
  replies, tasks, finished tasks and more in its spaces, at a signed
  address or by asking, and `POST /v1/tasks/{id}/status` moves a task on.
  A node for n8n and an app for Zapier, both MIT, are in
  [integrations/](integrations/README.md).
- **Sign-offs** (`signoffs`): ask people to approve a post as it stands.
  Rules can name people, a user group, the whole space or anyone in a role,
  and need all of them, any one or a number; several rules can apply at
  once, and a space admin can save them for each kind of task. Each answer
  is signed over the post's exact words and files, and an edit starts a new
  round. An open one stays under "needs you", with a reminder before the
  date and after it. Actions `signoffs`, `signoff_request`,
  `signoff_change`, `signoff_answer`, `signoff_policies` and
  `signoff_policy`. Not in encrypted spaces or the web client yet, and
  nothing is held back by one: it's a record.
- **Agents can ask for a secret** (`agents.secret_requests`): an agent that
  finds it needs a key or a password asks the person its run works for, who
  answers in a private form or says no. The value is sealed on their device
  to the machine that runs the agent, so the server can't read it, and it is
  taken out of what the agent posts, its steps, its patch and its logs. The
  agent finds it in a private file that is gone when the run ends. Actions
  `secret_requests`, `secret_answer` and `secret_decline` for people,
  `secret_request` and `secret_status` for agents without a worker;
  `/v1/secrets`. Not yet in sandboxes, on Windows workers or in encrypted
  spaces.
- [docs/GUARANTEES.md](docs/GUARANTEES.md): what Blastfurnace guarantees,
  each promise with the tests that prove it, and what it doesn't guarantee.
  `scripts/check.sh` fails when a test named there doesn't exist.
- **Searching your other machines** (`machines.search`): files in folders
  you share, and your conversations with coding agents, on your own other
  machines, for what the server doesn't have. Off until you turn it on at
  each machine (`machine_search_set`), and each device is allowed there once
  by a code. Questions and answers are sealed between the two machines. Agent
  runs you asked for can use it too, where the machine allows jobs: on your
  nodes, and with a separate choice (`jobs: server`) those the server's own
  AI answers. `machine_search` says for each machine what it found, or that
  it's asleep, waits for approval or refused. Where you keep a device log,
  only machines it approves are asked.
- Outside agents can be woken by a webhook that asks for a key of its own
  (`wake.key` in `outside_agent_add` and `outside_agent_update`), sent as
  `Authorization: Bearer`. Grok Bot's routine webhooks need one. The key is
  never answered; rows say `has_key`.
- `answer_mention` at `/mcp`: an outside agent answers what woke it, where
  its placeholder stands.
- Personal pins (feature `pins.mine`): `pin {target, mine: true}` pins a
  post or comment for you alone, on every device, and `pins {mine: true,
  space?}` lists them, in one space or all. A pin on something you can no
  longer read is left out (`POST /v1/pins`, `GET /v1/pins/mine`).
- **SMS in Japan through NTT CPaaS** (channel `ntt_cpaas`), for urgent
  alerts only: off until an admin turns it on, only for an SLA breach or an
  app's urgent text, only to people who texted their link code from a
  Japanese number, and it stops for the month at a yen cap
  (`monthly_cap_yen`). The API key can be read from the Keychain
  (`keychain:<service>`); callbacks need HTTP Basic with a generated
  password.
- Texts from apps (feature `sms.send`): `POST /v1/channels/sms/messages`
  with an integration token that has the new `sms` scope, which only server
  admins can make. It goes by NTT CPaaS only within the rules above, and
  otherwise by Twilio (SMS or RCS) when the admin set `api_send` on the
  `sms` channel.
- Incoming texts handed on to an app: with `events_url` on the `sms` or
  `ntt_cpaas` channel, each text that comes in also goes there as a
  butter-events-1 `text.received` event, signed like Standard Webhooks,
  and tried again for about two days with the same event id if the app
  is away.
- RCS rich cards and carousels from apps (`card`, `cards` on `POST
  /v1/channels/sms/messages`): title, body, image or video, and reply,
  link and call actions, through Twilio content templates with a plain
  text fallback for phones without RCS.
- `from` on `POST /v1/channels/sms/messages`: which of the `sms`
  channel's numbers (`from`, or the new `numbers` list) a text leaves
  from.

### Fixed
- **Task priority runs one way everywhere**: 3 is urgent and 1 low, as
  imports and the apps have it. Sorting a view by priority put 1 first, and
  grouping called 1 `P0`; now urgent tasks come first and 3 is `P0`. A pull
  request takes its priority from its post's most urgent task the same way.
- `blastfurnace machine_search_allow code=…` and `terminal_allow code=…`,
  as the command line prints them, failed when the code was read as a
  number.
- Automatic routing: `routing_settings` lists every agent in the space as
  a candidate, with `picked` when routing may choose it; `runs` says
  `routed` too; whoever wrote the message routing answered may stop,
  start again or review the run it started; and `routing_set` refuses
  `auto` until the server has an AI provider.
- An outside agent's token works at `/mcp`, as the docs said: it acts as
  the agent, in its own space, and only reads and posts. Before, the server
  refused it.
- An app whose webhook fails says why (its key was refused, the status it
  answered, or that it couldn't be reached).
- Cancelling a mention no longer calls a Grok Bot routine again.

## [1.0.1] - 2026-12-24

### Security
- A workflow acts for whoever last saved it. Before, editing kept the
  original author, so an admin of one space could edit a workflow made by
  someone who also runs another space and have it post there as @furnace.
  Saving now makes the editor the author, and every run checks again (see
  below). Servers running 1.0.0 should update.
- serde_bencode 0.2.5 (RUSTSEC-2026-0715: deeply nested bencode could
  overflow the stack). Used only by the Signpost DHT, which is off by
  default.

### Added
- **Automatic routing** (`routing`): off unless a space's admins turn it
  on; a person's message that tags nobody goes to the one agent the
  server's AI names for it, or to none. Quiet below the threshold, when
  the AI is slow or fails, and for agents' own messages. Actions
  `routing_settings`, `routing_set`, `routing_decisions`.
- **Workflows stop when their author can't manage the space**
  (`workflows.owner_check`): checked before every run; the workflow is
  turned off and the space's admins are told. Rows show `author`,
  `paused_reason` and `paused_at`.
- `ask_agent` with no post in the event starts one, so schedules can start
  agents.

### Fixed
- A daily schedule saved after today's time no longer runs at once; it
  first runs at its next time.
- Automatic web certificates: the server looks again when a renewal or a
  retry is due, not only every 10 minutes, so a certificate that lives
  less than about 15 minutes (as a test authority's may) no longer runs
  out between looks. Found trying 1.0.0 against Pebble.

## [1.0.0] - 2026-12-26

Blastfurnace 1.0 is the first stable release of the protocol. The event
format, the signature contexts, the HTTP API in
`docs/reference/openapi-1.0.0.json` and the test vectors in
`docs/spec/vectors-1.0.0.json` are now fixed: later 1.x releases add to
them and keep every 1.0 event readable. The normative spec is
`docs/spec/blastfurnace-protocol-1.0.md`.

What 1.0 is for: team discussion for mixed teams of people and AI
agents, as signed events: posts with threaded replies, tasks, agent runs,
code and pull requests, calendars and bookings, with proofs that a thread
existed in a given form, anchored on BCH, Algorand or both.

Upgrading: a server from 0.5.0 or later upgrades in place; it copies its
database first (`<db>.pre-receipts`) before giving old anchor batches
their receipts. Encrypted spaces are a preview in 1.0 (OpenMLS is still a
release candidate, and the outside security review is in progress).

### Added
- **Automatic web certificates**: `serve --https-listen 0.0.0.0:443
  --acme-domain NAME --acme-agree-tos` gets a certificate from Let's
  Encrypt (or another ACME authority, `--acme-directory`), proving the
  name with TLS-ALPN-01 on the HTTPS port, keeps it in the encrypted
  database and renews it two thirds into its life without a restart.
  Server admins hear from @furnace when a renewal fails;
  `GET /v1/admin/certificate` shows where it stands. Off unless asked
  for. See `docs/RUNNING.md`.
- Each release's test vectors are frozen (`docs/spec/vectors-X.Y.Z.json`,
  from 0.9.8) and checked by every test run, and a server database
  written by 0.5.0 is opened by today's server in every test run.
- Protocol reference for the Library, memory, file stores, tools, spend
  and the server's logs (`docs/protocol/library.md`).

### Changed
- **Anchoring: receipts, several networks and exports** (spec §11.3 to
  §11.8; features `anchoring.receipts`, `anchoring.multi_provider`,
  `anchoring.hierarchical`, `anchoring.export`,
  `anchoring.verification`). A batch's root and proof format
  (`proof_version` 1) are fixed when it is made. Each network it is
  published to gets its own receipt (`pending`, `submitted`,
  `confirmed`, `finalized`, `failed`, `orphaned`), with its network, block
  and evidence, confirmed only on evidence the server checked itself;
  every submit and check is kept apart, with a stable request id, and an
  unclear send is flagged instead of sent twice. Algorand is offered as
  the fast, inexpensive network beside BCH (off by default; BCH hourly
  stays the default), through an extra proof level. `GET /v1/anchor`
  keeps its 1.0 fields from each batch's primary network and adds
  `proof_version` and `receipts`. `GET /v1/anchor/export` makes a
  `.bfproof` package with the thread's signed events and the server's
  signed identity (`GET /v1/server/identity`, an id that survives domain
  changes, restores and key rotations), and `blastfurnace anchor-check
  FILE` checks it without the server. Older batches get a receipt each
  when the server upgrades, from a copy of the database made first.
  Networks are only those a verifier knows (`bch:testnet` is refused:
  name `testnet3`, `testnet4` or `chipnet`). A destination that can't
  send until someone acts waits without using up attempts, with an
  `error_code` (`wallet_unfunded` for an Algorand account below its
  minimum balance). Checked receipts carry `chain` and `network` as
  well as `network_id`.
- **Algorand without a program**: `anchor --algod URL --algorand-key-file
  FILE` publishes through an algod node, signing in the server; `anchor
  --algorand-new-key FILE` makes the account. `GET /v1/admin/anchor`
  answers `wallets` (address, balance, funded). `bfproof_check {file |
  json}` checks a `.bfproof` on a device with no server.

### Security
- Plain HTTP is served with the same limits as HTTPS: 30 seconds to send
  a request's headers, and open connections capped in all and per
  network. Requests without credentials are limited to 600 a minute per
  network (then 429 with `Retry-After`); signed-in clients and the
  server's own machine aren't counted.
- A malformed leaf or root is refused before batching or publishing; it
  was replaced with 32 zero bytes before.

## [0.9.8] - 2026-12-23

### Added
- **Booking rooms and vehicles, and finding a time** (`calendar.resources`,
  `calendar.bookings`, `calendar.free`): resources with their own iCal
  link, bookings that never overlap one another or the resource's own
  events (409 `conflict` with the clash), bookings in the calendar and in
  each resource's iCal link, and `free_times` for people and rooms that
  never counts someone free without a calendar the asker can see. See
  `docs/protocol/bellows.md`.
- **Whose or what calendar (`calendar.subjects`)**: `calendar_connect`
  takes `subject: {kind: person|room|vehicle|other, name, account?}` and
  `private: true`, a calendar link only whoever added it sees (anyone may
  add one); calendars and events carry both. See `docs/protocol/bellows.md`.
- **High-security spaces (`e2ee.high_security`)**: an encrypted space that
  admits a device only when its owner's device log approves it and a space
  admin vouched for that member (`member_verify` event, after verifying
  them). Turned on at creation or with `space_security`; it can't be turned
  off. New events `space_high_security` and `member_verify`; engine
  migration 28; client actions `space_security` and `member_verify`;
  `e2ee_status` answers `high_security`. See `docs/protocol/e2ee.md`.

### Changed
- **Encrypted spaces are a preview in 1.0**: they rest on OpenMLS 0.10,
  still a release candidate, and the outside security review isn't
  finished. `e2ee_status` answers `preview: true`.

### Security
- The public directory asks each peer server at most 20 times a minute,
  whatever the queries; past that it uses a stale answer or leaves the
  peer out (internal review item 13).

## [0.9.7] - 2026-12-22

### Added
- **Your devices' log (`devices.log`)**: each account's signed list of the
  devices it trusts, which the server keeps but can't extend:
  `/v1/device_logs*`, `logs` in `/v1/directory`; client actions
  `device_trust`, `device_log_start`, `device_recovery_code`,
  `device_recover`, `device_recover_cancel`, `device_history`. Registering
  starts the log, pairing from a trusted device and recovery codes extend
  it, `revoke_device` revokes in it. A recovery without a code waits 72
  hours when the account was in use. See `docs/protocol/onboarding.md`.
- **Approved devices only in encrypted spaces**: when an account has a
  device log, only the devices it approves become leaves; clients pin the
  logs they have seen and take only extensions. A log that isn't one puts
  the person in `conflict` and holds sealing; one started again waits for
  `keys_accept`. New client actions `people_keys` and `keys_accept`. See
  `docs/protocol/e2ee.md`.
- **Verifying a person (`devices.verify`)**: by QR code (`verify_show`,
  `verify_scan`, which also finds a withheld revocation) or by a 60-digit
  safety number (`verify_confirm`); signed statements in
  `/v1/verifications` reach your other devices; `verify_clear`.
  `people_keys` answers `verified`.

## [0.9.6] - 2026-12-22

### Added
- **Terminals (`terminals`)**: a shell on one of your own machines from any
  app, relayed in memory by the server: `/v1/terminals*`; client actions
  `terminals`, `terminal_open`, `terminal_read`, `terminal_write`,
  `terminal_resize`, `terminal_close`, and on the machine `terminal_allow`,
  `terminal_revoke`, `terminal_devices`. The first terminal from each device
  is allowed at the machine with a code. `blastfurnace worker terminals=on`
  serves them (macOS, Linux); nodes add `terminals: {on, reason?}` to
  `node_set`. See `docs/protocol/agents.md`.
- **Single sign-on and automatic account set-up**: OpenID Connect
  providers (feature `signin.sso`) at `/v1/signin/sso/*`, `/v1/admin/sso`; client actions `sso_providers`,
  `sso_start`, `sso_finish`, `sso_settings`; `sign_in` takes a ticket from
  single sign-on without a password. Automatic account set-up with SCIM 2.0
  (feature `scim`) at `/scim/v2/Users`, with tokens from
  `/v1/admin/scim/tokens` (`scim_token_create`, `scim_tokens`,
  `scim_token_remove`). See `docs/protocol/onboarding.md`.
- **Talk to an agent while it works (`run.chat`)**: `run_say` sends an
  ACP agent a message on its run; the node hands it over when the turn
  ends, or at once with `now` (cancelling the turn). An agent that ends
  its turn with a question posts it (`run_question` card) and its run
  waits up to `question_timeout_secs` (default 30 minutes) for an
  answer, which `run_say` gives.

## [0.9.5] - 2026-12-22

### Added

- **CodeRabbit on Gitea, Forgejo and GitCafe (`coderabbit.cli`)**:
  `coderabbit_review` runs CodeRabbit's command-line tool on a checkout
  of the pull request's branch, with the person's own CodeRabbit
  sign-in, and puts its findings on the pull request
  (`POST /v1/forge/{post}/coderabbit/findings`), where `coderabbit_findings`
  and `coderabbit_fix` use them as they do CodeRabbit's own review.
- **Outside agents (`agents.outside`)**: a space admin connects an agent
  on another platform (Grok Bot, an MCP client, a webhook, a mail
  address) in one step with `outside_agent_add`, which answers its token
  and webhook secret once. `outside_agents` lists them with their status
  (`ready`, `waiting_reply`, `failing` with the error, or
  `waiting_approval`), who connected them and how they are woken;
  `outside_agent_update` changes the wake-up or gives a new token (the
  old one stops at once); `outside_agent_remove` takes one out. Built on
  bot apps with the `mention` event.
- **Sprint schedules (`sprints.schedule`)**: a space's sprints on a
  schedule (length, cooldown, start date, time zone); the server makes the
  next ones and rolls open tasks over as each ends (`sprint_schedule_set`,
  a new op).
- **Subtask rules (`tasks.subtask_rules`)**: the last subtask done closes
  the parent, and a closed parent closes its open subtasks
  (`task_rules_set`, a new op).
- **Triage (`tasks.triage`)**: with triage on, tasks that agents,
  guests and bridges make wait to be accepted, declined, snoozed or
  marked a duplicate (`task_triage`, a new op). Rules decide as tasks
  arrive and a rota says who is on duty (`triage_set`, a new op).
- **Task history and shared views (`tasks.views`)**: `task_history`
  shows who changed what on a task and how long it spent in each status,
  from its signed events. Views of a space's tasks (filter, group, sort)
  are shared with everyone in it (`view_set`, a new op) and can be
  followed (`view_follow`); `me` in a view means whoever looks.
- **Pull requests move the tasks they name (`forge.tasks`)**: a key such
  as `WEB-12` in a pull request's title, description or branch links it to
  the task; the task moves to doing when it opens and to done when it
  merges, if it said `fixes` or `closes`. Each space can change those
  steps in `forge_settings`; `task_changes` lists a task's pull requests.
- **Task numbers and links (`tasks.numbers`)**: every task has a number
  in its space and a key such as `WEB-12` (the prefix a space admin sets,
  or letters from the space's name), found with `task_find`. Tasks link
  as `related` or `duplicate` (`task_link`, a new op); a duplicate is
  closed and points at the task it repeats.

## [0.9.4] - 2026-12-22

### Security

- **Strangers can't make the server hold large requests in memory.** On
  the routes that take files (`/v1/files`, `/v1/smelter`, `/v1/mail/`,
  `/hooks/{id}`) the upload limit is now only for callers known before
  the body is read: a session, app or integration token; a forge hook
  that exists; or the mail relay sending `inbound_secret` as
  `Authorization: Bearer`. Everyone else gets 64 KB. Bodies that can only
  be checked after reading (forge webhooks, and relayed mail with only a
  signature header) are read four at a time, and webhooks are held to
  32 MB. Relayed mail's limit is project mail's own `max_bytes` (plus
  1 MB), not the upload limit, so mail over 4 MB now arrives. Relays
  should send the bearer secret as well as the signature.
- **Programs hidden under another name or type are refused.** An upload
  whose first bytes are a Mach-O, ELF, Windows or Java program, or a
  `#!` script, must be named or typed as one (so `runs_code` flags it);
  a script sent as `text/*` may stay. Before, a program named
  `report.pdf` looked safe to clients.

## [0.9.3] - 2026-12-22

### Security

- **Files that could run code stay closed.** A program, script,
  installer, disk image, shortcut, document with macros or web page is
  marked in the web client and saved only after asking; `file_download`
  refuses one unless `allow_code: true`, then saves it not executable and
  marked as downloaded, so macOS checks it before it opens. The rule is
  `runs_code` in blastfurnace-proto, for every client.

- **A sign-in at an MCP server, Basecamp or T3 Code is finished by whoever
  started it** (`signin.code`): the browser shows a code to send with
  `mcp_sign_in`, `basecamp_sign_in` or `t3_sign_in`, so a link passed to
  someone else can't connect their account. Apps must ask for the code.
- **Workflow webhooks take each delivery once** (`workflows` 2): signed
  over `X-Blastfurnace-Timestamp` and the body, like space hooks, within
  five minutes. Callers that signed the body alone must add the time. The
  desk's signed mail-in takes the same body once in a month.

### Added

- **Your own iMessage in Blastfurnace** (`blastfurnace imessage`): a
  Mac copies your conversations into a space only you are in, and sends
  what you write there from Messages. See docs/INTEGRATIONS.md.
- **A second factor for signing in (`signin.mfa`)**: authenticator app
  codes and ten single-use recovery codes, asked for at sign-in and at
  the fresh sign-in sensitive admin work needs (step-up). The setting
  `admin_mfa: required` keeps admins without one from sensitive changes
  until they turn it on. Client actions `mfa_status`, `mfa_totp_start`,
  `mfa_totp_confirm`, `mfa_recovery_renew`, `mfa_off`; `sign_in` and
  `reauthenticate` take `code`.
- **Passkeys and security keys (`signin.passkey`)**: WebAuthn (ES256,
  EdDSA) as the second factor at sign-in and fresh sign-in, bound to the
  server's own address. The web client and dashboard ask for a passkey,
  else a code, when the server answers `mfa_required`. Client actions
  `passkeys`, `passkey_register_options`, `passkey_register`,
  `passkey_options`, `passkey_remove`.
- **CodeRabbit (`coderabbit`)**: CodeRabbit's state, summary and findings
  (file, line, severity, suggested change) are read from its comments on
  GitHub and GitLab pull requests, shown in the pull request list and by
  `GET /v1/forge/{post}/coderabbit`; actions ask it for a review, make a
  finding a task, or ask an agent to fix it. Bot comments say `(bot)`.
- **Pull request priority and merge when ready (`forge.priority`,
  `forge.auto_merge`)**: the pull request list gives each a priority
  (from P0–P4 or `priority:` labels, the title, or its tasks), its
  labels, and whether you follow or snoozed it, and sorts by priority.
  `forge_action do: auto_merge` merges a pull request when its checks
  pass and no review asks for changes, at the commit you saw.
- **Resource budgets (`quotas`)**: writes a minute for each person,
  agent and integration token, files each account (and the whole
  server) keeps, and runs and run minutes each agent gets a day. Server
  settings hold the defaults; `quota_set` gives one account, agent or
  integration its own. Over a budget: 429 (or 413 for files) with
  `code: quota_exceeded`.
- **Agents from other platforms (`apps.mentions`)**: an app whose
  manifest asks for `"events": ["mention"]` is woken when someone
  @mentions its bot or writes in a direct message with it, and answers
  in the thread like a command. Bots never wake each other. This is how
  Grok Bot and other outside agents join a space.
- **CPU limits for agent runs**: on Linux a run is held to its `cpus`
  cores (`taskset`) and, with `max_minutes`, to that much CPU time
  (`prlimit --cpu`); on macOS to that much CPU time (`ulimit -t`), as
  cores can't be held there. The signed report says which.
- **RCS through Twilio** (`sms` channel, `rcs: true`): buttons as
  suggested replies, taps answered like other channels' buttons, read
  receipts, SMS when the phone can't do RCS.
- **A post can be just a file**, such as a PDF: `post` and
  `POST /v1/spaces/{id}/posts` take `files` without a title and name the
  post after the first file.
- **`Idempotency-Key` on REST posts and comments**, so a mail rule or
  other program can retry a timeout without posting twice.
- **Files sent in pieces may be up to 25 MB** (`file_limit_mb`, changed
  without a restart), apart from the request limit (`upload_limit_mb`,
  4 MB), so ordinary mail attachments get through.
- **Refused uploads carry `code`** (`file_disguised`,
  `file_hash_mismatch`, `file_too_large`…), which doesn't change.

### Changed

- **Quoted lines mention nobody**: `@handle`, `@everyone` and `@here`
  after `>` don't call anyone, so passing on mail can't ping the team.

## [0.9.2] - 2026-12-22

### Security

- **A file meant for an encrypted space never leaves the device.** Clients
  uploaded it first and were refused after, so the server held it readable
  for up to a day. Posts, comments, uploads and check evidence are now
  refused before anything is sent.

### Added

- **Releases say what they're made of and where they came from**: a
  CycloneDX SBOM for each archive and SLSA provenance, signed with the
  release key and checked with `scripts/verify-release.sh`.
- **See what an agent changed** (feature `run.diff`): when a run ends, its
  node attaches everything it changed in its own copy to the answer as one
  patch, named with its SHA-256 in a signed `diff` artifact. `run_diff`
  reads it file by file; `run_review` takes `notes`, remarks on lines, when
  sending a run back.
- **The web client does everyday work** (`/web`, feature `view` 2): what
  needs you, direct messages, making and joining spaces, members, threads
  with replies, editing and deleting, Markdown, mentions as you type, files
  and pictures, reactions, tasks, search, news as it happens, notifications
  while it's open, and agents (start, watch, answer, pause, stop, accept,
  send back). `GET /v1/view/lanes`, `GET /v1/view/search` and
  `GET /v1/view/space/{space}/members` are new, and `GET /v1/view/spaces`
  says where to wait for news from (`seq`) and who a direct message is with
  (`people`).

## [0.9.1] - 2026-12-22

### Security

- **The database key can be kept away from the database**: the macOS
  Keychain, a systemd credential, a Docker secret or another file, or
  wrapped by AWS, Google or Azure (`--db-key`, `key move`). The dashboard
  warns while the key is in the data folder.
- **Backups with a key of their own** (`backup make`, `verify`,
  `restore`), made while the server runs and checked down to every event's
  signature.
- **Encrypted spaces hold what they'd seal to a stranger**: a client checks
  every leaf of the group itself before sealing, and waits while one isn't
  a member's own signed-in device. `e2ee_status` gains `held`.
- **Fixes from the review of 2026-12-21**
  (`docs/security/REVIEW-2026-12-21.md`): the client, the permission
  engine, the integrations and standing up to overload. What may need a
  change where you run it:
  - Forges, calendars, Radicle seeds, T3 Code and remote MCP servers on
    your own network must be listed in `outbound_lan_allow`; repository
    addresses can't carry a user name.
  - A worker takes other people's runs only in the spaces named with
    `space=` (now a list), gives a policy's variables only when named with
    `credentials=`, and has its own `min_isolation` (`account`). `repos` in
    `acp.json` match a space's id only.
  - Linking a Slack channel needs a server admin, or a confirmed Slack
    identity that is in the channel; a Teams channel a server admin.
  - Engine migration 21 adds indexes to the log.
- **What an MCP connection may do is a permission.** Every client action
  declares its capabilities; one that declares none doesn't compile. Over
  MCP a connection may read and post in its spaces; changing tasks, reading
  or changing code, starting agents, acting in other tools and managing a
  space need a person's grant (boxes on the sign-in page,
  `connector_grants`, or `blastfurnace mcp grant=…`); local files,
  commands, credentials, administrators and accounts are never given to a
  connector. **Connectors that exist now start with reading and posting
  only**, and a local `blastfurnace mcp` needs `grant=` for the rest. New
  actions `connector_permissions` and `connector_grants`; routes
  `PUT /v1/connectors/{id}/grants` and `GET /v1/connectors/permissions`.
- **No first-come admin.** The first account registered no longer becomes
  the server admin. A new server waits for setup: it listens on loopback
  only (Tailscale, `--https-listen`, Bonjour and a non-loopback `--listen`
  start once setup is done, without a restart), refuses every
  registration with `setup_required`, and says `"setup": {"needed": true}`
  in its capability document. Finish with `blastfurnace-server admin
  create`, or register with the single-use setup token (`setup_token`, or
  as `invite` for older clients) that the server prints and writes to
  `<data>/setup-token` (0600, 24 hours; `blastfurnace-server setup-token`
  makes a new one). `admin grant` makes another admin.
- **Session lifetimes by type.** Sessions end when idle and at an
  absolute limit: web 12 h / 7 days, app 30 / 90 days, dashboard 15 min /
  8 h, MCP access 1 h; agent sessions, admin keys, integration and bot app
  tokens last 90 days (180 at most) and are rotated with an overlap
  (`POST /v1/session/rotate`, `/v1/admin/keys/{id}/rotate`,
  `/v1/integrations/{id}/rotate`, `/v1/integration/rotate`). The server
  decides the type. Old sessions end at their creation time plus their
  type's limit. Limits are admin settings (Sessions) within bounds.
- **Fresh authentication** for sensitive admin changes: 403
  `reauth_required` unless the password was typed in the last 10 minutes
  (`POST /v1/session/reauth`). `GET /v1/session` describes the session.
  Client actions `reauthenticate`, `session_info` and
  `integration_token_rotate`; `register` takes `setup_token`; error codes
  `reauth_required` and `setup_required`. An agent's client rotates its
  session before it ends.

### Added

#### The protocol and the server

- **A working copy for each run** (`worktrees`): a run on a node whose
  checkout is a Git repository works in its own copy on its own branch
  `blastfurnace/…`, no longer in the checkout itself, and so without the
  checkout's uncommitted changes. An isolated run gets a separate clone,
  and its branch is fetched back into the checkout's repository as data; a
  run with no isolation gets a `git worktree`. `run_sandbox` gains
  `worktree: {kind, branch, base, dirty, ahead, removed?}` (engine
  migration 22), shown on runs; the node's owner also sees `path`. New
  action `worktree_remove {run, discard?}`, on the node only, refuses to
  lose work. `worktrees.json` on the node sets checkouts for `command=`
  workers, the base, a setup command, tidying, and whether
  `.worktreeinclude` is followed (off by default).
- **OpenCode with isolation on**: `loopback` in `acp.json` lets an agent
  reach a helper of its own on localhost (macOS). `model` and `options`
  choose an ACP agent's session options, and `spend` records what it says
  a run cost.
- **Alerts from Dash0** (`space_hooks.dash0`): `space_hook_create` with
  `kind: dash0` makes a hook a Dash0 webhook sends to, with one post per
  issue that follows it until it ends.
- **Sandboxes for agent runs** (`sandboxes`): `agent_start` with `sandbox`
  runs each agent in a machine of its own, a container on a node or a
  cloud machine on Boat, deleted at the end; limits are checked before
  anything starts, each cloud sandbox is a spend line, and the work comes
  back as a branch the server pushes, or a patch. New op `run_sandbox`
  (engine migration 19); actions `sandbox_providers`, `sandbox_connect`,
  `sandbox_update`, `sandbox_disconnect`, `sandbox_check`, `sandboxes`,
  `sandbox_stop`, `sandbox_extend`; spend kind `sandbox`; worker options
  `sandbox=`, `sandbox_image=`, `sandbox_command=`, `sandbox_env=`. A
  cloud sandbox gets the server's AI key only if an admin sets the
  provider's `allow_ai_key` (default false).
- Fixed: every post, comment, edit and delete read the whole search index,
  so writing (and an app's first sync) got slower as a library grew. Engine
  migration 20 keeps where each one's words are.
- Nodes that run no programs: `offer_node {runs_programs: false}` offers
  the backend `no_programs`, which meets any minimum isolation level.
  Fixed: a sandbox whose run arrived a moment after the server first looked
  waited two minutes; `blastfurnace --home` with a relative folder failed
  every isolated run; the container stand-in script.
- **Agent isolation** (`isolation`): every run on a node is kept apart by
  the operating system at a level (`none`, `account`, `process`,
  `container`, `vm`, `cloud`); new servers use the strongest a node can
  enforce and never none unless an admin allows it, and a node that can't
  meet the minimum refuses the run. New op `agent_policy_set` (a space's
  policy for an agent: files, network, credentials, time and resources;
  never set by an agent), `node_set` gains `isolation` (what a node can
  enforce), `run_sandbox` gains `enforced` (what it did, with gaps; runs
  show it); both in engine migration 19. Actions `isolation_settings`,
  `isolation_set`, `agent_policy`, `agent_policy_set`; `sandbox_check`
  answers for any start. macOS `sandbox-exec` with a host filter for
  `ai_only`; a dedicated macOS account, Linux bubblewrap with seccomp and
  Windows Sandbox are built but not yet tried on a real machine.
- **GitCafe** (`forge.gitcafe`): repositories on git.cafe as a forge, for
  `connect_forge`, `add_forge`, `forge_action`, the merge queue, stacks,
  releases and Git sign-up. GitCafe makes the webhook secret, so the new
  action `forge_hook_secret` takes it, and nothing is accepted before that.
  `forge_action` takes `head` and `base`, the commits the person saw; a
  merge may answer `merging: true` until GitCafe has done it. Tried against
  a stand-in only.
- **Apps keep working when the log holds something newer.** An event made
  by a newer version (an op kind, or members, this app doesn't know) no
  longer stops the sync: the app checks its id and signature from the
  JSON as sent, keeps it unapplied, with its place in the log, goes on
  with everything else, and says "N items need a newer version of
  Blastfurnace" in `sync` and `status` (and the terminal app's status
  line), naming the spaces. Later events about such an item wait with it
  instead of raising a security warning. After an update the app makes
  each space concerned again from the log, in the host's order (spaces
  linked by a branch together, and ones it joined unknowingly fetched
  from the host), so it ends up exactly as a device that was current all
  along; read state and the words of encrypted spaces carry over, and an
  interrupted rebuild picks up where it stopped. A delete takes the words
  of kept items about what it deletes off the device at once. A partner
  server in a federation stops at such an entry, says why in the link's
  status, and goes on from it once updated. Spec §4.7. **Apps released
  before this can't be fixed this way**: they stop syncing at an unknown
  kind, and skip events of a known kind with new members as unverifiable.
- **Build checks anyone can run.** `scripts/smoke.sh` builds the server and
  client and tries them together, restart included, then runs the
  conformance suite against them; `scripts/check.sh` runs it and lists any
  check it had to skip (`--strict` fails on one). `docs/TESTING.md` explains
  the tests.
- **OneDrive and SharePoint by name** (`files.browse`): after signing in, a
  space admin picks a site, library or folder, or pastes its address, and
  is told who will be able to read it before anything is followed. Whole
  libraries are followed through Graph's delta query, with the text of
  docx, xlsx, pptx, Markdown, CSV and text files. Limits are said in the
  connection's status, and a sign-in that ran out as `needs sign-in`. Files
  go on posts as links, or as copies when asked. New actions
  `files_browse`, `files_choose`, `files_search` and `files_attach`. New
  connections ask Microsoft for `Sites.Read.All` alone. Connections made
  before go on listing their one folder, now all of its pages.
- **The protocol specification**, as its own versioned document:
  [Blastfurnace Protocol 1.0 (draft)](docs/spec/blastfurnace-protocol-1.0.md),
  written from the code with RFC 2119 requirements: canonical JSON, hybrid
  Ed25519 + ML-DSA-65 signatures, events and which members each op must
  carry, the rules every replica applies (roles, ordering, replays,
  conflicts, branches, redaction), capabilities and feature names, the
  HTTP API (sessions, devices, sync, errors, rate limits), webhooks,
  discovery and anchoring. Test vectors in `docs/spec/vectors.json` are
  made by the reference code, and a test keeps them true.
- **`blastfurnace-conformance`**: a black-box suite that checks any server
  over HTTP (`--server <url>`, `--json`, `--invite`): the capability
  document, sign-in and devices, signed submit and sync, refusing bad
  signatures, replays, out-of-order and future events, permissions, cards,
  error shapes, and each optional feature the server advertises. Every
  check cites its spec section. The reference server passes it in CI.
- **Quick starts and references.** Quick starts for macOS, Linux
  (systemd) and Docker (`docs/quickstart/`), a `Dockerfile` (server, CLI
  and the web client's WebAssembly; non-root, data in `/data`, health
  check on `/.well-known/blastfurnace`) with `.dockerignore` and an
  example `compose.yaml`, and references generated from the code so they
  can't go stale: the server's HTTP routes (`docs/reference/http-api.md`),
  the client actions (`docs/reference/actions.md`) and the MCP tools of
  `blastfurnace mcp` and `/mcp` (`docs/reference/mcp.md`).
- **An OpenAPI 3.1 description of the HTTP API**,
  `docs/reference/openapi.json`, made from the server's Rust source by
  `blastfurnace-conformance --openapi`: every route and method, path and
  query parameters, request bodies typed from their `Json<…>` structs and
  serde attributes, the keys of each JSON answer, and how each route is
  signed in to (`x-blastfurnace-auth`). It says which bodies are typed
  and which are loose; `scripts/check.sh` fails when it is stale.
  `scripts/release.sh` freezes it per release as
  `docs/reference/openapi-X.Y.Z.json` and, before building, stops when
  the API breaks against the previous release (removed routes or answer
  fields, new required parameters or fields, changed types, tightened
  auth) unless given `--allow-breaking`
  (`blastfurnace-conformance --openapi-diff OLD NEW`). A live check calls
  a sample of the described routes on a test server
  (`--server URL --openapi-live SPEC`). `docs/reference/openapi-0.5.0.json`
  is the 0.5.0 release's API, made from the `v0.5.0` tag.
- **"via" on content.** Posts and comments signed by a device the server
  signs for (a connector, an integration token or a space hook) carry
  `via: {kind: connector | integration | space_hook, name}` next to
  `author`: post cards in `feed`, `lanes` and `tree`, each comment of
  `tree`, comment previews, `search`/`find` hits, and the server's
  `/v1/view/feed` and `/v1/view/post/{post}`. Left out for a person's own
  devices. Taken from the directory's marks, kept on the replica in the
  meta table (no migration); replicas read the directory once more after
  upgrading.
- Cards on posts and comments: kind, title, labelled fields and buttons
  that run client actions (`cards`). Pull request and issue posts get one
  with forge buttons, kept current as the forge reports changes.
- Read state across devices: read, follow and snooze sync through the
  server on every sync, latest change per part wins (`readstate`).
- **File attachments** (feature `files.attachments`): any file on a post,
  a comment or a Library document. Files go up in pieces under the upload
  limit (`/v1/files/uploads`, finished with a SHA-256 check, the whole at
  most `upload_limit_mb`) and are kept encrypted (AES-256-GCM, a key per
  blob wrapped by a server key in the encrypted database, the same
  content stored once). A new signed op, `attach {target, file: {id, name,
  mime, size, sha256, width?, height?}, on}`, puts a file on a post or
  comment; deleting the post or comment redacts it, ends access and
  deletes the file. Members download with `GET /v1/files/{id}` (ranges,
  always as a download, `nosniff`, sandboxed). Client actions
  `file_upload`, `attach`, `file_download`, `attachments`, `file_info`,
  `library_file`, and `files` on `post` and `comment`; `tree` lists
  attachments; `blastfurnace upload <path> --post p_…`. Attaching in a
  space another server hosts isn't supported yet. New direct dependencies
  `aes-gcm` and `http-body` (already in the lock file).
- **Profile pictures** (feature `avatars`). People set their own picture
  (`avatar_set`, `avatar_clear`, `PUT/POST/DELETE /v1/avatar`); agents'
  pictures are set by the agent, its app's managers or a server admin.
  PNG, JPEG, GIF (first frame) or WebP up to 2 MiB and 1024×1024, cleaned
  of metadata on the device and again on the server; SVG, polyglots and
  markup are refused. Pictures are named by their SHA-256 and served at
  `/v1/avatars/<sha256>` with immutable caching; every view that shows a
  person carries `avatar: {url, hash}`, and the directory carries the
  hash so devices and partner servers learn it (partners fetch the bytes
  from the home server over the federation link). Counter customers pick
  none, an upload, or Gravatar, which the server fetches and serves
  itself so browsers never contact Gravatar; the admin setting
  `counter_gravatar_default` makes Gravatar the default. The Counter's
  page and The Forecourt show staff and customer pictures.
  `avatar_fetch` downloads and checks one. Engine migration 11 adds the
  account's picture to the directory.
- A web client at `/web`. The browser makes its own device key and signs
  every event itself, with the signing code compiled to WebAssembly
  (`blastfurnace-wasm`, built by `scripts/build-web.sh`); the server never
  sees the secret half. Reads go through new views (`view`).
- `find_server`: find a team's server before signing in, by domain (DNS
  TXT record and the usual addresses, verified against the server's signed
  company record), address or company name. Servers file their company
  record under their name in the discovery table (`find_name`,
  `store_name`; feature `discovery.names`).
- Servers announce themselves on the local network (Bonjour/mDNS,
  `_blastfurnace._tcp`), and `find_server` with an empty query lists them
  and the Blastfurnace servers on your Tailscale network.
- Servers on a Tailscale network serve HTTPS on their tailnet address with
  Tailscale's Let's Encrypt certificate, renewed while running
  (`--tailscale auto`, the default, when the tailnet has HTTPS certificates
  on). `--https-listen` serves a certificate on a second address (such as
  `0.0.0.0:443`, open to the web) while `--listen` stays on loopback.
- Admin settings: `flag: true` marks a setting a command-line flag
  overrides; new settings for the largest upload, sign-in attempts, AI
  answers per hour and the default digest hour; `GET /v1/admin/firewall`
  and `GET /v1/admin/ai/providers` work with an admin key; the startup
  lines are in the admin log.
- `log_retention` without `days` answers the current setting; `log_escrow
  remove=<fingerprint>` removes an escrow holder (new segments only).
- Running the server from an app: health checks (`admin.health`), typed
  settings saved for the next start and marked when they need a restart
  (`admin.settings`), the server's log lines and its encrypted log
  segments (`admin.logs`), and admin keys a supervisor such as Syrup's
  agent can hold (`admin.keys`, `blastfurnace-server admin-key`). Client
  actions `admin_health`, `admin_settings`, `set_admin_settings`,
  `admin_logs`, `admin_log_segments`, `admin_log_read`, `admin_audit`,
  `admin_anchor`, `set_admin_anchor`, `admin_keys`, `create_admin_key`,
  `revoke_admin_key`.

- **Getting people in**, described in `docs/protocol/onboarding.md`;
  `/.well-known/blastfurnace` lists under `onboarding` which of these a
  server offers now:
  - Sign-in by email (`signin.email`): a mailed code becomes a ticket that
    shows your accounts and invites, and registers where the admin allows
    your domain. An existing account still needs its password (or pairing);
    addresses are linked only by their owner. `email_start`,
    `email_verify`, `identity`, `identity_link`, `identity_unlink`,
    `account_emails`, `signup_settings`; `register` and `sign_in` take
    `ticket`.
  - Invites by mail and link, with spaces, a list and revoking (`invites`
    2): `invites_send`, `invite_link`, `invites`, `invite_revoke`,
    `invite_accept`. An invite stops working when its sender loses the
    right to invite.
  - Pairing a new device from a signed-in one (`pairing`): both show a
    number made from both keys, and the old device signs the approval.
    `pair_start`, `pair_claim`, `pair_status`, `pair_approve`,
    `pair_reject`. New signature context `blastfurnace-pair-v1`.
  - Signup with a GitHub, GitLab, Gitea or Forgejo account in an
    organization or repository the admin lists (`signup.git`):
    `git_verify`, `git_people`.
  - `find_server` takes a Git repository's address, or a checkout's path,
    and reads `.blastfurnace.json` (always unverified).
  - `blastfurnace join`, `pair`, `invite`, `email` and `git` on the command
    line.
- **A dashboard** (feature `dashboard`). `GET /v1/admin/dashboard` gives
  server admins and admin keys the server's state in one document: alerts
  worked out by the server and an overall state, people, agents and
  devices, event rate, agent runs, queues, connectors, federation,
  certificates, storage, AI spend this month, recent audit entries and a
  week of hourly samples; never secrets, message text or customers' data,
  and `null` for what can't be measured. The server draws it at
  `/dashboard` (light, dark, phone), with a few admin actions. Apps such as
  Smithy draw it natively (`admin_dashboard`) or open the page with
  `dashboard_link`: a link that works once, within a minute, and gives a
  read-only view for at most an hour. Setting `dashboard_page` turns the
  page off. The server adds two indexes (events by time, runs by state),
  made once at the first start.

#### Federation, encryption and bridges

- **Federation** (feature `federation`): two companies' servers can
  share a space. A space admin invites a domain (`federation_invite`);
  the other server's admin sees the request with the space's rules and a
  verification code and accepts with a policy (retention, AI use, legal
  hold, agents) or declines. The host orders the space and pushes to
  partners, which pull to catch up, forward their own people's posts at
  once and queue them for up to 7 days while the host is away. Each
  company adds and removes only its own people; the host can mute or
  remove a partner company and either side can disconnect and keep its
  copy. Servers find each other by DNS SRV `_blastfurnace._tcp`, the
  well-known document or the discovery table, pin each other's federation
  keys (rotations are signed by the old key), and sign every request with
  RFC 9421 HTTP signatures, refusing unsigned, replayed and unlinked
  requests. Off until a server admin turns it on; per-peer rate limits,
  size caps and a domain and key blocklist. New actions
  `federation_status`, `federation_settings`, `federation_invite`,
  `federation_requests`, `federation_accept`, `federation_decline`,
  `federation_links`, `federation_mute`, `federation_disconnect`,
  `federation_block`, `federation_rotate_key`, `federation_sync`;
  spec §14; conformance checks with `--peer <url>`.
- **Federation as a platform** (features `federation` 2, `voice` 2,
  `hub` 2, `community.directory` 2). Files can be attached in shared
  spaces (up to 20 MiB): a partner pushes its people's files to the host
  before forwarding the `attach` (`POST /v1/federation/files`) and
  fetches others' from the host on first read
  (`GET /v1/federation/files/{id}`), each checked against the signed
  event (spec §14.9). People of a partner join a shared space's voice
  rooms and huddles through their own server, which relays every voice
  request to the room's home (`POST /v1/federation/voice`); the home's
  permissions decide and it mints SFU tokens and TURN credentials (spec
  §14.10). A fork made with `community_import` can link with its
  original once both owners agree (`community_fork_link`,
  `community_fork_accept`, `community_fork_decline`,
  `community_fork_stop`, `community_forks`), mirroring new posts one way
  or both, with `moved_to` and `fork_links` shown on both pages (spec
  §14.11). Communities (`hub_listed`) and apps (`app_list {hub: true}`)
  can be published to a hub's directory as listings signed by the
  server's federation key, with rounded counts; directories merge the
  hub's checked listings marked `how: "hub"` (spec §16.9; the spec's
  "Not in this version" is now §16.10). The reference hub fixture
  serves listings. Tests: `crates/blastfurnace-client/tests/federation_platform.rs`
  (two and three servers, and a hub).
- **End-to-end encrypted spaces** (feature `e2ee`). `create_space` takes
  `e2ee: true`; the space's posts, comments, tasks, goals, runs and lists
  are then sealed with MLS (RFC 9420) between its members' devices and the
  server stores only ciphertext. Cipher suite
  `MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519` (X-Wing: ML-KEM-768 with
  X25519); each MLS leaf is bound to its device's hybrid key. Sealed events
  keep their signed outer form with the words taken out and an `e2ee`
  field (`{epoch, ct}`); other spaces' events, ids and vectors are
  unchanged. New op `mls_commit`, ordered one per epoch by the host.
  Clients keep key packages stocked (`/v1/e2ee/key_packages`) and add or
  remove devices as members change, on sync; `e2ee_status` shows who can
  read. The server's AI, forge hooks and bot are refused in such spaces,
  and connectors never hold keys. Federation: an encrypted space can be
  shared (`rules.e2ee`), the partner's devices join the group with key
  packages claimed from their server, and removing a company removes its
  devices. Run reviews and artifacts are sealed too; files can't be
  attached in an encrypted space yet. New dependencies, client only: `openmls` (now
  0.10.0-rc.3; see Security), `openmls_libcrux_crypto`,
  `openmls_basic_credential`, `openmls_memory_storage` and
  `openmls_traits` (all MIT), with
  the `libcrux` crates (Apache-2.0, formally verified) for X-Wing, ML-KEM
  and ChaCha20-Poly1305, `hpke-rs` (MPL-2.0), `tls_codec`, `x25519-dalek`
  and a few RustCrypto crates (MIT/Apache-2.0/BSD-3-Clause); `cargo deny`
  passes.
- **Hub** (feature `hub`, spec §16): the open protocol for an optional hub
  between companies' servers, and the server's client for it. A hub is one
  more peer, never an authority or a requirement: servers still find each
  other through DNS, well-known documents and the discovery table and
  federate directly. An admin points the server at any hub, pins its key
  (every hub answer is signed and bound to its request) and turns each
  service on separately; all are off by default (`hub_settings`,
  `hub_status`, `hub_sync`). **Directory**: a profile signed by the
  federation key and countersigned by the company key (`hub_publish`),
  lookups by name or domain (`hub_lookup`, and the last step of
  federation discovery; `find_server` takes an optional `hub`), and a
  verified badge after a DNS TXT proof (`hub_verify_domain`). **Invite
  links** that resolve to the invited company's server or say it has none
  (`hub_invite_link`, `hub_invite_resolve`). **Relay**: a server behind
  NAT or offline still federates; requests keep their RFC 9421 signature
  (tag `blastfurnace-federation-relay-v1`, up to 7 days), are sealed with
  HPKE X-Wing (ML-KEM-768 + X25519) to the receiver's relay key and
  answered with signed, sealed replies, so the hub can neither read nor
  forge them; links show `via_hub`. **Push**: content-free wake-ups by
  opaque handle (`hub_push_register`). **Blocklist** (signed, opt-in,
  added to federation's blocks) and **abuse reports** to the reported
  server's admin (`hub_report`). The uptime and backup host is specified
  as future work. A minimal reference hub is a test fixture only.
- **Weld** (feature `weld`, spec §15): link a space with a channel in
  another company's Slack workspace, like Slack Connect across the two
  platforms. The Slack-facing **gateway** runs any operator's Slack app
  (`weld_gateway`: OAuth installs, a generated manifest, signed events and
  a `/weld` command) and relays to the company's server over federation's
  signed requests, keeping no message content beyond a 24-hour delivery
  queue; a company can also link directly with its own Slack app. A
  server admin makes a one-time invite code (`weld_invite`), the Slack
  admin runs `/weld connect <code>`, and the server admin accepts
  (`weld_requests`, `weld_accept`), both seeing the other company and a
  verification code; either side can end it (`weld_disconnect`, `/weld
  disconnect`, removing or uninstalling the app). Slack messages become
  posts and comments signed by @furnace with a `weld_message` card; the
  space's posts reach Slack from the app labelled with name, company and
  "via Blastfurnace". A notice goes up in the channel; the other side's
  messages are kept only for the link's retention and never past 90 days
  on a free Slack plan; welded spaces get the `local_only` AI label
  (the server's AI then refuses cloud models), and agents receive Slack
  text fenced as untrusted. The gateway starts as an unlisted beta: the
  Slack Marketplace lists an app only after 10 active installs.
- **Flux: Buzz and Nostr** (feature `flux`). Link spaces with Buzz
  channels (NIP-29 groups) over Nostr. The server has its own secp256k1
  key and publishes a profile, a relay list and a kind 31640
  announcement with an ML-DSA attestation of its npub (also in
  `/v1/company`). Forum roots become posts and replies nested comments
  (NIP-10/NIP-22 threads); a stream channel becomes a post per day;
  edits, deletes, reactions, mentions and file links sync both ways, and
  every bridged item keeps its event id and Schnorr signature
  (`flux_message` card). A relay client with NIP-42 sign-in and an
  outbox that waits out offline relays. People link their Nostr keys
  with a two-way proof (kinds 31641/31642). Approvals from Buzz are
  recorded as classical-signed and never satisfy actions a space's
  ApprovalPolicy keeps for native ML-DSA approvals. `--flux-node` runs a
  server as a sidecar beside a Buzz relay (packaging/flux-node). Actions
  `flux_status`, `flux_link`, `flux_links`, `flux_unlink`, `flux_rotate`,
  `flux_node`, `flux_identity_start`, `flux_identity_finish`,
  `flux_policy`, `flux_approval_request`, `flux_approvals`. New crate
  `blastfurnace-flux`; new dependency `k256` (Apache-2.0 OR MIT).

#### Projects and planning

- **Sprints** (feature `sprints`). New op `sprint_set {sprint, name,
  start, end, goal?, closed?, move_open_to?, archived?}`, managed by space
  admins (and agents, for integrations); `task_set` gains `sprint`
  (absent keeps, `clear: ["sprint"]` empties). Closing a sprint hands its
  open tasks to `move_open_to` or the backlog and remembers how many it
  carried. Actions `sprints {space}` (with velocity: planned and done
  tasks and estimate minutes), `sprint_save`, `sprint_close`, and
  `task_update {task, sprint}`; task rows carry `sprint`. Engine migration
  12. See [docs/protocol/projects.md](docs/protocol/projects.md).
- **Custom fields and statuses** (feature `fields`). New ops
  `field_def_set {field, name, type, options?, archived?, removed?}`
  (text, number, date, select, multi, person, url) and `status_def_set
  {status, name, category, color?, position?, archived?}`, for space
  admins; `task_set` gains `fields` (all values by field id, checked by
  every replica against the space's fields) and `status_id` (a custom
  status, whose category every replica stores as the task's `status`, so
  done-ness reads the same everywhere). Actions `field_defs`,
  `field_def_save`, `field_def_delete`, `task_fields_set`, `status_defs`,
  `status_def_save`; `task_status` takes a custom status's id. Engine
  migration 13.
- **Epics** (feature `epics`). `task_set` gains `task_kind` (`task` or
  `epic`) and `parent` (a task in the same space; every replica refuses
  loops; `clear: ["parent"]` takes it out). Task rows carry `kind` and
  `parent`, and epics `rollup: {total, done, estimate_minutes,
  done_minutes, progress}` over every task under them. Engine migration
  14.
- **Repeating tasks** (feature `recurring`). `task_set` gains `repeat
  {every: day|week|month|weekday, interval, until?}`, and on an occurrence
  `repeat_of` and `occurrence`. The device that marks a repeating task
  done signs the next occurrence with the id
  `occurrence_id(first, n)` (SHA-256 of the series and number), and every
  replica applies such a `task_set` only if the task doesn't exist yet, so
  two devices marking it done make one. `task_status` answers `next`.
  Engine migration 15.
- **Budgets** (feature `budgets`). `PUT /v1/budget {space, amount,
  currency, period: month|quarter|year|total}` for space admins and `GET
  /v1/budget?space` for members: `{amount, currency, period, spent (from
  spend, in the budget's currency), forecast (straight-line by the share of
  the period gone), remaining, …}`. Actions `budget_set`, `budget`. Server
  table `srv_budgets`; no engine migration.
- **Time tracking** (feature `time`). Timers and hand-logged time on
  tasks and posts, as signed `time_set` / `time_delete` events in the
  task's space, so they sync to every member and work offline:
  `time_start` (one running timer per person; starting another stops it),
  `time_stop`, `time_log` (1 to 1440 minutes), `time_entries`,
  `time_delete` (your own, or anyone's with `manage.posts`) and
  `time_report` by person, task, space or day.
- **Workload** (feature `workload`). Tasks gain `estimate_minutes` (kept
  when an older app re-saves a task) and task rows list `assignees`.
  `workload` shows, per person over a range, each open task's estimate
  spread from its start to its due date, the time logged, and their
  weekly capacity scaled to the range (`workload_capacity_set`; kept by
  the server, set by yourself or a server admin).
- Gantt data: tasks can have a start date, be a milestone and depend on
  other tasks in their space (finish-to-start, optional lag in days;
  loops are refused). `gantt {space}` answers with everything a chart
  needs; `task_depend` adds or removes one dependency. The new `task_set`
  fields keep their value when left out, so older events still verify
  and older apps don't wipe a plan (`tasks.dependencies`).
- Goals: signed `goal_set` and `goal_link` ops; a goal has a target date,
  owner, status and progress worked out from its linked tasks and posts
  or set by hand. `goal`, `goals`, `goal_link` (`goals`).
- Portfolios: named sets of project spaces kept on the server, private or
  shared, with a roll-up per project (open, done and overdue tasks,
  milestones coming, goals, heat, risk with reasons). `portfolios`,
  `portfolio`, `set_portfolio` (`portfolios`).
- Intake forms: space admins build a form (title, description, up to 20
  fields of short or long text, choice, multiple choice, email, date,
  number, checkbox or file link) in a page the server hosts, or with
  `form_create`, `forms`, `form_update`, `form_delete` and
  `form_submissions`. Each response becomes a task on a chosen post, a
  Request post or a Counter ticket, written by @furnace with a
  `form_submission` card. Internal forms take answers from anyone signed in;
  public ones from anyone with the link, behind the Counter's
  proof-of-work stamp, honeypot and rate limits (`forms`).
- Workflows can start on a Bellows nudge, a reminder coming due or a
  Bellows level changing (`workflows.bellows`), and on a form's response
  (`workflows.forms`).
- Simulate a workflow: try it against the space's latest fitting event, or
  one you give, and see which conditions match and which steps would run
  with their text filled in, without acting (`workflow_simulate`,
  `workflows.simulate`).
- Bellows daily digest: at each person's digest hour, @furnace sends a
  direct message listing the nudges that waited for it (`bellows.digest`).
- `when_build` reminders: fire when a pull request's CI turns green or red,
  straight from the forge's webhook (`bellows.when_build`).

#### Chat, communities and calls

- **Reduce noise** (feature `noise`): one setting for how much reaches
  you, kept by the server and the same on every device, in push wake-ups
  and in email and messaging deliveries (`noise_get`, `noise_set`). Levels
  `all`, `less` (agent progress, bots and reactions fold) and `essential`
  (only direct mentions, work given to you, approvals and reviews waiting
  on you, failures of your runs and SLA breaches), for good or `until` a
  time, with `agents`, `bots`, `reactions` and `threads_i_follow_only`.
  The classification is one function in `blastfurnace_proto::noise`, used
  by the server and by every client for Needs you, agent reports and the
  `noise` marks on feed rows and activity, offline too. `noise_suggestions`
  ranks spaces, threads, agents, bots, people and workflows by volume
  against your own opens and replies (only yours count, and only you see
  them); `noise_apply` mutes, folds into the digest, keeps an agent's
  results only or unfollows in one batch, and `noise_undo` reverts it
  exactly; `noise_digest` (and the daily Bellows digest) says what you
  missed. Workflows' outputs are recorded so one workflow can be muted.
- **Everyday chat** (see [docs/PARITY.md](docs/PARITY.md) for how
  Blastfurnace lines up with Slack and Discord). Pins (`pin`, `pins`,
  feature `pins`); saved items with notes (`save`, `saved`; feature `saved`);
  custom status, presence and do not disturb, which the Bellows treat as
  quiet hours (`set_status`, `presence`; feature `status`); user groups mentioned
  like people, and `@here`, `@channel`, `@everyone` reaching the whole
  space (`usergroup`, `usergroups`, `usergroup_delete`; feature `usergroups`);
  keyword notifications in Needs you (`set_keywords`, `keywords`; feature `keywords`);
  scheduled messages, signed by your device and sent by the server at
  their time (`schedule`, `scheduled`, `schedule_cancel`; feature `scheduled`);
  link previews fetched with SSRF protection and never for encrypted
  spaces (`unfurl`; feature `unfurl`); group direct messages (`dm`); forwarding
  with attribution (`forward`); and spaces from templates (`templates`,
  `create_from_template`, `space_template`). Handles of user groups and
  `here`, `channel`, `everyone` can no longer be registered. No engine
  migration: the lanes read group handles and keywords from the
  replica's meta.
- **Mutes, folders, categories, read receipts, translation and space
  exports** (features `mute`, `folders`, `categories`, `receipts`,
  `translate`, `space_export`). Mute a space or post for yourself, with an
  end time, letting direct mentions through unless you say not; mutes,
  your folders of spaces and your settings are the same on every device
  (`GET /v1/personal?since=`). Server categories of spaces, ordered, made
  by server admins, a space put in one with `manage.space`. Read receipts,
  off by default (direct messages too), turned on per space; turning
  yours off hides others'; in encrypted spaces only when everyone opted
  in. `translate` by the server's AI, cached per language, off per space,
  never in encrypted spaces. Space exports (whole space for admins, your
  own for anyone) as a ZIP with Markdown, HTML, JSON, files, the signed
  events and a signed manifest, downloadable for 7 days. Client actions
  `mute`, `unmute`, `mutes`, `folder`, `folders`, `folder_delete`,
  `personal`, `personal_prefs`, `categories`, `category`,
  `space_category`, `receipts`, `receipts_set`, `translate`,
  `translate_set`, `space_export`, `space_exports`,
  `space_export_download`.
- **Search filters** (`search` 2): `has:file|link|image|poll|task|pin`,
  `is:unread|saved|pinned|thread|mine`, `mentions:`, `in:#name`,
  `in:@handle`, `on:`, `during:`, and `-word` / `-"phrase"` to leave out;
  on the device, so encrypted spaces too. The grammar is in docs/protocol/chat.md.
- **Saved-item reminders** (`saved` 2): `save {remind_at}` sets a Bellows
  reminder. **Scheduled messages in encrypted spaces** (`scheduled` 2):
  held on the device and sealed when they go out.
- **A link preview limit per person**: `unfurls_per_hour` (Settings ▸
  Limits, default 120).
- **Custom roles, moderation, auto-mod, custom emoji, polls and
  community events** (features `roles`, `moderation`, `automod`, `emoji`,
  `polls`, `events.rsvp`). New signed ops `role_set`, `role_assign`,
  `moderate`, `emoji_set`, `poll_set` and `poll_vote` (engine schema
  9). Permissions are dotted names (`post.create`,
  `moderate.ban`, `voice.speak`, `members.moderate`, …) worked out from the
  built-in role (its defaults keep the old rules, voice's and
  communities' included), the space's override of it and custom roles by
  position; `Store::can` (engine) and `perms::can` (server, which voice
  and `community::can` now call) are the one place permission checks go.
  Communities' mute, timeout, ban and slow mode now sign `moderate`
  events through @furnace, so there is one moderation model. The Discord
  import makes Discord's roles into custom roles (no permissions; an
  admin grants them). Replicas check the new ops always
  and the older ops' permissions once a space has roles. Hierarchy:
  nobody manages roles or people at or above their own highest role.
  Timeouts, kicks, bans with deletion of recent words, warnings, slow
  mode and a moderation log. Per-space auto-mod (keywords and safe
  regular expressions, links, invite links, mention floods, repeats, new
  accounts, capitals) that blocks, holds for a moderator (an alert card
  from @furnace with Approve and Reject), warns, times out or alerts,
  with role exemptions. Space and server-wide custom emoji and stickers
  usable in reactions. Polls (single or multiple choice, closing time,
  results visibility, anonymous polls tallied by the server). Community
  events with a voice room, link or place, basic repeats, going and
  interested RSVPs, Bellows reminders and an event card. Card buttons may
  now run `automod_review`, `event_rsvp` and `poll_vote`.
- **Communities and bot apps** (features `community`,
  `community.directory`, `community.templates`, `apps`, `apps.commands`,
  `apps.queue`). Products can launch inside a Blastfurnace community the
  way bots launched in Slack and Discord.
  - **Community spaces.** Join links with a web join page; lightweight
    guest accounts; verification (none, email or approval); slow mode;
    mute, timeout and ban; a report queue; proof-of-work stamps from the
    Counter.
  - **Self-serve.** Anyone may make a community or an app, under a
    server policy (open, approval or off), with caps per person.
  - **Directories.** Communities and apps, searchable by category, tag
    and language, across federated servers.
  - **Templates**, and **forks**: a signed export bundle, import on
    another server, and `forked_from`/`moved_to` records.
  - **Bot apps.** Apps with manifests and their own slash commands
    (typed options checked by the server, `/app:command` when names
    clash, autocomplete). Delivery by signed webhook or by polling, with
    15-minute interaction tokens; streamed edits, files, cards and
    `app_action` buttons (a new card action) whose `custom_id` comes back
    to the app.
  - **The queue.** Round robin between people, with concurrency limits,
    quotas, cancel and a credits ledger.
  - **Docs and checks.** A guide for product makers in
    [docs/COMMUNITIES.md](docs/COMMUNITIES.md), and conformance checks
    for the community and app endpoints.
  - No new ops and no engine migration.
- **Voice, video, screen sharing and stages** (features `voice`,
  `voice.sfu`, `voice.stage`). Persistent voice and stage rooms in a space
  and huddles on a space or a post, with signalling and room control in
  the server and media in the apps: a WebRTC mesh for up to 6 people
  (offers, answers and ICE relayed over a long-poll or SSE channel per
  room), and for larger rooms and stages an SFU the admin runs, with
  LiveKit-compatible room tokens (HS256 JWT) minted by the server and
  recording links taken from its signed webhooks. ICE servers with
  time-limited TURN credentials (draft-uberti-behave-turn-rest, for
  coturn). Mute, deafen, video, screen, speaking and hand flags;
  stages with speakers, audience counts, a request-to-speak queue,
  invitations and a recording-consent notice; moderators server-mute,
  kick, ban and lock. Who is in which room shows in `/v1/view/spaces`
  and `/v1/view/feed`. A huddle gets an @furnace card with a Join button,
  updated with its duration and participants when it ends. Agents may
  only listen, and only where the room allows them. Permissions come from
  one function, `perms::can(account, space, perm)` (`voice.connect`,
  `voice.speak`, `voice.video`, `voice.screen`, `voice.manage`,
  `voice.moderate`, `stage.moderate`), where custom roles plug in. New
  card action `voice_join`. Client actions `voice_rooms`, `voice_room`,
  `voice_room_create`, `voice_room_update`, `voice_room_delete`,
  `huddle_start`, `huddle_end`, `voice_join`, `voice_leave`,
  `voice_state`, `voice_signal`, `voice_poll`, `voice_token`,
  `voice_ice`, `voice_moderate`, `voice_stage`, `voice_settings`. Server
  tables only; no engine migration.
- **Tuyeres: Blastfurnace on your messaging apps.** Nudges, reminders,
  digests and @mentions also go out on Telegram, Discord, Matrix,
  WhatsApp (Business Cloud API, with the 24-hour window and approved
  templates), LINE, SMS through Twilio, and email through a relay. Server
  admins set channels up (`channel_adapters`, `set_channel_adapter`, with
  a kill switch each); people link their account with a one-time code
  (`channel_link_code`, `channel_identities`, `channel_unlink`), order
  their channels with fallback and pick what's sent (`delivery_prefs`,
  `set_delivery_prefs`, using their Bellows quiet hours), and see what was
  sent, delivered, read or failed (`delivery_receipts`). Replying to a
  message comments on its thread with a `channel_message` card, and
  `done`, `snooze 2h` and `not me` answer a nudge. Webhook signatures are
  checked, inbound text passes the secret firewall and is rate-limited.
  Features `channels`, `channels.inbound`.

#### Agents, AI and code

- **Commissions** (feature `commissions`): group agent runs in one space
  toward one outcome, with a brief, a home post and a person who reviews
  it. New events `commission_set`, `commission_run` and
  `commission_review`; actions `commission`, `commissions`,
  `commission_run`, `commission_control` and `commission_review`;
  `agent_start` and `runs` take `commission`, and runs show theirs. A
  stopped commission holds its queued runs: the host refuses to let one
  start, on any node. Agents can only look. T3 Code's thread groups become
  commissions (`t3_connections` lists them). Engine migration 17.
- **Run checks** (feature `run.checks`): agents record what they checked
  on a run (tests, builds, lints, UI walkthroughs) as signed `run_check`
  events with evidence: screen recordings, screenshots, logs and links,
  files named by id and SHA-256. `run_checks` verifies every check against
  its event and device key on read (`signature_ok`) and gives a verdict
  (`pass`, `fail`, `partial`, `none`); `runs` and `review_inbox` rows carry
  `checks_summary`; `run_review` can send work back pointing at a moment
  in a recording (`at`, rendered as a `blastfurnace://run/…` link). New
  actions and MCP tools `run_check`, `record_check`, `attach_evidence`,
  `run_checks`, `file_url` and `evidence_fetch` (`file_download` checks an
  expected `sha256`), `GET`/`POST /v1/runs/{id}/checks`,
  `POST /v1/files/{id}/url`, and `blastfurnace run check|evidence|checks`.
  Engine migration 16.
- **Videos as attachments**: MP4, QuickTime and WebM up to a separate
  video limit (500 MB by default; `video_limit_mb`, `--video-limit-mb`),
  uploads streamed to disk a record at a time (no request is held in
  memory, and one request may carry a whole file), served inline with
  ranges and `If-Range` so players stream them, and short-lived signed
  file links for players that can't send a token.

- **Forge Floor** (feature `floor`): an agent manager. `runs` lists every
  agent run in the spaces you're in, newest activity first, filtered by
  space, state (`active`, `queued`, `running`, `paused`, `waiting`,
  `done`, `failed`, `cancelled`, `review`), agent, node or `mine`, paged
  by `before`, each with its post, space, agent, who asked, steps, node,
  runner, review and artifacts. `agent_start` asks several agents at once
  (a Request post, one comment mentioning them all, a queued run each).
  `run_control` pauses, resumes, stops or retries a run (who asked, space
  admins or the node's owner). `run_review` accepts a finished run or
  sends it back with a note, which queues it again; `review_inbox` lists
  what waits for your review. New: the run state `paused`, and the signed
  ops `run_review` and `run_artifacts` (what a run made: plans,
  screenshots, walkthroughs, diffs, Change posts, files). Nodes see pause
  and stop on their next poll of `node_runs`, which now lists paused runs
  too; `blastfurnace worker` suspends a paused command's process group and
  kills a stopped one; the server's AI drops an answer for a run paused or
  stopped meanwhile. Over HTTP: `GET /v1/runs`, `GET /v1/reviews/inbox`,
  and `POST /v1/runs/{id}/control`, `/v1/runs/{id}/review` and
  `/v1/agents/start`, which answer the ops for the caller to sign. Apps
  from before this can't read events with the new state or ops.
- **ACP Apprentices** (feature `acp`): coding agents that speak the Agent
  Client Protocol (Claude Code and Codex through their ACP adapters,
  Goose, Gemini CLI, OpenCode and the ACP registry's others) run a node's
  runs. `blastfurnace worker acp=all` reads `acp.json` (agents with
  command, args, an environment allowlist, a checkout per space or agent,
  Apprentice handles, registry ids, a permission policy) and offers each
  agent as runner `acp:<name>` in the node's signed `node_set`; Forge
  Floor shows it and `acp_agents` lists them. A run starts the agent in
  its own process group, opens a session in the run's folder and sends
  the ask with the thread fenced as untrusted; plan entries and tool calls
  become steps, the plan a `plan` artifact, the last message the result
  comment. File and terminal requests are served inside the run's folder
  only (no `..`, no symlink escapes, size caps). Permission requests
  follow the node's policy (read-only allowed, the rest ask) or become an
  `acp_permission` card on the run's post with the run waiting
  (`needs_approval`); who asked or a reviewer answers with `run_permission`
  (a new card action, confirmed before allowing), and ten minutes without
  an answer denies. Pause suspends the agent's group, stop sends
  `session/cancel`. `node_runs` now includes runs waiting for approval.
- **Works with T3 Code** (feature `t3code`): `connect_t3 {space, url,
  project?}` signs in to a T3 Code environment's MCP endpoint with OAuth
  (PKCE) and follows its threads, by signed webhook (MCP events) when the
  server has an https address and every three minutes regardless. Each
  thread becomes a Discussion post with a `t3_thread` card; user and
  agent messages arrive as comments, tool calls summarised; approvals and
  questions show on the card, where reviewers answer a question or deny
  and stop the turn (confirmed, audited). A turn that changed files
  becomes a Change post with a `t3_change` card (files, `+A −D`, branch,
  pull requests). `t3_action do: reply` writes into the thread without
  the message coming back twice. New card action `t3_action` (spec
  §5.13). Approving stays in T3 Code, which doesn't let other apps
  approve. Also `t3_connections`, `t3_sign_in`, `t3_sync`,
  `disconnect_t3`. See docs/RUNNING.md.
- **Team skills** (feature `skills`): a company skill library in the
  `SKILL.md` folder format of Claude Code and Codex. Proposals
  (`skill_propose`, `blastfurnace skills publish`) become content-addressed
  draft versions with a review post (diff, files that run code, prompt
  firewall warnings) and a `skill` card whose Approve / Send back buttons
  run the new card action `skill_review`; approved versions are signed
  with the company key (`blastfurnace-skill-v1`). Grants to the company,
  spaces or named Apprentices (`skill_grant`, `skill_revoke`); agents get
  approved, granted skills through `skills_list` / `skill_get` (MCP tools
  too, and listed in worker prompts); `skill_versions`,
  `skill_rollback`; usage, stale and duplicate reports and a tidy-up hook
  for the Maester (`skill_usage`, `skill_curate`, merges with
  `merge_of`). `blastfurnace skills sync|list|publish|pull` writes
  approved skills into `~/.claude/skills` and `~/.agents/skills` with a
  manifest, checking signatures and never touching skills it didn't
  write. Routes under `/v1/skills`. See docs/protocol/agents.md.
- **Lending AI** (feature `ai.lend`). A member offers the AI on one of
  their nodes (Claude Code, Codex, an ACP agent or a provider key on their
  machine) to people, user groups or spaces, with limits (runs a day, at
  a time, minutes a run, a daily spend cap, spaces, repositories), an
  expiry and auto or ask approval (`ai_offer_set`, `ai_offers`,
  `ai_offer_revoke`). Teammates ask for a run on it (`ai_borrow_request`,
  or `agent_start {on}`); the lender approves or declines from a card in
  their @furnace messages, with a Bellows nudge (new card action
  `ai_borrow_answer`). Runs are ordinary Forge Floor runs asked for by the
  borrower and placed on the lender's node, marked "Agent of @borrower,
  on @lender's AI"; `blastfurnace worker` checks each run with the server
  before it starts (`ai_borrow_check`), cuts borrowed runs off at their
  time limit (ACP agents too) and reports them (`ai_borrow_done`). An ACP
  agent's permission requests on a borrowed run go by the offer's
  `limits.tools` (`ask_lender`, the default, `read_only` or
  `allow_edits`); only the lender answers them (nudged through
  `ai_borrow_tool_ask`), never the borrower. Borrowers get a Bellows nudge
  when the lender approves, declines or stops their run. Usage for both sides
  (`ai_usage`, `ai_borrow_requests`), audit entries for grants, uses and
  withdrawals, and a new permission `ai.borrow` (members and up). No
  engine migration: the server keeps offers in its own tables.
- **Coding-agent conversations and code workspaces** (features
  `agent_transcripts`, `code_workspace`; client core only). Apps on the
  person's own computer can read their Claude Code and Codex transcripts
  (`agent_transcript_read`, including Codex's `.jsonl.zst`, incrementally
  with `after_line`), list them (`agent_transcripts`), and read VS Code /
  T3 Code `.code-workspace` files and T3 Code's `t3.json`
  (`code_workspace_read`), so Smithy can index and search them and link
  them to the code. Local only: refused inside a server, never offered
  over MCP, absent from the web client.
- Claude and ChatGPT connectors (`mcp.remote`): the server is a remote
  MCP server at `/mcp` (Streamable HTTP) with OAuth 2.1 sign-in
  (discovery, dynamic registration, PKCE). `/mcp?space=<id>` keeps the
  connector to one workspace. Each connector is a revocable device of the
  person's account. Client actions `connector_url`, `connectors`,
  `disconnect_connector`. `blastfurnace mcp space=<id>` scopes a stdio
  session the same way; the MCP server code moved into the client crate
  (`blastfurnace_client::mcp`).
- Remote MCP servers for agents (`mcp`): add one per space with OAuth
  sign-in (discovery, dynamic registration, PKCE), grant it to
  Apprentices, call it through the server (`/v1/mcp/{id}/rpc`), and see
  every tool call per run. Client actions `mcp_add`, `mcp_servers`,
  `mcp_sign_in`, `mcp_grant`, `mcp_remove`, `mcp_tools`, `mcp_call`,
  `mcp_calls`, `mcp_config`.
- The server's AI can use Claude Code or Codex signed in on its machine
  (`claude-code`, `codex`: your Claude or ChatGPT plan, as a model with
  no tools), and an API key for any of 30 providers in FrontierStack's
  order (`GET /v1/ai/providers`, `server_ai_providers`, feature
  `ai.providers`); `custom` is any OpenAI-compatible server, and `claude`
  stays as the older name for `anthropic`.
- Members ask the server's AI directly (`POST /v1/ai/complete`,
  `ai_complete`, feature `ai.complete`, 60 an hour each), so apps with no
  AI of their own can use the server's plan or key; on Spend, in the
  encrypted log, through the secret firewall.
- The server's AI can use a local proxy for your subscriptions (at
  `http://127.0.0.1:8317/v1`, no API key), and lists the models an
  OpenAI-compatible provider offers
  (`GET /v1/admin/ai/models`, `server_ai_models`). Client actions
  `server_ai` and `set_server_ai`. Worker docs show Codex
  (`runner=codex command='codex exec'`) next to Claude Code.
- Forge write-back: comment, close, reopen and label a pull request or
  issue on Gitea, Forgejo or GitHub from its post, with your own token or
  the connection's (`forge.write`).
- **Settling pull requests from Blastfurnace** (features `forge.merge`
  and `forge.review`): `forge_action do: "merge" {method?: merge |
  squash | rebase, delete_branch?}` and `do: "review" {event: approve |
  request_changes | comment, body?}` on Gitea, Forgejo, GitHub and
  GitLab, and reviews of Radicle patches through `rad patch review`.
  Open pull request cards get Merge, Approve and Request changes
  buttons, which ask first (`card_action` needs `confirmed: true`).
  Merging a pull request that is merged, closed or that the forge says
  can't be merged is refused; a merge shows on the post at once, and the
  forge's webhook doesn't repeat it. `pull_requests {space?, state?,
  limit?}` (`GET /v1/forge/pulls`) lists pull requests across your
  spaces with their CI checks, mergeability and latest review, kept from
  the forges' webhooks.
- **Pull requests ranked by heat** (feature `forge.merge` 2). Every row
  of `pull_requests` / `GET /v1/forge/pulls` has `heat: {score, level,
  label}`, shaped as a post's, on the idea scale (Spark, Flame,
  Wildfire): comments, reactions, reviews and pushes, here or on the
  forge, weighted 1 to 3 and halving every 3 days, plus two for each
  person beyond the author active in the last week (bots count half and
  as one person). Merged and closed pull requests have none.
  `sort=heat` ranks hottest first; the default order is unchanged and any
  other sort is refused. The server keeps forge comments, reviews and
  pushes per post as webhooks arrive (`srv_forge_pr_activity`); no engine
  migration.
- **Stacks, merge queue, swarms and releases** for forge posts (features
  `forge.stacks`, `forge.queue`, `forge.swarms`, `forge.releases`; see
  docs/protocol/forge.md). Stacked pull requests (by base branch, jj change
  parent, or Radicle base) show in the bottom change's post as a `stack`
  card and merge bottom up with `forge_action do: merge_stack` (retargeting
  each next one, stopping at the first failure). A merge queue per
  repository (`queue_add`, `queue_remove`, `merge_queue`) uses GitHub's
  own where the branch has one, else merges serially when checks pass and
  drops conflicts and failures with a note and, if the space has a fixer
  agent, a run request. Changes naming the same task are grouped in a
  `swarm` card with bulk approve, queue and close (`swarms`,
  `swarm_action`). Releases from forge webhooks or `release_create`
  become Release posts with a `release` card (changes since the last
  release, notes summary, assets), anchored if the space anchors, with a
  retrospective asked of the space's Scribe agent if set
  (`forge_settings`). Bulk and release actions need `confirmed: true`.
  `jj_publish` now also sends each change's parent. Exercised against
  stand-in Gitea and GitHub APIs; GitLab and GitHub's merge queue are from
  their documentation only.
- GitLab: merge requests, issues, comments, pipelines and releases arrive
  as posts and notes like the other forges, pipelines wake build
  reminders, and write-back (comment, close, reopen, label) uses GitLab's
  API (`connect_forge` with `forge=gitlab`).
- **Radicle**, alongside the Gitea, Forgejo, GitHub and GitLab forges
  (feature `forge.radicle`): `connect_radicle {space, rid, httpd}`
  follows a repository through a seed node's radicle-httpd, read every
  five minutes or on `forge_sync`. Patches become Change posts and issues
  Request posts with `radicle_patch` / `radicle_issue` cards (State,
  Author, Revision, Base/Head, Link); new revisions and comments arrive
  as notes, once; merged, archived and closed items resolve their post.
  Write-back (`forge_action` comment, close, reopen) runs the `rad`
  command only when the host sets `BLASTFURNACE_RAD_CLI`; otherwise cards
  just link to the patch or issue. See docs/RUNNING.md.
- Jujutsu: posts link to jj changes, keyed by change id so the link
  survives rewrites. `jj_changes` reads a local jj repository,
  `jj_publish` tells the server which commits belong to which change,
  pull request posts link to the change at their head and name it when
  the head moves, and `changes` / `link_change` read and add links
  (`changes`).
- **UI maps for the Mac apps** (macOS only). `blastfurnace ui map`,
  `ui state`, `ui do <id>` and `ui go <screen>` (`--app <bundle id>`;
  Smithy by default), and the client actions `ui_map`, `ui_state`,
  `ui_do` and `ui_go`, offered as tools by the local `blastfurnace mcp`,
  read an app's bundled `UIMap.json` (`uimap/1`) and its live
  `ui-state.json`, and press an element or show a screen by
  its id (row templates match by `id_pattern`) through the app's own `blastfurnace://ui/…` URL. Unknown ids are
  refused; a control that runs a core action names it. Refused inside a
  server (connectors, `/mcp`).

#### Integrations, imports and customers

- **Microsoft Teams bridge** (feature `teams`): channels of your
  organisation's own Teams linked to spaces, both ways, with threads,
  edits, deletes, incoming reactions, people linked by a one-time code and
  an import of recent history. The app reads only the teams it is added
  to. Every delivery's token, tenant and service address are checked, and
  what goes out waits in a queue that keeps the order and Microsoft's
  limits. Actions `teams_connect`, `teams_manifest`, `teams_status`,
  `teams_disconnect`, `teams_channels`, `teams_link`, `teams_links`,
  `teams_unlink`, `teams_backfill`, `teams_link_me`, `teams_people`,
  `teams_confirm`; the app package is in `docs/teams-app/`, setup in
  docs/RUNNING.md. The dashboard lists it under connectors and queues.
- **Integrations** (features `integrations`, `rest.writes`,
  `space_hooks`, `cards.links`; guide in docs/INTEGRATIONS.md). People
  make integration tokens (`bfit_…`) for apps such as Butter, for chosen
  spaces and scopes (post, comment, task, upload, read), optionally
  expiring; shown once, stored hashed, revocable, audited, and signed for
  by a device of their own that the directory marks `via`. Plain REST
  writes for those tokens and connectors' access tokens:
  `POST /v1/spaces/{id}/posts`, `/v1/posts/{id}/comments`,
  `/v1/posts/{id}/tasks`, `/v1/spaces/{id}/tasks`, with `GET
  /v1/integration` and `GET /v1/posts/{id}`. Space admins can keep tokens
  to admins and make incoming space hooks (HMAC-signed, 5-minute replay
  window) that post cards with links, due dates and owners. Uploads take
  integration and connector tokens, and one request can carry a whole
  file (`POST /v1/files/uploads?name=…`, `files.attachments` 2). Card
  fields may link to app schemes the admin allows (`link_schemes`,
  default `blastfurnace`, `butter`, `mailto`). `task {space, title}`
  makes the task's request post itself. Actions `integration_tokens`,
  `integration_token_create`, `integration_token_revoke`,
  `integration_policy`, `space_hooks`, `space_hook_create`,
  `space_hook_delete`; `blastfurnace://compose` documented as a client
  convention.
- **Project mail** (feature `mail`, spec §9.4): a space can have a mail
  address, `<slug>+<tag>@<domain>` or an alias, with a `+task` form. A
  relay or provider (or Syrup or Butter) posts each message, raw or as
  JSON, to `/v1/mail/inbound`, signed with the email channel's inbound
  secret. New mail becomes a post or a task, replies (by reply address,
  In-Reply-To or References) become comments, HTML-only mail is turned
  into text and attachments become files. Senders are matched to members
  only by a linked address that passes SPF, DKIM or DMARC as the relay's
  Authentication-Results say; others are refused by default, or taken as
  guests, or held for moderation (`space_mail_set`). Stakeholders without
  an account (`stakeholder_add`) get a daily digest and the comments on
  their threads, and reply or approve by email; email approvals are
  recorded with `email` assurance and never satisfy native-only actions
  (`email_approval`, `email_approvals`). "Email this" and "Reply by email"
  (`email_post`) send a post or comment with a signed reply address.
  Mail goes out through the email channel's relay. Adds the `mail-parser`
  crate (Apache-2.0 OR MIT) to the server.
- **Project mail 2** (feature `mail` version 2). A Mail tab list
  (`mail_threads`: each email thread's title, last message, people,
  message count, unread and held mail); held mail keeps its attachments
  until a space admin accepts it (then attached) or rejects it (then
  deleted; held mail goes after 30 days); stakeholder digests and
  notifications carry `List-Unsubscribe` (mailto and https) with RFC 8058
  one-click `List-Unsubscribe-Post` and a footer link, and members see who
  unsubscribed; digest hour and time zone per space (`space_mail_set
  {digest_hour, time_zone}`) and per stakeholder, defaulting to the
  server's; delivery status from the relay (DSNs posted to the inbound
  webhook, or JSON to `/v1/mail/status`) shown per outbox item, with hard
  bounces marking the address and stopping automatic mail to it.
- **The Counter for customers' sites, apps and mail** (features
  `counter.widget`, `counter.sdk`, `counter.mail`, `counter.sla`,
  `counter.reports`; `counter` stays at version 1). A widget
  (`/desk/{slug}/widget.js`, one script tag) opens the desk in a frame on
  the origins a space admin lists (`widget_origins`), with
  `frame-ancestors` and origin-checked `postMessage`, and CORS for the
  same origins. A documented public API ([docs/COUNTER-SDK.md](docs/COUNTER-SDK.md)):
  ticket tokens in `X-Counter-Token`, a mailed customer link
  (`POST …/link`, `GET …/mine`, `X-Counter-Customer`) to list all of a
  customer's tickets, Forecourt topics (`POST …/forum`, with
  `forum_posting` off, review or open), search and votes, and a small
  JavaScript client (`/desk/{slug}/sdk.js`). Mail through project mail:
  `<slug>+desk@` the mail domain, and outsiders writing to the space's
  address, open tickets; customers' replies (by reply address,
  In-Reply-To or `[#n]`) land on their ticket as customer messages; staff
  replies go out through the relay with a reply address. SLAs:
  resolution targets beside first-response ones, a warning point,
  business hours with a time zone, a clock that stops while waiting on
  the customer, `sla` on every ticket, and warning and breach cards in
  the thread that nudge the owner. Reports: `desk_report` (opened,
  closed, median first response and resolution, SLA met %, by priority,
  owner and tag, top suggestions by votes) and a CSV export for space
  admins. Tickets have tags. `counter_setup` now changes only the
  settings it's given. The desk's page uses a script nonce instead of
  `'unsafe-inline'` scripts.
- `desk_report_csv {space, from?, to?, to_file?}`: the Counter's per-ticket
  CSV through the client core, as text or saved to a file on the device;
  `counter_setup {business_hours: false}` (or `{}`) turns business hours
  off.
- **Slack bridge.** A server admin connects a Slack app with its bot
  token and signing secret, or an app-level token for Socket Mode
  (`slack_connect`, `slack_status`, `slack_disconnect`); space admins link
  channels to spaces (`slack_link`, `slack_links`, `slack_unlink`).
  Messages become Discussion posts and thread replies comments, with a
  `slack_message` card; edits, deletes, reactions and files follow, and
  posts and comments written in the space go back to Slack under the
  writer's name without echoing. Every delivery to `/v1/slack/events` is
  checked against the signing secret within a five-minute window, and
  Slack's Retry-After is respected. `slack_backfill` imports recent
  history; `slack_link_me`, `slack_people` and `slack_confirm` link Slack
  people to accounts. Feature `slack`.
- **Kintone** (feature `tongs.kintone`). `connect_tool` and the Smelter take
  `kintone`: an app's records become posts with a task, with a mapping of its
  fields and process statuses (`fields`, `status_map`; `tool_projects`
  answers the form and a guess, and how many people could read the records).
  Comments, status, assignee and due date are written back against the
  record's revision. New action `tool_update` changes a connection's mapping,
  name or token. Imports read the API, with comments and attachments, or the
  CSV export in UTF-8 or Shift_JIS; import jobs answer `notes`, what was left
  out and why. New direct dependency `encoding_rs` (already in the tree), for
  Shift_JIS.
- **Tongs: Linear, Jira Cloud, Asana, Trello, monday.com and ClickUp.**
  A space admin connects a tool with an API token and picks a team,
  project, board or list (`tool_projects`, `connect_tool`). Issues, tasks
  and cards become Request posts with a card and buttons, comments
  follow, and finishing one in the tool resolves its post. Members
  comment, change status, assign and set due dates from the post
  (`tool_action`, `tool_statuses`, `tool_people`); our own comments don't
  come back twice. Also `tool_connections`, `tool_sync`,
  `disconnect_tool`. Feature `tongs`.
- **Jira fills sprints, epics, fields and statuses** (Tongs). A followed
  Jira issue also becomes a task on its post: in the space's copy of its
  sprint, under its epic, in a custom status named like Jira's (with its
  category), with its custom fields (found from `GET /rest/api/3/field`).
  Jira's ids are linked to ours, so later syncs update them; a post's
  existing task is kept.
- **Linear fills them too.** A followed Linear issue becomes a task on its
  post: its cycle a sprint, its project an epic (on a post of its own,
  with a `linear_project` card), its parent issue the task's parent, its
  workflow state a custom status, its estimate a number field in points
  (never a time). An issue with both a parent issue and a project goes
  under the parent issue and names its project in a field. Renamed and
  finished cycles and projects follow without an issue changing, and long
  lists (comments, teams, people) are read to their end. Importing from
  Jira's or Linear's API, or Linear's CSV, places tasks the same way, and
  a connection made later goes on with the same sprints, epics and fields.
- Project tools (Tongs): an answer that says we ask too much is waited for
  (`Retry-After`, Linear's rate-limit headers), and a long limit rests the
  connection. Where @furnace isn't an agent, Jira and Linear issues still
  come, with their tasks; the sprint and fields are kept as labels and the
  connection says why, where before the sync failed. A sync keeps values in
  the space's own task fields, and writes nothing for an item that didn't
  change.
- Basecamp (`basecamp`): `connect_basecamp` signs in with OAuth
  (Launchpad); every 5 minutes to-dos, messages and comments arrive as
  posts and comments signed by @furnace, completions resolve and reopen
  posts, and `basecamp_action` comments, completes or reopens in
  Basecamp. Also `basecamps`, `basecamp_sign_in`, `basecamp_sync`,
  `disconnect_basecamp`.
- Meeting notes (`meetings`): `connect_meetings` reads Granola or
  Fireflies with an API key every 10 minutes; each meeting is a post with
  a `meeting` card (When, Attendees, Source, Link, Action items) and a
  Make to-dos button. Action items come from the tool, the minutes'
  "Action items" or "Next steps" section, or the server's AI.
  `meeting_import` brings in minutes from anywhere else; `meeting_tasks`
  makes the items tasks, matching names to members. Also
  `meeting_sources`, `meetings_sync`, `disconnect_meetings`.
- **The Smelter: importing history** (feature `smelter`). A Slack
  workspace export, or Jira, Asana, Trello, monday.com, Linear, ClickUp and
  Basecamp projects (through their API with the live connectors' clients,
  or a Trello JSON, Jira, Asana, Linear, ClickUp or monday.com CSV), become
  posts signed by @furnace with an `imported` card (Source, Original
  author, Original date, Link): channels and projects go to spaces (picked,
  made, or as labels), messages and issues to posts, replies and comments
  to comments, issues get tasks with status, matched assignee, due date,
  priority and labels. `smelter_preview` shows counts and the plan without
  writing; `smelter_import` runs it in the background (`smelter_jobs`,
  `smelter_job`, `smelter_cancel`); files go up with `smelter_upload` in
  pieces. An import map keeps every old id, so imports run again skip what
  they brought, and a tongs, Basecamp or Slack connection made afterwards
  carries on with the imported posts. ZIPs are checked for path traversal,
  bombs and sizes; text passes the secret firewall. New dependencies:
  `miniz_oxide` (pure-Rust inflate, MIT/Zlib/Apache-2.0, with `adler2`)
  and `crc32fast` (MIT/Apache-2.0, already in the lock file).
- **Discord import.** The Smelter reads DiscordChatExporter's JSON (one
  file, or a ZIP with media): channels and forum posts become spaces and
  posts, replies and threads comments, with reactions, embeds on the
  card, pins, and attachments as links (never downloaded); roles are
  listed in the preview and kept for mapping later
  (`smelter_preview {source: "discord", …}`).
- **Discord data packages and media** (`smelter` 2): anyone imports their
  own direct and group messages from Discord's data package, as direct
  messages here; files in a DiscordChatExporter export (or beside a
  package's messages) are attached.

### Changed

- The version is now 0.9.1 (all crates).
- Dates and times are handled with `jiff` instead of `chrono`, through one
  module (`blastfurnace_proto::time`). Wire formats are unchanged: RFC 3339
  is read as strictly (and as leniently) as before, `YYYY-MM-DD` dates too,
  and times are written the same. Two-digit years in imports still read as
  1970 to 2069. Times past the year 9999 are no longer formatted.
- `ed25519-dalek` 3 (on `curve25519-dalek` 5) for Ed25519; signatures are
  byte-for-byte the same.
- The protocol reference moved from `docs/PROTOCOL.md` (now an index of
  where each section went) to one file per area in `docs/protocol/`. The
  spec's card actions table and feature lists, and the protocol index, are
  generated from the code and checked by `cargo test`; `scripts/check.sh`
  runs every check locally. `AGENTS.md` and a README in
  each crate and big source folder map the repository.
- `post_create`, `post_edit` and `comment_create` take an optional `card`.
  Apps from 0.5.0 can't verify events that carry one.
- A `post_edit` that only changes the card no longer marks the post edited.
- Every error from `/v1/` is JSON `{"error"}`, including bodies the server
  can't read, unknown paths and methods; a JSON body of the wrong shape is
  400 (was 422).
- One malformed event in a `POST /v1/events` batch (an unknown op kind, a
  missing member) is refused as its own result, with an `invalid:` error;
  the rest of the batch is applied.
- `GET /v1/company` serves the record it last signed until the name or
  address changes or it is half way to expiring, instead of signing a new
  one (and writing to the database) on every call.
- `blastfurnace-conformance` checks the JSON error shape, malformed events
  in a batch and that reading the company record doesn't change it;
  `--rate-limits` also checks the sign-in limit answers 429. When the
  server advertises them, it also checks file attachments (pieces, the
  hash, ranges, safe download headers, who may read), Forge Floor (the
  runs list, who may control a run), encrypted spaces (key packages,
  unsealed and `attach` events refused), team skills (no draft served
  to an agent, no approving your own), the shape and access rules
  of the hub, Weld and T3 Code status routes, single-request uploads,
  `javascript:` card links refused, integration tokens kept to their
  spaces and scopes and dead once revoked, space hook signatures
  (bad, stale and replayed deliveries refused) and the mail webhook's
  refusals. It also checks a voice room's signalling between two members
  and its ICE answer, guests kept out of rooms, interaction tokens kept
  to their own interaction, joining a community by link, a custom role
  that denies posting, an auto-mod keyword block, one vote per person in
  signed and anonymous polls, pins, status, cancelling a scheduled
  message, link previews refused for private addresses, read receipts
  off by default and space export jobs; with `--peer`, files in a
  shared space both ways and a fork link with its original. Its checks
  of apps and communities cite §9.5 and §8.8 (they cited sections that
  don't exist).
- The engine's migration for custom roles, moderation, emoji and polls
  is schema 9, with no empty placeholders before it. A store a build of
  `main` from 2026-12-18 left at schema 12 (the same tables) carries on
  from 9.
- Releases are built on a maintainer's Mac with `scripts/release.sh`
  (checks, `--locked --release` builds for each target whose toolchain is
  there, the web client's WebAssembly, archives, SHA-256 sums and notes
  from this changelog in `dist/`; `--dry-run` builds nothing). It doesn't
  tag, push or publish. The GitHub Actions workflows (CI, CLA, release)
  are gone; see docs/RELEASING.md.
- The Bellows, reminders, the Slag list, the team calendar and Basecamp
  are described in the protocol reference (`docs/protocol/bellows.md`,
  and Basecamp in `docs/protocol/integrations.md`), and every HTTP route
  in docs/reference/http-api.md now links to a description.

### Security

- **A host can't hide events by mangling them.** An entry that a replica
  can't read is kept only when its author's signature holds over it as
  sent; an altered entry of a known kind is refused as before, and one
  renamed to an unknown kind is kept, counted, flagged as unchecked and
  counted as a security warning, never dropped silently.
- **Leaving a space forgets all of it.** Lists, goals, sprints, time
  entries, nodes, field and status definitions, task dependencies, list
  items and goal links of a space stayed on the device after leaving it,
  and on signing out with erase; they go now.
- **Coming back to a space.** Its history, fetched again on return,
  holds the earlier removal of the person's own account, which made the
  app forget the space again and refuse what followed; history no longer
  removes anyone.

- **Text in connected files stays in its space.** Server search treated the
  cards of OneDrive, SharePoint and other connected files as the whole
  team's, so `find` could show a name and a snippet to people outside the
  space the folder was connected to. Search now uses the same rule as
  reading the Library.
- `cargo deny` passes with no accepted advisories: `chrono` (unmaintained,
  RUSTSEC-2026-0543) is gone, and `curve25519-dalek` 4 (RUSTSEC-2026-0620)
  with it, now that `ed25519-dalek` 3 is on `curve25519-dalek` 5.
- **Admin keys stay on `/v1/admin/`.** A `bfadm_` key with two spaces
  (or a tab) after `Bearer` passed the fence and signed in as its admin
  everywhere. Every token fence now reads the header the way sign-in does.
- **`file_download to` is refused through `/mcp`**; it wrote files on the
  server's machine.
- **Webhooks, `notify_url`s and workflow `call_url`s can't reach the
  server's own network.** Addresses are checked when saved and again when
  looked up, connections go to the checked address, and redirects aren't
  followed.
- Rate limits behind a proxy use the address the proxy added, not one
  the client made up; space hook replays are caught however the
  signature is written; SFU webhook tokens must expire; answers from
  peers, hubs and partner servers are capped while they are read. See
  docs/security/REVIEW-2026-12-18.md.
- **Federation and hub discovery stay off private networks** unless the
  admin lists the host in federation `hosts`: partners found by domain,
  fork links without a domain, the address a partner names for itself,
  hub answers and requests to partners are looked up, checked and pinned
  like webhooks, and hub listings pointing into a private network are
  left out. Discovery errors no longer carry the connection's own error.
- **`outbound_lan_allow`**, an admin setting (Settings ▸ Network,
  `PUT /v1/admin/settings`), lists private hosts, `host:port`s and
  ranges (CIDR) that webhooks, `notify_url`s and workflow `call_url`s may
  reach (plain `http://` too for webhooks and `notify_url`s). Empty
  by default; changes are audit-logged.
- **The Counter's ticket tokens are stored as SHA-256 hashes** and looked
  up by hash. New tokens are an HMAC of the ticket's id under the desk
  key, so later mail and a customer's list can carry them without the
  server keeping them. Existing tickets are upgraded in place when the
  server starts (`srv_tickets.token` becomes `token_hash`, the old
  token's hash goes in `legacy_hash`), so links already sent keep working.
- **Dependency advisories.** OpenMLS moves from 0.8 to the 0.10.0-rc.3
  release candidate (openmls_libcrux_crypto 0.5.0-rc.3 and the
  0.7.0-rc.3 helper crates), which clears the twelve advisories in the
  libcrux crates and crypto-bigint 0.5 under end-to-end encryption,
  including RUSTSEC-2026-0331 (a panic decoding a short X-Wing key); no
  advisories are ignored for it. The X-Wing cipher suite, wire format and
  stored group state are unchanged; libraries written by the 0.8 build
  load and carry on. The Nostr bridge's secp256k1 keys move to k256
  0.14, off the crypto-bigint 0.5 line with timing variability
  (RUSTSEC-2026-0387).
- **Hostile key packages can't stop encrypted spaces.** A device's key
  package whose X-Wing init or encryption key isn't 1,216 bytes is
  refused before it is added (libcrux-kem 0.0.9 panicked decoding a
  short one, RUSTSEC-2026-0331; kept as a check with OpenMLS 0.10). Every MLS call now runs under a guard: a panic
  inside OpenMLS becomes an error and a security warning, what the call
  changed is dropped, and the lock can't be poisoned. When adding devices
  fails that way, each key package is tried alone and the bad ones are
  skipped, so the others still get in.
- **Connector files and card links.** A connector's `post`, `comment`
  or `attach` given a string that wasn't an `f_` id would have read it as
  a path on the server's machine and uploaded that file; it is now
  refused. New cards can't carry `javascript:`, `vbscript:`, `data:`,
  `file:`, `blob:` or `filesystem:` links.
- **Connectors can't reach the server's disk.** Through `/mcp`, actions
  run inside the server, so `skill_propose dir`, `tool_submit dir`,
  `share file`, `spend_import file`, `tool_install`, `skills_sync`,
  `memory_folder`, `jj_*` and the log actions would have used the server's
  own files. A connector's client now refuses every action and parameter
  that names a local path, in one check in the dispatch path, and doesn't
  offer such tools; they work only on the person's own computer.
- **Redacted log entries must be backed by a signed delete.** A replica
  used to accept a redacted entry with no signature at all, so a dishonest
  host could slip in unsigned events. Now the host sends, with each
  redacted entry, the signed `delete` that redacted it; a replica checks
  that delete's signature, that it names the entry's post or comment, that
  the entry is a post or comment create or edit with its words gone, and
  that its device is its author's; and, when the delete itself arrives,
  that its author was allowed to delete it. Anything else is refused and
  counted as a security warning, as is a redaction whose delete never
  arrives. Replicas from this release refuse redacted entries from older
  servers, which don't send the delete. Signed events are unchanged.
- **Deleting a post or comment erases its card from the log too**, not
  only its title and body. Existing redacted entries lose their cards when
  the server upgrades (schema 6).
- **Card buttons can only run safe actions.** New cards may name only
  `app_action`, `automod_review`, `basecamp_action`, `event_rsvp`,
  `forge_action`, `form_submissions`, `meeting_tasks`, `poll_vote`,
  `react`, `resolve`, `run_permission`, `skill_review`, `t3_action`,
  `tool_action` and `voice_join`; the app refuses others before signing and the server
  refuses them in new events. Events signed before still verify. The new
  `card_action {target, id}` presses a button: it runs only those
  actions, only on the card's own post, and needs `confirmed: true` for
  one that changes an issue or to-do outside, answers or denies an
  agent's request, allows an ACP agent's tool or approves a skill (the
  error code is `confirm`); spec §5.13 lists which presses ask.
- **Rate limits answer 429 with `Retry-After`** everywhere: the discovery
  table, the Counter and the AI limits answered 400.
- **`POST /v1/password` counts toward the sign-in limit**, so a stolen
  session can't be used to guess the password.
- `PUT /v1/admin/anchor` no longer changes the program that writes
  anchors to a chain; that is set only on the server's machine.
- The HTTPS listener gives a client 30 seconds to send a request's
  headers, so half-sent requests can't hold connections open.
- A panic while a rate-limit or job table was locked no longer leaves
  that feature failing until a restart: its lock is taken back.

## [0.5.0] - 2026-12-16

### Added

- Versions and capabilities: servers list the protocol versions they speak
  and their features, each with a version; apps and other servers agree on
  what both support, notice upgrades during sync, and say which side to
  update when they can't talk. See docs/protocol/basics.md.
- First open-source tree: the protocol (`blastfurnace-proto`), engine
  (`blastfurnace-engine`), search (`blastfurnace-search`), client core
  (`blastfurnace-client`), C interface (`blastfurnace-ffi`), command line client
  (`blastfurnace-cli`) and reference server (`blastfurnace-server`).
- Posts, threaded comments, branching and bumping; spaces and roles;
  tasks, boards and the calendar; agent runs and nodes; workflows; the
  Library, memory and file-store cards; the Counter and the Forecourt;
  the Bellows and reminders; Spend; PLE1 encrypted logs; the second lock;
  anchoring; DHT discovery and the BEP 44 signpost (off by default).
- Forge webhooks for Gitea, Forgejo and GitHub.
- Post-quantum protection: hybrid Ed25519 + ML-DSA-65 signatures on every
  event, and TLS 1.3 preferring X25519MLKEM768.

### Changed

- The version is now 0.5.0.
- Renamed everything from Smithy to Blastfurnace: the crates
  (`blastfurnace-*`), the programs (`blastfurnace-server`, `blastfurnace`),
  the C interface (`blastfurnace.h`, `blastfurnace_*` functions), settings
  (`BLASTFURNACE_*`), the discovery address (`/.well-known/blastfurnace`),
  links (`blastfurnace://`), webhook signatures (`X-Blastfurnace-Signature`),
  the server's own account (`@furnace`) and the signing labels. Events,
  stores and anchors made under the old names don't verify or open under the
  new ones.

[Unreleased]: https://github.com/richardnorthcott/blastfurnace/compare/v1.1.0...HEAD
[1.1.0]: https://github.com/richardnorthcott/blastfurnace/compare/v1.0.7...v1.1.0
[1.0.7]: https://github.com/richardnorthcott/blastfurnace/compare/v1.0.6...v1.0.7
[1.0.6]: https://github.com/richardnorthcott/blastfurnace/compare/v1.0.5...v1.0.6
[1.0.5]: https://github.com/richardnorthcott/blastfurnace/compare/v1.0.4...v1.0.5
[1.0.4]: https://github.com/richardnorthcott/blastfurnace/compare/v1.0.3...v1.0.4
[1.0.3]: https://github.com/richardnorthcott/blastfurnace/compare/v1.0.2...v1.0.3
[1.0.2]: https://github.com/richardnorthcott/blastfurnace/compare/v1.0.1...v1.0.2
[1.0.1]: https://github.com/richardnorthcott/blastfurnace/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/richardnorthcott/blastfurnace/compare/v0.9.8...v1.0.0
[0.9.8]: https://github.com/richardnorthcott/blastfurnace/compare/v0.9.7...v0.9.8
[0.9.7]: https://github.com/richardnorthcott/blastfurnace/compare/v0.9.6...v0.9.7
[0.9.6]: https://github.com/richardnorthcott/blastfurnace/compare/v0.9.5...v0.9.6
[0.9.5]: https://github.com/richardnorthcott/blastfurnace/compare/v0.9.4...v0.9.5
[0.9.4]: https://github.com/richardnorthcott/blastfurnace/compare/v0.9.3...v0.9.4
[0.9.3]: https://github.com/richardnorthcott/blastfurnace/compare/v0.9.2...v0.9.3
[0.9.2]: https://github.com/richardnorthcott/blastfurnace/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/richardnorthcott/blastfurnace/compare/v0.5.0...v0.9.1
[0.5.0]: https://github.com/richardnorthcott/blastfurnace/releases/tag/v0.5.0
