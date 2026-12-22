# The Library, memory, file stores, tools, spend and logs

Server-side features that keep what a team knows and what it spends. None
of them changes the event format: their state is the server's, kept in
its encrypted database (or, for the Library and memory, in a folder the
host chose), not signed team data. Every request needs a session or token
(`Authorization: Bearer …`). Errors are `{error, code}` as everywhere
([basics.md](basics.md)). Times are milliseconds since 1970.
[docs/FEATURES.md](../FEATURES.md) says what people see.

## Notes: paths and limits

The Library and memory hold Markdown notes named by a relative path:

- ends in `.md`, at most 200 bytes, no leading `/`, no `\`, no empty, `.`
  or `..` segment, no segment starting with `.`, no control characters;
- a note is at most 512 KB; at most 5,000 notes and 64 MB in all per book.

A note is `{path, body?, size, updated_at, updated_by?}`; lists leave out
`body`. Bodies pass the prompt firewall (`guard`) before they are kept.
When the host sets `--library-vault` or `--memory-vault`, the book is a
plain folder of Markdown files instead (for Obsidian and the like).

## The Library (`library`)

The team's specs, manuals, past jobs and logs. Anyone on the server may
add to and fix the open shelves, like a wiki. The Scribe (@furnace)
keeps three shelves, each under a space id: `Jobs/<space>/…`,
`Logs/<space>/…` and `Files/<space>/…` (file store cards). Only that
space's members read them, and only the Scribe and Maesters write them.
`Tools/…` changes only through tool review (below). A Maester may read,
write and remove anything; server admins are always Maesters.

| Request | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/library` | | `{notes: [note], maester, vault, spaces: {id: name}}`: the notes you may read |
| `GET /v1/library/doc?path=` | | a note with its `body` |
| `PUT /v1/library/doc` | `{path, body}` | `{ok: true}` |
| `DELETE /v1/library/doc?path=` | | `{ok: true}` (Maesters, or the open shelves' rules) |
| `GET /v1/admin/maesters` | | `[{id, handle, name}]` (server admins) |
| `PUT /v1/admin/maesters` | `{handle, on}` | makes someone a Maester or not (server admins) |

Every write and delete is in the audit log (`library_written`,
`library_deleted`).

## The team's memory (`memory`)

Short notes agents and people keep for each other: conventions,
decisions, where things are. Anyone on the server reads and writes them,
agents included; link guests don't write.

| Request | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/memory` | | `{notes: [note], vault}` |
| `GET /v1/memory/note?path=` | | a note with its `body` |
| `PUT /v1/memory/note` | `{path, body}` | `{ok: true}` |
| `DELETE /v1/memory/note?path=` | | `{ok: true}`: whoever wrote it last, or a server admin |

Audit: `memory_written`, `memory_deleted`.

## File stores (`files`)

A space admin connects a file store to a space. Every 30 minutes the
server lists what changed and keeps a card for each file in the Library
under `Files/<space>/<store>/`: name, link, kind, who changed it and
when, and for documents with plain text the first 16 KB of it. The files
stay where they are; Blastfurnace only reads. Tokens and secrets stay in
the server's database and are never sent to devices.

`provider` is one of `google` (Google Drive), `microsoft` (OneDrive and
SharePoint), `dropbox`, `box`, `notion` or `confluence`. `config`:

- OAuth providers: `client_id` and `client_secret` (the host's app with
  that provider); then sign in.
- `notion`: `token` (an integration token), or OAuth as above.
- `confluence`: `base_url` (https), `email` and `api_token`.
- optional `folder`, where the provider has one.

| Request | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/files?space=` | | `[{id: "fs_…", space, space_name, provider, provider_name, name, folder, following, browse, signed_in_as, notes, problem, last_sync, status, files}]` |
| `POST /v1/files` | `{space, provider, name, config}` | `{id, status}`: `waiting` (a token was given; the first listing starts) or `needs sign-in` |
| `GET /v1/files/{id}/sign-in` | | `{url, redirect_uri}`: open `url` in a browser |
| `GET /v1/files/oauth?state=&code=` | | the provider's redirect back; an HTML page |
| `POST /v1/files/{id}/sync` | | the listing's result, or `{running: true, status}` after 25 seconds (it goes on) |
| `DELETE /v1/files/{id}` | | `{ok: true}` (space admins) |

Secrets (`client_secret`, `token`, `api_token`) are never in an answer.
Choosing a OneDrive or SharePoint library, search and attaching a file to
a post: [integrations.md](integrations.md#file-stores-onedrive-and-sharepoint-filesbrowse).
File attachments (`files.attachments`, ids `f_…`) are in
[basics.md](basics.md).

## Make me a tool (`tools`)

Someone asks for a tool; an Apprentice (agent) builds it on a node; an
Artisan reviews it; a Master Smith (server admin) puts it on the shelf
(`Tools/<name>.md` in the Library) for everyone. Nothing is installed
until a person has read it, and whoever built it can't approve it. The
thread is an ordinary Request post in the space.

`kind` is `cli`, `skill`, `mcp` or `memory`. `status` goes `requested`
→ `built` → `approved` or `rejected` → `installed`; a rejected tool can
be built again.

| Request | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/tools?id=` | | `[{id, space, space_name, post, name, kind, description, status, updated_at, note, requested_by, built_by, reviewed_by, files}]`: `files` is the names in a list, the contents with `id`. Members of the space and admins see a tool; installed ones are seen by everyone |
| `POST /v1/tools` | `{space, name, kind, description, agent?}` | `{id, post, asked}`: the Request post, and the agent asked to build it |
| `PUT /v1/tools/{id}/files` | `{files: {path: text}}` | `{id, status: "built"}` (the builder) |
| `POST /v1/tools/{id}/review` | `{approve, note?}` | `{id, status}` (not the builder) |
| `POST /v1/tools/{id}/install` | | `{id, status: "installed", shelf}` (Master Smiths, once approved) |

## Spend (`spend`)

What AI and SaaS cost, per person, space, vendor, kind, item or month.
Lines come from the server's own AI calls (priced from the price table),
from nodes and agents reporting usage, and from imports. Amounts in
answers are in the currency's units (kept as millionths). People see
their own lines and those of spaces they run; server admins see
everyone's.

A line (`entries[]`): `{at?, person?, space?, vendor, item?, kind?,
amount?, currency?, tokens_in?, tokens_out?, note?, source?}`. `person`
is a handle or account id, empty for a shared cost. A line with tokens
and no amount is priced from the table by `item` (the model).

| Request | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/spend?by=&from=&to=` | `by`: `person` (default), `space`, `vendor`, `kind`, `item` or `month`; the last 30 days by default | `{by, from, to, rows: [{key, currency, amount, tokens_in, tokens_out, lines, unpriced}], totals: {currency: amount}, scope, gaps: [text]}` |
| `GET /v1/spend/lines?limit=` | at most 200 by default | the latest lines you may see |
| `POST /v1/spend` | `{entries: [line]}`, at most 1,000 | `{added: [id]}` |
| `POST /v1/spend/import` | `{csv, source?}`: `date,person,space,vendor,item,kind,amount,currency,note`, dates `YYYY-MM-DD`, a header row skipped | `{imported, errors}` |
| `GET /v1/spend/prices` | | `{model: {input, output, currency}}`: per million tokens, in millionths |
| `PUT /v1/spend/prices` | `{model, price?: {input, output, currency}}` | `{ok: true}`; no `price` goes back to the built-in one (Master Smiths) |
| `DELETE /v1/spend/line/{id}` | | `{ok: true}` |

`gaps` says what the report can't know: lines with tokens and no price,
costs only imports can fill in, and AI on people's machines that isn't
reported.

## The server's logs (`logs`)

Every AI call the server makes, with prompt and answer, is written to
encrypted log segments under `<data>/logs` (the PLE1 format devices use),
so a Master Smith or an escrow holder can audit what was sent. Segments
older than the retention period (90 days by default) are shredded. There
is no HTTP route: on the server's machine, `blastfurnace-server logs`
lists them, `--read NAME` reads one (the read is audited), `--escrow
FILE` adds a FrontierStack escrow holder's certificate and `--retention
DAYS` sets how long they're kept (1 to 3,650).
