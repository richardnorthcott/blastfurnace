# The server's AI and MCP

The server's AI, the server as an MCP server, and remote MCP servers.
Part of the [protocol reference](README.md).

## The server's AI (`ai.providers`, `ai.complete`)

`GET /v1/ai/providers` (any account) lists what `PUT /v1/admin/ai` takes,
grouped as apps show it: `subscriptions` (`vibeproxy`, `claude-code`,
`codex`; no key), `local` (`custom`, an OpenAI-compatible endpoint) and
`api_keys` (30 providers in FrontierStack's order: `{id, name, base}`).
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

