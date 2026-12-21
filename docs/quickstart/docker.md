# Quick start: Docker

A server in a container, built from the `Dockerfile` in the repository's
root and run with its `compose.yaml`. The image holds the server
(`blastfurnace-server`), the command line client (`blastfurnace`) and the
web client's WebAssembly; it runs as an unprivileged user and keeps its
data in the volume at `/data`.

## 1. Build and start

```bash
git clone https://github.com/richardnorthcott/blastfurnace.git && cd blastfurnace
```

```bash
docker compose up -d --build
```

The build compiles everything from source, so the first one takes a
while. The server listens on port 8640, published on this machine's
loopback only (`127.0.0.1:8640`), with plain HTTP. Docker checks it with
`GET /.well-known/blastfurnace`; `docker compose ps` shows it healthy once
it answers.

```bash
docker compose logs -f furnace
```

The first start makes the database key, `db.key`, in the volume. To keep
it out of the volume, set `BLASTFURNACE_DB_KEY` (64 hex digits) from a
secret instead; `compose.yaml` shows where.

To open it to others, put a TLS proxy (Caddy, nginx, a tunnel) in front
of port 8640, and change `--public-url` in `compose.yaml` to the address
people reach it at (`https://blastfurnace.example.com`). The image's own
default command, for `docker run`, is the same without `--public-url`:

```bash
docker build -t blastfurnace .
```

```bash
docker run -d --name blastfurnace -p 127.0.0.1:8640:8640 -v blastfurnace-data:/data blastfurnace \
  serve --listen 0.0.0.0:8640 --insecure-http --tailscale off --no-bonjour --public-url https://blastfurnace.example.com
```

`--insecure-http` is needed because the server refuses plain HTTP on any
address but loopback unless it is behind a TLS proxy. More options are in
[RUNNING.md](../RUNNING.md).

## 2. The first admin

A new server has no admin, and registering first doesn't make one. Until
it has one it listens only on the container's own loopback, so port 8640
doesn't answer yet (`docker compose logs furnace` says it is waiting for
setup). Make the admin account with the server's own command, inside the
container:

```bash
docker compose exec -e BLASTFURNACE_PASSWORD='a long passphrase' furnace \
  blastfurnace-server admin create --handle me --name "Me"
```

Within a few seconds the server opens port 8640, with no restart. (The
setup token in `docker compose logs furnace` works too, from inside the
container.)

Invite people (each code works once, for 7 days):

```bash
docker compose exec furnace blastfurnace-server invite
```

## 3. Open the web client

Open http://127.0.0.1:8640/web (or `/web` at your public URL) and sign in.

## 4. Connect the CLI

Install the CLI on your own machine (the [macOS](macos.md) and
[Linux](linux.md) quick starts say how), then:

```bash
BLASTFURNACE_PASSWORD='…' blastfurnace sign_in server=http://127.0.0.1:8640 handle=me
```

```bash
blastfurnace lanes
```

Plain HTTP works only to this machine (loopback); from elsewhere use the
server's HTTPS address. `blastfurnace help` lists every action (see the
[actions reference](../reference/actions.md)); `blastfurnace mcp` gives
agents the same tools (see the [MCP reference](../reference/mcp.md)).

## 5. Back up

Everything is in the volume: the encrypted database (`blastfurnace.db`),
its key (`db.key`), files, logs and certificates. Stop the server, copy
the volume with a throwaway container, and start it again:

```bash
docker compose stop furnace
```

```bash
docker run --rm -v blastfurnace_furnace-data:/data:ro -v "$PWD":/backup debian:bookworm-slim \
  tar -czf /backup/blastfurnace-backup.tar.gz -C /data .
```

```bash
docker compose start furnace
```

Compose names the volume after the project folder
(`blastfurnace_furnace-data` for a checkout called `blastfurnace`;
`docker volume ls` shows it). Keep a copy of `db.key` somewhere separate
from the backups: without it the database can't be read, and with it
anyone holding a backup can. After restoring, check the audit log's
hash chain:

```bash
docker compose exec furnace blastfurnace-server audit-verify
```

## 6. Upgrade

Back up first. Then pull, rebuild and restart:

```bash
git pull && docker compose up -d --build
```

The data stays in the volume, and the server updates its database when
it starts. Before 1.0 a new version can change the protocol or the HTTP
API; read [CHANGELOG.md](../../CHANGELOG.md) before upgrading.
