# Quick start: Linux

A server run by systemd, listening on loopback behind a TLS proxy, with
you as its admin. Commands are for Debian and Ubuntu; other
distributions have the same packages under their own names.

## 1. Install

Homebrew works on Linux too (`brew install richardnorthcott/tap/blastfurnace`,
then follow the [macOS quick start](macos.md)). Otherwise build from
source. You need Rust (stable, from [rustup](https://rustup.rs)), a C
compiler and OpenSSL's headers for SQLCipher:

```bash
sudo apt install build-essential pkg-config libssl-dev git
```

```bash
git clone https://github.com/richardnorthcott/blastfurnace.git && cd blastfurnace
```

```bash
cargo build --release --locked -p blastfurnace-server -p blastfurnace-cli
```

Add `-j2` on a machine short of memory. Install the two programs, and the
web client's WebAssembly where the server looks for it
(`../share/blastfurnace/web` next to the program):

```bash
sudo install -m 755 target/release/blastfurnace-server target/release/blastfurnace /usr/local/bin/
```

```bash
rustup target add wasm32-unknown-unknown && scripts/build-web.sh
```

```bash
sudo install -D -m 644 web/blastfurnace.wasm /usr/local/share/blastfurnace/web/blastfurnace.wasm
```

## 2. Run it with systemd

Make a system user for it:

```bash
sudo useradd --system --home-dir /var/lib/blastfurnace --shell /usr/sbin/nologin blastfurnace
```

Save this as `/etc/systemd/system/blastfurnace.service`, with your own
public URL and name:

```ini
[Unit]
Description=Blastfurnace server
After=network-online.target
Wants=network-online.target

[Service]
User=blastfurnace
Group=blastfurnace
StateDirectory=blastfurnace
StateDirectoryMode=0700
Environment=BLASTFURNACE_DATA=/var/lib/blastfurnace
ExecStart=/usr/local/bin/blastfurnace-server serve --listen 127.0.0.1:8640 --public-url https://blastfurnace.example.com --name "Example"
Restart=on-failure
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload && sudo systemctl enable --now blastfurnace
```

```bash
journalctl -u blastfurnace -f
```

The first start makes the database key, `db.key`, in
`/var/lib/blastfurnace`. Before real use, move it out
of the data folder into a systemd credential:
[The database key](../RUNNING.md#the-database-key).

The server speaks plain HTTP on loopback; put a TLS proxy in front that
forwards your public name to `127.0.0.1:8640` (with Caddy,
`reverse_proxy 127.0.0.1:8640`). Or let the server do TLS itself with
`--tls-cert` and `--tls-key`, or join a Tailscale network: see "Reaching
it from other machines" in
[RUNNING.md](../RUNNING.md#reaching-it-from-other-machines). On a
headless server, `--no-bonjour` stops the local network announcement.

Check it answers:

```bash
curl -s http://127.0.0.1:8640/.well-known/blastfurnace
```

## 3. The first admin

The first account registered on a server becomes its admin. On the
server:

```bash
BLASTFURNACE_PASSWORD='a long passphrase' blastfurnace register server=http://127.0.0.1:8640 handle=me name="Me"
```

Or make accounts with the server's own command, run as the service's
user against its data folder (it asks for the password, or reads it from
`BLASTFURNACE_PASSWORD`):

```bash
sudo -u blastfurnace blastfurnace-server --data /var/lib/blastfurnace user add --handle me --name "Me" --admin
```

Invite others with `blastfurnace invite` (signed in as an admin), or
with `blastfurnace-server --data /var/lib/blastfurnace invite` the same
way as `user add`.

## 4. Open the web client

Open `https://blastfurnace.example.com/web` (your public URL) and sign in.

## 5. Connect the CLI

On your own machine:

```bash
BLASTFURNACE_PASSWORD='…' blastfurnace sign_in server=https://blastfurnace.example.com handle=me
```

```bash
blastfurnace lanes
```

The CLI keeps its encrypted library in `~/.local/share/blastfurnace` (or
`BLASTFURNACE_HOME`). `blastfurnace help` lists every action (see the
[actions reference](../reference/actions.md)); `blastfurnace mcp` gives
agents the same tools (see the [MCP reference](../reference/mcp.md)).

## 6. Back up

Backups are encrypted with a key of their own. Make it once, and keep a
copy somewhere away from the server and the backups:

```bash
sudo -u blastfurnace blastfurnace-server backup new-key --key file:/mnt/keys/backup.key
```

Then, while the server runs, write a backup to another disk:

```bash
sudo -u blastfurnace blastfurnace-server --data /var/lib/blastfurnace backup make --to /mnt/backups --key file:/mnt/keys/backup.key
```

Check it can be restored, with the folder the last command printed:

```bash
sudo -u blastfurnace blastfurnace-server --data /var/lib/blastfurnace backup verify /mnt/backups/blastfurnace-<time> --key file:/mnt/keys/backup.key
```

Restoring, and the places a key can be kept, are in
[RUNNING.md](../RUNNING.md#backups). Memory and Library vaults kept as
plain files, and TLS certificates, aren't in it.

## 7. Upgrade

Back up first. Then pull, rebuild, install and restart:

```bash
git pull && cargo build --release --locked -p blastfurnace-server -p blastfurnace-cli
```

```bash
sudo install -m 755 target/release/blastfurnace-server target/release/blastfurnace /usr/local/bin/
```

```bash
sudo systemctl restart blastfurnace
```

Rebuild the WebAssembly too (`scripts/build-web.sh`, then install it as
in step 1). The server updates its database when it starts. Within 1.x a new version
only adds to the protocol and the HTTP API; read
[CHANGELOG.md](../../CHANGELOG.md) before upgrading.
