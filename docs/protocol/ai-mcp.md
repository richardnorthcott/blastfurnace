# The server's AI and MCP

The server's AI, the server as an MCP server, and remote MCP servers.
Part of the [protocol reference](README.md).

## The server's AI (`ai.providers`, `ai.complete`)

`GET /v1/ai/providers` (any account) lists what `PUT /v1/admin/ai` takes,
grouped as apps show it: `subscriptions` (`claude-code`, `codex`; no
key), `local` (`custom`: an AI on the server's machine by `port` alone,
kept as `http://127.0.0.1:<port>/v1`, or any OpenAI-compatible
`endpoint`; `relays: true` when it passes prompts on to the internet, so
it doesn't count as a model on this machine) and `api_keys` (30 providers
in FrontierStack's order: `{id, name, base}`). `server_ai` answers
`{provider, model, endpoint, relays, local, has_key}`. The provider name
an older local proxy setting used is still taken, as `custom` at
`http://127.0.0.1:8317/v1` with `relays`.
`GET /v1/admin/ai/models` (server admins) asks the configured provider
which models it offers: `{provider, models}`.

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
| `GET /.well-known/oauth-protected-resource/mcp` | The same document, at the path-suffixed address (RFC 9728) some clients ask for `/mcp` |
| `GET /.well-known/oauth-authorization-server` | RFC 8414 metadata |
| `POST /oauth/register` | RFC 7591; public clients (`none`) |
| `GET`/`POST /oauth/authorize` | sign-in page; PKCE S256 required |
| `POST /oauth/token` | `authorization_code`, `refresh_token` |
| `POST /mcp` | JSON-RPC, bearer access token |
| `GET /v1/connectors`, `DELETE /v1/connectors/{id}` | yours, each with its `grants`; removing signs its device out |
| `PUT /v1/connectors/{id}/grants {grants: [names]}` | replaces what a connector was given; only its person, from the app |
| `GET /v1/connectors/permissions` | every capability with its words and `scoped`, `grant` or `denied`, for a settings screen |

A connector is a device of the person's account named after the client
("Claude (Studio)"). Client actions: `connector_url {space?}`,
`connectors`, `disconnect_connector {connector}`,
`connector_permissions`, `connector_grants {connector, grants}`.
`blastfurnace mcp space=<id>` keeps a stdio session to one workspace the
same way.

Each connector may read and post in its spaces; anything more (changing
tasks, reading code, starting agents, managing a space…) is a box the
person ticks on the sign-in page, unticked at first, or a later
`connector_grants`. Files, commands, credentials, accounts and
administrators can't be given to a connector at all. Connectors from
before this start with nothing ticked. The list is in the
[MCP reference](../reference/mcp.md#permissions).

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

Some servers answer `initialize` and `tools/list` to anyone and give the
401 only to `tools/call`. So the well-known addresses are asked after a
success too, and metadata whose `resource` is this server's address (or a
path above it) means the same as a 401. Metadata about anything else on
that host is ignored. A connection that was kept as one without a sign-in
is looked at again by `POST …/sign_in`.

**Finishing a sign-in (`signin.code`).** A sign-in link works in any
browser, so what the provider gives back waits: the page the browser comes
back to shows a six-digit code and who started the sign-in, and nothing is
connected until that person sends it, `POST …/sign_in {code}` (the actions
take `code`), answering `{status: "connected"}`. Someone else's code, or a
wrong one, is refused; after five wrong ones, or ten minutes, the sign-in
starts again. Until then the connection goes on with what it had.

`POST /v1/mcp/{id}/rpc` passes JSON-RPC on with the token, carrying
`Mcp-Session-Id` and `MCP-Protocol-Version` both ways and returning JSON
or an event stream as the server sent it. A call goes through when the
server is granted (`PUT /v1/mcp/{id}/grants {account, on}`) to the
Apprentice of the run named by `?run=` (or `X-Blastfurnace-Run`) while
that run is live, to the caller's own account, or when the caller is a
space admin. Every `tools/call` is recorded (tool, account, run, agent,
outcome, duration; not the arguments) and listed by `GET
/v1/mcp/calls?run=` or `?mcp=`. `GET /v1/mcp` lists servers without
secrets; `POST /v1/mcp/{id}/sign_in` makes a fresh link; `DELETE /v1/mcp/{id}`
removes one (space admins).

**What agents may change (`mcp.changes`).** Each server has a rule,
`changes`, given when it is added or with `PUT /v1/mcp/{id} {changes}`
(`mcp_changes`):

| `changes` | What passes |
|---|---|
| `read` | MCP's own reading methods, and tools the MCP server lists with `annotations.readOnlyHint: true` |
| `ask` | The same, and any other tool once a person says yes to that call |
| `allow` (the default) | Everything |

A tool that says nothing about itself counts as one that changes things,
and the server reads the marks from the MCP server itself, at most five
minutes old. They are only as good as the MCP server's word. Under `read`
and `ask` a message is one JSON-RPC object, not a batch; other methods are
refused, and an agent can't answer a question the MCP server puts to its
user. A call that isn't let through is answered as a tool error that says
what to do.

The connection acts with the rights of whoever signed in to it
(`signed_in_by`). A space admin can make the rule stricter; only that
person can make it looser, and only that person answers under `ask`. The
question is a comment by @furnace on the run's post, with a card of kind
`mcp_change` whose buttons run `mcp_answer` (`POST /v1/mcp-asks/{ask}
{approve, post?}`). It shows the tool and its arguments in full, with
known secrets blacked out. A yes is for the same tool and arguments, in
that run, once, for ten minutes. The call waits up to 45 seconds for it,
then tells the agent to call again. Without a run there is nowhere to ask,
so the call is refused. Removing the server, taking it
from the Apprentice, the run's end, a new sign-in or another rule ends what
was asked or allowed. When nobody answers in ten minutes the question
lapses, and the agent is told to leave the change for later.

While that person's account is limited to areas (`access.areas`), nobody
can use the server with their sign-in, reading included.

The MCP server's own approvals come after this. When it answers that its
owner has to open a page first and nothing has run yet
(`URLElicitationRequiredError`, `input_required`, or a tool error that
starts with "Nothing has run yet"), the yes still counts for the same call
afterwards, and the agent gets the page's address as text. After any other
answer, or none, it is used up, so nothing is done twice. When none came,
the agent is told that the change may or may not have been made.

**ACP agents.** A node gives an agent whose `initialize` answer has
`mcpCapabilities.http` the servers granted to its Apprentice, in
`session/new`. Each is an address on the node itself with a secret in its
path, good while the run lasts; the node passes messages on to
`/v1/mcp/{id}/rpc?run=` with its own session. The agent never has a token.
A run held to a host filter reaches them through the filter's own port. A
run whose policy has network `none` gets none.

