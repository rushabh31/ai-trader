# The agents page: how output becomes booked profit

`/agents` (open it from the desk's AGENTS & P&L link, or go to http://127.0.0.1:8000/agents) shows
what each agent produced and the profit it actually booked. It refreshes every 5 seconds while the
tab is visible.

## What is on the page

| Area | What it shows |
|---|---|
| **FINAL BOOKED P&L** | Total realized profit in the chosen window, all agents and symbols. |
| **Agent cards** | Booked profit, trade count, and wins/losses per agent. |
| **UNREALIZED** (tagged NOT BOOKED) | Open-position profit, from Alpaca positions and local portfolios. Never added to the booked figure. |
| **SIMULATED** (tagged NOT REAL) | Only when SIMULATE is on. The result of the replayed strategy. |
| **Pipeline strip** | Counts from signal to booked profit: signals, orders, fills, closed trades, booked. The signal, order and fill counts are for the charted symbol; the headline figure covers every symbol. |
| **Candle chart** | Price bars for one symbol with each agent's outputs marked on the bar where they happened. |
| **Cumulative booked profit** | One line per agent plus the total, on the same time axis as the candles. |
| **What the agents did** | A feed of the same events, newest first. |
| **Closed trades** | Each matched trade: close time, agent, symbol, quantity, entry, exit, P&L. |

Controls: symbol box (GO), candle timeframe (1Min, 5Min, 15Min, 1Hour, 1Day), window (1D, 3D, 5D,
10D), SIMULATE, and legend chips that hide an agent. `?sim=1` in the URL turns the simulation on.

The two charts share one time grid. Scrolling or zooming the price chart moves the profit chart with
it; the profit chart cannot be scrolled on its own. Marker times are snapped to the bar they fall in.

## What "booked" means

**Booked profit is realized profit only: a sell matched against the buy it closes.** Open positions
are never counted. A trade that is still open contributes nothing to FINAL BOOKED P&L until it is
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

SIMULATE replays the autopilot's technical strategy over the charted bars:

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
| "DEMO DATA" and no trades | Demo mode: bars are simulated and no orders exist. |
| Candles but a flat profit line | No closed trades in the window. Open positions are not booked. |
| "no broker", "Alpaca account not configured" or "Alpaca orders unavailable" in the booked-profit chart's subtitle | Demo mode, no Alpaca keys, or the Alpaca orders call failed. Local portfolio fills still count. |
| Sells listed as unmatched | The matching buy is older than the window. |

## Limits

- Booked profit is only as complete as Alpaca's order history for the window. The page reads up to
  four pages of 500 orders, caches them for 15 seconds, and de-duplicates by order id.
- Matching has been checked against a real Alpaca paper account with one manual (`desk`) round trip.
  The news bot's and autopilot's attribution is unit-tested only.
- Prices on the live desk depend on your Alpaca data feed (`iex` is delayed relative to SIP).
