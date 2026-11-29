# Deployment

ai-trader runs as one Docker Compose project. It is built for a single home server or NAS, but each
service is a separate container and can be moved or scaled on its own.

## Requirements

- Docker Engine 24+ with Compose v2, on x86-64 or arm64.
- About 1 GB of memory for the whole stack with the simulator; more if you load a large universe.
- Ports 3070 (API and dashboard) and 3071 (stream) free on the host, or change them in
  `docker-compose.yml`.

## Files on the host

```
ai-trader/
├── docker-compose.yml
├── alpaca-keys.txt          you fill this in (Alpaca paper keys), mode 600
├── secrets/                 generated on first start; one folder per service
│   ├── postgres/            database passwords
│   ├── migrate/             owner DB login, signing key, owner API token
│   ├── app/                 app DB login, signing key
│   └── research/            app DB login, signing key, anthropic_api_key (empty until you fill it)
└── data/postgres/           the database
```

The secrets are mounted as **folders**, not single files, because some NAS Docker front ends create
every container before the `init` step has written the files, and a missing single-file bind mount
fails the whole project. Scripts run as `sh /script` because some NAS bind mounts deny execute.

## Start, stop, upgrade

```sh
docker compose up -d --build     # start or upgrade in place
docker compose ps                # init, db-roles and migrate show "exited (0)": that is expected
docker compose logs -f api
docker compose down              # stop; ./data and ./secrets stay
```

To upgrade, replace the code (git pull, or copy a new release over the folder without touching
`alpaca-keys.txt`, `secrets/` or `data/`) and run `docker compose up -d --build`. `migrate` applies
new schema migrations on every start.

## NAS Docker front ends

Most NAS Docker apps (Synology Container Manager, UGREEN UGOS, QNAP Container Station, TrueNAS)
can create a project from a folder with a `docker-compose.yml`:

1. Copy the repository folder to the NAS, for example into the shared `docker` folder.
2. Copy `alpaca-keys.example.txt` to `alpaca-keys.txt` there. Leave it empty for the simulator.
3. Create a project from that folder's compose file and start it.
4. If the front end only *creates* containers on deploy, press Start afterwards.

Some front ends keep their own copy of the compose file (and some look for `docker-compose.yaml`
rather than `.yml`). After you change the compose file, reload it in the front end before
redeploying.

## Reaching it from outside your network

Do not port-forward 3070 or 3071. Put the desk behind something that authenticates you first:

- **Cloudflare Tunnel with Cloudflare Access.** Create an Access application for your hostname that
  allows only your own login, then add a public hostname on your tunnel pointing to
  `http://<host>:3070`. Add the Access application first so the hostname is never public. The
  dashboard polls the REST API, so the stream port is not needed for it.
- **Tailscale or WireGuard.** Reach the LAN address directly over the VPN.
- **A reverse proxy with single sign-on** (Authelia, Authentik, oauth2-proxy) in front of port 3070.

The desk's own bearer token still protects every API route behind any of these.

## Backups

Back up `data/postgres` with `pg_dump` rather than copying the folder while it runs:

```sh
docker compose exec postgres pg_dump -U postgres -Fc harness > harness-$(date +%F).dump
```

Keep `secrets/` with the backup (the database passwords and signing key are in it), and keep both
somewhere only you can read.

## Switching to Alpaca paper

See [alpaca.md](alpaca.md). In short: fill in `alpaca-keys.txt`, start with
`HARNESS_CONFIG=/app/config/harness.alpaca.yaml`, run `ingest-alpaca`, then `arm ac_alpaca`.
