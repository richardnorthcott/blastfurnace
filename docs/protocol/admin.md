# Running the server from an app

Health, the dashboard, settings, logs and admin keys.
Part of the [protocol reference](README.md).

## Running the server from an app (`admin.*`)

For server admins, shaped so an app can draw them without knowing each
item.

| Route | Feature | |
|---|---|---|
| `GET /v1/admin/health` | `admin.health` | `{status, checks: [{id, label, value, status: ok\|warning\|error\|off, detail?}]}` |
| `GET /v1/admin/dashboard[?history=false]` | `dashboard` | the server's state in one document ([below](#the-dashboard-dashboard)) |
| `POST /v1/admin/dashboard/link {embed?}` | `dashboard` | `{url, path, expires_in, read_only}`: a link that opens the page once |
| `POST /v1/dashboard/session {code}` | `dashboard` | `{token, expires_at, read_only}`: what the page exchanges a link's code for (not signed in) |
| `GET /v1/admin/settings` | `admin.settings` | `{settings: [{key, label, group, kind: bool\|text\|number\|choice\|secret, value, default, options?, help?, restart, flag?, min?, max?, step?, confirm?}]}` (min/max/step on numbers; `confirm: {value: why}` is what to tell the admin before the setting takes that value, such as the workspaces that `registration: open` opens) |
| `PUT /v1/admin/settings {values}` | `admin.settings` | `{restart_needed}` |
| `POST /v1/admin/settings/restore {keys, confirm?}` | `admin.upkeep` | `{restart_needed, warnings}`; 409 `confirm_needed` with `warnings: [{key, why}]` until `confirm: true` ([below](#restart-defaults-and-new-versions-adminupkeep)) |
| `GET /v1/admin/upkeep` | `admin.upkeep` | `{version, install, restart: {possible, by?, why?, by_hand?}, update: {check_on, checked_at, latest, newer, url, steps, automatic: false}}` |
| `POST /v1/admin/update/check` | `admin.upkeep` | asks GitHub for the latest release now; answers as `GET /v1/admin/upkeep` |
| `POST /v1/admin/restart {confirm: true}` | `admin.upkeep` | `{ok, by}`, then the server restarts; 409 where nothing would start it again |
| `GET /v1/admin/logs?level&since&limit` | `admin.logs` | `[{at, level, target, message}]`, newest last |
| `GET /v1/admin/logs/segments[?path=]` | `admin.logs` | encrypted (PLE1) segments, or one opened (audited) |
| `GET`/`POST /v1/admin/keys`, `DELETE /v1/admin/keys/{id}` | `admin.keys` | admin keys |
| `GET /v1/admin/audit`, `GET`/`PUT /v1/admin/anchor` | | as before; the anchor command is only set on the server's machine |
| `GET /v1/admin/certificate` | | the web certificate the server keeps itself (`--acme-domain`): `{on, domains, directory, names, issuer, not_before, not_after, renew_at, renewed_at, last_attempt, last_error, next_attempt, serving: issued\|stand-in}`, or `{on: false}` |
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

Client actions: `admin_health`, `admin_dashboard`, `dashboard_link`, `admin_settings`, `set_admin_settings`,
`settings_restore`, `server_upkeep`, `server_update_check`, `server_restart`,
`admin_logs`, `admin_log_segments`, `admin_log_read`, `admin_audit`,
`admin_anchor`, `set_admin_anchor`, `admin_keys`, `create_admin_key`,
`revoke_admin_key`.

### Restart, defaults and new versions (`admin.upkeep`)

**Defaults.** Every setting carries `default`: its value with nothing
saved and no flag given at start. `settings/restore` puts the named
settings back to it, as a change would be checked and audited
(`setting_restored`), and forgets the saved value so the setting follows
the default from then on; a flag given at start still wins. It needs a
fresh password. Where the default may cut off how this admin reached the
server (the address in the request's `Host` is the one `https_listen` or
`public_url` gives, or Tailscale), or is a shorter session or key lifetime
than now, it answers 409 `confirm_needed` with the reasons, and goes ahead
only with `confirm: true`. An admin key can't restore session lifetimes.

**Restart** is a server admin's own act: in person (not an admin key, an
agent or a device the server signs for), with a fresh password, and
audited (`server_restarted`). The server stops only where something
starts it again: Homebrew's service (`keep_alive`, seen from launchd's
`XPC_SERVICE_NAME`), or a service manager that says so with
`BLASTFURNACE_SUPERVISOR=systemd|docker|launchd|syrup` in the server's
environment (set it only where that manager restarts the server:
`Restart=always` or `on-failure`, a Docker restart policy). Elsewhere it
answers 409 with how to restart by hand (`restart.by_hand`), and nothing
stops. Accepted, it answers, stops taking requests within a second and
exits with status 75.

**New versions.** With the `update_check` setting on (off by default),
once a day, or whenever an admin calls `update/check`, the server asks
`api.github.com` for this project's latest release, with the User-Agent
`Blastfurnace` and nothing else about itself. Only a plain `vX.Y.Z` tag
that isn't a pre-release counts, and the link is always this project's
own release page. It never updates itself (`automatic: false`): `steps`
says how to update this install (`install`: `homebrew`, `docker`,
`syrup`, `systemd` or `other`); the steps for a downloaded archive check
its signatures with `scripts/verify-release.sh`.

## Several teams on one server (`hosting`)

One Blastfurnace can run more teams beside its own. Each is a server
process of its own, with its own folder, database, key, accounts, admins,
settings and address; to an app it is a server like any other, and
signing in to two teams is signing in to two servers. Only the main server
lists `hosting`, and only it answers these routes (404 elsewhere).

| Route | |
|---|---|
| `GET /v1/public/teams` | `{teams: [{name, url}]}`: this team and the others that run, are listed and aren't [hidden](#hidden-servers-serverhidden), for someone choosing where to sign in. Not signed in |
| `GET /v1/admin/teams` | `{teams, address: {needed, help, shared_port}, memory: {teams, teams_bytes, each_bytes}, backups: {folder, key_on_same_disk}, new_listed, most}` |
| `POST /v1/admin/teams {name, address?, listed?}` | makes a team and starts it: `{team, setup_link, app_link, days}` |
| `PUT /v1/admin/teams/{id} {listed}` | whether `/v1/public/teams` names it |
| `POST /v1/admin/teams/{id}/backup` | starts a backup, checked once made: `{ok, running}`; the list says how it went |
| `POST /v1/admin/teams/{id}/pause`, `…/resume`, `…/restart` | stops, starts or restarts it |
| `POST /v1/admin/teams/{id}/setup-link` | a new link for the first admin, while there is none; the one before stops |
| `POST /v1/admin/teams/{id}/remove {confirm}` | takes it off the server: `{ok, backup, folder}`. `confirm` is its name |

A team is `{id, main, name, url, state, reason, health, people,
database_bytes, data_bytes, memory_bytes, listed, needs_admin, forward_to,
created_at, backup: {running, at, ok, checked, folder, error}, next_backup,
can}`. The first one is the main server's own (`id: "main"`, `main:
true`).

- `state` is `running`, `starting`, `stopping`, `removing`, `paused` or
  `failed`; `reason` is a sentence for a failed one, which is tried again
  by itself. What isn't running has no `health`, `people` or sizes (null).
- `health` is `ok`, `warn` or `critical`, as that team's own dashboard
  says; why is only told to that team's admins.
- `can` names the routes that work now (`listed` for the `PUT`). `remove`
  is left out for an admin key: it takes a person with a fresh password.
- `forward_to` is where a proxy in front passes the team's name on to,
  when its address isn't served by the main server.
- `next_backup` is always null: there is no schedule yet.

Refusals carry `code`: `name_taken`, `address_taken`, `address_needed`
(`address.help` says why), `invalid`, `confirm_needed`, `backup_failed`
(the team wasn't removed and runs as before) and `busy`. All changes are
in the main server's audit log.

**Who.** Admins of the main server's team look after the others, and an
admin key of it may do everything but remove. That gives them no account
in the others and nothing people write there. A team's admins run their
team only, and don't learn that there are others.

**The first admin.** `setup_link` is `<team>/join/<setup token>`, and works
once, for 7 days. `GET /v1/public/join/{token}` answers `{kind: "setup",
name, server, registration: "setup", app_link}`; registering with the
token as `invite` (or `setup_token`) makes that account the admin.

Client actions: `hosting_teams`, `hosting_list`, `hosting_new`,
`hosting_do`, `hosting_remove`.

## Tools down (`tools_down`)
A server admin (Master Smith) stops all agent and automated work on the
whole server at once, for an emergency, and everyone on the team is told.
It holds until a server admin lifts it, also across restarts. Stopping one
space's workflows is a smaller thing
([Standing work](workflows.md#standing-work-workflowsstanding)).

| Route | |
|---|---|
| `GET /v1/tools-down` | `{on, rev, message, by, since, edited_by, edited_at, lifted_by?, lifted_at?, can_change, paused_runs?, not_stopped?}` for anyone signed in; the last two for server admins |
| `POST /v1/admin/tools-down {message?}` | gives the order. While it holds, giving it again pauses whatever still runs |
| `PUT /v1/admin/tools-down {message}` | rewords the notice while it holds; `""` for the standard words |
| `POST /v1/admin/tools-down/lift {resume?: true}` | lifts it; answers as above with `resumed_runs` |
| `GET /v1/events?…&tools_down=<rev>` | every answer carries `tools_down` (as the first row, without the admin's part); with a `rev` other than the server's it answers at once |

`message` is at most 2,000 characters, and empty means the standard words,
which an app says in its reader's language. An agent never gives or lifts
the order, even as a server admin. An admin key can give it and reword the
notice, but lifting takes a person with a fresh password (`reauth`).

**What stops**

- Runs that are queued, running or waiting for an answer are paused; their
  nodes hold them as any paused run. No run starts, goes on or finishes,
  whoever asks. Turns in T3 Code threads are asked to stop there;
  `not_stopped` lists the ones that didn't confirm.
- Agents' events are refused, and so are those of devices the server signs
  for (integrations, connectors, space hooks, bot apps). The error starts
  `forbidden: tools down`. Over HTTP an integration's or bot app's token,
  and a space hook, get 503 with `code: tools_down` and `Retry-After`;
  reading still works.
- Workflows, standing work, automatic routing, the server's AI, the Scribe,
  meeting notes by AI, sprints on a schedule, merge queues and merges set to
  happen when ready, deliveries to outside automations, and agents'
  scheduled messages.
- An MCP connection only reads.

**What goes on:** people's own writing and their scheduled messages,
bridges, reminders, calendars, backups, and what comes in from forges, mail
and project tools.

**The notice** comes with every answer to `/v1/events`, for an app to show
on top of everything; as a direct message from `@furnace`, edited when the
notice is reworded and answered when the order is lifted; and through each
person's messaging channels. Accounts made from a community's join link
aren't told.

**Lifting** puts the runs the order paused back in their queues, or with
`resume: false` leaves them paused, to be resumed one by one. Runs someone
paused before stay paused. What happened meanwhile starts no workflow, and
a schedule's time that passed isn't made up for. Turns stopped in T3 Code
aren't started again.

**Limits.** A node hears of the order on its next sync, seconds later when
connected; what an agent did before that stays done, and a node that is
offline hears when it is back. Work people run in other programs, and runs
in spaces another company's server hosts, aren't this server's to stop: its
own agents' events there are refused, and its clients show their runs as
paused.

Client actions: `tools_down` (`cached: true` for what the last sync said),
`tools_down_order`, `tools_down_notice`, `tools_down_lift`; `sync` answers
`tools_down_changed`.

## Accounts limited to areas (`access.areas`)

A server admin limits what a member can use, for support staff and others
who don't build the product. Every other account keeps the access it has.
Limits are kept in the server's database, so each team with its own server
has its own.

| Area | What it opens |
|---|---|
| `calendar` | the team's calendars, bookings and meeting times |
| `support` | the support desks (Counters) the person is a member of, with their tickets, user forums (Forecourts) and daily reports |
| `community` | the public communities they are a member of, with their daily reports |

The ready-made choice `support_staff` is all three. Direct messages always
work, and so does the account itself (password, devices, status, saved
posts). The rest of the server is closed: other spaces, the list of open
spaces, the Library, team memory, tasks and planning, agents and runs, AI,
forges, connectors, workflows, voice and administration.

| Route | |
|---|---|
| `GET /v1/admin/access` | `{areas: [{id, name, about}], presets: [{id, name, about, areas}]}` |
| `GET /v1/admin/members?q=&id=&after=&limit=` | the server's accounts by handle: `{members: [{id, handle, name, admin, agent, disabled, areas, limited_by, limited_at}], total, next}`. `areas` is null without a limit; `q` is part of a handle or name; `limit` is 1 to 200 (50); `next` goes in `after` |
| `PUT /v1/admin/members/{id}/access {areas: [id] \| null, leave?: true}` | limits the account, or with null lifts its limit: `{id, areas, left}` |
| `GET /v1/events?…&access=<rev>` | every answer carries `access: {rev, areas, spaces}`, the asker's own; with a `rev` other than the server's it answers at once. Without a limit `rev` is 0 and `areas` null; `spaces` are the only ones a limited account's app should still hold. `GET /v1/me` has it too |

An admin key can read these and take access away. Giving an account more
than it has is for a person with a fresh password: a key gets 403 with
`code: needs_person`. Server admins and agents can't be limited, and a
limited account can't be made an admin.

**Nobody is left half limited.** While the person is in spaces the areas
don't open, nothing changes and the answer is 409 `{code: in_other_spaces,
spaces: [{id, name, kind, blocked}], can_leave}`; `name` is null for a
private space the admin isn't in. With `leave: true` they are taken out of
those spaces in the same step, by `member_remove` events that `@furnace`
signs, also where it isn't a member. That can't be done, and nothing
changes, while a space is `blocked`: `only_owner` (someone else has to
become an owner first) or `shared` (with another company's server; take the
person out there). Lifting a limit doesn't put anyone back in a space.

**When a limit is set** it holds at once, for every session and device:

- A request outside the areas gets 403 with `code: outside_areas`, also one
  that was already waiting for its answer. The person leaves voice rooms,
  and streams of those end.
- Their own app deletes what it kept from the spaces they left the next
  time it reaches the server, which is at once when it is running.
- Integration tokens, connectors (MCP), bot apps and workflows that act for
  them, and MCP servers signed in to by them, stop until the limit is lifted. A calendar link works with
  `calendar`.
- Nobody can add them to a space outside their areas, admins included; the
  database refuses it.

**Closed by default.** The server keeps a list of the requests each area
opens and of the kinds of events a limited account may send. Whatever isn't
on it is refused, so a new request or kind of event stays closed until
someone opens it; the build's tests fail until it is named either way.

**Invites.** `areas` in `POST /v1/invites`, `/v1/invites/link` and
`/v1/admin/invites` (server admins) limits the accounts made with the
invite, from their first moment. An account that exists already keeps its
access when it accepts one.

**When support needs a developer**, add the developer to the support desk's
space: they answer in the ticket's thread, which customers don't see. Or
write to them directly. Someone with full access can turn a ticket into a
post in a team space (`ticket_escalate`).

**Limits.** Someone limited still sees the names of everyone on the server.
They see everything in the desk's own space, so keep that for support. An
agent in that space answers them with what the agent itself may read. A
device that never comes online again keeps what it had. While anyone can
register, a limited person can make a second account.

Client actions: `access`, `access_members`, `access_set`; `invite`,
`invites_send` and `invite_link` take `areas`; `status` answers `areas`, and
`sync` `access_changed`.

## Hidden servers (`server.hidden`)

With the setting `hidden` on (or `--hidden`; off by default) a server is
announced and listed nowhere; whoever has its address or an invite reaches
it as before. It applies at once, both ways. While it is on:

- `POST /v1/dht` answers 404, and what the server asks other nodes carries
  no `from`. When it is turned on, the server stores one last company record
  with the nodes it knows, whose only endpoint is `https://hidden.invalid`
  and which ends within a minute, and names itself to them once by that
  address, so older copies go. No signpost is published;
- the profile at the hub has `listed: false` and no `record`, and its
  communities and apps are taken off;
- `GET /v1/public/communities`, `/v1/public/apps` and `/v1/public/directory`
  answer an empty list and `hidden: true` to anyone not signed in, and
  `/v1/public/teams` leaves the server out;
- the Flux announcement is deleted (NIP-09), and the furnace's Nostr profile
  has no `website`;
- Bonjour says goodbye, and every answer has `X-Robots-Tag: noindex,
  nofollow, noarchive`.

`/.well-known/blastfurnace` and `GET /v1/company` still answer, because
signing in needs them. What hiding can't do:
[SECURITY.md](../SECURITY.md#hidden-servers).

## Hidden admins (`accounts.hidden`)

A server admin (Master Smith) can hide their own account from the rest of
the team. Nobody can hide someone else's, and it ends when they stop being
a server admin.

| Route | |
|---|---|
| `GET /v1/account/hidden` | `{hidden, can_hide, unlisted_admins, signs_in_as?, shown_as?: {handle, name}}` for anyone signed in; the last two while you are hidden |
| `PUT /v1/account/hidden {hidden}` | hides your account or shows it again; a person, on their own device |

While an account is hidden, the server keeps its handle, name and picture
aside and uses a stand-in everywhere: the name "Server admin", the handle
`server-admin` (`server-admin-2` for a second one, and so on) and no
picture. So posts and comments, old and new, notifications, mail, exports,
bridges and other servers all say "Server admin". `GET /v1/directory` adds
`hidden: {accounts, named}`: the ids of hidden accounts, for apps to leave
out of their lists, and whether the names given are the real ones, as they
are for server admins. The handle is the stand-in's for everyone, so a
mention means the same person on every device. `GET /v1/status` leaves
hidden accounts out for everyone but server admins, and the directory
doesn't give the names of their devices.

What stays visible, so nobody is misled about who can read their messages:

- `unlisted_admins` tells everyone how many admins aren't listed. The
  client action `account_hidden {space}` adds how many are in that space
  (`unlisted_here`), as `unlisted_admins` does in
  `GET /v1/view/space/{space}/members`. Apps show it with the members.
- Direct messages and encrypted spaces list everyone in them, the admin as
  "Server admin".
- `@server-admin` reaches the admin.
- The signed log keeps the account's id, so someone who noted it down
  before can still tell whose it is. Names already written in a post,
  exported, mailed or notified stay there. Another server learns of the
  change when it is next sent something of the account's.
- The audit log records `account_hidden` and `account_shown`.

The admin signs in with their own handle as before; the stand-in's handle
signs nobody in. Neither handle can be taken by someone else. An app from
before this feature shows the stand-in in its lists.

With several teams on one server (`hosting`), hiding is each team's own:
someone who runs two teams hides in each. The list of teams, a team's
sign-in and invites, and what the first team's admins see of the others name
nobody, or the stand-in. `GET /v1/admin/members` gives server admins the real
name, with `hidden: true`.

`GET /v1/events?…&directory=<version>` answers at once when the directory's
version is another one, so waiting apps change the name right away; `sync`
answers `people_changed`.

Client actions: `account_hidden`, `account_hide`; `people` and `members`
leave hidden accounts out, and mark them `hidden: true` for server admins.

## The dashboard (`dashboard`)

`GET /v1/admin/dashboard` answers a server admin, an admin key or a
read-only dashboard session with one document, made from the same
measurements as `/v1/admin/health`. It is cheap enough to ask for every 10
seconds. `null` means the server can't measure that or keeps no record of
it, never zero. Times are Unix milliseconds.

| Member | |
|---|---|
| `format`, `at` | `1`; when it was made |
| `state` | `ok`, `warn` or `critical`: the level of the worst alert |
| `alerts` | `[{level: ok\|warn\|critical, code, message, link}]`, worst first; one `ok` entry (`all_well`) when there is nothing to say. `link` is a section of the page, such as `#queues`, or null |
| `server` | `{name, version, protocol, public_url, uptime_seconds, memory_peak_bytes, cpu_seconds}` |
| `storage` | `{data_bytes, database_bytes, log_bytes, disk_free_bytes, key, backup}`, the sizes at most a minute old. `key` is `{place: data\|env\|file\|keychain\|systemd\|aws-kms\|gcp-kms\|azure-kms, beside_database}` (null when it can't be told), or null; `backup` is `{made_at, checked_at}`, from `blastfurnace-server backup` |
| `network` | `{listeners: [url] or null, certificates: [{name, expires_at, days_left}], tailscale: {on, wanted} or null, bonjour: {on, wanted} or null, discovery_peers}` |
| `counts` | `{people, agents, devices: {total, active_24h}, spaces: {total}}` |
| `events` | `{last_hour, last_24h}` |
| `runs` | `{queued, running, failed_24h, by_state: {state: n}}` |
| `queues` | `[{id, label, waiting, failed_24h, oldest_at}]` for `push`, `email`, `channels`, `webhooks` (bot app deliveries), `schedules`, `federation`, `teams`, `buzz`. Push wake-ups aren't queued, so `push` has `devices` and `last_at` instead |
| `connectors` | `{total, failing, ai_apps, items: [{kind, label, name, state: ok\|error\|sign_in\|pending\|off, last_success_at, error: {code, message} or null}]}`: at most 100 items, those with problems first; `ai_apps` counts people's Claude and ChatGPT connectors |
| `federation` | `{on, peers: [{domain, spaces, state: ok\|error\|pending, last_sync_at, waiting, error}]}` |
| `ai` | `{on, provider, model, month_start, spend: [{currency, amount}], tokens_in, tokens_out, unpriced_calls}` for this calendar month (UTC) |
| `audit` | `{entries, intact, checked_at, recent: [{seq, at, actor, action}]}`: the chain is checked again every 10 minutes |
| `problems` | `{errors_1h, warnings_1h}` in the server's log |
| `history` | `{step_ms, hours, samples: [{at, events, people, runs_done, runs_failed, problems, waiting, data_bytes, disk_free_bytes}]}`: an hour each for 7 days, oldest first. An hour the server wasn't running for is missing. Left out with `?history=false` |
| `viewer` | `{read_only, expires_at}`: how this request was signed in |

It never has secrets, message text or customers' data in it. A stored
error can quote any of those, so errors of connectors and partners are one
of `sign_in`, `unreachable`, `rate_limited`, `not_found`, `their_error` and
`failed` with fixed words, and audit entries come without their details
(`actor` is null when it isn't an account here). Readers ignore members
they don't know; new ones may be added.

Alert codes: `disk_low`, `key_beside_database` (the database key is in the
data folder), `backup_unchecked` (backups are made, and none was checked
in 30 days), `certificate_expiring`, `certificate_expired`,
`certificate_unreadable`, `tailscale_down`, `audit_broken`, `runs_failed`,
`queue_stuck` (something due has waited 15 minutes; critical after 2
hours), `queue_failed`, `connector_failing`, `connector_signed_out`,
`federation_failing`, `log_problems`, `all_well`.

### The page, and showing it in an app

The server draws the document itself at `/dashboard`. An admin signs in
there with the browser's own device key, as in the web client, and can
also change settings, make an invite, sync federation and revoke admin
keys, through the same routes as any app. The setting `dashboard_page`
(on) turns the page, its links and their sessions off; the API stays.

An app has two ways to show it:

- **Draw it natively** from `admin_dashboard`.
- **Open the page in a web view.** Ask for a link with `dashboard_link
  {embed: true}` and open its `url`:
  `<server>/dashboard?embed=1#link=<code>`. `embed=1` hides the page's own
  header. The page must be a web view's main page; it refuses to be framed.

A link works once, within 60 seconds. Its code is in the URL's fragment,
which is never sent to a server, so it reaches no log. The page takes it
out of the address, exchanges it at `POST /v1/dashboard/session` and gets
a token (`bfdash_…`) that can `GET /v1/admin/dashboard` and nothing else.
The session lasts 8 hours at most (15 minutes idle), and ends sooner when the admin loses the
role, signs out where the link was made, changes their password or turns
the page off, or when the server restarts. The page then says the view has
ended: the app asks for a new link. Only a person makes links: admin keys
and agents are refused, and `dashboard_link` isn't offered over MCP.

## Resource budgets (`quotas`)

Each account, agent and integration token, and the server as a whole,
has budgets, so one of them can't crowd out the rest. Server settings
(group Budgets) hold the defaults; a server admin can give one subject
its own value. 0 is no cap.

| Key | Default | Counts |
| --- | --- | --- |
| `writes_per_minute` | 3000 | events one person sends (`POST /v1/events`) |
| `agent_writes_per_minute` | 6000 | events one agent account sends |
| `integration_writes_per_minute` | 60 | REST writes and hook deliveries of one integration token |
| `storage_gb` | 50 | files one account uploaded that the server keeps |
| `server_storage_gb` | 0 | every file on the server (settings only) |
| `agent_runs_per_day` | 0 | runs one agent starts in 24 hours (a `run_set` for a new run) |
| `agent_run_minutes_per_day` | 0 | minutes one agent's runs ran in 24 hours |

- `GET /v1/admin/quotas?subject=` → `{defaults, set, limits, used,
  server_storage_bytes}`: anyone for themselves, server admins for any
  subject.
- `PUT /v1/admin/quotas {subject, key, value}` (server admins, fresh
  password): `value: null` goes back to the default. Audited as
  `quota_set`.

Over a budget the answer is 429 (`slow down: quota: …`), or 413 for
files (`too large: quota: …`), with `code: "quota_exceeded"`. A batch of
events counts as many writes as it holds and is refused whole.
