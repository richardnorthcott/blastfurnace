# References

Made from the code, so they can't go stale; don't edit them by hand.

| File | What | Regenerate with |
| --- | --- | --- |
| [http-api.md](http-api.md) | Every HTTP route of the reference server, with links to the protocol section that describes it | `BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-client --lib generated_docs` |
| [openapi.json](openapi.json) | The same routes as an OpenAPI 3.1 description: parameters, request bodies, answers, auth | `BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-conformance --test openapi` |
| `openapi-X.Y.Z.json` | The description as released in version X.Y.Z, frozen by `scripts/release.sh` | never: kept as released |
| [actions.md](actions.md) | The client core's JSON actions | as http-api.md |
| [mcp.md](mcp.md) | The MCP tools of `blastfurnace mcp` and `/mcp` | as http-api.md |

`scripts/check.sh` fails when any of them is stale.

## The OpenAPI description

`blastfurnace-conformance --openapi` (code in
`crates/blastfurnace-conformance/src/openapi.rs`) reads every
`.route("…", …)` in `crates/blastfurnace-server/src` and each handler's
signature and body. Axum keeps its route table private, and annotating
400-odd handlers for a generator such as `utoipa` would be a large change
to keep in step by hand, so the description comes from the source the way
`http-api.md` does. What it can and can't know:

- **Typed:** path parameters; query parameters from a `Query<SomeStruct>`;
  request bodies from a `Json<SomeStruct>` or `Form<SomeStruct>`, with
  the struct's fields, their Rust types and their `#[serde(…)]` renames,
  defaults and skips (a field without `Option` or a default is required);
  nested structs and plain enums as shared schemas.
- **Keys only:** answers. Handlers build them with `json!({…})`, so an
  answer lists the top-level keys of the objects the handler returns
  (`x-blastfurnace-shape: keys`), with a type only where the value is a
  literal, and none marked required.
- **Loose** (`x-blastfurnace-shape: loose`): `Json<Value>` bodies, raw
  bytes and text, answers built in another function, enums with data.
  Each operation links (`externalDocs`) the section of the spec or
  `docs/protocol/` that describes it.
- **Auth** (`x-blastfurnace-auth`), from what the handler and the
  functions it calls do: `public`, `bearer` (a session token), `admin`
  (under `/v1/admin/` or through an admin helper; an admin's session
  token or an admin key), `token` (another bearer token: an app's, an
  integration's, an interaction's), `server-signature` (federation, spec
  §14), `webhook-signature` (an HMAC of the body with the hook's secret,
  or a provider's signature or secret header) or `counter-token` (the
  Counter's customer links). Routes with a secret in the path (a mail
  action link, a channel hook key) count as `public`.

`info.description` in the file gives the counts of what is typed and
what is loose.

## Checking each release against it

`scripts/release.sh`, before it builds, checks the description is
current, compares it with the newest earlier
`docs/reference/openapi-<version>.json` with
`blastfurnace-conformance --openapi-diff OLD NEW`, and stops on a
breaking change unless given `--allow-breaking`. It then freezes the
description as `openapi-<this version>.json`, to commit with the release.

Breaking: a path or method removed; a new required query parameter or
request field, or an optional one made required; a request body made
required; a request or answer field's type changed; an answer field
removed; a content type changed; auth tightened (`public` to signed in,
`bearer` to `admin`). Additions (paths, methods, optional parameters and
fields, answer fields) pass. Loose parts can't be compared: if an answer
that listed its keys becomes loose, or a `json!` type isn't a literal,
the check says nothing about it, so read the diff of `openapi.json` too. Paths compare by shape, so renaming a path
parameter isn't a change.

`cargo test -p blastfurnace-conformance --test openapi` also runs the
comparison (from 1.0 it fails on a break; before, it lists them) and a
light live check: it starts the reference server, signs up, calls a
sample of the described `GET` routes (the core ones first) with and
without a sign-in, and checks the auth, the status and the answers'
field types. `blastfurnace-conformance --server URL --openapi-live
docs/reference/openapi.json` does the same against any test server.
