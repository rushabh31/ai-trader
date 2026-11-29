# Quick start

You need Docker with the Compose plugin. The simulator needs no keys at all.

## With the npm CLI

```sh
npx github:rushabh31/ai-trader init my-desk     # or: npm install -g github:rushabh31/ai-trader
cd my-desk
npx github:rushabh31/ai-trader up               # builds one image and starts every service
```

Then open <http://localhost:3070>. Sign in with the owner token the first start generated:

```sh
cat secrets/migrate/harness_api_token
```

The token stays in your browser's local storage. Use **Settings → Sign out** to remove it.

Other commands: `ai-trader status`, `ai-trader logs api`, `ai-trader down`,
`ai-trader harness cost-estimate --summary`, `ai-trader doctor`. Run `ai-trader help` for all of them.

## With Docker Compose directly

```sh
git clone https://github.com/rushabh31/ai-trader && cd ai-trader
cp alpaca-keys.example.txt alpaca-keys.txt      # leave it empty for the simulator
docker compose up -d --build
```

## What happens on first start

1. `init` generates the desk's own internal secrets in `./secrets` (database passwords, the
   authorization signing key and the owner API token). It never creates or reads broker or model keys.
2. `postgres` starts with its data in `./data/postgres`.
3. `db-roles` creates the two database roles (`harness_owner` owns the schema, `harness_app` serves
   traffic under row-level security). It is safe to run on every start.
4. `migrate` applies the schema, loads the synthetic fixture tape and bootstraps the tenant, the
   simulated paper account `ac_paper` and the owner principal.
5. The seven long-running services start: `api`, `gateway`, `research-worker`, `order-service`,
   `exits`, `projector` and `scheduler`.

The `init`, `db-roles` and `migrate` containers exit once they finish. Some Docker UIs show the
project as "error" because of that; the long-running services are what matter.

## Try a cycle

In the dashboard, **Today → Run a research scan** queues a run. **Research** shows what it ranked
and a chart of each candidate. If it proposes a trade, **Today** lists it under *Waiting for your
approval*. Approval asks the risk service to sign a short-lived authorization, and the order service
sends it to the simulated venue. The risk service vetoes approvals outside the morning entry window
(09:35 to 10:30 New York time by default) or on stale quotes, so a scan run in the evening usually
waits for the next morning.

From the command line, `harness demo --approve` runs one full simulated cycle.

## Next

- Switch to real data and Alpaca paper orders: [alpaca.md](alpaca.md)
- Put it on a home server: [deployment.md](deployment.md)
