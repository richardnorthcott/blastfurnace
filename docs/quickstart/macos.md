# Quick start: macOS

A server on your Mac at `http://127.0.0.1:8640`, with you as its admin.

## 1. Install

With [Homebrew](https://brew.sh), which installs the server
(`blastfurnace-server`) and the command line client (`blastfurnace`):

```bash
brew install richardnorthcott/tap/blastfurnace
```

```bash
brew services start blastfurnace
```

The server now starts at login on 127.0.0.1:8640. Its encrypted data is
in `$(brew --prefix)/var/blastfurnace` and its log in
`$(brew --prefix)/var/log/blastfurnace.log`.

Or build from source (you need Rust and the Xcode command line tools):

```bash
git clone https://github.com/richardnorthcott/blastfurnace.git
```

```bash
cd blastfurnace && cargo build --release --locked -p blastfurnace-server -p blastfurnace-cli
```

```bash
./target/release/blastfurnace-server --data ~/blastfurnace-data serve --listen 127.0.0.1:8640 --name "My team"
```

Add `-j2` to the build on a Mac short of memory. The first start makes
the database key, `db.key`, in the data folder. Copy the two programs
somewhere on your `PATH` (`/usr/local/bin`, say) to use the commands below
as they are.

If your Mac is on a Tailscale network with HTTPS certificates turned on,
the server also listens on its Tailscale address with HTTPS and uses that
as its public URL (`--tailscale off` turns it off). See "Reaching it from
other machines" in [RUNNING.md](../RUNNING.md#reaching-it-from-other-machines).

## 2. The first admin

The first account registered on a server becomes its admin:

```bash
BLASTFURNACE_PASSWORD='a long passphrase' blastfurnace register server=http://127.0.0.1:8640 handle=me name="Me"
```

This also signs the command line client in as you. Then invite people
(each code works once, for 7 days):

```bash
blastfurnace invite
```

## 3. Open the web client

Open http://127.0.0.1:8640/web and sign in with your handle and password.
The browser makes its own signing key, so what you post there is signed
by you.

If the page says the WebAssembly isn't installed (Homebrew installs it
only from a release that publishes it), build it from a source checkout
and copy it into the data folder's `web/`:

```bash
rustup target add wasm32-unknown-unknown && scripts/build-web.sh
```

```bash
mkdir -p "$(brew --prefix)/var/blastfurnace/web" && cp web/blastfurnace.wasm "$(brew --prefix)/var/blastfurnace/web/"
```

## 4. Connect the CLI

`register` already signed this Mac's CLI in. To sign in again, or as
another account:

```bash
BLASTFURNACE_PASSWORD='…' blastfurnace sign_in server=http://127.0.0.1:8640 handle=me
```

```bash
blastfurnace lanes
```

`blastfurnace help` lists every action (see the
[actions reference](../reference/actions.md)). Plain HTTP works only to
this machine (loopback); from other machines use the server's HTTPS
address. To give Claude Code, Codex or another agent the same tools, run
`blastfurnace mcp` as an MCP server (see the [MCP reference](../reference/mcp.md)).

## 5. Back up

Everything is in the data folder: the encrypted database
(`blastfurnace.db`), its key (`db.key`), files, logs and certificates.
Stop the server, copy the folder, and start it again:

```bash
brew services stop blastfurnace
```

```bash
tar -czf ~/blastfurnace-backup-$(date +%Y%m%d).tar.gz -C "$(brew --prefix)/var" blastfurnace
```

```bash
brew services start blastfurnace
```

Keep a copy of `db.key` somewhere separate from the backups (a password
manager, say): without it the database can't be read, and with it anyone
holding a backup can. Or keep the key out of the folder entirely by
passing it as `BLASTFURNACE_DB_KEY` (64 hex digits). After restoring,
check the audit log's hash chain:

```bash
blastfurnace-server --data "$(brew --prefix)/var/blastfurnace" audit-verify
```

## 6. Upgrade

Back up first. Then:

```bash
brew upgrade blastfurnace && brew services restart blastfurnace
```

From source, pull, rebuild and restart the server the same way you
started it:

```bash
git pull && cargo build --release --locked -p blastfurnace-server -p blastfurnace-cli
```

The server updates its database when it starts. Before 1.0 a new version
can change the protocol or the HTTP API; read
[CHANGELOG.md](../../CHANGELOG.md) before upgrading.
