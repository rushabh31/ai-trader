---
title: "Agents & P&L"
description: "How agent output becomes booked profit, and what each part of the page means."
---

`/agents` (**Agents** in the tab bar or top bar, or http://127.0.0.1:8000/agents) shows every agent
and every symbol on one page: what is held now, what has been booked, and what the agents are
doing. It updates over the desk's live stream. If the stream drops, it asks the server
every 5 seconds instead.

The page has no order buttons. It does have the autopilot's card (mode, symbols, interval,
**Start** / **Stop** and a summary of your [trading rules](/docs/accounts/trading-rules)). The
signals on the candles are explained in [Reading the chart](/docs/desk/chart-signals).

![The Agents & P&L page in demo mode](/screenshots/agents-light.png)

## What is on the page

| Area | What it shows |
|---|---|
| **Status bar** | Market open or closed with the next close or open, the account (paper, or "Live account · real money"), **Last change** (when the page last received new data, and how long ago), and the **Booked window** (1D, 3D, 5D, 10D). The window changes only the booked figures, the closed trades and the profit line. It does not change open positions or the activity feed. |
| **Scoreboard** | One cell each for All agents, Autopilot, News bot and You. Claude and Other get a cell only when they have something in the window. Each cell has an **Open** tile (tagged NOT BOOKED), a **Booked** tile for the window, a status line, a few counts, and the agent's last action. Pressing an agent's name filters the activity feed to that agent. |
| **Open positions** | One row per buy order that is still held, so a symbol bought twice has two rows. Each row shows who bought it and when, quantity, entry price, the price now, the stop and target, and the open P&L for that row. |
| **Chart** | Candles for one symbol, with each agent's actions marked on the bar where they happened. When that symbol is held, its target and stop are drawn as dashed lines and the average entry as a solid line. While the market is open, the last candle moves with live prices. The chips above the chart are the stocks the autopilot is watching, with what it last decided for each. |
| **Booked profit over time** | One line per agent plus the total, on the same time axis as the candles. Closed trades only: open positions are not in this line, because the program does not record open P&L over time. |
| **Live activity** | Everything the agents did, all symbols, newest first. The autopilot's checks are grouped by cycle ("Autopilot · cycle 8 · 15 checked · 1 buy · 14 holds"). Orders, buy and sell decisions, skipped orders, errors, news bot judgements and closed trades get their own rows. Holds are folded into one line per cycle. Filters: All, Autopilot, News bot, You, Orders only. |
| **Closed trades** | Each matched trade in the window: close time, agent, symbol, quantity, entry, exit, booked P&L. |

To chart a symbol, click its position row, its chip, or the symbol in a feed row, in the
scoreboard or in the closed trades, or type it in the search box. If the chart is off screen, a click
on a symbol (other than a chip) scrolls it into view.

Controls: candle timeframe (1Min, 5Min, 15Min, 1Hour, 1Day), Booked window, Simulate, **Expand**,
legend chips that hide an agent's markers, and the feed filters.

The view is kept in the address bar, so a reload or a shared link opens the same view:
`?symbol=&tf=&days=&agent=&sim=1&hide=`. Values left at their default are not written. The same
settings are saved in the browser's local storage. Opening `/agents` with none of them in the URL
brings back the last view.

With no symbol in the URL or in the saved view, the chart shows the largest open position. If
nothing is held, it shows the symbol the autopilot is checking, then the first stock it watches,
then SPY.

**Expand** opens both charts over the whole window, with the candles filling the screen and the
profit chart below. Press Close or Esc to return.

The two charts share one time grid. Scrolling or zooming the price chart moves the profit chart with
it; the profit chart cannot be scrolled on its own. Marker times are snapped to the bar they fall in.

## Open and booked P&L

The page shows two different numbers and never adds them together.

- **Open** (tagged NOT BOOKED) is profit or loss on positions still held, if they were sold at
  today's price. It changes with every price tick and can disappear before anything is sold. In
  the All agents cell it is Alpaca's unrealized P&L for the account. Local portfolio positions are
  shown on a separate line. An agent's own Open figure is computed from its rows: (price now minus
  entry) times quantity. The rows can differ from the broker's total by a cent.
- **Booked** is realized profit from trades that have been sold. It changes only when a sell
  fills. See the next section for how it is counted.

"Account today" in the All agents cell is Alpaca's change in equity since yesterday's close. It
includes both kinds and anything else that moved the account, so it is shown as its own figure.

## Where stops and targets come from

The autopilot and the news bot buy with bracket orders: one buy plus two sell orders, a take-profit
limit and a stop. The page gets them from `GET /api/desk/positions`, a read-only endpoint. It asks
Alpaca for the open positions and the recent orders, including bracket legs, and splits each
position into the buy orders that built it. Sells are matched first-in-first-out, the same way as
booked profit. For each buy it returns the agent (from the order's `client_order_id` prefix), the
shares still held, the entry price, the take-profit and stop prices, and whether those legs are
still working. Shares it cannot match to a buy order (bought outside the window or outside this
program) are shown as one row, "Not linked to an agent order".

On the row, the bar between **Stop** and **Target** shows where the price is now. The tick marks
the entry and the ring marks the price now. An order with no stop or no target says so in words
instead of drawing the bar.

A desk built before this endpoint answers 404, and then the page stops asking. When the endpoint
returns an error instead, the page does the same for that refresh. In both cases it builds the rows from
`/api/desk/account`: filled buy orders for the symbol, newest first, until they add up to the
position. The target comes from the working sell limit order of the same size. The stop's price is
not in that data, so the stop shows "—" and the header says stop prices need a server update.

Positions that the autopilot records to a local portfolio (record mode) are not at the broker and
are not listed here; see them on the desk.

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

## Agents and markers

Agents on the page: `newsbot`, `autopilot`, `desk` (your manual ticket), `claude` (decisions and
guard reviews from the Robinhood path) and `other`.

Markers on the candles come from:

- **Journal events**: news bot signals and orders, autopilot orders, desk orders, guard reviews and
  allowed or submitted orders.
- **Journal decisions**: buy / sell / pass decisions. A thesis starting `[newsbot]` or `[autopilot]`
  belongs to that agent; everything else is Claude's.
- **Alpaca fills** for the symbol.
- **Local portfolio fills**, with the booked amount when it is a sell.

Hover a bar to read what the agents did there.

Claude's Robinhood activity appears as decisions and guard events, not as booked profit, because
Robinhood fills are not visible to this program.

## The simulation (not real)

Simulate replays the autopilot's technical strategy over the charted bars:

- Enter on a technical BUY at the bar's close.
- Exit at the 2-ATR stop or the 3-ATR target (the stop first when one bar touches both), on a
  technical SELL, or at the last bar.
- Long only, one position at a time, sized `capital * MAX_POSITION_PERCENTAGE`.
- The first 35 bars are warm-up for the indicators.
- Signals that could not be entered are reported as skipped entries, not hidden.

It is a replay of an algorithm on historical bars, not a record of orders, and has no fees, slippage or
partial fills. It is always labeled NOT REAL and drawn dashed. The response includes `compute_ms`; the
Rust replay of 365 bars took about 2 ms in a local measurement.

## Why you might see nothing

| You see | Reason |
|---|---|
| "DEMO DATA" and no trades | Demo mode: bars are simulated and no orders exist. Open positions say "Demo mode has no broker positions." |
| "Nothing is held right now." | No open position at Alpaca. Record-mode autopilot positions live in a local portfolio and show on the desk. |
| Stop shows "—" | `GET /api/desk/positions` is missing (the desk binary is older than it) or returned an error, so the rows were built from `/api/desk/account`, which has no stop prices. An older desk needs an update and restart. |
| "The live stream dropped." | The websocket closed. The page retries with backoff and reads the server every 5 seconds meanwhile. |
| "Cannot reach the desk." | Several requests in a row failed. The page keeps the last data it had and keeps retrying. |
| Candles but a flat profit line | No closed trades in the window. Open positions are not booked. |
| "no broker", "Alpaca account not configured" or "Alpaca orders unavailable" in the booked-profit chart's subtitle | Demo mode, no Alpaca keys, or the Alpaca orders call failed. Local portfolio fills still count. |
| Sells listed as unmatched | The matching buy is older than the window. |

## Limits

- Booked profit is only as complete as Alpaca's order history for the window. The page reads up to
  four pages of 500 orders, caches them for 15 seconds, and de-duplicates by order id.
- Matching has been checked against a real Alpaca paper account with one manual (`desk`) round trip.
  The news bot's and autopilot's attribution is unit-tested only.
- Prices on the live desk depend on your Alpaca data feed (`iex` is delayed relative to SIP).
- Live prices on the page come only for symbols it asks the stream to watch: the held symbols, the
  charted one and the autopilot's list, up to 40.
- `GET /api/desk/positions` reads up to 500 recent orders. A position built from older buys shows
  those shares as "Not linked to an agent order".
