# Running Smithy

## Server

```bash
cargo build --release -j2 -p blastfurnace-server
```

```bash
./target/release/blastfurnace-server --data /var/lib/smithy serve \
  --listen 0.0.0.0:443 --tls-cert fullchain.pem --tls-key privkey.pem \
  --public-url https://smithy.example.com --name "Example"
```

- The first start creates `<data>/db.key`. Back it up somewhere safe and
  separate from the database. Or pass the key as `SMITHY_DB_KEY` (64 hex
  characters) from a secrets manager.
- Add `--pq-only` once every client supports post-quantum key exchange
  (the client core does).
- Behind a TLS-terminating proxy, listen on loopback, or pass
  `--insecure-http` if the proxy is on another host.

Accounts from the command line (the password comes from
`SMITHY_PASSWORD` or the first line of standard input):

```bash
blastfurnace-server --data /var/lib/smithy user add --handle aiko --name "Aiko Tanaka" --admin
```

```bash
blastfurnace-server --data /var/lib/smithy invite
```

```bash
blastfurnace-server --data /var/lib/smithy audit-verify
```

### More server commands

```bash
blastfurnace-server --data /var/lib/smithy serve … --dht-peer https://smithy.other.example
```

`--signpost` also publishes a signpost to this server on BitTorrent's
public DHT (it makes the address public, so it's off by default), and
`--signpost-key <hex>` finds Smithy nodes through someone else's.

```bash
blastfurnace-server --data /var/lib/smithy anchor --chain bch --command /usr/local/bin/bch-op-return --every 60
```

```bash
blastfurnace-server --data /var/lib/smithy logs --retention 90 --escrow frontierstack-escrow.json
```

```bash
blastfurnace-server --data /var/lib/smithy ai --provider claude
```

### File stores

To connect Google Drive, OneDrive and SharePoint, Dropbox, Box or Notion
by OAuth, register Smithy as an app with the provider (read-only scopes),
with the redirect address `<public-url>/v1/files/oauth`, and give the client
id and secret when connecting. Notion can also use an integration secret,
and Confluence an API token with the account's email.

### Connecting Gitea, Forgejo or GitHub

A space admin runs `connect_forge` (`blastfurnace connect_forge space=s_… forge=gitea`). It returns a URL
and secret. In the repository's webhook settings, set the URL, the
secret, content type `application/json`, and the events: pull requests,
issues, issue comments, reviews, statuses and releases.

## CLI

```bash
cargo build --release -j2 -p blastfurnace-cli
```

```bash
SMITHY_PASSWORD='…' blastfurnace sign_in server=https://smithy.example.com handle=aiko
```

```bash
blastfurnace lanes
```

```bash
blastfurnace post space=s_… title="Nightly build failed" type=incident body="See the log"
```

Arguments are `key=value` pairs (numbers, `true`/`false` and JSON lists
or objects are parsed), a JSON object, or `-` to read JSON from standard
input. `blastfurnace help` lists every action. The library is kept in
`~/Library/Application Support/Smithy CLI` (or `SMITHY_HOME`), encrypted
with the key in `key` there (or `SMITHY_KEY`).

Agents use the CLI the same way: sign in as an agent account, then
report with `run` (steps can be plain strings or `{text, state}`).

## Linking the client core into an app

```bash
cargo build --release -j2 -p blastfurnace-ffi
```

This gives `target/release/libblastfurnace_ffi.a` and the header
`crates/blastfurnace-ffi/smithy.h`. For a local server, sign in with
`http://127.0.0.1:8640` (plain HTTP is allowed only on loopback).
