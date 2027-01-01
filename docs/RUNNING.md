# Running Blastfurnace

New here? Start with a quick start for [macOS](quickstart/macos.md),
[Linux](quickstart/linux.md) or [Docker](quickstart/docker.md). The
references, generated from the code, list the server's
[HTTP routes](reference/http-api.md), the [client actions](reference/actions.md)
(the CLI's commands) and the [MCP tools](reference/mcp.md).

## Server

### With Homebrew (macOS and Linux)

```bash
brew install richardnorthcott/tap/blastfurnace
```

```bash
brew services start blastfurnace
```

The server then starts at login on 127.0.0.1:8640, keeping its data in
`$(brew --prefix)/var/blastfurnace` and its log in
`$(brew --prefix)/var/log/blastfurnace.log`. The formula is
`packaging/homebrew/blastfurnace.rb`.

### From source

```bash
cargo build --release -j2 -p blastfurnace-server
```

```bash
./target/release/blastfurnace-server --data /var/lib/blastfurnace serve \
  --listen 0.0.0.0:443 --tls-cert fullchain.pem --tls-key privkey.pem \
  --public-url https://blastfurnace.example.com --name "Example"
```

- The first start creates the database key at `<data>/db.key`. That is fine
  for trying it out; for real use keep it somewhere else
  ([The database key](#the-database-key)) and make
  [backups](#backups) with a key of their own.
- Add `--pq-only` once every client supports post-quantum key exchange
  (the client core does).
- Behind a TLS-terminating proxy, listen on loopback, or pass
  `--insecure-http` if the proxy is on another host.
- **Finish setup.** A new server has no admin, and registering first
  doesn't make one. Until an admin exists the server listens on loopback
  only: Tailscale, `--https-listen`, Bonjour and a non-loopback `--listen`
  wait (a non-loopback `--listen` answers on `127.0.0.1` at its port
  meanwhile), and every registration is refused with `setup_required`.
  The log says so. Make the admin one of two ways, on the server's machine:
  - `blastfurnace-server --data <data> admin create --handle me --name "Me"`
    (password from `BLASTFURNACE_PASSWORD` or the first line of stdin), or
  - register with the **setup token**: at each start without an admin the
    server prints a single-use token (`bfsetup_…`, 24 hours) to its console
    and writes it to `<data>/setup-token`, readable by its owner only.
    `blastfurnace register server=http://127.0.0.1:8640 handle=me name="Me"
    setup_token="$(cat <data>/setup-token)"`, or paste it into an app where it
    asks for an invite. `blastfurnace-server --data <data> setup-token`
    makes a new one without a restart.

  Whichever comes first wins: the token is spent and its file deleted, and
  the waiting listeners start within seconds, with no restart. After that,
  people join with invite codes. To let anyone who can reach the server
  make an account, with no invite and nobody's OK, set "New accounts" to
  "Anyone" in the settings (it applies at once), or start with
  `--open-registration`. They can then read and join every workspace that
  isn't only for invited people. `blastfurnace-server admin grant --handle …` makes another admin.
- `--memory-vault <folder>` and `--library-vault <folder>` keep the
  team's memory and the Library as plain Markdown files in that folder
  (an Obsidian vault, say) instead of in the encrypted database.
- `blastfurnace-server serve --help` lists every option.

### Reaching it from other machines

- **Tailscale (on by default).** On a machine on a Tailscale network, the
  server also listens on its Tailscale address with HTTPS, using the
  `*.ts.net` certificate `tailscale cert` fetches from Let's Encrypt, and
  takes `https://NAME.TAILNET.ts.net:8640` as its public URL unless it has
  another. See [Tailscale](#tailscale).
- **The web.** With a certificate for a public name,
  `--https-listen 0.0.0.0:443 --tls-cert … --tls-key …` adds an HTTPS
  listener for everyone while `--listen` stays on loopback, and becomes the
  public URL unless `--public-url` says otherwise.
- **The web, with a certificate it keeps itself.** Point the name at the
  server, open port 443, and give
  `--https-listen 0.0.0.0:443 --acme-domain chat.example.com
  --acme-email you@example.com --acme-agree-tos`. The server gets a free
  certificate from Let's Encrypt, proving it holds the name on port 443
  itself (TLS-ALPN-01; port 80 isn't needed), keeps it and its key in the
  encrypted database, and renews it two thirds into its life (about 30
  days before it runs out) without a restart. `--acme-agree-tos` says you
  accept Let's Encrypt's subscriber agreement
  (https://letsencrypt.org/repository/). Repeat `--acme-domain` for more
  names (up to 10; no wildcards). Until the first certificate arrives it
  serves a self-signed one. A failed attempt is tried again after 1, 2,
  4 … hours (at most 12), and server admins get a direct message from
  @furnace at the first failure and again 14 and 7 days before the
  certificate runs out. `GET /v1/admin/certificate` shows where it stands.
  Try it first with `--acme-staging` (Let's Encrypt's test server, whose
  certificates browsers don't trust); `--acme-directory URL` (and
  `--acme-root FILE` for a test CA such as Pebble) picks another
  authority. Not for a server behind a proxy (`--insecure-http`) or one
  given `--tls-cert`; Syrup keeps its own certificates.
- **The local network.** The server announces itself with Bonjour (mDNS)
  as `_blastfurnace._tcp`, so apps list it under nearby servers. On Linux
  this needs UDP port 5353 open; `--no-bonjour` turns it off. The
  announcement carries the public URL, so devices on the network still
  need a way to reach that address (Tailscale, or a public name).
- **Hidden.** The setting "Hidden server", or `--hidden`, keeps the server
  from being announced or listed anywhere, so people need its address or an
  invite. It is off by default, applies at once, and a team on a shared
  server sets its own. What it can't hide:
  [SECURITY.md](SECURITY.md#hidden-servers).

### Tailscale

Tailscale is a private network between your own machines, phones and
agents. With it nobody else can reach the server at all, and there is no
port to open, no domain to buy and no certificate to look after.

**On the server's machine.** Install Tailscale and connect it. In its admin
console, on the DNS page, turn on MagicDNS and HTTPS certificates. That's
all: the server notices within a few minutes, without a restart, and does
so again when Tailscale starts later than it (after a reboot), reconnects,
or gives the machine another name or address. The certificate is kept in
`<data>/tls` and fetched again every day. A certificate names the machine
in Let's Encrypt's public logs, so give it a name you don't mind others
reading. `--tailscale on` makes the server refuse to start when this can't
work, `off` turns it off, and `--tailscale-port 443` picks another port.

**A public address and Tailscale at once.** With both, invites, pairing
codes and connector addresses can be made for either one: `via: public` or
`via: tailscale` in `invites_send`, `invite_link`, `pair_start` and
`connector_url`. An app that signed in by one goes on by the other when its
own stops answering, and `reach_use {via: tailscale}` keeps a device to
Tailscale alone. `reach` lists the addresses, and tells an admin what to do
when Tailscale isn't working.

**Who can use it**

| Who | Over Tailscale |
| --- | --- |
| Team members | Yes, once they are in your tailnet, or you [share the server's machine](https://tailscale.com/docs/features/sharing) with them. An invite says they need Tailscale first |
| Phones and tablets | Yes, with Tailscale's app connected |
| Widgets and watch apps | Through the phone: they have no Tailscale of their own |
| Agents and workers on your machines, and containers with Tailscale in them | Yes |
| Agents that run in their maker's cloud (Claude and ChatGPT connectors, Grok Bot) | No. They need a public address |
| Webhooks from GitHub, Slack and other services | No. They need a public address |

People in a community who joined by its link aren't told the tailnet
address.

**Waking agents on your tailnet.** The server doesn't call private
addresses until an admin allows them. For an agent whose webhook is on the
tailnet, add its machine's full name (`agent.TAILNET.ts.net`) to
"Private hosts webhooks may reach", described next. Adding the ranges
`100.64.0.0/10, fd7a:115c:a1e0::/48` allows the whole tailnet instead.

**A public address through Tailscale.** Where something outside must get
in, [Tailscale Funnel](https://tailscale.com/docs/features/tailscale-funnel)
gives the machine a public name on port 443, 8443 or 10000. It puts the
server on the open internet, so treat it like any public server.

**Passkeys** belong to the server's public address. When that isn't the
Tailscale one, sign in with a password or by pairing over Tailscale.

**Limits of Tailscale's own.** Its access rules can keep a member's device
from reaching port 8640; allow it there. A machine with a tag can't be
shared with people outside your tailnet, and can't use a machine others
shared. Tailscale's plans limit how many people a tailnet has, and its free
plan is for personal use: see [its prices](https://tailscale.com/pricing).

### Webhooks to your own network

Forges (Gitea, GitLab and others), calendars, Radicle seeds, T3 Code and
remote MCP servers that people connect to a space, app webhooks, integration subscriptions (n8n, Zapier), community and Counter `notify_url`s and workflow
`call_url` steps reach only public internet addresses over `https://`:
anyone can make a space, an app or a community, so the server never sends
into its own network for them. To let them reach a service on your
network (a Gitea, an automation server, a mailer), list it in the admin setting
`outbound_lan_allow` (Settings ▸ Network ▸ "Private hosts webhooks may
reach", or `PUT /v1/admin/settings {"values": {"outbound_lan_allow":
"10.20.0.0/16, n8n.lan:5678, 192.168.1.20"}}`): host names, addresses,
`host:port` (`[v6]:port`) and address ranges (CIDR, at most /8 wide for
IPv4, /7 for IPv6), up to 100, separated by commas. It is empty by
default. A host listed by name or address, or an address written in a
listed range, may also use plain `http://`; a name that only resolves into
a listed range still needs `https://`, and so do workflow `call_url` steps. Everything else private stays
refused. Changes apply at once and go in the audit log
(`setting_changed`). Federation partners on your network are listed in
federation `hosts` instead.

Accounts from the command line (the password comes from
`BLASTFURNACE_PASSWORD` or the first line of standard input):

```bash
blastfurnace-server --data /var/lib/blastfurnace user add --handle aiko --name "Aiko Tanaka" --admin
```

```bash
blastfurnace-server --data /var/lib/blastfurnace invite
```

```bash
blastfurnace-server --data /var/lib/blastfurnace audit-verify
```

### Letting people in

Besides one-time codes, admins can invite by mail or link, and let some
people register by themselves. Mailed codes and invitations need the email
channel ([Messaging channels](#messaging-channels-tuyeres)): an SMTP relay's
send address and a from address; project mail isn't needed. Until then
`signin.email` isn't offered, and invites come back as links.

```bash
blastfurnace invite send ken@example.com mei@example.com --spaces s_… --note "See you there" --add-furnace
blastfurnace invite link --spaces s_… --days 7 --uses 20
blastfurnace invite list
blastfurnace invite revoke iv_…
```

The page an invite link opens offers to open it in an app that's
installed, and the command line. To suggest the app your team uses to
people who have none yet, set "App for newcomers" and "Where to get it"
in the server's settings (`newcomer_app_name`, `newcomer_app_url`, an
https address).

Who may register without an invite (nobody, until you say so): addresses at
your own mail domains, and people in a Git organization or with write
access to a repository.

```bash
blastfurnace signup_settings domains='["example.com"]'
blastfurnace signup_settings git='[{"url":"https://git.example.com","kind":"gitea","orgs":["studio"]}]'
```

List only domains whose every mailbox you would let in, never a public mail
provider. A Git host on your own network must also be in
`outbound_lan_allow` ([Webhooks to your own network](#webhooks-to-your-own-network)).
Put `{"server": "https://blastfurnace.example.com"}` in
`.blastfurnace.json` in a repository, and people find the server by the
repository's address.

### More server commands

```bash
blastfurnace-server --data /var/lib/blastfurnace settings list
blastfurnace-server --data /var/lib/blastfurnace settings reset https_listen
```

`settings list` shows what admins saved from an app (Settings in Smithy,
the admin page); `settings reset KEY` puts one back to its default, for a
setting that stops the server from working. Stop the server first; it
applies at the next start and is written to the audit log. A saved
`https_listen` without a certificate given at start no longer stops the
server: it starts without that address and says why in its log.

```bash
blastfurnace-server --data /var/lib/blastfurnace serve … --dht-peer https://blastfurnace.other.example
```

`--signpost` also publishes a signpost to this server on BitTorrent's
public DHT (it makes the address public, so it's off by default), and
`--signpost-key <hex>` finds Blastfurnace nodes through someone else's.

```bash
blastfurnace-server --data /var/lib/blastfurnace anchor --chain bch --command /usr/local/bin/bch-op-return --every 60
```

`anchor --now` batches the waiting threads and runs the command at once;
`--explorer` gives a transaction link (with `{txid}`) for a chain without
a built-in one.

The command gets `BLASTFURNACE_ANCHOR_HEX` (45 bytes: `BLASTFURNACE1` and
the root), `BLASTFURNACE_ANCHOR_ROOT`, `BLASTFURNACE_ANCHOR_CHAIN`,
`BLASTFURNACE_ANCHOR_NETWORK` and `BLASTFURNACE_ANCHOR_REQUEST_ID` (the
same for every try of one publication), and prints the transaction id;
the receipt is then `submitted`. It may run for 2 minutes; when it runs
over or prints no id, nothing is sent again until you look:
`anchor --resolve REQUEST_ID` sends it again, or `--resolve REQUEST_ID
--txid TXID` records the transaction you found. A failure is retried
after 1, 2, 4… minutes, and after 8 tries the receipt is `failed` and the
batches go into the next publication. A `--check-command` gets
`BLASTFURNACE_ANCHOR_TXID` too and prints the evidence that the
transaction is in a block (spec §11.5), exits 1 while it isn't, or 2
when it can't tell. The server checks that evidence itself before
calling a receipt `confirmed`, then `finalized` after `--finality`
confirmations (6 on BCH, 1 on Algorand unless set). Without a check
command, receipts stay `submitted` with confirmation `unknown`.

Before its first start after an upgrade from 0.9, the server copies its
database beside itself (`server.db.pre-receipts`) and gives each older
batch a receipt from its old columns; its network wasn't recorded, so
it is `unknown` and flagged for review.

`anchor --revoke-key KEY_ID --reason compromised` marks one of the
server's past federation keys revoked in its identity record
(`GET /v1/server/identity`); every key and rotation stays listed.

Bitcoin Cash, hourly, is the default. Algorand is the fast, inexpensive
option (every 5 minutes), alone (`--chain algorand --every 5`) or as a
second chain beside BCH:

```bash
blastfurnace-server --data /var/lib/blastfurnace anchor --multi-chain on \
  --second-chain algorand --second-every 5 \
  --second-command /usr/local/bin/algorand-note --second-check-command /usr/local/bin/algorand-proof
```

Algorand needs no program: the server publishes through an algod node
with an account whose key it keeps in a file.

```bash
blastfurnace-server anchor --algorand-new-key /var/lib/blastfurnace/algorand.key
blastfurnace-server --data /var/lib/blastfurnace anchor --multi-chain on \
  --second-network testnet --algod https://testnet-api.4160.nodely.dev \
  --algorand-key-file /var/lib/blastfurnace/algorand.key
```

The first prints the account's address (the key file is made 0600); fund
it before anchoring. Each publication is a zero payment to itself with
the 45 bytes as its note; its lease is the hash of the request id, so the
network refuses a second copy. `GET /v1/admin/anchor` (Settings ▸
Anchoring) shows the address, its balance and whether it is funded;
`BLASTFURNACE_ALGOD_TOKEN` is sent to nodes that want one.

Each chain writes on its own schedule, and only when something is new;
the hourly BCH anchor covers every batch since its last one. The wallet
for each chain is yours to fund: at the minimum fees, Algorand every 5
minutes is about 8.6 ALGO a month and BCH hourly about 0.002 BCH.

```bash
blastfurnace-server --data /var/lib/blastfurnace logs --retention 90 --escrow frontierstack-escrow.json
```

`logs` alone lists the encrypted logs; `logs --read <name>` reads one.

```bash
blastfurnace-server --data /var/lib/blastfurnace ai --provider claude
```

For an AI on the server's own machine, such as Ollama (port 11434) or
LM Studio (port 1234), pick `custom` and give its port alone; it is kept
as `http://127.0.0.1:<port>/v1`. Give `--endpoint` instead for any other
OpenAI-compatible address. Without `--model` the first model it offers is
used; apps list them with `server_ai_models`. If what listens on that port
passes prompts on to a service on the internet, add `--relays true` (or
`relays: true` in `set_server_ai`), so spaces that allow only models on
this machine don't use it.

```bash
blastfurnace-server --data /var/lib/blastfurnace ai --provider custom --port 11434 --model llama3.3
```

Or use Claude Code or Codex, signed in on the server's Mac (`claude auth
login`, `codex login`), as a model with no tools: `--provider claude-code`
or `--provider codex`. The server runs the app as the user it runs as, so
sign in as that user. It looks in `~/.local/bin`, `~/.claude/local`,
`/opt/homebrew/bin` and `/usr/local/bin`, after any folders in
`BLASTFURNACE_AI_PATH`.

```bash
blastfurnace-server --data /var/lib/blastfurnace ai --provider claude-code --model sonnet
```

Every other provider takes an API key: `openai`, `anthropic`, `google`,
`xai`, `deepseek`, `openrouter`, `mistral`, `groq` and 22 more, in
FrontierStack's order (`server_ai_providers` lists them; ids match
FrontierStack's and KeyRotate's). `custom` is any OpenAI-compatible
server, such as Ollama, at `--endpoint`.

Translation uses the same provider and key with its small, cheap model
(Claude Haiku, GPT Luna, Gemini Flash-Lite), or the model set above where
the server knows no small one. An admin chooses another in an app, or with
`set_translate_ai`: `model` alone for another model, `provider`, `key` and
`endpoint` for another service or a model on this machine, or `provider:
off` for none. `translate_ai` shows what is used.

```bash
BLASTFURNACE_AI_KEY=… blastfurnace-server --data /var/lib/blastfurnace ai --provider groq --key
```

Members can ask the server's AI directly (`ai_complete`, 60 answers an
hour each), so an app without an AI of its own, such as the App Store
Smithy, can use the plan or key you set. It goes on Spend and in the
encrypted log, and passes the secret firewall both ways.

Workers run agents on people's own machines with their own subscriptions.
**On Linux, install bubblewrap first** (`sudo apt install bubblewrap`, or
`sudo dnf install bubblewrap`). Without it a Linux worker refuses every run
and says so, unless a server admin allows a weaker level
([Isolation for agent runs](#isolation-for-agent-runs)). macOS needs
nothing more.

```bash
blastfurnace worker name="Build Mac" runner=claude-code command='claude -p'
```

```bash
blastfurnace worker name="Build Mac" runner=codex command='codex exec'
```

The worker takes the runs your own account asks for, in any space. To take
everyone's in a space, name it: `space=s_…` (several, separated by
commas). Anyone can add your account to a space of theirs, so it never
does so by itself. Two more things are yours alone to say, whatever a
server or a space's admin asks:

- `credentials=ANTHROPIC_API_KEY,GITHUB_TOKEN`: the variables of this
  machine an agent's policy may name. None otherwise, except those an ACP
  agent's own `env` lists. A run can't see the sign-in in this machine's
  keychain or home folder. For Claude Code on a Claude plan, make a token
  with `claude setup-token` (it lasts a year), put it in
  `CLAUDE_CODE_OAUTH_TOKEN` where the worker starts, and name that variable
  here and in the agent's policy. The run holds the token while it works.
- `min_isolation=none|account|process|container|vm`: the weakest isolation
  it accepts (`account` otherwise). A machine that can't keep runs apart
  needs `min_isolation=none` here as well as the server's `allow_none`.
- `whole_machine=on`, for a machine with nothing on it but agents: where
  the server and the agent's policy allow `none`, runs get the whole
  machine, though it could keep them apart. Every minimum still holds.

#### Coding agents over ACP

Agents that speak the [Agent Client Protocol](https://agentclientprotocol.com)
run as ACP Apprentices: the worker talks to them over stdio, shows their
plan and tool calls as the run's steps, serves their file and terminal
requests inside the run's folder, and asks on the run's post before an
edit or a command. List them in `acp.json` in the CLI's library folder
(`~/Library/Application Support/Blastfurnace CLI/acp.json` on macOS,
`~/.local/share/blastfurnace/acp.json` elsewhere, or `BLASTFURNACE_HOME`),
or give `acp_config=path`:

```json
{
  "agents": [
    {"name": "claude", "command": "npx", "args": ["-y", "@agentclientprotocol/claude-agent-acp"],
     "env": ["ANTHROPIC_API_KEY"], "handles": ["builder"], "options": {"mode": "default"}},
    {"name": "codex", "command": "npx", "args": ["-y", "@agentclientprotocol/codex-acp"], "env": ["OPENAI_API_KEY"],
     "vars": {"DEFAULT_AUTH_REQUEST": "{\"methodId\":\"api-key\"}", "CODEX_ACP_EXTERNAL_SANDBOX": "true"},
     "options": {"mode": "external-sandbox"}},
    {"name": "goose", "command": "goose", "args": ["acp"], "env": ["GOOSE_PROVIDER", "GOOSE_MODEL", "ANTHROPIC_API_KEY"]},
    {"name": "gemini", "command": "gemini", "args": ["--acp"], "env": ["GEMINI_API_KEY"]},
    {"name": "opencode", "command": "opencode", "args": ["acp"], "loopback": true}
  ],
  "repos": {"s_…": "/Users/aiko/src/osaka"}
}
```

```bash
blastfurnace worker name="Build Mac" acp=all
```

Notes:

- OpenCode starts a server of its own on localhost, so it needs
  `"loopback": true` to run with isolation on (macOS). Choose its model
  with `"model"`. It doesn't see your own OpenCode sign-in or settings
  inside a run: pass them by name in `env` (your provider's key, or
  `OPENCODE_CONFIG_CONTENT`), and list your provider's host in
  `BLASTFURNACE_AI_HOSTS` if a run is refused the network. OpenCode's own
  permission settings are its own; Blastfurnace enforces the run's policy.
- Claude Code and Codex don't speak ACP themselves; their adapters do.
  The ACP registry lists them as `claude-acp`
  (`@agentclientprotocol/claude-agent-acp`, which uses the Claude Agent
  SDK and your Claude Code sign-in or `ANTHROPIC_API_KEY`) and `codex-acp`
  (`@agentclientprotocol/codex-acp`); older releases were published as
  `@zed-industries/claude-code-acp` and `@zed-industries/codex-acp`. Goose
  (`goose acp`), Gemini CLI (`gemini --acp`) and OpenCode (`opencode acp`)
  speak it natively. Check each agent's own documentation for the
  current flag.
- Keep the two adapters' `options` and `vars` above. Claude Code's starts
  in Auto mode, where a model decides instead of asking on the run's post;
  `"mode": "default"` brings the questions back. From 1.0.3 the worker
  chooses an agent's `default` mode anyway when `acp.json` names no mode,
  so nodes set up from an older guide ask too. An isolated Codex sees no
  sign-in of yours, so it has to be told to use its key, and on Linux its
  own sandbox can't start inside the run's, so `external-sandbox` leaves
  the walls to Blastfurnace (tried on Linux with claude-agent-acp 0.120.1
  and codex-acp 2.18.0).
- With a local copy of the ACP registry's `registry.json` (`"registry":
  "/path/registry.json"`), an agent can name its registry id instead:
  `{"name": "claude", "registry": "claude-acp"}` fills in `npx -y
  <package>` for `npx` and `uvx` agents. Nothing is downloaded by
  Blastfurnace; `npx` and `uvx` fetch the adapter themselves the first
  time, so run each agent once by hand and sign it in.
- Only the variables named in `env` (and `vars`, set to fixed values)
  reach the agent, besides `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`,
  `TMPDIR`, `TERM`, `LANG` and `LC_ALL`.
- `repos` maps a space (its id, not its name) to the checkout its runs work from; an
  agent's own `cwd` wins. In a Git repository each run gets
  [a copy of its own](#a-working-copy-for-each-run). Without one, each run gets a private folder
  that is sealed into the encrypted log and shredded afterwards.
- A run goes to the agent whose `handles` include its Apprentice (or that
  is named like it); with `command` as well, the others run that command.
  `acp=goose,claude` offers only those agents.
- `permissions` sets `allow`, `ask` or `deny` by tool kind (`read`,
  `edit`, `delete`, `move`, `search`, `execute`, `think`, `fetch`,
  `switch_mode`, `other`, and `default`). Reads, searches and thinking go
  ahead; the rest ask on the run's post and are denied after
  `permission_timeout_secs` (600) with no answer.
- `acp_agents local=true` shows what the worker would offer.

#### Scion crews

[Scion](https://googlecloudplatform.github.io/scion/overview/) is Google's
open-source platform for teams of coding agents (Claude Code, Codex, Gemini
and others), each in a container, on your machine or on servers. A Scion
project can be an Apprentice: mention it, and the run starts one Scion
agent, the lead, which may start others. Each is a step on the run. The
lead's questions and its answer come to the post, and pausing or stopping
the run does the same to every agent it started.

Scion crews are off until a server admin allows them with
`isolation_set allow_scion=true`. Blastfurnace can't check how Scion keeps
its agents apart, so a Scion run would otherwise count as container
isolation on Scion's word alone. Until then, a run says so and starts
nothing in Scion.

1. In Scion, set the project up and check that `scion start` works in it.
   Then make an access token for that project:

   ```bash
   scion hub token create --project osaka --name blastfurnace --expires 90d --scopes \
   project:read,agent:create,agent:read,agent:list,agent:message,agent:lifecycle,inbox:read,template:read,template:list,harness_config:read,harness_config:list,skill:read,skill:list
   ```

2. Add the project to `acp.json`:

   ```json
   {"agents": [
     {"name": "crew", "title": "Osaka crew", "handles": ["crew"],
      "scion": {"hub": "https://scion.example.com", "harness": "claude"}}
   ]}
   ```

   `project` (an id or slug) is needed only with a token for more than one.
   `template` and `harness` choose what the lead starts from, `model` beside
   `scion` its model. `http://` works only for a hub on the same machine or
   on Tailscale.

3. Run the worker with the token in its environment:

   ```bash
   SCION_HUB_TOKEN=scion_pat_… blastfurnace worker name="Scion box" acp=crew
   ```

   `"token_env"` names another variable. The token goes to the hub only,
   never to an agent or a post.

Good to know:

- **What Scion's agents may do is set in Scion.** They don't ask before
  they use a tool, and this node can't check their containers. Each run says
  so. A policy with no network, or one that asks for a virtual machine,
  refuses the run, and a crew can't work on a lent AI.
- The ask and its thread go to Scion, where the project's other members can
  read them. The team's memory notes and skills don't.
- The agents work in the Scion project's own workspace. `repos` and working
  copies don't apply, so there is no patch on the post: have the project's
  template push a branch or open a pull request.
- When a run ends, its agents are suspended, not deleted, so you can look
  at them or carry on in Scion (`scion list`, `scion delete`). Stopping a
  run stops them.
- If the worker itself goes away in the middle of a run, the agents go on
  in Scion until you stop them there.
- Scion is before its 1.0 and may change. This was checked with its source
  of 26 December 2026 (`ddc7dc85`), on Docker with Claude Code.

**Scion's agents can read and post here too**, whoever started them. As an
admin of the space, connect them as an outside agent and keep the `token`
it shows once as a secret in Scion:

```bash
blastfurnace outside_agent_add space=s_… name="Scion" platform=mcp
printf %s "bfapp_…" | scion hub secret set --project SMITHY_TOKEN -
```

Then name the server in the template they start from
(`.scion/templates/<name>/scion-agent.yaml`) and run
`scion templates sync <name>`:

```yaml
schema_version: "1"
default_harness_config: claude
secrets:
  - key: SMITHY_TOKEN
mcp_servers:
  smithy:
    transport: streamable-http
    scope: global
    url: https://your-server.example/mcp
    headers:
      Authorization: "Bearer ${SMITHY_TOKEN}"
```

They act as that one agent, in that space, and may read and post like any
connected agent.

#### Docker Agent teams

[Docker Agent](https://docs.docker.com/ai/docker-agent/) (in Docker Desktop
4.63 and later, or `brew install docker-agent`; once called cagent) runs a
team of agents from one YAML file. To give work to a team from a post:

1. Make an Apprentice for the team and add it to the space, as for any agent.
2. On the machine that runs it, list the team in `acp.json`, named like the
   Apprentice:

   ```json
   {"agents": [{"name": "devteam", "docker_team": "/Users/aiko/teams/dev.yaml",
                "env": ["ANTHROPIC_API_KEY"], "cwd": "/Users/aiko/src/app"}]}
   ```

3. Start the worker: `blastfurnace worker name="Build Mac" acp=all`.

Then mention `@devteam` or start it from Forge Floor. The run's steps say
which member is doing what, edits and commands ask on the post, and what the
team changed comes back as a patch to review.

- `env` names the key of every AI model the team uses. A provider that isn't
  Anthropic, OpenAI, Google or Mistral also needs its host in
  `BLASTFURNACE_AI_HOSTS`.
- For a team in a registry, run `docker agent share pull myorg/team` first
  and give the file it saves. Read it before you use it: its `permissions:
  allow` rules let tools run without asking on the post. A new version comes
  only when you pull again.
- A kept-apart run reads that one file. On a Mac it may also open the
  file's folder, which shows the names of the files there but not what
  they hold, so keep the team file in a folder of its own. If it names others beside it
  (`instruction_file`, say), put their folder in `BLASTFURNACE_ISOLATION_READ`.
- Members started in the background can't ask: Docker Agent denies them what
  would need a yes.
- Not in a kept-apart run: tools that need Docker itself (`ref: docker:…`
  from Docker's MCP catalogue), Docker Model Runner on macOS, and members that are
  other coding programs (`harness:`) signed in under your own home folder.

The other way round, a team you run yourself with `docker agent run` can
read and post here. Sign the command line client in as the team's
Apprentice, in a folder of its own
(`BLASTFURNACE_HOME=/Users/aiko/teams/bf blastfurnace sign_in …`), and add
this to an agent in the team's file:

```yaml
toolsets:
  - type: mcp
    command: blastfurnace
    args: [mcp]
    env: {BLASTFURNACE_HOME: /Users/aiko/teams/bf}
    tools: [spaces, find, tree, post, comment]
```

Keep `tools` short: there are about 300, more than some AI models take. In a
run the team needs none of this; its answer is posted for it.

#### A working copy for each run

When the checkout is a Git repository, each run works in its own copy, on
its own branch (`blastfurnace/fix-the-login-test-5f0c1a2b`), and your
checkout stays as it is (feature `worktrees`). Nothing to set up. After
the run, the branch is in your repository:

```bash
git log main..blastfurnace/fix-the-login-test-5f0c1a2b
git merge blastfurnace/fix-the-login-test-5f0c1a2b
```

- A copy starts from the commit your checkout is at. **Changes you haven't
  committed aren't in it**, nor are files Git ignores (`.env`,
  `node_modules`).
- Changes the agent didn't commit stay in the copy: `runs` shows on the
  node where it is (`worktree.path`) and what's in it (`dirty`, `ahead`).
- The agent can't change the copy's Git settings or hooks (`git config`
  fails there). Don't run Git in a repository it made inside the copy: that
  one's settings are the agent's.
- Submodules are empty and Git LFS files are pointers in a copy.
- With isolation (the default) a copy is a full clone, so a large
  repository takes time and disk for each run.
- Remove a copy on the node. It's refused, saying what would be lost,
  while there's work in it that is nowhere else:

  ```bash
  blastfurnace worktree_remove run=r_…
  blastfurnace worktree_remove run=r_… discard=true   # loses that work
  ```

  Only a person can: on a worker signed in as an agent account this is
  refused, so sign the worker in as yourself, or let it tidy up.

`worktrees.json`, beside `acp.json`, changes how copies are made. All of it
is optional:

```json
{
  "repos": {"s_…": "/Users/aiko/src/osaka"},
  "tidy_after_days": 14,
  "by_repo": {
    "/Users/aiko/src/osaka": {
      "base": "main",
      "include": true,
      "setup": {"command": "npm ci", "timeout_secs": 600}
    }
  }
}
```

- `repos` gives a worker with `command=` checkouts too (an ACP agent's
  are in `acp.json`).
- `base` is `HEAD` (where your checkout is, the default), `default` (the
  repository's default branch) or a branch or tag.
- `tidy_after_days` lets the worker remove old copies with nothing to
  lose. Without it, copies stay until you remove them.
- `include` copies the ignored files that the repository's
  `.worktreeinclude` lists (one path a line). It's off because **anyone
  who can commit there can list `.env`, and the agent can read what's
  copied**. Turn it on for repositories whose authors you trust.
- `setup` runs in each new copy before the agent, inside the run's
  isolation: with `network: "ai_only"`, `npm ci` can't reach its registry
  unless the agent's policy names the host. If it fails, so does the run,
  and its output is in the node's log.
- With isolation, an agent whose policy narrows `files.write`, or whose
  `cwd` is a folder inside the repository, can't write to the copy's
  `.git`, so it can't commit; its changes stay in the copy.

### File stores

To connect Google Drive, OneDrive and SharePoint, Dropbox, Box or Notion
by OAuth, register Blastfurnace as an app with the provider (read-only scopes),
with the redirect address `<public-url>/v1/files/oauth`, and give the client
id and secret when connecting. Notion can also use an integration secret,
and Confluence an API token with the account's email.

#### OneDrive and SharePoint

Blastfurnace needs an app registration of your own in Microsoft Entra. It
only reads. Someone who may register apps does this once:

1. Open [entra.microsoft.com](https://entra.microsoft.com), then **Entra
   ID** > **App registrations** > **New registration**.
2. Give it a name people will recognise on Microsoft's consent page, such
   as "Blastfurnace file reader". Under supported account types choose
   **Single tenant only**. Register.
3. On the app's **Overview**, copy the **Application (client) ID** and the
   **Directory (tenant) ID**.
4. **Authentication** > **Add Redirect URI** > **Web**, and enter
   `<public-url>/v1/files/oauth` exactly, for example
   `https://forge.example.com/v1/files/oauth`.
5. **Certificates & secrets** > **New client secret**. Copy its **Value**
   at once (not the Secret ID); it is shown only then. It lasts 24 months
   at most: note the date, because the connection stops when it ends.
6. **API permissions** > **Add a permission** > **Microsoft Graph** >
   **Delegated permissions**, and add `offline_access` and one of:
   - `Sites.Read.All`, for any site the person who signs in can open
     (`access: sharepoint`, the default);
   - `Sites.Selected`, for only the sites an admin lists (`access:
     selected`). A SharePoint admin must also grant the app `read` on each
     site (`POST /sites/{site-id}/permissions` in Graph), and you paste the
     site's address, as Microsoft has no search for this permission;
   - `Files.Read`, for one person's own OneDrive (`access: onedrive`).

   `User.Read`, which Microsoft adds by itself, isn't needed.
7. **Grant admin consent for (your organization)** on the same page. In
   most organizations `Sites.Read.All` needs this, because Microsoft's
   default policy doesn't let people approve it themselves.

Then, in Smithy or with `files_connect`, give the client ID, the secret's
Value and the Directory (tenant) ID, and sign in. **Sign in with an
account that can open only what the space should read**: Blastfurnace reads
as that person, and everyone in the space can read what it brings. Last,
choose a library or folder. Before anything is read you see how many files
it holds and how many people will be able to read them.

If the status becomes `needs sign-in`, the sign-in ran out or was
withdrawn; sign in again and it carries on. "The app's client secret has
expired" means step 5 again, then connecting again.

### Uploads and screen recordings

Files go up in pieces and are encrypted as they reach the disk; a request
body is cut into 1 MiB records as it arrives, so no upload is held in
memory, however large. A single request is capped by `upload_limit_mb`
(4 MB unless changed, and a restart to change it); a file sent in pieces
by `file_limit_mb` (25 MB unless changed, at once). Only a caller the
server knows before reading the body gets the upload limit (a session,
app or integration token, a forge hook that exists, or the mail relay
with its bearer secret); anyone else may send 64 KB. Project mail is held
to its own `max_bytes` instead. Uploads whose first bytes are a program
or a `#!` script are refused unless their name or type says so. Videos (MP4, QuickTime and WebM, such as an
agent's screen recording of a UI check) are capped separately, 500 MB by
default:

```bash
blastfurnace-server --data /var/lib/blastfurnace serve --video-limit-mb 200
```

The flag (or `BLASTFURNACE_VIDEO_LIMIT_MB`) wins over the `video_limit_mb`
setting, which an admin changes from Smithy's Server tab or with
`admin_settings_set` and which applies at once. An upload may grow to the
larger of the two limits before it finishes; finishing refuses a video
over the video limit and any other file over the upload limit, and
deletes it. Big videos need disk for the upload and the stored copy
(twice the size, briefly), not memory. Videos are served in ranges
(`206`, `If-Range`) so players stream them, and `POST /v1/files/{id}/url`
makes a link that works for up to an hour without signing in, for players
that can't send a token (see [Security](SECURITY.md#attached-files)).

### Running it from an app

Server admins see the server's health, change its settings and read its
logs from Smithy's Server tab or Syrup (`admin_health`, `admin_settings`,
`admin_logs`). A supervisor on the server's machine holds an admin key
instead of a person's session:

```bash
blastfurnace-server --data /var/lib/blastfurnace admin-key --name "Syrup agent"
```

### The dashboard

Open `/dashboard` on the server (say, http://127.0.0.1:8640/dashboard) and
sign in as a server admin. It shows what needs attention, people, agents,
queues, connectors, federation, certificates, storage, AI spend and the
last 7 days, refreshed every 10 seconds, and lets you change settings,
make an invite, sync federation and revoke admin keys. Signing in with a
password needs the web client's WebAssembly, like `/web`. Smithy can show
the same dashboard (`admin_dashboard`, `dashboard_link`).

It is served wherever the server is, on every address it listens on. It
tells a visitor nothing before they sign in, but a page for admins needn't
be reachable by everyone:

- Keep `--listen` on 127.0.0.1 (the default) or serve on your tailnet
  (`--tailscale`), and reach the dashboard there.
- Behind a public proxy, let only your own network reach `/dashboard`,
  `/v1/admin/` and `/v1/dashboard/`. In nginx:

  ```nginx
  location ~ ^/(dashboard|v1/admin|v1/dashboard)(/|$) {
      allow 10.0.0.0/8;
      deny all;
      proxy_pass http://127.0.0.1:8640;
  }
  ```

  Smithy's server settings use `/v1/admin/` too, so admins then need that
  network for them as well.
- Never serve it over plain HTTP beyond this machine: passwords and
  session tokens would travel in the clear.
- Turn the page off with the setting "Dashboard page" (`dashboard_page`)
  if you don't use it. Apps still read the numbers through the API.

**Restarting and updating.** Under Version and restart, the page shows the
version, and, if you turn on "Look for new versions" (`update_check`; it
asks GitHub once a day and sends nothing about the server), when a newer
one is out and the steps to update this install. The server never updates
itself. When people's apps have
features this server is too old for, each admin gets one direct message from
@furnace saying which, with the same steps. Restart Server works where something starts the server again:
Homebrew's service (`brew services start blastfurnace`) does, and so do
the Docker Compose file and a systemd unit with `Restart=always` once you
tell the server so with `BLASTFURNACE_SUPERVISOR`:

```ini
[Service]
Restart=always
Environment=BLASTFURNACE_SUPERVISOR=systemd
```

Anywhere else the button is off and the page says how to restart by hand.
Each setting has Restore default; where the default could cut off the way
you reach the server (the public address or HTTPS address you're using,
Tailscale) or sign people out, it asks again first.

### Several teams on one server

One server can run more teams beside the first, for a studio with several
clients, say. Each has a database, key, accounts, admins, settings and
address of its own, and none can see another. Someone in two teams has an
account in each, and an app signs in to each.

On the dashboard, open **Teams on this server ▸ Add a team** and give it a
name. You get a link: whoever opens it, within 7 days, makes their account
as that team's first admin. You look after the server; that gives you no
account in the team.

**Address.** Without one, a team gets this server's address with a port of
its own, the first free one after `--listen`'s. With a web name of its own:

- The server has `--https-listen` with a certificate from `--acme-domain`:
  point the name at this server as you did for the main one, and give it as
  the team's address. The team shares the port and gets its own
  certificate.
- The server has `--https-listen` with `--tls-cert`: the same, with a
  certificate that covers the name as well.
- A proxy is in front: pass the name on to the address shown beside the
  team (`http://127.0.0.1:8641`, say).

**What it costs.** A team is a server process of its own, so it uses memory
all the time, not only when it is busy: about 40 MB for a small one
(measured on Linux, a release build with one person signed in). The dashboard shows
what each uses now. Pausing a team stops its process.

**Starting, stopping, updating.** The teams start and stop with the main
server and are updated with it: they are the same program. One that fails
is started again, a little later each time, and the dashboard says why;
the others aren't touched. If the main server is killed, its teams stop by
themselves.

**Backups.** Back up makes an encrypted backup of one team and checks that
it can be restored. It goes to `BLASTFURNACE_BACKUP_DIR`, with the key at
`BLASTFURNACE_BACKUP_KEY_PLACE`; without those, to `team-backups` in the
data folder with keys in `team-backup-keys`, on the same disk, so copy both
elsewhere. The first team, the server itself, is backed up from here only
with both set, the folder outside its data folder: its key can't be kept
in its own data folder, nor next to the backups. There is no schedule: `blastfurnace-server --data
DATA/teams/ID backup make …` works from cron as for any server
([Backups](#backups)).

**Removing** asks for the team's name and your password. The team is
stopped, backed up and checked, and its folder is moved to `teams-removed`,
where it stays until you delete it. If the backup fails, the team stays.

**Moving a team to a machine of its own:** pause it, copy its folder
(`teams/ID`), and run `blastfurnace-server --data` on the copy, with a new
address. The other way round, restore a backup into an empty folder under
`teams` with a `team.json` that names it (`{"id": "tm_…", "name": "…",
"port": 8650}`, the id being the folder's name), and restart the server.
If the database key is in the Keychain, move a team with a backup, not by
its folder.

A team shares this machine with the others, so what would let its admins
reach the machine is yours to decide, and off for them: addresses and
ports, `outbound_lan_allow`, carriers, and the server's AI through a
program or address on this machine or its network (set that with
`blastfurnace-server --data DATA/teams/ID ai …`). Processes of one system
account can read each other's files: for teams that must be kept from one
another even if the server program itself is broken into, use separate
accounts or machines.

### Meeting notes

A space admin connects Granola (an API key from Settings, API keys;
Business plans) or Fireflies (Integrations, Fireflies API):
`connect_meetings space=… provider=granola api_key=…`. Other tools'
minutes come in with `meeting_import`. With the server's AI set, it also
finds action items in minutes that don't list them.

### Voice, video and stages

Calls of up to 6 people work with nothing more: the apps connect to each
other directly and the server only introduces them. Two more pieces make
calls work everywhere and let them grow; both are separate programs you
run, and Blastfurnace never sends media through itself.

**STUN and TURN (coturn).** Most networks need a STUN server to find a
public address; strict ones (corporate firewalls, mobile carriers) need
a TURN relay. Run [coturn](https://github.com/coturn/coturn) with a
shared secret, so Blastfurnace can hand out short-lived credentials
(draft-uberti-behave-turn-rest):

```
# /etc/turnserver.conf
listening-port=3478
tls-listening-port=5349
realm=turn.example.com
use-auth-secret
static-auth-secret=<a long random string>
cert=/etc/letsencrypt/live/turn.example.com/fullchain.pem
pkey=/etc/letsencrypt/live/turn.example.com/privkey.pem
no-multicast-peers
denied-peer-ip=10.0.0.0-10.255.255.255
denied-peer-ip=172.16.0.0-172.31.255.255
denied-peer-ip=192.168.0.0-192.168.255.255
total-quota=200
```

Then, as a server admin:

```
blastfurnace voice_settings stun='["stun:turn.example.com:3478"]' \
  turn='["turn:turn.example.com:3478?transport=udp","turns:turn.example.com:5349?transport=tcp"]' \
  turn_secret='<the same string>'
```

Open UDP and TCP 3478, TCP 5349 and coturn's relay ports (49152–65535
UDP by default) in the firewall.

**An SFU (LiveKit) for larger rooms and stages.** Run
[LiveKit](https://docs.livekit.io/home/self-hosting/deployment/) with an
API key and secret (`keys:` in `livekit.yaml`), and point its webhooks at
Blastfurnace so recordings are linked:

```
# livekit.yaml
keys:
  <API key>: <API secret>
webhook:
  api_key: <API key>
  urls:
    - https://blastfurnace.example.com/v1/voice/sfu/webhook
```

```
blastfurnace voice_settings sfu_url=wss://sfu.example.com sfu_api_key=<API key> sfu_api_secret=<API secret>
```

From then on stages and rooms with a `max` above 6 use the SFU, and
joining gives the apps its address and a token. Recording is LiveKit's
Egress (its own service); when a recording finishes, the link shows on
the room and, for a huddle, on its card. `voice_settings` with no fields
shows the settings (secrets only as set or not) and the webhook address;
`mesh_max`, `signal_rate`, `turn_ttl` and `token_ttl` tune the limits.

### Claude and ChatGPT projects

In Claude (Settings, Connectors, Add custom connector) or ChatGPT (a
project's connectors), add `<public URL>/mcp?space=<id>` (or `/mcp` for
all your workspaces) and sign in on the page that opens. The server needs
`--public-url` set to an address those services can reach over HTTPS,
such as a Tailscale Funnel or a public host name. For Claude Code or
Codex on your own machine, use `blastfurnace mcp space=<id>` instead.

Either may read and post at once. To let it do more, tick the boxes on the
sign-in page (or `connector_grants connector=… grants=tasks,read_code`
later); on your own machine add `grant=tasks,read_code`, or `grant=all`. The
[MCP reference](reference/mcp.md) lists the tools both offer.

### Connecting Basecamp

Register an app at launchpad.37signals.com/integrations with the redirect
URI `<public URL>/v1/basecamp/oauth`, then in a space (as its admin):
`connect_basecamp space=… client_id=… client_secret=…` and open the
`sign_in` link it answers with. The server needs `--public-url` for the
sign-in to come back to it.

### Connecting T3 Code

Blastfurnace works with T3 Code through the MCP endpoint every T3 Code
environment serves. The environment needs an https address: turn on T3
Connect (Settings, Sharing & access, or `t3 connect`) or Tailscale HTTPS,
then print the address with `t3 mcp url`. In a space, as its admin:
`connect_t3 space=… url=https://…/mcp` (add `project=…` to follow one
project, else all of them) and open the `sign_in` link it answers with.
Approve it on T3 Code's page with your T3 Connect account or a pairing
code from `t3 auth pairing create`. The server needs `--public-url` for
the sign-in to come back. Grant at least "Supervised" access so replies
and stopping a turn work; "Read only" shows threads but can't write.

Milestones arrive at once by webhook only when `--public-url` is https
(T3 Code calls public https addresses only); otherwise the server reads
the threads every three minutes. The sign-in lasts 30 days; then
`t3_connections` shows `needs sign-in` and `t3_sign_in` gives a new link.

What was checked: the MCP path, the OAuth endpoints and PKCE rules, the
tool names and their arguments and results (`t3_thread_list`,
`t3_thread_read`, `t3_thread_send`, `t3_thread_interrupt`,
`t3_pending_request`), the activity item types, the milestone event
shapes, and that outside apps can't approve a permission request, all
read from T3 Code's public source on 2026-12-17, and thread groups (the
`group` in `t3_thread_list`, given only while Settings, Labs, Thread
groups is on) on 2026-12-20. The webhook format
(Standard Webhooks headers and signature) is from the MCP events
specification (SEP-3415) that T3 Code's server implements. Not checked
against a live T3 Code: that `initialize` with protocol revision
2025-06-18 and a session id is accepted next to the newer stateless
revision, that `events/subscribe` works in such a session with the
extension declared in `_meta`, the `file_change` text layout (`+A -D` on
its second line), and whether a token from `t3 auth session issue` is
accepted as `token`. There is no `t3 thread` CLI fallback: it only runs
on the T3 Code machine itself and adds nothing the MCP endpoint lacks.

The above follows the threads a T3 Code environment has. To have a t3os PC
take runs from Forge Floor, make it
[an agent machine](#a-t3os-pc-as-an-agent-machine); one PC can do both.

### A t3os PC as an agent machine

[t3os](https://github.com/pingdotgg/t3os) turns a spare PC into a Linux box
for coding agents, with Claude Code, Codex and Node on it. `blastfurnace
machine` makes such a PC a node: it shows under Nodes, and Apprentices
placed there use the PC's own Claude Code and Codex. It works on any Linux
PC with systemd and Node 22 or later.

1. On your own computer, as a server admin, make an invite for the spaces
   the PC should work in:

   ```bash
   blastfurnace invite link --spaces s_… --uses 1
   ```

2. On the PC (`ssh` to it), install the CLI, from the first release after
   1.0.2:

   ```bash
   sudo apt-get install -y bubblewrap libssl-dev
   cargo install --locked --git https://github.com/richardnorthcott/blastfurnace --tag v… blastfurnace-cli
   ```

3. Still there, with the link from step 1:

   ```bash
   blastfurnace machine setup https://blastfurnace.example.com/join/… repo=~/Code/app
   ```

The PC gets an agent account of its own, named after it (`handle=` and
`name=` change that), and a systemd service that starts with the PC. Never
sign it in as yourself: every agent on it could act as you, so setup
refuses a person's account. `blastfurnace machine status` shows how it is;
running `setup` again, without a link, picks up a new sign-in, space or
option; `blastfurnace machine remove` ends it.

| Option | |
| --- | --- |
| `space=s_…,s_…` | The spaces it takes runs from (all its account is in, otherwise) |
| `repo=~/Code/app` | The checkout those runs start from, each in a copy of its own |
| `ask=off` | Edits and commands go ahead without a card on the run's post |
| `whole_machine=on` | Runs get the whole PC (below); `off` goes back |
| `adapters=latest` | The newest ACP adapters, not the versions tried here |

**Kept apart (the default).** A run sees its own copy of the project, not
the PC's home folder, keys or `sudo`. t3os's agent screens and its Chrome
don't work in such a run. The AI keys come from where t3os's setup puts
them, read again each time the service starts: `env` in
`~/.claude/settings.json` for Claude Code and an API key in
`~/.codex/auth.json` for Codex. A ChatGPT sign-in for Codex is a file that
such a run can't have, so Codex is left out then, and `status` says so.

**The whole PC.** With `whole_machine=on` a run has what an agent you start
there by hand has, `sudo` and every file on the PC included, and Codex can
use its ChatGPT sign-in. Anyone who may start agents in those spaces then
has the PC, so keep nothing else on it. A server admin has to allow it too:
`blastfurnace isolation_set allow_none=true minimum=none`. That is for the
whole server; other nodes keep their own `min_isolation` (`account` unless
you changed it), and `agent_policy_set space=…` sets a minimum for a space.

What was checked: setup, runs by Claude Code and Codex with a card, an
answer and a diff, both kinds of run, `remove`, and what a kept-apart run
can't read, on a stand-in for t3os 0.0.8 (its layout on Linux with its
Node, no systemd) with stand-in AI servers. Not yet: a real t3os PC, real
sign-ins, the service under systemd, agent screens in a whole-PC run.

### Connecting Linear, Jira, Asana, Trello, monday.com, ClickUp or Kintone

A space admin makes a token in the tool, lists what it can follow with
`tool_projects`, then connects one:
`connect_tool space=… tool=linear token=… project=ENG`. Where each
token is made:

- **Linear**: Settings, Account, Security & access, Personal API keys.
  `project` is a team's key, name or id. Cycles, projects, sub-issues,
  estimates and workflow states come along (see
  [protocol/integrations.md](protocol/integrations.md#project-tools-tongs)).
  The key's request budget is its person's, shared with their other tools.
- **Jira Cloud**: id.atlassian.com, Security, Create and manage API tokens.
  Also give `email` (the account's) and `site` (`acme.atlassian.net`).
  `project` is a project key.
- **Asana**: the developer console (app.asana.com/0/my-apps), Create new
  token (a personal access token). `project` is a project's name or id.
- **Trello**: trello.com/power-ups/admin, make a Power-Up, then API key;
  open the Token link beside the key to make a token. Give both, as `key`
  and `token`. `project` is a board's name, short link or id.
- **monday.com**: your avatar, Developers, My access tokens. `project` is a
  board's name or id.
- **ClickUp**: your avatar, Settings, Apps, API Token (`pk_…`). `project`
  is a list's name or id.
- **Kintone** (cybozu.com and kintone.com; not on its Lite course, which
  has no API): as the app's administrator open the app's settings, App
  Settings, API Token, Generate. Tick **View records** (レコード閲覧), and to
  write back also **Edit records** (レコード編集: due date, assignee)
  and, when the assignee is the process's own, **Manage app** (アプリ管理).
  Press Save, then **Update App** (アプリを更新), or the token doesn't work yet.
  Also give `site` (`acme.cybozu.com`); `project` is the number in the app's
  address, `12` in `https://acme.cybozu.com/k/12/`, or `guest/5/12` in guest
  space 5. `tool_projects` answers the app's fields, a guess at which is
  the title, text, assignee and due date, and how many people in the space
  will be able to read the records. The token reads every record, also
  those Kintone hides from some people, so choose the space with care.
  Kintone's IP address limits apply to the server's address.

The token acts as the person who made it: comments and changes made from
Blastfurnace show as theirs in the tool, signed with the member's name. A
bot or service account keeps that tidy. Tokens are kept encrypted in the
server's database and never shown again; disconnect and connect again to
change one.

@furnace must be an agent (or admin) of the space to make Jira's and
Linear's sprints, fields and statuses; `connect_tool` adds it as one. In a
space where it's only a member they are kept as labels, and
`tool_connections` says so in `error`.

### Importing history (the Smelter)

A space admin (or a server admin, who may also let the import make
spaces) previews first, then imports:

```
blastfurnace smelter_preview source=slack local_file=~/Downloads/acme-export.zip team_url=https://acme.slack.com
blastfurnace smelter_import source=slack local_file=~/Downloads/acme-export.zip team_url=https://acme.slack.com
blastfurnace smelter_jobs
```

Give `space=…` to put everything in one space, or `mapping` to choose a
space per channel or project, match people by hand, or map statuses
(see [protocol/smelter.md](protocol/smelter.md)). Running an import again skips what it brought in.
Where to get each export, and how sure we are of its format:

- **Slack**: Workspace settings, Import/Export data, Export (workspace
  owners and admins). The ZIP has `users.json`, `channels.json` and a
  folder per channel of daily files; exports of all conversations also
  have `groups.json` (private channels, imported) and `dms.json` and
  `mpims.json` (direct messages, not imported). *Verified against Slack's
  help page* for the files and message fields (`ts`, `user`, `text`,
  `subtype`, `reactions`); `thread_ts` on replies and the `files` fields
  (`permalink`, `title`) are as real exports have them but *not in
  Slack's documentation*. Files themselves aren't in exports; they stay
  links.
- **Trello**: on the board, Menu, Print, export and share, Export as
  JSON. Card, list, checklist and `commentCard` fields are *checked
  against a published importer*, not Trello's documentation. Trello puts
  only the latest 1,000 actions in the file, so older comments may be
  missing; importing through the API (`token` and `key`, as for
  `connect_tool`) reads every card that is open.
- **Jira Cloud**: Filters, the issue list, Export, Export CSV (all
  fields). Repeated `Comment` columns of `date;accountId;text` are
  *documented by Atlassian*; the other headers (`Issue key`, `Issue id`,
  `Summary`, `Status`, `Status Category`, `Assignee`, `Reporter`,
  `Created`, `Due date`, `Labels`, `Sprint`, `Attachment`, `Priority`) are
  *from published samples*; dates are read in Jira's default
  `13/Feb/24 10:15 AM` form (and ISO), as UTC. One export holds at most
  1,000 issues (10,000 with the background export). With a token
  (`email`, `site`, `project`) the import reads up to 2,000 issues.
- **Asana**: the project, the arrow by its name, Export/Print, CSV.
  Columns (`Task ID`, `Name`, `Section/Column`, `Assignee`, `Assignee
  Email`, `Due Date`, `Tags`, `Notes`, `Projects`, `Parent Task`,
  `Completed At`) are *from Asana's forum and a published importer*. The
  CSV has no comments; import through the API (`token`, `project`) for
  them.
- **Linear**: Settings, Import/Export, Export CSV. Headers are *verified
  against Linear's documentation*; it has no comments, so use the API
  (`token`, `project` = team) for those. `ID` is the identifier
  (`ENG-12`), which a Linear connection made later recognises. `Cycle
  Number`, `Cycle Start`, `Cycle End`, `Estimate`, `Project ID` and `Parent
  issue` place the tasks; that `Team` is the team's name is *our reading*.
- **ClickUp**: Settings, Workspace, Import/Export, Export (or a List
  view's export, all columns). `Task ID`, `Task Name`, `Task Content`,
  `Status`, `Date Created`, `Due Date`, `Assignees` (`[a,b]`), `Tags`,
  `Priority`, `List Name`, `Attachments` (JSON) are *from ClickUp's help,
  read through a mirror*; the `Comments` column's form is a *guess* (read
  as JSON when it is, else as one comment).
- **monday.com**: the board, More actions, Export board to Excel, then
  save the sheet as CSV. monday.com has *no CSV export of its own*, and
  column titles are each board's own, so this layout (board name row,
  group name rows, a header row starting `Name`, columns such as Person,
  Status, Date, Item ID) is a *guess*; add an `Item ID` column before
  exporting so re-imports recognise items. The API (`token`, `project`)
  is the surer way.
- **Kintone**: with a token as above (`source=kintone site=… project=12
  token=…`), which brings comments and attachments. Or the app's record
  list, Options (…), Export to file: choose UTF-8 or Shift-JIS, include the
  header row and the Record number, and give `site` and `project` with the
  file. Put the comments' CSV in a ZIP with it to bring those.
  *Documented by Cybozu*; the Japanese names of the comments file's columns
  are a *guess*.
- **Basecamp**: its export is web pages, so import through the API:
  `connection` (a Basecamp connection already signed in), or `token` and
  `account`. Every to-do, message and comment is read.

Through the API the import uses the same token kinds as the live
connectors (see below), or `connection=` an existing connection.

### Connecting Slack

A Slack workspace admin makes the app at api.slack.com/apps: Create New
App, From a manifest, pick the workspace, and paste this (change the name
and the request URL to your server's `--public-url`):

```json
{
  "_metadata": {"major_version": 2, "minor_version": 1},
  "display_information": {"name": "Blastfurnace"},
  "features": {
    "bot_user": {"display_name": "Blastfurnace", "always_online": true},
    "app_home": {"messages_tab_enabled": true, "messages_tab_read_only_enabled": false}
  },
  "oauth_config": {
    "scopes": {
      "bot": [
        "channels:history", "channels:read", "channels:join",
        "groups:history", "groups:read", "im:history",
        "chat:write", "chat:write.customize",
        "users:read", "users:read.email", "reactions:read"
      ]
    }
  },
  "settings": {
    "event_subscriptions": {
      "request_url": "https://blastfurnace.example.com/v1/slack/events",
      "bot_events": [
        "message.channels", "message.groups", "message.im",
        "reaction_added", "reaction_removed"
      ]
    },
    "socket_mode_enabled": false,
    "org_deploy_enabled": false,
    "token_rotation_enabled": false
  }
}
```

What each scope is for: reading messages in public and private channels
(`channels:history`, `groups:history`), finding channels by name and
joining public ones (`channels:read`, `groups:read`, `channels:join`),
the one-time code sent in a direct message (`im:history`), posting as
the writer (`chat:write`, `chat:write.customize`), names, avatars and
emails (`users:read`, `users:read.email`) and reactions
(`reactions:read`).

Install the app to the workspace, then copy the **Bot User OAuth Token**
(`xoxb-…`, under OAuth & Permissions) and the **Signing Secret** (Basic
Information). A server admin connects it:

```bash
blastfurnace slack_connect bot_token=xoxb-… signing_secret=…
```

Slack checks the request URL when you save it, so connect first (the
server answers Slack's challenge only once it knows the signing secret).

**No public address?** Use Socket Mode instead: set
`"socket_mode_enabled": true` and leave out `request_url`, make an
app-level token with the `connections:write` scope (Basic Information,
App-Level Tokens; `xapp-…`), and give it as `app_token=xapp-…` as well.
The server then opens the connection to Slack itself.

Then, in each space, a space admin links channels and, if they like,
imports recent history:

```bash
blastfurnace slack_link space=s_… channel=#general
```

```bash
blastfurnace slack_backfill link=sll_… limit=200
```

The app joins a public channel by itself; invite it to a private one in
Slack (`/invite @Blastfurnace`). Each person who wants their Slack
messages to show as them (and Slack mentions to reach them) runs
`slack_link_me` and sends the code to the app in Slack. A server admin
can match people instead: `slack_people` lists who has been seen with
their email, and `slack_confirm user=U… account=@aiko` links one.

### Connecting Microsoft Teams

This links channels of your organisation's own Teams with spaces. Four
things are made at Microsoft: an app registration, a bot, a Teams app
package, and the app's place in each team. Your server needs a public
https address (`--public-url`) that Microsoft can reach. You need an
account that may register apps in Entra and make an Azure Bot in an Azure
subscription, and the Teams admin may have to allow custom apps.

1. **Register the app.** In the [Entra admin center](https://entra.microsoft.com),
   App registrations, New registration: name it Blastfurnace and choose
   accounts in this organisational directory only (single tenant). Copy
   the **Application (client) ID** and the **Directory (tenant) ID**.
   Under Certificates & secrets make a client secret and copy its
   **Value** (it's shown once; note when it expires). Add no API
   permissions.
2. **Connect it here**, as a server admin:

   ```bash
   blastfurnace teams_connect tenant=<tenant id> client_id=<client id> client_secret=<value>
   ```

   The answer has the `events_url` and the app's `manifest`
   (`blastfurnace teams_manifest` shows them again).
3. **Make the bot.** In the [Azure portal](https://portal.azure.com),
   create an **Azure Bot**: type Single Tenant, use the existing app
   registration, and give the two IDs from step 1. Under Configuration set
   the **Messaging endpoint** to the `events_url`
   (`https://blastfurnace.example.com/v1/teams/events`). Under Channels
   add **Microsoft Teams** (commercial).
4. **Package the Teams app.** Save the `manifest` as `manifest.json`
   beside `color.png` and `outline.png` from `docs/teams-app/` (use your
   own icons if you like: 192×192, and 32×32 white on transparent), put
   your organisation's name and policy pages under `developer`, and zip
   the three files without a folder:

   ```bash
   zip -j blastfurnace-teams.zip manifest.json color.png outline.png
   ```

   `docs/teams-app/manifest.json` is the same file with made-up ids.
5. **Upload it.** In the Teams admin center, Teams apps, Manage apps,
   Upload new app; or in Teams, Apps, Manage your apps, Upload an app, if
   custom app upload is allowed for you. Team owners must be allowed to
   consent to apps for their teams (resource-specific consent).
6. **Add it to each team** you want to link: Apps, Blastfurnace, Add to a
   team. The team's owner is shown the one permission it asks for, to read
   this team's channel messages.

Then, in each space, a space admin picks a channel, links it and, if they
like, imports recent history:

```bash
blastfurnace teams_channels
```

```bash
blastfurnace teams_link space=s_… team=19:… channel=19:…
```

```bash
blastfurnace teams_backfill link=… limit=200
```

A team shows up once the app was added to it after the messaging endpoint
was set; if one is missing, write a message in it, or remove the app and
add it again. Only standard channels can be linked. Each person who wants
their Teams messages to show as them runs `teams_link_me` and sends the
code to the app in a Teams chat. A server admin can match people instead:
`teams_people` lists who has been seen, and
`teams_confirm user=… account=@aiko` links one.

When the client secret expires, `teams_status` says `sign_in` and messages
wait up to a day: make a new secret and run `teams_connect` again with it.

**Trying it without Microsoft.** A debug build has a stand-in that plays
Microsoft on this machine:

```bash
cargo run -p blastfurnace-server --example teams_standin -- 9100 http://127.0.0.1:8787
```

It prints the `teams_connect` line to use and how to write a message in
its one team. Release builds refuse it.

### Linking Buzz (Flux)

Flux links spaces with Buzz channels over Nostr. The server makes its own
Nostr key the first time Flux is used (`blastfurnace flux_status` shows
its npub). To link a channel:

1. A Master Smith (server admin) links a space:

   ```bash
   blastfurnace flux_link space=s_… relays=wss://relay.buzz.example.com group=<channel id> mode=forum name=design
   ```

   `group` is the channel's id: its UUID in Buzz, the `h` tag on its
   events. `mode` is
   `forum` for a forum channel (posts and replies) or `stream` for a
   chat (one post per day, messages as comments). The answer names the
   furnace's npub and the link waits (`pending`).
2. An admin of the Buzz channel adds that npub to the channel as a bot
   member. The link turns `active` within seconds (`flux_links`), and
   anything written in the space meanwhile is sent.

People link their Nostr key with `flux_identity_start`: they sign the
claim it gives with their key (in Buzz, or any Nostr signer) and send it
back with `flux_identity_finish event=…`, or publish it to the relay.
`flux_rotate` gives the furnace a new key; each channel then adds the new
npub. `flux_policy space=s_… native_only=release,merge_main,money,delete`
sets which actions a Buzz approval can never satisfy (that is the
default).

#### Running a Flux node

A Flux node is a server that runs beside a Buzz relay and shares
whichever channels the channels' admins choose: when an admin adds the
furnace's npub to a channel, the node makes a Closed space for it (the
server's admins are its owners) and links it; removing the npub stops
sharing. It uses only the relay's WebSocket and NIP-11 document, as a
bot member.

```bash
blastfurnace-server --data /var/lib/blastfurnace serve --flux-node wss://relay.buzz.example.com …
```

or `BLASTFURNACE_FLUX_NODE=…`; `--flux-node off` stops. On the same
machine as the relay, plain `ws://127.0.0.1:<port>` works (`ws://` is
refused for any other host). `packaging/flux-node/` has a Dockerfile and a
compose file that runs the node in the relay's network namespace.

### Weld gateway

Weld links a space with a channel in **another company's** Slack
workspace (see [protocol/federation.md](protocol/federation.md#weld-weld)). The Slack-facing
end is a **gateway**: any server can be one, with a Slack app its admin
makes once. Companies then link through it; a company can also be its own
gateway (a "direct" link).

Both the gateway and each company's server turn federation on first
(`federation_settings enabled=true domain=… url=…`): their requests to
each other are signed with the federation key.

**Make the Slack app.** At api.slack.com/apps: Create New App, From a
manifest, and paste [weld-slack-manifest.json](weld-slack-manifest.json)
with `weld.example.com` changed to your server's address (or paste the
manifest `weld_gateway` shows, which has it filled in). The scopes are
only what one channel needs: reading and posting messages, reactions,
people's names, the workspace's name and plan, and the `/weld` command.
For other workspaces to install it, turn on Manage Distribution.

**Turn the gateway on** with the app's Client ID, Client Secret and
Signing Secret (Basic Information):

```bash
blastfurnace weld_gateway enabled=true product=Blastfurnace app_name="Blastfurnace Weld" client_id=… client_secret=… signing_secret=…
```

`product` is the name people's messages are "via" in Slack. Slack checks
the events URL when you save the manifest, so turn the gateway on first.
Slack admins install the app at `https://<server>/v1/weld/slack/install`.
For a self-run app installed in one workspace, add its bot token instead:
`blastfurnace weld_gateway bot_token=xoxb-…`.

**The Slack Marketplace.** Slack lists a new app only once it has 10
active workspace installs, after its own review, so a gateway starts as
an unlisted beta (`listed` stays false) installed by link. The
Marketplace's rules forbid apps that replicate Slack or export its data,
and impersonating users: Weld posts as the app, labels each message
"via …", shares one channel at a time and never imports history. Have
your counsel check Slack's API terms before you offer a gateway to other
companies.

**Weld a space** (the company's server admin):

```bash
blastfurnace weld_invite space=s_… gateway=weld.example.com company_name="Beta Corp"
```

Give the code it prints to the Slack workspace's admin, who adds the app
to the channel and runs `/weld connect <code>` there. Then:

```bash
blastfurnace weld_requests
blastfurnace weld_accept request=wl_…
```

Compare the verification code with the Slack admin if you want to be sure
you're linking with the right workspace. The other company's messages
are kept for `retention_days` (365), and never more than 90 days on a
free Slack workspace (`slack_plan=free|paid` on `weld_accept` or
`weld_update` overrides what Slack reported). The space's AI label
becomes `local_only`: only a model on this server answers there.
`weld_disconnect link=wl_…` ends it; so does `/weld disconnect` in Slack.

### Using a hub

A hub is an optional helper between companies' servers (see
[protocol/federation.md](protocol/federation.md#hub-hub)); you never need one, and you can use
any hub that speaks the open protocol. Federation must be on first
(`federation_settings`). Point the server at the hub, compare the
fingerprint it shows with the one the hub's operator publishes, and turn
on only the services you want:

```bash
blastfurnace hub_settings url=https://hub.example.net
blastfurnace hub_settings services='{"directory":true,"invites":true,"relay":true,"blocklist":true,"reports":true}'
blastfurnace hub_status
```

Give `key=<base64url>` the first time instead if the operator published
the hub's key; the server then refuses a hub showing another.

- **Behind NAT, on a laptop, or offline at night:** turn on `relay`.
  Keep `federation_settings url=` the address your people use; partners
  that can't reach it send through the hub, sealed to this server, and
  the server collects it by polling the hub (outgoing HTTPS only, no
  open port). Partners must use the relay too. Mail waits at the hub for
  up to 7 days.
- **Be found by name:** turn on `directory`, then get the verified badge:
  `blastfurnace hub_verify_domain` prints a TXT record
  (`_blastfurnace-hub.<domain>`); add it to your DNS, then run
  `blastfurnace hub_verify_domain check=true`.
- **Blocklist:** with `blocklist` on, the hub's signed list is fetched
  every hour and its domains and keys are refused like your own
  `federation_block`s. Turn it off to drop it.
- **Reports** about your server show in `hub_status` and the audit log;
  send one with `blastfurnace hub_report domain=… reason=spam details="…"`.
- **Push** (`push`): apps register with `hub_push_register`; the hub gets
  only device tokens and content-free wake-ups.

`blastfurnace hub_sync` does the background work now. To leave, turn every
service off (the hub forgets the server) or `hub_settings url=""`. The
hub sees who talks to whom and when, even though it can't read relayed
requests; see [SECURITY.md](SECURITY.md#hub).

### When the internet is down (Reticulum)

Servers of linked companies can go on sharing posts over a
[Reticulum](https://reticulum.network) network: a local network without
internet, or radio. Posts, comments and other small events travel, sealed
with post-quantum keys; files wait for a direct connection.

Blastfurnace uses the Reticulum that you install yourself. It isn't part of
Blastfurnace, and has [its own licence](https://github.com/markqvist/Reticulum/blob/master/LICENSE).
Each server's computer needs:

1. Python 3.8 or later, and Reticulum 1.6.1 or later, but before 2.0. Install
   it as the user the server runs as, or for everyone:

   ```bash
   pipx install rns        # or: pip install rns
   ```

2. The [Reticulum carrier](../integrations/carriers/reticulum/README.md): a
   `carriers` folder beside `blastfurnace-server` with `reticulum` in it, or
   its full path in `BLASTFURNACE_CARRIERS`. It isn't part of the downloads
   yet: copy `integrations/carriers/` from the source.

`blastfurnace carriers` says whether they were found, and what to do if not.
The server looks in its `PATH` and the usual places; `BLASTFURNACE_PYTHON` can
give the full path of the Python that has Reticulum, for example in a virtual
environment.

Then turn it on at both servers (federation must be on). One listens and the
other connects, or both connect to a Reticulum node you run:

```bash
blastfurnace carrier_settings carrier=reticulum enabled=true options='{"listen": ["0.0.0.0:4242"]}'
blastfurnace carrier_settings carrier=reticulum enabled=true options='{"connect": ["192.168.1.20:4242"]}'
blastfurnace carriers
```

If Reticulum already runs on the server's computer (`rnsd`, as the same user),
leave both out, and its own interfaces are used, radio included:

```bash
blastfurnace carrier_settings carrier=reticulum enabled=true options='{"listen": null, "connect": null}'
```

Do this while the servers can still reach each other, and they fetch each
other's cards. Otherwise swap the output of `carrier_card` by hand, give it
to `carrier_peer`, and compare the fingerprints.

- **The first minutes:** a new address takes Reticulum some proof of work,
  once. That is luck: seconds, or five minutes and more on a Mac, and longer
  on a small board. Until then the other server can't find it, messages wait,
  and an invitation says to try again later.
- **Nodes between the servers** may be older: 1.1.2 and later worked in tests,
  and 0.9.4 didn't.
- **LoRa:** set the radio up in Reticulum itself, use it as above, and set
  the option `"slow": true` at both servers. A short post is about 6 KB: some 20 seconds of
  airtime at 3.1 kbit/s, and 2 minutes at 0.5 kbit/s. The first contact of
  a day adds about 10 KB. These are from a simulated link, not a radio.
  Mind the airtime your country allows.
- After a server restarts, messages to it may wait a few minutes while the
  other side notices and opens a new session.

**Other networks,** such as a satellite service, need a carrier of their own.
Anyone can write one, in any language:
[integrations/carriers](../integrations/carriers/README.md) has the interface
and an example. Several can be on at once.

### Messaging channels (Tuyeres)

A server admin sets up each channel with `set_channel_adapter kind=…`
and its settings; the server checks them with the platform and answers
the `webhook_url` to give the platform (if it can't register it itself).
The webhook URL is built from `--public-url`, which must be the HTTPS
address the platforms reach. `channel_adapters` shows what is set up,
never the secrets; `set_channel_adapter kind=… enabled=false` switches a
channel off at once, `inbound=false` stops reading what comes in.

- **Telegram**: talk to @BotFather, `/newbot`, and copy the token.
  `set_channel_adapter kind=telegram token=…`. The server calls `getMe` and
  `setWebhook` with a secret token of its own; nothing else to do.
- **Discord**: discord.com/developers/applications, New Application. From
  General Information copy the Application ID and Public Key; under Bot,
  reset and copy the token. `set_channel_adapter kind=discord
  application_id=… public_key=… bot_token=…` registers the `/link`,
  `/reply`, `/done` and `/snooze` commands. Then paste the answered
  `webhook_url` as the Interactions Endpoint URL (Discord checks it at
  once). Under Installation, allow User Install so people can use the
  commands in DMs without a shared server.
- **Matrix**: make an account for the bot on your homeserver and get an
  access token (log in with `POST /_matrix/client/v3/login`, or copy it
  from a client's settings). `set_channel_adapter kind=matrix
  homeserver=https://matrix.example.org access_token=…`. People start a
  direct chat with the bot (it accepts invites) and send their code.
- **WhatsApp**: in a Meta app with the WhatsApp product, note the phone
  number's id (WhatsApp, API Setup); make a system user in Business
  Settings with `whatsapp_business_messaging` and generate its token; copy
  the app secret from App settings, Basic. `set_channel_adapter
  kind=whatsapp phone_number_id=… access_token=… app_secret=…` answers a
  `verify_token` (once). In WhatsApp, Configuration, set the callback URL
  and that verify token and subscribe to `messages`. To reach people who
  haven't written in 24 hours, have a Utility template approved whose body
  is one parameter (such as `{{1}}`) and give `template=… template_language=en`.
- **LINE**: in the LINE Developers Console make a Messaging API channel.
  Copy the channel secret (Basic settings) and issue a long-lived channel
  access token (Messaging API). `set_channel_adapter kind=line
  channel_secret=… channel_access_token=…`, then set the webhook URL on the
  Messaging API tab, turn on Use webhook and turn off auto-reply messages.
- **SMS (Twilio)**: from the Twilio Console copy the Account SID and Auth
  Token, and buy or pick a number. `set_channel_adapter kind=sms
  account_sid=AC… auth_token=… from=+15550001111`. On the number, set "A
  message comes in" to the webhook URL (HTTP POST). Twilio signs with the
  exact URL it calls, so `--public-url` must match it.
- **Email**: point it at a mail relay's HTTP sending endpoint that takes
  JSON (`send_url`, with `send_token` as a bearer token if it needs one)
  and say what the mail is `from`. `inbound_address` is where people send
  mail to; have the relay post mail arriving there to the webhook URL,
  signed with the answered `inbound_secret`, and only after it passed
  SPF/DKIM/DMARC. Plain SMTP is not built in.

People then run `channel_link_code kind=…` and follow the `how` it
answers.

### Project mail

Spaces can take mail at their own addresses. Blastfurnace runs no SMTP
server: your mail relay or provider receives the mail and posts it to the
server, and the server sends through the email channel's relay.

1. Set up the **email channel** first (above): `set_channel_adapter
   kind=email send_url=https://relay.example.com/send
   from=furnace@mail.example.com`. Keep the `inbound_secret` it answers
   once: it signs mail coming in.
2. Pick a mail domain (a subdomain such as `mail.example.com` keeps your
   own mail apart), point its MX record at your relay or provider, and
   publish SPF and DKIM for the `from` address so outgoing mail is
   delivered.
3. `mail_settings domain=mail.example.com authserv_id=mx.example.com`
   (`authserv_id` is the name your relay puts first in the
   `Authentication-Results` header it adds; set it so a header a sender
   forged is never believed). `mail_settings` shows the `inbound_url`.
4. Have the relay post every message for the domain (catch-all, or
   `*+*@` and your aliases) to `inbound_url`, after checking SPF, DKIM and
   DMARC and adding `Authentication-Results`:
   - as the raw message (`Content-Type: message/rfc822`), with the
     envelope recipient in `?rcpt=` if it can;
   - signed: `X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256 of the
     body with inbound_secret>`. If the provider can only add a fixed
     header, send `Authorization: Bearer <inbound_secret>` instead;
   - and, when the answer has a `bounce`, send that note back to the
     sender (or drop it). A 4xx other than 429 means don't retry.

   With Postfix, a pipe transport that runs `curl --data-binary @-` with
   the signature works; most hosted providers (inbound parse or routing
   webhooks) can post the raw message to a URL, and a Cloudflare Email
   Worker can sign it. Syrup and Butter post the JSON form, signed the
   same way.
5. In a space, `space_mail_set space=… enabled=true` (a space admin;
   @furnace must be in the space). `space_mail space=…` shows the address
   and its `+task` form; `alias=kiln` adds `kiln@mail.example.com`;
   `guests=guest` or `guests=moderate` lets people who aren't members
   write in (the default, `off`, refuses them with a bounce note).
6. Members link the address they mail from once: `channel_link_code
   kind=email`, then send the code to the email channel's
   `inbound_address`. Only linked addresses whose mail passes SPF, DKIM
   and DMARC count as the member.
7. Stakeholders: `stakeholder_add space=… email=ann@example.net name="Ann
   Lee"`. Digests go out at `digest_hour` (UTC, default 9);
   `stakeholder_digest space=…` sends one now. `mail_outbox space=…`
   shows what was sent and why anything failed.
8. The Counter: once mail is set up, every desk takes mail at
   `<slug>+desk@mail.example.com` (`counter_setup` answers it as
   `mail_address`; `mail=false` turns it off), and its staff replies go
   out by mail. Make sure the relay passes `*+desk@` and `*+desk+*@` to
   `inbound_url` too. If the desk has a `notify_url` (Syrup), that sends
   the customer mail instead.

### The Counter on a website

A space admin lists the sites that may embed the desk:
`counter_setup space=… slug=help widget_origins='["https://www.example.com"]'`.
The answer's `widget.snippet` is the tag for the site. The server's
`public_url` must be the address customers' browsers reach, over HTTPS.
If a site has a Content-Security-Policy, it needs the server in
`script-src` and `frame-src`. See [COUNTER-SDK.md](COUNTER-SDK.md) for
the widget's options and the public API.

### Connecting Gitea, Forgejo, GitHub or GitLab

A space admin runs `connect_forge` (`blastfurnace connect_forge space=s_… forge=gitea`). It returns a URL
and secret. In the repository's webhook settings, set the URL, the
secret, content type `application/json`, and the events: pull requests,
issues, issue comments, reviews, statuses and releases.

For GitLab use `forge=gitlab`. In the project's Settings → Webhooks, set
the URL, put the secret in "Secret token", and tick merge request,
issue, confidential issue, comment, pipeline and release events.
Write-back uses GitLab's API at `/api/v4` with a personal, project or
group access token that has the `api` scope.

### Connecting GitCafe

GitCafe makes the webhook's secret itself, so connecting takes one more step.

1. A space admin runs
   `blastfurnace connect_forge space=s_… forge=gitcafe repo_url=https://git.cafe/owner/repo`.
   It answers the connection's `id`, the webhook `url` and the `events`.
2. On GitCafe, open the repository's Settings → Webhooks and add a webhook
   with that URL (the server must be reachable over HTTPS) and those events.
   Use the repository's settings, not the organization's.
3. Save it. GitCafe shows the signing secret once; copy it.
4. Back here, as yourself: `blastfurnace forge_hook_secret hook=h_… secret=…`.
   Deliveries are refused until then, and GitCafe sends the early ones again.
5. Optional, but worth it: give the connection a token with
   `forge_connection_token`, made under Settings → Tokens on GitCafe, that
   may read and write the repository's pull requests and issues. With it,
   posts show people's names and GitCafe Actions checks, and members without
   their own token can act. GitCafe tokens always expire, so put the date in
   a calendar.

Members link their own token with
`blastfurnace forge_token host=git.cafe token=…`.

If you rotate the secret on GitCafe, run step 4 again at once. If deliveries
show 403 there, the secret is wrong, the clock is more than five minutes off,
or the repository was renamed (disconnect it and connect it again). Use
**Request redelivery** for the ones that were lost.

### Connecting a Radicle repository

Radicle sends no webhooks, so the server reads a seed node's
radicle-httpd every five minutes. A space admin runs

```bash
blastfurnace connect_radicle space=s_… rid=rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5 httpd=https://seed.radicle.xyz
```

The seed must have the repository (it seeds it) and serve radicle-httpd
over https. Add `web=https://…/nodes/<seed>` to point links at another
Radicle explorer than app.radicle.xyz. `forge_sync hook=h_…` reads it at
once; `radicle_connections` shows the last sync and any error.

**Writing back is off by default.** Comments and state changes on
Radicle must be signed with a Radicle key, and the server holds none.
To let members comment, archive or close, and reopen from Blastfurnace:

1. Install the Radicle CLI on the server's machine and create an
   identity for the server (`rad auth`), ideally one used for nothing
   else; give it an alias people will recognise, such as
   `blastfurnace`. Every write is signed by this identity, and comments
   start with the name of the member who wrote them.
2. Run a Radicle node with that profile (`rad node start`), seeding the
   repository, so what `rad` writes is announced. If the profile's key
   has a passphrase, run the server with `RAD_PASSPHRASE` set or an
   ssh-agent holding the key, since `rad` gets no terminal.
3. Start the server with `BLASTFURNACE_RAD_CLI=/path/to/rad`, and
   `BLASTFURNACE_RAD_HOME=/path/to/profile` if it isn't `~/.radicle` of
   the user the server runs as.

The server runs `rad` directly (no shell), with a 30-second timeout, and
records each write in the audit log. Cards made while this is unset have
no buttons; they gain them as the next sync updates them. The `--repo`
option the server passes is taken from radicle-cli's source and hasn't
been tried against every release; if your `rad` refuses it, the error
shows on the action.

### Isolation for agent runs

Every run on a node is kept apart from the rest of the machine (feature
`isolation`). A new server uses the strongest level each node can enforce
and refuses runs on a node that can't do better than none. Look and change
it as a server admin, in the app or the CLI:

```bash
blastfurnace isolation_settings
blastfurnace isolation_set minimum=process        # or account, container, vm, cloud
blastfurnace isolation_set allow_none=true minimum=none   # not recommended: a warning on every run
blastfurnace agent_policy_set agent='*' network=ai_only max_minutes=120   # the floor for every agent
blastfurnace agent_policy_set agent=@builder space=s_… credentials='["GITHUB_TOKEN"]' files='{"write":["src","tests"]}'
```

`nodes` shows what each node offers (`isolation: [{level, backend, ready,
reason?, gaps: [{text, reason?}]}]`); `sandbox_check` shows what a start would get before
anything starts. Per platform:

- **macOS: `process` works out of the box** (`/usr/bin/sandbox-exec`).
  The agent reads its own program if it's installed under your home
  folder (a gap on the run says which folder); a runtime it needs there
  too (Node under `~/.nvm`, say) goes in `BLASTFURNACE_ISOLATION_READ`
  (folders separated by `:`), readable, never writable. Give it its AI key through
  the ACP agent's `env`, or the policy's `credentials` together with the
  worker's `credentials=`. For `ai_only` the
  worker runs a host filter on 127.0.0.1; set `BLASTFURNACE_AI_HOSTS` to
  change the hosts (default: the Anthropic, OpenAI, Google and Mistral
  APIs).
- **macOS, a dedicated account (`account`), once, by an admin.** Not yet
  tried on a real machine. Blastfurnace finds it but never makes it:

  ```bash
  sudo sysadminctl -addUser blastfurnace-agent -fullName "Blastfurnace agent" -password -   # asks; no login use
  sudo dseditgroup -o create blastfurnace
  sudo dseditgroup -o edit -a blastfurnace-agent -t user blastfurnace
  sudo dseditgroup -o edit -a "$USER" -t user blastfurnace
  echo "$USER ALL=(blastfurnace-agent) NOPASSWD:SETENV: ALL" | sudo tee /etc/sudoers.d/blastfurnace-agent
  sudo chmod 0440 /etc/sudoers.d/blastfurnace-agent
  ```

  Log out and in (for the group), then restart the worker. Other names:
  `BLASTFURNACE_AGENT_ACCOUNT`, `BLASTFURNACE_AGENT_GROUP`.
- **Linux: `container` with bubblewrap, which you install first**
  (`apt install bubblewrap` or `dnf install bubblewrap`, then restart the
  worker). Without it the node refuses every run, unless a server admin
  allows a weaker level (`isolation_set allow_none=true minimum=none`).
  `prlimit` (util-linux) caps processes and memory. Not yet tried on
  a real machine: check a run's `enforced` before relying on it. Needs
  unprivileged user namespaces (on by default on most distributions; on
  Ubuntu 24.04 and later, AppArmor may need a profile allowing `bwrap`).
- **Windows: not yet.** Windows Sandbox's configuration is made and
  checked, but runs aren't handed to it, so a Windows node refuses isolated
  runs (or runs them with none, if an admin allowed it). For now, use a
  node on macOS or Linux, or a sandbox (Docker, Boat).
- **Sandboxes** (below) are `container`, `vm` or `cloud` by themselves.

### Sandboxes for agent runs

Agent runs can each work in a machine of their own (feature `sandboxes`).

**On a node, in a container (free).** Start the worker with Docker (or
Apple's `container` tool) and an image that has `sh`, `git`, `tar`,
`base64` and your agent:

```bash
blastfurnace worker name=Sandboxes sandbox=docker sandbox_image=ghcr.io/you/agent:latest \
  sandbox_command='claude -p --dangerously-skip-permissions' sandbox_env=ANTHROPIC_API_KEY
```

`sandbox_env` names the variables of the worker's environment the agent
gets (only those); add `sandbox_offline=true` when the agent works with
no network (then `network: "none"` can be asked for). The worker deletes
containers it left behind when it starts. A container with a network can
also reach the node's local network; blocking that takes firewall rules set
as root (see [SECURITY.md](SECURITY.md#agent-sandboxes)).

**On Boat (paid).** As a server admin, in the app or the CLI:

```bash
blastfurnace sandbox_connect provider=boat api_key=… 'limits={"usd_month":50,"minutes_per_run":120,"running":3}' \
  allow_ai_key=true
```

`allow_ai_key=true` lets these sandboxes hold the server's AI key, which
they need to work; without it such runs are refused. The agent can read
the key and has an open network, so give the server a separate key with a
spending limit first (`set_server_ai`). `sandbox_update id=…
allow_ai_key=false` takes it back.

`usd_month` is required (`null` for no limit). Give the key the
`network.write` scope on a plan with network controls so the server can
close sandboxes to the internet. The server's AI must be an Anthropic or
OpenAI key (`set_server_ai`), and @furnace a member of each space that
uses Boat. A run's code comes from the space's connected repository
(`repo`), fetched with the connection's token; the server pushes the
work back to a new branch with the same token.

**What leaves the server for Boat:** the thread and team memory, the
approved skills granted to the agent, the repository at one commit, and
the AI key (if allowed). Never the forge token, and nothing from encrypted spaces.

**Trying it without Boat** (debug builds only; the stand-in isolates
nothing: its commands run as you):

```bash
cargo run -p blastfurnace-server --example boat_standin -- 9200
```

It prints the `sandbox_connect` line to use, and plays a Gitea repository
too. `scripts/fake-container.sh` plays `docker` for a worker
(`sandbox_bin=scripts/fake-container.sh`, debug builds only).

### The database key

The database is encrypted, and whoever has it together with its key can
read everything the server can. So keep the key where a copy of the data
folder doesn't take it along. `--db-key` (or `BLASTFURNACE_DB_KEY_PLACE`)
says where:

| Place | Where the key is |
|---|---|
| `data` | `db.key` in the data folder: the default, and the dashboard warns about it |
| `file:/path` | A file, readable by its owner only: 32 bytes, 64 hex digits or base64. A Docker or Kubernetes secret is `file:/run/secrets/<name>` |
| `keychain` | The macOS Keychain of the account the server runs as. For a server started at boot, `keychain:/Library/Keychains/System.keychain`, run as root |
| `systemd`, `systemd:<name>` | A credential systemd hands the service (`blastfurnace-db-key`) |
| `aws-kms:<key id>@/path`, `gcp-kms:<key>@/path`, `azure-kms:<key url>@/path` | A file with the key wrapped by a cloud key service, unwrapped at each start with that cloud's own command (`aws`, `gcloud`, `az`), signed in as the server's account |

`BLASTFURNACE_DB_KEY` may hold the key itself, for a secrets manager that
sets variables. The other subcommands (`user`, `backup`, `audit-verify`)
find the key the same way.

Move the key of a server that has data already:

```bash
blastfurnace-server --data <data> key move --to keychain
```

It writes the key to the new place, reads it back, opens the database with
it, notes the place in `<data>/key-place` and only then removes `db.key`.
Backups made earlier may still hold the old copy; `--new-key` gives the
database a new key too (stop the server first). `key where` says where the
key is and which it is, never the key itself. The server never makes up a
new key for a database that exists.

**systemd** hands over a key that only this machine can decrypt:

```bash
sudo systemd-creds encrypt --name=blastfurnace-db-key /var/lib/blastfurnace/db.key /etc/blastfurnace/db.key.cred
```

Then in the unit's `[Service]` section, and after a start that worked,
remove `db.key` (keep a copy of it elsewhere first: the credential can't be
read on another machine):

```ini
LoadCredentialEncrypted=blastfurnace-db-key:/etc/blastfurnace/db.key.cred
Environment=BLASTFURNACE_DB_KEY_PLACE=systemd
```

Other commands need the credential as well: run them with
`systemd-run --pipe --wait -p User=blastfurnace` and the same two settings.

**Docker**: `compose.secrets.yaml` beside `compose.yaml` keeps the key as a
secret; its first lines say how.

**Cloud key services**: `key move --to` wraps the key for AWS and Google.
Azure's tool takes a key to wrap only on its command line, where other
programs can read it, so wrap it another way (RSA-OAEP-256, base64) and
start with `--db-key`. These three follow each cloud's documentation and
haven't been tried against a real account yet.

What this protects: a stolen or copied data folder, disk or backup. A
program running as the server's own account, or the machine's
administrator, can still get at the key: the server itself has to.

### Backups

A backup is encrypted with a key of its own, so the server's key is never
in it and never needed to read it. Make that key once and keep a copy of it
away from both the server and the backups:

```bash
blastfurnace-server backup new-key --key keychain
```

Then, as often as you like, while the server runs:

```bash
blastfurnace-server --data <data> backup make --to /Volumes/Backups --key keychain
```

`--key` takes the same places as `--db-key`, except `data`; with `env` the
key is in `BLASTFURNACE_BACKUP_KEY`. `BLASTFURNACE_BACKUP_KEY_PLACE` saves
repeating it. A key kept in a file is refused inside the backup's folder or
the data folder, and on the backup's own disk unless you add `--same-disk`.

Each backup is a new folder, `blastfurnace-<time>`, with the database,
attachments, encrypted logs and the small databases of connectors, apps and
integrations. It leaves out memory and Library vaults kept as plain
Markdown, TLS certificates, and unfinished uploads. Every backup is
complete, so remove old ones as you see fit.

A backup nobody has tried isn't one yet:

```bash
blastfurnace-server --data <data> backup verify /Volumes/Backups/blastfurnace-<time> --key keychain
```

It checks every file against the backup's signed list, opens a copy of the
database, and checks its pages, every event's signature, the audit log's
chain and that no attachment is missing. The dashboard shows when that last
happened and warns after 30 days.

Restore into a new, empty folder, with a server key at a place you choose:

```bash
blastfurnace-server --data <new folder> --db-key keychain backup restore /Volumes/Backups/blastfurnace-<time> --key keychain
```

Then start the server with that folder. Don't run the restored copy and the
old server at once: both would answer for the same people.

## CLI

```bash
cargo build --release -j2 -p blastfurnace-cli
```

```bash
BLASTFURNACE_PASSWORD='…' blastfurnace sign_in server=https://blastfurnace.example.com handle=aiko
```

```bash
blastfurnace lanes
```

```bash
blastfurnace post space=s_… title="Nightly build failed" type=incident body="See the log"
```

A new computer gets in from one that is signed in (`pair`), from an invite
(`join`), or with a code sent by mail or a Git token:

```bash
blastfurnace pair start
blastfurnace pair claim https://blastfurnace.example.com ABCDE-FGHJK
blastfurnace pair status --wait 60
blastfurnace pair approve "123 456"
blastfurnace join https://blastfurnace.example.com/join/… --handle ken --name Ken
blastfurnace email start https://blastfurnace.example.com ken@example.com
blastfurnace email verify https://blastfurnace.example.com ken@example.com 12345678
BLASTFURNACE_GIT_TOKEN='…' blastfurnace git verify https://blastfurnace.example.com git.example.com
BLASTFURNACE_PASSWORD='…' blastfurnace register server=https://blastfurnace.example.com handle=ken name=Ken ticket=…
```

Run `pair start`, `status` and `approve` on the old computer, `claim` and
`status` on the new one; approve only if both show the same number.

Arguments are `key=value` pairs (numbers, `true`/`false` and JSON lists
or objects are parsed), a JSON object, or `-` to read JSON from standard
input. `blastfurnace help` lists every action; so does the
[actions reference](reference/actions.md). The library is kept in
`~/Library/Application Support/Blastfurnace CLI` (or `BLASTFURNACE_HOME`), encrypted
with the key in `key` there (or `BLASTFURNACE_KEY`).

Agents use the CLI the same way: sign in as an agent account, then
report with `run` (steps can be plain strings or `{text, state}`).

They record what they checked on a run, with evidence, as signed checks
(feature `run.checks`):

```bash
blastfurnace run check r_… --name "cargo test" --kind test --status pass --passed 41 --skipped 2
blastfurnace run check r_… --name "Sign-in walkthrough" --kind ui --status pass --evidence ./walk.mp4
blastfurnace run evidence r_… k_… ./after.png --title "Signed in" --marker 1200:Tapped-Sign-in:pass
blastfurnace run checks r_…
```

### Team skills

Write the team's approved skills that you can use into Claude Code's and
Codex's skill folders:

```bash
blastfurnace skills sync --dry-run
```

```bash
blastfurnace skills sync --target both
```

`--target` is `claude` (`~/.claude/skills/<name>/`), `codex`
(`~/.agents/skills/<name>/`) or `both` (the default). `--dir DIR` uses
`DIR/.claude/skills` and `DIR/.agents/skills` instead of your home folder,
which is how a project gets its own copy. (Older Codex releases read
`~/.codex/skills` instead; sync doesn't write there.) Each skills
folder gets `.blastfurnace-skills.json`, the list of what Blastfurnace
wrote: a skill you made yourself, a file you added, or a skill you
changed since the last sync is never overwritten or deleted, and a skill
whose company signature or files don't check is refused. Run it again
whenever you like (or from cron); it only changes what changed.

```bash
blastfurnace skills list
```

```bash
blastfurnace skills publish ./sql-style --space s_…
```

```bash
blastfurnace skills pull sql-style --target claude
```

`publish` proposes the folder for review (its name must be the `name` in
its `SKILL.md`; hidden files are left out; symbolic links and binary files
are refused). Reviewers approve on the post's card or with `blastfurnace
skill_review version=sv_… decision=approve`. Workers list a run's skills
in the prompt, and agents read one with `blastfurnace skill_get
name=…` (the worker's `BLASTFURNACE_RUN` picks the run's Apprentice).

## Linking the client core into an app

```bash
cargo build --release -j2 -p blastfurnace-ffi
```

This gives `target/release/libblastfurnace_ffi.a` and the header
`crates/blastfurnace-ffi/blastfurnace.h`. For a local server, sign in with
`http://127.0.0.1:8640` (plain HTTP is allowed only on loopback).
