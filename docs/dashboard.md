# Dashboard

The API serves the dashboard at `/` (port 3070 in Docker). It is one static page with no build step
(`src/harness/web/index.html`), so it deploys with the API and talks only to the same origin. It
refreshes by polling the REST API (every 20 seconds by default, set in **Settings**).

Sign in with an API token. The owner token is in `secrets/migrate/harness_api_token`; add more
principals with `harness add-principal`. The token stays in the browser's local storage until you
sign out.

| Tab | What it shows | What you can do |
|---|---|---|
| **Today** | An equity hero card (cash, available, reserved, gross exposure, broker sync), the desk controls tile, proposals waiting for approval, open positions, alerts and desk health | Approve, hold or cancel proposals; run a research scan; arm the account; turn the account kill switch on or off |
| **Research** | Recent runs, the candidates a run ranked (score, entry limit, invalidation, forecast, veto reason) | Open a candidate's daily chart with SMA 50/100, the prior 60-day high, the entry limit and the invalidation level |
| **Book** | Positions with marks and unrealized P&L, active exit plans, orders with fills and venue confirmation | Read only |
| **LLM costs** | Approximate tokens and dollars per trade for every model route (low, typical, high), per-role detail, and measured cost from model receipts | Change how many candidates are researched per proposed trade |
| **Settings** | Theme, refresh interval, your principal, roles and accounts, and the account's mandate limits | Sign out |

Every command (approve, hold, cancel, scan, arm, kill switch) asks for confirmation and sends an
`Idempotency-Key`, so a double click or a retry never runs it twice.

The page sets a strict Content-Security-Policy (`connect-src 'self'`, no frames, no external
scripts or fonts). The Manrope and DM Sans fonts are embedded under the SIL Open Font License.

The layout follows the design system of the earlier AI Day Trader dashboard: a sticky glass header
with status pills and a segmented tab bar, a blue control tile next to the hero card, and list rows,
tables and confirmation sheets in the same style. On phones the tabs dock to the bottom of the
screen and tables stack into rows. The theme follows the system unless you pick Dark or Light in
Settings or with the moon and sun button in the header.

## Building your own front end

`clients/desk-ts` is a typed TypeScript client for the REST API and the WebSocket stream, with JSON
schemas generated from the server's contracts (`harness contracts`). The API allows CORS from
`http://localhost:5173` for local development of such a client.
