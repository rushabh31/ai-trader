# Running Ennead AI in Docker

This runs the multi-user desk (`adt desk`) in a container. Ennead AI is the product; `adt`
is its command, and the image also links it as `ennead`. Everyone signs in with their
own account. Each user connects their own Alpaca, model (Typesafe, Anthropic or any
OpenAI-compatible endpoint) and news keys in **Settings → Connections**, and their journal
lives in its own SQLite file.

What runs where:

| Service | Profile | What it does |
|---|---|---|
| `migrate` | default | Runs `adt db migrate` against `auth.db`, then exits. The app waits for it. |
| `app` | default | The desk on port 8000 in the container. It is published on `127.0.0.1:8080` only. |
| `caddy` | `proxy` | TLS on ports 80 and 443 with automatic Let's Encrypt certificates. Use it with `deploy/compose.proxy.yml`. |
| `backup` | `backup` | Runs `adt db backup` every `ADT_BACKUP_INTERVAL_HOURS` (default 6) and keeps `ADT_BACKUP_KEEP` snapshots (default 14). |
| `admin` | `tools` | One-off `adt` commands against the data volume, such as adding users, checking status or restoring. |

Volumes: `adt-data` (`/data`: `auth.db`, the owner's `journal.db`, `users/<id>/journal.db`,
news bot files), `adt-backups` (`/backups`), and `caddy-data` and `caddy-config`
(certificates).

Not in the container: the Claude and Robinhood autopilot (`adt autopilot run`) and the order
guard hook. They stay host CLI features for the owner.

Every container runs as uid 10001 with a read-only root filesystem, `/tmp` on tmpfs, all
Linux capabilities dropped, `no-new-privileges` and an init process. Caddy keeps only
`NET_BIND_SERVICE`. `migrate`, `backup` and `admin` have no network at all.

## Requirements

- Docker Engine 24+ with Compose v2.24+ (for `env_file: required` and `!reset`).
- About 2 GB of free disk to build the image. The runtime image is about 100 MB.
- A local disk for the volumes. SQLite on NFS or other network storage is not supported.

All commands run from the repository root.

## First run

```sh
# 1. Settings (non-secret). Edit as needed.
cp deploy/env.example deploy/adt.env

# 2. Secret files. Every file must exist; an empty file means "not set".
mkdir -p secrets && chmod 700 secrets
touch secrets/adt_master_key secrets/alpaca_api_key secrets/alpaca_secret_key \
      secrets/typesafe_api_key secrets/news_api_key

# 3. Build the image.
docker compose build

# 4. Generate the master key that encrypts users' stored keys.
docker compose run --rm -T admin auth keygen > secrets/adt_master_key

# 5. Optional: the owner's own keys (user 1 uses these instead of Settings).
printf '%s' 'PK...'  > secrets/alpaca_api_key
printf '%s' 'abc...' > secrets/alpaca_secret_key

# 6. Linux only: let the container user read the secret files (see "Secrets").
sudo chown 10001:10001 secrets/* && sudo chmod 0400 secrets/*

# 7. Create auth.db, then the first account (the owner, always an admin).
docker compose run --rm migrate
docker compose run --rm admin user add alice

# 8. Start.
docker compose up -d
docker compose ps        # app should become "healthy"
```

Open <http://127.0.0.1:8080> and sign in as `alice`. To reach it from another machine
without the proxy, use an SSH tunnel (`ssh -L 8080:127.0.0.1:8080 server`) or a VPN such as
Tailscale. The port is never published on a public interface.

Add `--env-file deploy/adt.env` to `docker compose` commands if you set `ADT_HTTP_PORT`,
`ADT_IMAGE` or `ADT_DOMAIN` there. Compose substitutes those names into the YAML from your
shell or from that file. Do not keep the stack's settings in a `.env` next to
`docker-compose.yml`, because that file is also your host `.env`.

## Creating the admin

The first `adt user add` claims user 1, the owner, and makes it an admin whatever `--role`
says. It asks for the password twice on the terminal. For scripts:

```sh
printf '%s\n' "$PASSWORD" | docker compose run --rm -T admin user add alice --password-stdin
```

In the container the desk listens on `0.0.0.0`. It refuses to start (exit 2) until an active
admin exists, the master key is set and cookies are Secure. That is why the admin is
created with `admin` before `docker compose up`.

## Adding and managing users

Admins can add users on the **Admin** page in the desk. The same is possible from the
command line:

```sh
docker compose run --rm admin user add bob --role trader     # trader | viewer | admin
docker compose run --rm admin user list
docker compose run --rm admin user passwd bob
docker compose run --rm admin user role bob viewer
docker compose run --rm admin user disable bob               # revokes sessions, stops autopilot
docker compose run --rm admin user enable bob
docker compose run --rm admin user sessions bob --revoke
```

New users connect their own keys after they sign in, in **Settings → Connections** (a short
welcome flow walks them through it). Live
trading needs three things: the server switch `ALPACA_LIVE_TRADING=true` in
`deploy/adt.env` (off by default), a verified live Alpaca connection, and the user
switching to live with their password and the typed confirmation `LIVE`.

## Secrets

Secrets never go in the image, in `deploy/adt.env` or in `docker-compose.yml`. Each one is
a file in `./secrets/`. Compose mounts it at `/run/secrets/<name>`, and the app reads it
through `<NAME>_FILE`, for example `ADT_MASTER_KEY_FILE=/run/secrets/adt_master_key`. A
non-empty `NAME` variable would win over `NAME_FILE`, so do not set the plain variables.

| File | Variable | Used for |
|---|---|---|
| `adt_master_key` | `ADT_MASTER_KEY` | Encrypts every user's stored connections. Required before anyone can save keys. |
| `alpaca_api_key`, `alpaca_secret_key` | `ALPACA_API_KEY`, `ALPACA_SECRET_KEY` | The owner's Alpaca account. |
| `typesafe_api_key` | `TYPESAFE_API_KEY` | The owner's model key for headline judgments. |
| `news_api_key` | `NEWS_API_KEY` | The owner's NewsAPI key. |

The owner's files are the *server environment* keys. The owner can also save keys in
**Settings → Connections**; a key saved there wins and the file stays as the fallback
(labelled "From the server environment"). Anthropic and OpenAI-compatible keys are easiest
to add in Settings. To supply them as files instead, add `ANTHROPIC_API_KEY_FILE` or
`OPENAI_API_KEY_FILE` and a matching secret in a compose override; the plain model names
(`ADT_ANTHROPIC_MODEL`, `OPENAI_BASE_URL`, `ADT_OPENAI_MODEL`) go in `deploy/adt.env`.

Compose bind-mounts these files with their host owner and mode. On Linux the container user
(uid 10001) must be able to read them, so run `sudo chown 10001:10001 secrets/*` and
`sudo chmod 0400 secrets/*`. Docker Desktop on macOS and Windows needs no change. Keep
`secrets/` out of git and out of backups of the data volume. Add `secrets/` and
`deploy/adt.env` to `.gitignore` if they are not there yet.

## TLS

Use Caddy for a public host name. Point DNS at the server, open ports 80 and 443, then
run:

```sh
export ADT_DOMAIN=desk.example.com
docker compose -f docker-compose.yml -f deploy/compose.proxy.yml --profile proxy up -d
```

To avoid repeating the flags, set them in the shell once:

```sh
export COMPOSE_FILE=docker-compose.yml:deploy/compose.proxy.yml COMPOSE_PROFILES=proxy
```

The overlay `deploy/compose.proxy.yml` does three things:

- It stops publishing the app, so only Caddy listens.
- It sets `DESK_PUBLIC_ORIGIN=https://$ADT_DOMAIN` for the origin check.
- It sets `DESK_TRUSTED_PROXY=true`, so the desk takes the client IP from Caddy's
  `X-Forwarded-For` for rate limiting and the audit log.

Never set `DESK_TRUSTED_PROXY=true` while the app port is reachable without the proxy.
Anyone who can reach the port could then forge their IP address.

Caddy stores certificates in `caddy-data`; keep that volume. To give Let's Encrypt a
contact address, add `email you@example.com` to the global block in `deploy/Caddyfile`. To
use nginx or another proxy instead, keep the same three rules: terminate TLS, replace
`X-Forwarded-For` (never append to it), and pass WebSocket upgrades for `/ws`.

## Backups and restore

`adt db backup --out DIR` writes `DIR/adt-<UTC timestamp>/` with:

- `auth.db`
- the owner's `journal.db`
- every `users/<id>/journal.db`
- `manifest.json` with the row count of each table

It copies each file with SQLite's online backup API, so it is safe while the desk runs.
Files are 0600 and directories 0700. A snapshot appears only once it is complete. Older
snapshots beyond `ADT_BACKUP_KEEP` (default 14) are deleted. Nothing else in `DIR` is
touched.

Scheduled backups:

```sh
docker compose --profile backup up -d     # first snapshot now, then every 6 hours
docker compose logs backup
```

One backup now, and a copy off the host:

```sh
docker compose run --rm admin db backup --out /backups
docker run --rm -v adt_adt-backups:/b:ro -v "$PWD":/out debian:bookworm-slim \
  tar -C /b -czf /out/adt-backups.tgz .
```

The master key is not in the snapshots. Back it up separately, somewhere else, such as a
password manager. A snapshot without its key still restores accounts and journals, but
every stored connection is then unreadable, and users must enter their keys again. A key
without the snapshots is useless. Both are needed.

Restore:

```sh
docker compose stop app
docker compose run --rm admin db restore --from /backups/adt-20261207T120000Z      # shows what it will overwrite
docker compose run --rm admin db restore --from /backups/adt-20261207T120000Z --yes
docker compose up -d
```

`restore` checks every file in the snapshot against its manifest before it writes
anything. It then copies each database over the live one and reports any user journal the
snapshot does not have. Those journals are left in place. Use `adt db restore` rather than
copying files: a plain copy over `/data` is safe only after deleting every `*-wal`,
`*-shm` and `*-journal` file there, because SQLite would pair a leftover one from an
unclean stop with the copied database and corrupt it. Restore needs the
master key that was in use when the snapshot was taken. If you rotated the key since then,
use the old key.

To list snapshots: `docker compose run --rm --entrypoint ls admin -l /backups`.

## Master key

- Generate it with `adt auth keygen`: 32 random bytes in base64.
- In Docker the key is required: the desk listens on `0.0.0.0` in the container and
  refuses to start without it. The image sets `ADT_MASTER_KEY_AUTOGEN=false`, so a
  container never writes a key file onto the data volume.
- Outside Docker, a desk with no key configured creates `master.key` (mode 0600) next to
  `auth.db` on first start and prints one warning. `adt db backup` does not copy it, so
  keep your own copy. Set `ADT_MASTER_KEY_AUTOGEN=false` to turn this off; the desk then
  shows the `adt auth keygen` command instead of letting anyone save keys.
- Losing the key means every user must enter their keys again. Accounts and journals are
  not affected.
- The key never appears in logs, backups or the image.

Rotate the key, for example after someone who had it leaves:

```sh
docker compose run --rm -T admin auth keygen > secrets/adt_master_key.new
docker compose stop app
docker compose run --rm admin db backup --out /backups
docker compose run --rm \
  -v "$PWD/secrets/adt_master_key:/run/secrets/old_key:ro" \
  -v "$PWD/secrets/adt_master_key.new:/run/secrets/new_key:ro" \
  -e ADT_MASTER_KEY_OLD_FILE=/run/secrets/old_key \
  -e ADT_MASTER_KEY_FILE=/run/secrets/new_key \
  admin auth rotate-key
mv secrets/adt_master_key secrets/adt_master_key.retired
mv secrets/adt_master_key.new secrets/adt_master_key
docker compose up -d
```

`rotate-key` re-encrypts every stored connection under the new key in one transaction.
Keep the retired key until no snapshot that needs it is left, which is 14 rounds by default.
Then destroy it. On Linux, apply the same `chown`/`chmod` as above to the new file.

## Upgrading

```sh
git pull
docker compose build
docker compose run --rm admin db backup --out /backups
docker compose up -d        # migrate runs first and must succeed; then the app restarts
```

- `migrate` copies `auth.db` to `auth.db.bak-v<old version>` before it changes anything,
  then applies every new migration, each in its own transaction.
- The app runs with `ADT_DB_AUTO_MIGRATE=false`. It refuses to start while migrations are
  pending, so it never runs a new binary on an old schema.
- A database written by a newer `adt` is refused, never downgraded by accident.

Check where you are:

```sh
docker compose run --rm admin db status
docker compose run --rm admin db check      # exit 0 up to date, 1 pending, 2 newer than this adt
```

Roll back a release:

1. Stop the app.
2. With the new image, run `docker compose run --rm admin db downgrade --to <n>`. This saves
   `auth.db.bak-v<current>` first.
3. Switch to the old image and start it.

Restoring the snapshot taken before the upgrade is the simpler rollback. Downgrading to 0
drops every table in `auth.db`.

Per-user journals keep their own built-in schema. They need no migration step.

## Day-to-day

```sh
docker compose ps
docker compose logs -f app
docker compose restart app
docker compose down          # stops containers; volumes (your data) stay
```

`docker compose down -v` deletes the volumes, which means all data. Take a backup first
and copy it off the volume.

Health: the image's `HEALTHCHECK` runs `adt health`. This does a GET on
`http://127.0.0.1:$DESK_PORT/healthz` inside the container and exits 0 only on
`{"ok":true}`. Run it yourself with `docker compose exec app adt health`.

Stopping: Docker sends SIGTERM. The desk stops the autopilots and the news bot, then exits
within `stop_grace_period` (30 s).

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `app` never starts; `migrate` exited non-zero | `docker compose logs migrate`. "newer than this adt" means the volume was used by a newer image, so run that image or restore a snapshot. A permissions error on `/data` means the volume was created by another user. The adt services drop every capability, so fix it from a plain container: `docker run --rm -v adt_adt-data:/data debian:bookworm-slim chown -R 10001:10001 /data`. |
| App exits with "pending migrations" | Something started the app without `migrate`. Run `docker compose run --rm migrate`, or just `docker compose up -d`. |
| App exits 2 at start | Read the log line. The desk listens on `0.0.0.0` in the container, which it refuses without an active admin, a master key and secure cookies. Create the admin, fill `secrets/adt_master_key`, and keep `DESK_COOKIE_SECURE=true`. |
| `unhealthy` | `docker compose exec app adt health` prints the reason. "connection refused" means the desk is not listening yet or crashed (see the logs). "answered 404" means the image is older than the `/healthz` route. |
| Cannot sign in at `http://127.0.0.1:8080` | Session cookies are `Secure`. Chrome and Firefox accept them on `localhost`/`127.0.0.1` over plain HTTP; older Safari does not. Use another browser for the loopback port, or use the proxy with a real host name. |
| "secret file not found" from compose | Every file under `secrets/` listed in `docker-compose.yml` must exist. Create the missing ones empty (`touch`). |
| App exits saying the master key is missing | `secrets/adt_master_key` is empty or unreadable by uid 10001 (Linux: `chown 10001:10001`, `chmod 0400`). Fill it with `adt auth keygen` output (see "First run") and start again. |
| A backup failed | `docker compose logs backup`. "nothing to back up" means the data volume is empty. Each failed round is retried at the next interval. Half-written snapshots are never left as `adt-*`, only as `.adt-*.partial`, and those are cleared after a day. |
| `database is locked` | The volume is on network storage, or two stacks share one volume. Use local disk and one app instance per volume. The agents run in-process, so a second instance would trade twice. |
| Port 8080 already in use | Set `ADT_HTTP_PORT` in `deploy/adt.env` and pass `--env-file deploy/adt.env`. |

## Home NAS: automatic updates

The home NAS install follows `main`. A small watcher there (Portainer stack `nas-autodeploy`)
checks `main` once a minute, builds each new commit as `ennead-ai:<short id>`, backs up the
database, runs `adt db migrate`, switches the stack's `ennead-ai:live` tag and waits for the
health check. If the new build doesn't turn healthy, it switches back to the previous image.
Pushing to `main` is therefore a deploy to the NAS. The watcher lives on the NAS, outside this
repo. On the NAS the stack, containers and data folder are named `ennead-ai`, and the app is at
ennead.patelhome.cloud.
