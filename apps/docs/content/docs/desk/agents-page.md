---
title: "Agents & P&L"
description: "How agent output becomes booked profit, and what each part of the page means."
---

`/agents` (**Agents** in the tab bar or top bar, or http://127.0.0.1:8000/agents) shows every agent
and every symbol on one page: what is held now, what has been booked, and what the agents are
doing. It updates over the desk's live stream. If the stream drops, it asks the server
every 5 seconds instead.

The page has no order buttons. It does have the autopilot's card (mode, symbols, interval,
**Start autopilot** / **Stop autopilot** and a summary of your [trading rules](/docs/accounts/trading-rules)). The
signals on the candles are explained in [Reading the chart](/docs/desk/chart-signals).

<!-- TODO screenshot: agents-d-light.png — Agents on a desktop: agent cards, autopilot card, live activity, booked profit by agent -->

![The Agents & P&L page in demo mode](/screenshots/agents-light.png)

## What is on the page

| Area | What it shows |
|---|---|
| **Booked window** | **1D**, **3D**, **5D** or **10D** next to the page title. It changes only the booked figures and the profit chart, not open positions or the activity feed. |
| **Agent cards** | One each for All, Autopilot, News bot (owner) and You, a swipeable row on a phone. Each shows the booked P&L for the window, the agent's state (Off, Signals only, Paper, LIVE, Paused), its open P&L, its trades today against the cap (the All card shows the win rate) and its last action. |
| **Autopilot** | **Mode**, **Symbols**, **Check every** and **Portfolio**, the **Start autopilot** / **Stop autopilot** button, and a summary of your [trading rules](/docs/accounts/trading-rules) that links to them (**Edit rules ›**, or **Trading rules ›** before you set any). |
| **News bot** (owner) | The bot's state and limits, **Start bot** / **Stop bot** and **Pause trading**. |
| **Live activity** | Everything the agents did, all symbols, newest first. The autopilot's checks are grouped by cycle ("Autopilot · cycle 8 · 15 checked · 1 buy · 14 holds"). Orders, buy and sell decisions, skipped orders, errors, news bot judgements and closed trades get their own rows; holds are folded into one line per cycle. Each buy or sell row carries the same `B` / `S` tag as the chart and opens the [Chart](/docs/desk/chart-signals) on that signal. Filters: **All**, **Autopilot**, **News bot**, **You**, **Orders**. |
| **Booked profit by agent** | One line per agent plus the total, closed trades only. Open positions are not in this line, because the program does not record open P&L over time. |

The candles with each agent's buys and sells are on the **Chart** page; see
[Reading the chart](/docs/desk/chart-signals). Open positions with their stop and target are on
**Orders**.

## Open and booked P&L

The page shows two different numbers and never adds them together.

- **Open** is profit or loss on positions still held, if they were sold at
  today's price. It changes with every price tick and can disappear before anything is sold. In
  the All card it is Alpaca's unrealized P&L for the account. Local portfolio positions are
  shown on a separate line. An agent's own Open figure is computed from its rows: (price now minus
  entry) times quantity. The rows can differ from the broker's total by a cent.
- **Booked** is realized profit from trades that have been sold. It changes only when a sell
  fills. See the next section for how it is counted.

Today's change in account equity (open and booked together, plus anything else that moved the
account) is on **Home** under **Account**, not on this page.

## Where stops and targets come from

The autopilot and the news bot buy with bracket orders: one buy plus two sell orders, a take-profit
limit and a stop. The page gets them from `GET /api/desk/positions`, a read-only endpoint. It asks
Alpaca for the open positions and the recent orders, including bracket legs, and splits each
position into the buy orders that built it. Sells are matched first-in-first-out, the same way as
booked profit. For each buy it returns the agent (from the order's `client_order_id` prefix), the
shares still held, the entry price, the take-profit and stop prices, and whether those legs are
still working. Shares it cannot match to a buy order (bought outside the window or outside this
program) stay unattributed, and a position built by more than one agent says "Several agents".

On a position row (on **Orders**) the levels read `Stop 118.20 → Target 122.60`, or one line per agent
when several agents' buys built the position with different levels. A position with neither says
"No stop or target".

A desk built before this endpoint answers 404, and then the page stops asking. When the endpoint
returns an error instead, the page does the same for that refresh. In both cases it builds the rows from
`/api/desk/account`: filled buy orders for the symbol, newest first, until they add up to the
position. The target comes from the working sell limit order of the same size. The stop's price is
not in that data, so the position says "No stop or target" or shows the target alone.

Positions that the autopilot records to a local portfolio (record mode) are not at the broker and
are not listed here; see them on **Orders** with the portfolio selected.

## Why holds from before a reload are not kept

The feed is built from two sources:

- **The journal** (the SQLite file) stores orders and buy or sell decisions. A decision to hold is
  never written there.
- **The live stream** carries everything else: each "analysis started", each hold with its reason,
  skipped orders and "cycle complete". The server keeps only the newest 200 of these in memory. A
  cycle over 15 stocks produces about 75, so that covers the last two or three cycles. A desk
  restart clears them.

So after a reload the page gets back the holds from roughly the last two or three cycles, and
nothing earlier. Only those cycles are drawn as full groups. Older autopilot rows are shown one by
one under the note "Earlier autopilot checks that ended in a hold are not kept after a reload."
Buy and sell decisions and orders come from the journal, so a reload does not lose them. The page
reads up to the newest 500 journal rows, so on a very busy day the oldest ones drop off. Closed
trades come from Alpaca and cover the booked window. While the page stays open it keeps
everything it receives, up to 2,000 events.

There is no event for a fill. An entry shows as its Order row. An exit shows as a **Closed** row
the next time the page reads booked profit: at once when the account update shows the position
changed, and otherwise every 15 seconds while streaming.

## What "booked" means

**Booked profit is realized profit only: a sell matched against the buy it closes.** Open positions
are never counted. A trade that is still open contributes nothing to the booked figure until it is
sold, whether by its take-profit, its stop, the end-of-day flatten, or by hand.

There are two sources, added together:

1. **Alpaca fills.** Filled orders from the account (nested, so bracket legs are included) are
   matched first-in-first-out, per symbol. Each order belongs to the agent whose `client_order_id`
   prefix it carries (`newsbot-`, `autopilot-`, `desk-`; anything else is `other`). Bracket legs have
   Alpaca-generated ids, so they inherit their parent's agent.
   - A sell first closes its own agent's lots, then the oldest lots of any agent (for example a paper
     "close all", or you closing a bot's position by hand). The profit goes to whoever opened the lots.
   - A sell whose buy falls outside the chosen window is counted as **unmatched** and never guessed
     at. Widen the window to include the buy.
2. **Local portfolio fills.** Each sell fill carries its own realized profit; it is attributed by the
   fill's source (`autopilot`, otherwise `desk`).

Closed trades are counted separately from wins and losses, so a breakeven trade still counts as a
trade.

## Agents and signals

Agents on the page: `newsbot`, `autopilot`, `desk` (your manual ticket), `claude` (decisions and
guard reviews from the Robinhood path) and `other`.

The signals drawn on the Chart page come from:

- **Journal events**: news bot signals and orders, autopilot orders, desk orders, guard reviews and
  allowed or submitted orders.
- **Journal decisions**: buy / sell / pass decisions. A thesis starting `[newsbot]` or `[autopilot]`
  belongs to that agent; everything else is Claude's.
- **Alpaca fills** for the symbol.
- **Local portfolio fills**, with the booked amount when it is a sell.

How they are drawn and what each tag means: [Reading the chart](/docs/desk/chart-signals).

Claude's Robinhood activity appears as decisions and guard events, not as booked profit, because
Robinhood fills are not visible to this program.

## The simulation (API only)

`GET /api/desk/simulate/:symbol` replays the autopilot's technical strategy over the charted bars
(see [API](/docs/reference/api)). The v5 pages do not show it; any simulated trade that reaches the
chart has a dotted grey outline and says `SIM`.

- Enter on a technical BUY at the bar's close.
- Exit at the 2-ATR stop or the 3-ATR target (the stop first when one bar touches both), on a
  technical SELL, or at the last bar.
- Long only, one position at a time, sized `capital * MAX_POSITION_PERCENTAGE`.
- The first 35 bars are warm-up for the indicators.
- Signals that could not be entered are reported as skipped entries, not hidden.

It is a replay of an algorithm on historical bars, not a record of orders, and has no fees, slippage or
partial fills.

## Why you might see nothing

| You see | Reason |
|---|---|
| A **DEMO DATA** badge and no trades | Demo mode: bars are simulated and no orders exist. |
| "No open positions" on Orders | No open position at Alpaca. Record-mode autopilot positions live in a local portfolio: pick it on Orders. |
| "No stop or target" on a position | The buy had no bracket legs, or the positions endpoint failed and the rows were built from `/api/desk/account`, which has no stop prices. |
| The connection dot says **Reconnecting** | The live stream closed. The page retries with backoff and reads the server every 5 seconds meanwhile. |
| "Can’t reach the desk; retrying." | Several requests in a row failed. The page keeps the last data it had and keeps retrying. |
| "No closed trades yet" and a flat profit line | No closed trades in the window. Open positions are not booked. |
| "no broker" in the booked-profit chart's subtitle | Demo mode, no Alpaca keys, or the Alpaca orders call failed. Local portfolio fills still count. |
| Sells listed as unmatched | The matching buy is older than the window. |

## Limits

- Booked profit is only as complete as Alpaca's order history for the window. The page reads up to
  four pages of 500 orders, caches them for 15 seconds, and de-duplicates by order id.
- Matching has been checked against a real Alpaca paper account with one manual (`desk`) round trip.
  The news bot's and autopilot's attribution is unit-tested only.
- Prices on the live desk depend on your Alpaca data feed (`iex` is delayed relative to SIP).
- Live prices on the page come only for symbols it asks the stream to watch: the held symbols, the
  charted one and the autopilot's list, up to 40.
- `GET /api/desk/positions` reads up to 500 recent orders. Shares from older buys stay unattributed.
