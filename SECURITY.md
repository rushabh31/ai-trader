# Security policy

ai-trader handles broker keys and can place (paper) orders, so security reports are taken seriously.

## Reporting a vulnerability

Please use GitHub's **private vulnerability reporting** on this repository (Security → Report a
vulnerability). Do not open a public issue for a vulnerability, and do not include real keys,
tokens or account numbers in a report.

Useful details: the version or commit, how to reproduce it, and what an attacker could do
(for example read another account's data, bypass the risk service, or send an order without an
authorization).

## Scope

In scope: the services in this repository, the dashboard, the npm CLI, the Docker Compose setup and
the default configuration.

Out of scope: your own deployment's network exposure, third-party brokers and model providers, and
issues that need live trading enabled (it is disabled in every release so far).

## Hardening checklist

- Keep ports 3070 and 3071 on your LAN; reach them through an authenticating tunnel or VPN.
- Keep `alpaca-keys.txt` and `secrets/` readable only by you (`chmod 600` / `700`).
- Use Alpaca **paper** keys only.
- Rotate the owner API token by replacing `secrets/migrate/harness_api_token` and restarting.

See [docs/security.md](docs/security.md) for the full model.
