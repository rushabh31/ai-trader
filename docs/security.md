# Security model

## Money

- **Paper only.** `live_trading_enabled` is false in every shipped config and nothing in this
  release sets it. Live accounts are skipped at bootstrap and can never arm. Alpaca arming refuses
  any base URL other than the paper endpoint. IBKR and Robinhood are disabled stubs.
- **Models never set numbers.** Prices, sizes and limits come from deterministic code. A model can
  only veto or shrink a proposal.
- **Every order needs a signed authorization.** The risk service re-checks limits, quotes and the
  entry window, reserves cash and signs a short-lived HMAC authorization; the order service sends
  nothing without one.
- **One order writer.** The order service holds a fence in Postgres. A second copy started by
  mistake loses the fence and exits; it cannot double-submit.
- **No blind retries.** A lost broker response leaves the order `unknown` until reconciliation.
- **Kill switch** at desk, account, broker, strategy or model scope.

## Keys and secrets

- The desk's own secrets (database passwords, signing key, owner API token) are generated on first
  start into `./secrets`, in one folder per service, mode 700, files 600. Each container mounts only
  its own folder at `/run/secrets`.
- You create broker and model keys yourself. `alpaca-keys.txt` is loaded only by the services that
  talk to Alpaca. The model key is mounted only into the research worker.
- Secrets come from `*_FILE` paths or environment variables; nothing logs, prints or stores them.
  The npm CLI checks that the keys file is filled in but never reads the values out.
- `.gitignore` and `.dockerignore` exclude `alpaca-keys.txt`, `secrets/`, `data/`, `.env` and `var/`.

## Access

- API tokens are stored as SHA-256 hashes. Each principal is bound to specific accounts and roles.
- Row-level security isolates tenants and accounts in Postgres; the services connect as
  `harness_app`, which cannot bypass RLS.
- The dashboard is a static page with a strict Content-Security-Policy. It only talks to its own
  origin and keeps the token in local storage until you sign out.

## Exposure

Ports 3070 (API and dashboard) and 3071 (stream) are meant for your LAN. To reach the desk from
outside, put it behind an authenticating proxy or tunnel (for example Cloudflare Tunnel with
Cloudflare Access limited to your own login) and never port-forward these ports. See
[deployment.md](deployment.md).

## Reporting a vulnerability

See [SECURITY.md](../SECURITY.md).
