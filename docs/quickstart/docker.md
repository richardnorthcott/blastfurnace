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
it out of the volume, as a Docker secret, add `compose.secrets.yaml`; its
first lines say how.

To open it to others, there are two ways. **With HTTPS of its own**, for a
machine whose port 443 people can reach: `compose.https.yaml` has the
server get a certificate from Let's Encrypt for your name and renew it.
Point the name at the machine, then put it in a file called `.env` beside
`compose.yaml`:

```bash
printf 'FURNACE_DOMAIN=chat.example.com\nFURNACE_EMAIL=you@example.com\n' > .env
```

```bash
docker compose -f compose.yaml -f compose.https.yaml up -d --build
```

That accepts [Let's Encrypt's subscriber
agreement](https://letsencrypt.org/repository/). HTTPS opens once the
first admin exists (step 2), and the first certificate can take a minute.
Give both `-f` files in the later commands on this page too, or put
`COMPOSE_FILE=compose.yaml:compose.https.yaml` in `.env` and leave them
out. `compose.secrets.yaml` can be added the same way.

**Behind a TLS proxy** (Caddy, nginx, a tunnel): put it in front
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

Backups are encrypted with a key of their own. Make one on the host, and
keep a copy away from the server and the backups:

```bash
(umask 077; openssl rand -hex 32 > backup_key)
```

Write a backup into a folder of the host while the server runs. The
container's account (10001) must be able to write to that folder and read
`backup_key`:

```bash
docker compose run --rm --no-deps -v /mnt/backups:/backups -v "$PWD/backup_key":/run/secrets/backup_key:ro \
  furnace backup make --to /backups --key file:/run/secrets/backup_key
```

Check it the same way with `backup verify /backups/blastfurnace-<time>
--key file:/run/secrets/backup_key`. If `make` says the key is on the
backup's own disk, keep `backup_key` on another one. Restoring is in [RUNNING.md](../RUNNING.md#backups).

## 6. Upgrade

Back up first. Then pull, rebuild and restart:

```bash
git pull && docker compose up -d --build
```

The data stays in the volume, and the server updates its database when
it starts. Within 1.x a new version
only adds to the protocol and the HTTP API; read
[CHANGELOG.md](../../CHANGELOG.md) before upgrading.
