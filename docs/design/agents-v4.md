# Agents & P&L v4: design spec

For the engineer who builds it. Build exactly this. The mockup is the visual reference:
`/private/tmp/claude-501/s/460665992181/scratchpad/design/agents-v4/mock.html`
(open it with `?theme=dark`, `?state=quiet`, `?state=reconnect`, `?state=live`).
The `<style id="agents-css-v4">` block in the mockup is the new `static/css/agents.css`, ready to copy.
All numbers in the mockup are fixed sample values. From the brief: the symbols, share counts, open P&L
per symbol and the SPY round trip. Placeholders I made up to fill the layout: five of the fifteen watched
symbols (TSLL, PLTR, MSTU, AMD, TSLA), entry, stop and target prices, the equity and "account today"
figures, the "of 10" and "of 5" daily limits, cycle times, confidence figures, order message wording and
every "why" sentence.

## 0. What changes, in one paragraph

The page stops being "one symbol, booked profit only". It becomes "every agent, every symbol, open and
booked side by side, updating over the websocket". The first screen at 1440x900 holds a scoreboard
(one cell per agent), the open positions with their stop and target, and a live activity feed grouped
by autopilot cycle. The candle chart becomes a drill-down: it shows whichever symbol you last clicked,
and it now has a forming candle, a live price and the bracket lines.

## 1. Things in the code that differ from the brief (read before building)

| # | Fact (verified in `src/`) | Consequence |
|---|---|---|
| 1 | `/api/desk/account` orders carry `limit_price` but **no `stop_price`**, no parent/leg link, and only the 25 newest orders. | Stops cannot be shown from today's data, and attribution drops off on a busy day. This spec uses the one new endpoint the brief allows (section 4). RULES.md says "no Rust or API changes"; the brief overrides it for this one read-only endpoint. Build the client-only fallback first (step 6), the endpoint last (step 11). |
| 2 | Order `origin` for the news bot is **`bot`**, not `newsbot`. `/pnl` agent keys use `newsbot`. | Normalise: `bot` → `newsbot` everywhere on the client. |
| 3 | `actorOf()` in desk.js returns `null` for the autopilot's live events (`decision`, `analysis_started`, `order_skipped`, `order_failed`, `analysis_error`): they have no `AUTO` prefix. | Use the extended rule in section 3.1. |
| 4 | `/api/desk/events` reads the journal only (max `limit=500`). The journal holds orders and BUY/SELL decisions (a HOLD is never journaled; a BUY decision is journaled even when its order was then not placed). The live-only events (`analysis_started`, `strategy_signal`, HOLD `decision`s, `order_skipped`, "Autopilot ON", "cycle N complete") reach the page only through the websocket: `hello.data.events` and then `event` messages. | Take the first feed from `hello`, then merge the GET (limit 500) for older journal rows. Cycle grouping must work from timestamps alone (section 3.3). |
| 4b | `hello.data.events` is cut to the newest **200** events (`HISTORY_EVENTS`), and the hub keeps only 200 live events. One cycle over 15 stocks emits roughly 75. | After a reload, only the last two or three cycles have their holds. Older history has buys, sells and orders only. Section 3.3 says what to show; "today" counts never come from counting events (section 5.2). |
| 4c | No event is emitted when an order fills or when a bracket's stop or target leg sells. `/api/desk/agents/:symbol` has fill markers, but for one symbol only. | The feed gets its "Closed" rows from `/pnl` trades, and positions are refetched when an `account` message shows a changed position (sections 3.4, 5.5). |
| 5 | A BUY/SELL decision can appear twice: live id `a<ts>-decision-<SYM>` and journal id `d<rowid>`. | Dedupe (section 3.2). |
| 6 | In demo mode `/api/desk/account` is just `{connected:false, message:"Demo mode"}`: no positions, orders or clock. | Section 6, demo state. |
| 7 | `pnl.unrealized` is `{alpaca: number|null, portfolios: number}`, not one number. | Section 5.2. |
| 8 | Live prices come over the websocket only for symbols you `watch`. | Send `{type:"watch", symbols:[…]}` (section 3.4). |

## 2. Information architecture

Top to bottom. "Left" and "right" apply from 1101px up.

1. **Top bar** (unchanged component). The search box stays but only chooses the charted symbol.
2. **Status bar**: page title, market pill, account pill, "Last change" clock, booked-window switch.
3. **Stale notice** (hidden unless the stream is down or an API call failed).
4. **Scoreboard**: four cells: All agents, Autopilot, News bot, You. Claude and Other get a cell only
   when they have a trade, a position or an event in the window.
5. **Work grid**
   - Left: **Open positions**, then the **chart card** (watched-stock chips, candles, booked profit over
     time), then **Closed trades**.
   - Right: **Live activity**, sticky, full viewport height, scrolls inside.
6. **Footer** (definitions).

### Layout per breakpoint

| Width | Scoreboard | Work grid | Notes |
|---|---|---|---|
| ≥1101 (1440x900 reference) | 4 columns | `minmax(0,1fr) 420px`; feed `position:sticky; top:78px; height:calc(100dvh - 94px)` (`top:112px` under `body.is-live`) | First screen shows scoreboard, all position rows (up to 4) and about 6 feed rows; the chart header and chips peek above the fold. Checked in `v4-1440-light.png`. |
| 761–1100 | 2 x 2 | one column, order: positions, activity (max-height 440px, scrolls inside), chart, closed trades | Top-bar search wraps to its own row (existing behaviour). |
| ≤760 | 1 column; a cell with class `idle` collapses to one or two lines | same order as above | Status bar wraps; title on its own line. Watched-stock chips scroll sideways on one line. Tables stack (`.tbl-stack`). Bottom nav as today. |
| 390 | as ≤760 | as ≤760 | No horizontal overflow (checked: 0px at 390, 760, 1100, 1440). |

An agent cell is `idle` when the agent has no open position, no closed trade in the window, and is not
running.

## 3. Data layer

### 3.1 Who did it (actor rule)

```
actor(ev):
  type in news_signal, news_skip                                   -> newsbot
  type in autopilot, strategy_signal, analysis_started,
          analysis_error, order_skipped                            -> autopilot
  id starts with "a" and contains "-decision-" or "-order_failed-" -> autopilot
  message starts with "BOT"      -> newsbot
  message starts with "AUTO"     -> autopilot   (also "Autopilot …")
  message starts with "CLAUDE"   -> claude
  message starts with "MANUAL"   -> desk
  type == guard                  -> claude
  otherwise                      -> null (neutral glyph, no name)
```
Orders and positions: `origin` `autopilot|bot|desk|other` → `autopilot|newsbot|desk|other`.
Display names: News bot, Autopilot, You, Claude, Other. Hues and glyphs: `Theme.glyph(actor, size)`.

### 3.2 Event store and dedupe

Keep one array `S.events`, newest first, max 2000 (the page fills it over time while it stays open). Insert by `id`; skip an id already present. Also skip
a journal decision (`id` starts with `d`) when a live decision for the same `symbol` and action exists
within 5 seconds of it (and the reverse); keep the journal one because it has the stored reason.

### 3.3 Autopilot cycles (grouping)

A cycle is a run of autopilot events of type `analysis_started`, `strategy_signal`, `decision`,
`order_submitted`, `order_skipped`, `order_failed`, `analysis_error`.
- Sort ascending. Start a new cycle when the gap from the previous autopilot event is more than
  `max(45 s, interval_seconds / 3)`, or when an event "Autopilot cycle N complete" sits between them.
- Number them backwards from the status: the cycle in progress is `cycles + 1` (when
  `autopilot.current_symbol` is set), the newest finished one is `cycles`. If a "cycle N complete" event
  is present, use its N. If the number cannot be known (older than today's run), show the time only:
  "Autopilot · 10:56".
- Per cycle compute: start and end time, symbols checked (distinct symbols with a decision or
  analysis_started), buys, sells, holds, skipped, errors.
- **Complete or not.** A cycle is complete when it started after the oldest live-only event in the store
  (the oldest `analysis_started` or HOLD decision). Only complete cycles are drawn as groups with
  "15 checked · 1 buy · 14 holds". Older autopilot rows (journal only) are drawn as plain rows, under one
  note line: "Earlier autopilot checks that ended in a hold are not kept after a reload. Decisions to buy
  or sell, orders and closed trades below are complete." Show the note only when such older rows exist.
- `strategy_signal` events are not listed as rows. They feed the "why" line of the same symbol's
  decision when the decision has no `data.reason`.

### 3.4 Websocket

Reuse the desk's connection pattern (`connect()` in desk.js: token in the query string, retry delay
`min(15 s, 1 s x 2^n)`, `ping` every 25 s). Messages used:

| Message | Use |
|---|---|
| `hello` | `data.events` → event store; `data.autopilot`, `data.newsbot`, `data.account` → state. Then render everything. |
| `event` | Insert in the store; update feed, scoreboard "Last", chart markers if `symbol` is the charted one. If type is `order_submitted`, `flatten` or the message starts with `FILL`, refetch `/pnl` and positions after 2 s (once, debounced). |
| `autopilot` | Replace autopilot status: scoreboard cell, chips. |
| `newsbot`, `newsbot_process` | Replace news bot status. |
| `account` | Replace account: positions, orders, clock, mode. If the set of `(symbol, qty)` positions differs from the previous message (a stop, target or manual sell filled), refetch `/pnl` and positions at once. |
| `quotes` | Per symbol: update the position rows' Now, bracket dot and open P&L; update the forming candle and the chart sub-line if it is the charted symbol. |

After `open`, and whenever the set changes, send `{type:"watch", symbols:[held symbols…, charted symbol,
autopilot universe…]}` (max 40, same cap as the desk).

### 3.5 Polling

| What | When streaming | When the stream is down |
|---|---|---|
| `GET /api/desk/pnl?days=N` | every 15 s, plus 2 s after an order/fill event, plus on window change | every 5 s |
| `GET /api/desk/positions` (new) | every 10 s, plus after each `account` message and order/fill event | every 5 s |
| `GET /api/desk/agents/:symbol?timeframe&limit` | on symbol/timeframe change, then every 30 s (new completed bars and markers) | every 5 s |
| `GET /api/desk/autopilot`, `/newsbot`, `/account`, `/events?limit=500` | once at load (so the page paints before `hello`) | every 5 s |
| `GET /api/desk/simulate/:symbol` | only while Simulate is on, on symbol/timeframe change | same |

Skip polls while `document.hidden`; run one full refresh on `visibilitychange` back to visible.
A local 1-second timer updates only text: the cycle countdown, "N s ago", and the retry countdown.

## 4. New endpoint: `GET /api/desk/positions` (read-only)

One row per open position, split into the buy orders ("lots") that built it, each with its bracket legs.
The server has what the client lacks: `stop_price`, the leg link (Alpaca `legs` / `parent_order_id`,
fetch orders with `nested=true`), and orders older than the newest 25.

```json
{
  "connected": true,
  "mode": "paper",
  "as_of": "2026-12-07T16:42:16Z",
  "positions": [
    {
      "symbol": "SOXL",
      "qty": 106,
      "avg_entry_price": 27.42,
      "current_price": 27.565,
      "unrealized_pl": 15.37,
      "unrealized_plpc": 0.53,
      "lots": [
        {
          "agent": "autopilot",
          "order_id": "b0c1…",
          "qty": 53,
          "entry_price": 27.31,
          "opened_at": "2026-12-07T16:06:41Z",
          "take_profit": 28.13,
          "stop": 26.90,
          "legs_status": "working"
        }
      ],
      "unattributed_qty": 0
    }
  ]
}
```
Rules:
- `agent`: `autopilot | newsbot | desk | claude | other`, from the buy order's client order id
  (`pnl::agent_of_order`).
- `lots`: filled buy orders that are still (partly) held, newest sells consumed first-in-first-out, the
  same matching `/pnl` uses. `qty` is the part still held.
- `take_profit`, `stop`: numbers, or `null` when the order has no such leg. `legs_status`:
  `working | filled | canceled | none`.
- `unattributed_qty`: shares the lots do not explain (bought outside the window or outside this app).
- `unrealized_plpc` is in percent, like `/account`.
- When the broker is not connected: `{"connected": false, "message": "…", "positions": []}`.
- Record-mode autopilot positions live in local portfolios, not at the broker. Out of scope here; the
  page says so (section 5.3 empty state).

**Client fallback until the endpoint exists** (and whenever it returns an error): build lots from
`/account`: for each position, take filled `buy` orders for that symbol with `origin` not `other`, newest
first, until their `filled_qty` sums to the position qty; entry = `filled_avg_price`. Target = a working
`sell` `limit` order with `origin:"other"`, same symbol and qty → `limit_price`. Stop: price unknown, so
the bracket cell shows "Target 28.13 · stop set, price not available" and no track. Shares not covered
become one row "Not linked to an agent order".

## 5. Components

Formatting everywhere: money `+$8.83`, `-$0.90`, `$0.00` (sign always printed, tone class `up`, `down`,
`flat`); prices two decimals; times in New York, `HH:MM:SS` in the feed and `HH:MM` elsewhere, with the
weekday or date in front when not today.

### 5.1 Status bar (`#statusbar`)

| Part | Data | Copy |
|---|---|---|
| Title | — | "Agents & P&L" (`h1`) |
| Market pill `#mkt` | `account.clock.is_open`, `next_close`, `next_open` | Open: `pill mint` "Market open · closes 4:00 PM ET". Closed: `pill` "Market closed · opens Tue 9:30 AM ET". No clock: hide. |
| Account pill `#acct-mode` | `account.mode` | `pill` "Paper account"; live: `pill warn` "Live account · real money" (amber is allowed only here, under `body.is-live`). Demo: hide (the DEMO DATA badge says it). |
| Last change `#asof` | newest of: last websocket message that changed state, last successful poll | "Last change **11:42:11 ET** · 7 s ago". The seconds count ticks each second. Over 60 s: "· 3 min ago". It is not an `aria-live` region. |
| Booked window `#days-seg` | — | label "Booked window", buttons 1D 3D 5D 10D with `aria-pressed`. Sets `days` for `/pnl`: booked figures, win rate, closed trades, the profit line. It does not change open positions or the feed. |

Keep `#live-badge`, `#demo-badge`, `#conn` in the top bar. `#conn` states: `conn live` "Streaming",
`conn connecting` "Reconnecting", `conn` "Offline". Title: "Live stream from the desk. Falls back to a
5-second refresh if the stream drops."

### 5.2 Scoreboard (`#board`, one `article.bcell` per cell)

Every cell has the same five lines. Updates: on every `/pnl`, positions, `account`, `autopilot`,
`newsbot` and `event` change.

| Line | All agents | Autopilot | News bot | You |
|---|---|---|---|---|
| Head: glyph, name, state | `pill` "3 buys · 1 closed today": buys = `autopilot.trades_today + newsbot.orders_today` (agent buys; manual orders are not in it), closed = `pnl.total.trades` when the window is 1D (otherwise "1 closed in 3D"). Both zero: "No trades yet" | see states below | see states below | `pill` "Manual orders" |
| **Open** tile, tag NOT BOOKED | sum of `positions[].unrealized_pl` (equals `pnl.unrealized.alpaca`); if `pnl.unrealized.portfolios` is not 0 add a second line "+ $x in local portfolios" | sum over that agent's lots of `(current_price − entry_price) × qty` | same | same |
| **Booked · 1D** tile | `pnl.total.booked` | `pnl.agents.autopilot.booked` (missing key = `$0.00`) | `pnl.agents.newsbot.booked` | `pnl.agents.desk.booked` |
| Pulse line | "Account today **+$7.93** · equity $100,007.93" (`account.account.day_pl`, `.equity`) | see below | see below | "1 closed trade: 0 wins, 1 loss" plus the win/loss bar (`.hbar`), or "No closed trades in this window." |
| Facts | "**2** symbols held · **3** bracket orders working" (positions count; lots with `legs_status:"working"`) | "**2** positions · **3** of 10 buys today · win rate —" (`trades_today`, `limits.max_trades_per_day`) | "No positions · 0 of 5 buys today" (`orders_today`, `max_trades_per_day`) | "No positions · win rate 0% (0 of 1)" (no reliable count of manual orders exists, so none is shown) |
| Last | "Account figures come from Alpaca" | "Last: 11:31 bought 53 **SOXL** @ 27.53" (newest order/fill/decision-with-action event of that actor; the symbol is a button that charts it) | same, or "Last: nothing in this window" | same |

Win rate = `wins / trades` from `/pnl` for the window, as "67% (2 of 3)". With 0 closed trades show "—",
never 0%.

The Open tile label is "Open" with the tag "NOT BOOKED"; the Booked tile label is "Booked · 1D" (the
window). The two are never added together anywhere on the page.

Autopilot state (badge) and pulse line, from `/autopilot`:

| Condition | Head state | Pulse line |
|---|---|---|
| `running` and `current_symbol` (cycle number = `cycles + 1`; if the build finds `cycles` already counts the running cycle, use `cycles`) | `badge badge-ap` "Checking SOXS" (pulsing dot in the autopilot hue, the existing "working now" badge) | "**Cycle 10** · 4 of 15 stocks checked" + progress bar (`role=progressbar`). Checked = distinct symbols in the cycle in progress; total = `universe.length` (or `config.symbols.length` when not AUTO). |
| `running`, no `current_symbol`, `next_cycle_at` | `pill` "Waiting" | "Next check in **1:42** · cycle 9 done" + bar showing the share of `interval_seconds` already waited. Countdown ticks each second. |
| `running`, market closed | `pill` "Waiting for the open" | "Runs again when the market opens." |
| not `running` | `pill` "Off" | "Not running. Start it on the Desk." (link to `/desk`) |
| `last_error` set | add a second line in `down` tone: the error text | |
| `config.mode == "record"` | append to Facts: "· recording to portfolio default, no broker orders" | |

News bot state, from `/newsbot`:

| Condition | Head state | Pulse line |
|---|---|---|
| `newsbot.process.running` (the field desk.js reads), or `last_activity` within 2 minutes | `badge badge-ap a-newsbot` "Reading headlines" | "**7** headlines judged today · Jev median 840 ms" (`signals_today`, `median_jev_ms`) |
| `paused` | `pill` "Paused" | "Paused on the Desk." |
| `signals_today == 0` and no `last_activity` today | `pill` "Not started today" | "No headlines judged today. Start it on the Desk." |
| otherwise | `pill` "Idle" | "**7** headlines judged today · last 10:14" |

Interaction: the agent name is a button (`aria-pressed`). It sets the feed filter to that agent and gives
the cell class `on`. Pressing it again clears the filter. "All agents" is not a button.

### 5.3 Open positions (`.p-pos`, `table.tbl.tbl-stack.tbl-pos`)

One row per lot (one bracket order), sorted by symbol, then oldest first. Source: `/api/desk/positions`
(fallback in section 4). `Now`, the track and the P&L move on every `quotes` message for that symbol
(use `last`), and are replaced on every positions refresh.

| Column | Content |
|---|---|
| Symbol · opened by | agent glyph (xs) + symbol as a button; second line "Autopilot · bought 11:06" (`lots[].agent`, `opened_at`) |
| Qty | `lot.qty` |
| Entry | `lot.entry_price` |
| Now | `position.current_price` or the newer quote; flashes with the existing `flash-up` / `flash-down` class on change |
| Stop → target | Bracket track. Left end = stop, right end = target, vertical tick = entry, ring = price now, coloured fill between entry and now (green above entry, red below). Under it: "Stop **26.90**" and "Target **28.13**". The track has `role="img"` and `aria-label="Stop 26.90, entry 27.31, now 27.57, target 28.13"`. Position of x = `(x − stop) / (target − stop)`, clamped 0–100%. No stop or no target: no track, text only: "Target 28.13 · no stop", "No stop or target on this order", or the fallback text from section 4. |
| Open P&L (header tag NOT BOOKED) | `(now − entry) × qty` and the percent under it, with sign and tone |

Header sub-line: "3 bracket orders in 2 symbols · open P&L **+$8.83**, not booked". The total is the
broker's figure (sum of `unrealized_pl`); the rows are computed per lot and may differ from it by a cent.
Row for `unattributed_qty > 0`: neutral glyph, second line "Not linked to an agent order", entry =
position average, no track.
Rows of the charted symbol get class `sel` and `aria-current="true"`.
Empty: "Nothing is held right now. When an agent buys, the position shows here with its stop and target."
Autopilot in record mode, nothing at the broker: add "Autopilot is recording to a local portfolio; see it
on the Desk."
Not connected: "Positions are not available: {message}."

### 5.4 Chart card (`#chart-card`, `.panel.charts.p-candles`)

Both charts stay in this one card so they keep one width and one time axis (existing rule, existing code).

**Header.** `h2` = the symbol (`#c-sym`). Sub-line `#c-sub`: "5-min candles · last 27.57 at 11:42:16 ET"
(quote `last` and its time; when closed: "5-min candles · last session · market closed"; source other
than alpaca is appended: "· demo data"). Then `#tf-seg`, the Simulate switch (kept, unchanged, still
labelled NOT REAL in its overlay and chip), and the Expand button (`[data-expand]`, unchanged).

**Watched-stock chips (`#uni`).** Label "Autopilot is watching". One button per `autopilot.universe`
symbol (or `config.symbols` when not AUTO), in the autopilot's order. Small text after the symbol:
- "checking" + pulsing dot when it is `current_symbol`;
- "holds 106" when a position exists (qty);
- otherwise the last decision this cycle in lower case: "hold", "buy", "sell", "skipped";
- nothing if not checked yet this cycle.
The charted symbol has class `on` and `aria-pressed="true"`. Held symbols not in the universe are added
at the end. Autopilot off and nothing held: "Autopilot is off, so it is watching nothing. Chart a symbol
with the search box above." Updates on `autopilot` and `event` messages.

**Candles (`#price-chart`).** Bars and markers from `/api/desk/agents/:symbol`, as today, plus:
- **Forming candle.** On each quote for the charted symbol, `candles.update()` the bar whose slot holds
  "now": open = first price seen in the slot (or the previous close), high/low stretched, close = `last`.
  Only for intraday timeframes and only while the market is open. Same approach as `liveCandle()` in
  desk.js. The note "The last candle is still forming" shows beside the legend while this is active.
- **Bracket lines.** For each lot of the charted symbol: dashed price lines "Target" (`--green-t`) and
  "Stop" (`--red-t`); one solid line "Avg entry" (`--dim`) at `avg_entry_price`. Titles carry the
  meaning; colour is secondary. Use `autoscaleInfoProvider` so every stop and target stays inside the
  price scale. Remove the lines when the position closes.
- **Markers** as today (agent hue, arrow up for buys, down for sells), text "Autopilot buy 53".
- Legend chips (`#legend`): one toggle per agent present (existing `.chip[data-a]`, add `aria-pressed`),
  then static chips Target, Stop, Average entry when lines are drawn.
- Caption (`#hover`): on crosshair move, what the agents did on that bar, as today. When not hovering it
  shows the newest agent event on this symbol, with the reason: "Bought 53 SOXL, filled 27.53. Target
  28.36, stop 27.12. Why: …". No activity: "No agent activity on SPY in these candles."

**Booked profit over time (`#pnl-chart`).** Unchanged data and behaviour (`pnl.total.series`,
`pnl.agents.*.series`). New heading "Booked profit over time", sub-line "all symbols · closed trades only
· open positions are not in this line". Read-out line (`#pnl-hover`) when not hovering: "Total **-$0.90**
· You **-$0.90** · Autopilot **$0.00** (no closed trades yet)". Open P&L history is not recorded
anywhere, so it is not drawn. Do not fake it from in-page samples.

**Which symbol is charted** (first match): `?symbol=` → the symbol of the largest open position by
market value → `autopilot.current_symbol` → first universe symbol → `SPY`. The default is not written
to the URL; a user choice is.

### 5.5 Live activity (`.p-feed`, `#feed`, `role="log"`)

All symbols, newest first. Source: section 3.2. Header: "Live activity", sub-line "all symbols · newest
first" (with a filter: "Autopilot only · newest first"). Filter buttons (`#feed-filter`, `.tabs`,
`aria-pressed`): All, Autopilot, News bot, You, Orders only. "Orders only" keeps `order_submitted`,
`order_failed`, `order_skipped`, `order_cancelled`, `flatten` and Closed rows, and hides cycle groups with none.

**Cycle group** (`details.grp`, native disclosure, keyboard works by default):
- Summary line 1: glyph, "**Autopilot · cycle 8**", time "11:31:05 – 11:33:19" (in progress: "started
  11:41:05").
- Summary line 2: "15 checked · **1 buy** · 14 holds" (add "· 1 skipped", "· 1 error" when not zero). In
  progress: "In progress · 4 of 15 checked · 0 buys so far".
- Body, newest first: one row per order, per BUY/SELL decision, per skipped order and per error. For the
  cycle in progress, also the newest `analysis_started` row and the last HOLD with its reason.
- Then one line for the holds: "14 holds: IBIT, NVDA, FFAI, SOXS, SNDK, SNXX and 8 more". Each symbol is
  a button that charts it. Show six, then "and N more" (a button that lists them all).
- Open by default: the cycle in progress, and any cycle with a buy, sell, skip or error. Cycles with only
  holds start closed. A user's open/close choice for a group is kept while the page is open.

**Row** (`.feed-row`): glyph, **name**, time; then symbol (button), a tag, the message; then an optional
"why" line in smaller text.

| Event | Tag | Message | Why line |
|---|---|---|---|
| live autopilot `decision` (`data.recommendation`) | Buy / Sell / Hold (`em.buy`, `em.sell`, plain) | "53 shares · 74% confidence · technical" (`data.quantity`, `data.confidence`, `data.primary_strategy`) | `data.reason` |
| journal `decision` (`data.action`, `.price`, `.confidence`, `.thesis`) | Buy / Sell / Hold | "at 27.53 · 74% confidence" | thesis without its `[autopilot]` / `[newsbot]` prefix |
| `order_submitted` | Order | the message without its `AUTO ` / `BOT ` / `MANUAL ` prefix | — |
| closed trade (not an event: one row per `pnl.trades[]` item, id `t-<time>-<symbol>-<agent>`, placed at `time`, actor = `agent`) | Closed | "Sold 1 @ 722.80, bought @ 723.70 · booked **-$0.90**" (`qty`, `exit_price`, `entry_price`, `pnl` with sign and tone). If the lot it closes had a known stop or target equal to the exit price within 0.5%, say "Stop hit:" or "Target hit:" first. | — |
| `order_skipped` | Not placed | text after "not placed - " | — |
| `order_failed`, `analysis_error` | Failed (`lv-error` styling) | message | — |
| `news_signal` | Buy / Sell signal | headline part of the message | "p=0.82" and the block reason if any |
| `news_skip` | Skipped | reason | headline |
| `flatten` | Sold before close | message | — |
| `autopilot` "Autopilot ON …" | Started | "Orders go to the Alpaca paper account · 15 in-play stocks · every 5 minutes" (`config.mode`: `live` → "Orders go to the Alpaca {paper|live} account", `record` → "Recording to portfolio {name}, no broker orders"; AUTO → "{n} in-play stocks", else the symbols; `interval_seconds`) | — |
| `autopilot` "Autopilot OFF" | Stopped | "Autopilot stopped" | — |
| `autopilot` "universe: …", "cycle N complete" | not shown as rows (they drive the chips and the grouping) | | |
| `guard` | Guard | message | — |
| anything else | the type in capitals | message | — |

There are no separate fill rows: an entry is the Order row, an exit is the Closed row. A Closed row
appears on the next `/pnl` fetch after the position change (within about 2 s when streaming).

New rows arriving over the websocket get class `new`: a 0.3 s rise and a 2.4 s fade from the accent tint.
Nothing else animates. If the user has scrolled the feed down, do not move it: show a button at the top
of the list, "3 new · show", which scrolls to the top.

Empty: "Nothing has happened in this window. Autopilot checks, news judgements, orders and fills from
every symbol show here as they happen." With a filter: "Nothing from the News bot yet."

### 5.6 Closed trades (`.p-trades`)

Unchanged table and data (`pnl.trades`). Header sub-line "1 in the last 1 day · booked -$0.90". Last
column header "Booked P&L". The symbol is a button that charts it. Empty: "No closed trades in the last
1 day. A trade counts here once it is sold."

### 5.7 Footer

"Booked = realized profit from closed trades (Alpaca fills matched first-in-first-out, plus local
portfolio fills). Open P&L is the broker's unrealized figure for positions still held; it is shown next
to booked profit and never added to it. The simulation replays the autopilot's technical strategy on the
charted bars; it is not a record of orders. Charts by TradingView Lightweight Charts™ (Apache 2.0)."

## 6. States

| State | How it is detected | What the page shows |
|---|---|---|
| **Market closed** | `account.clock.is_open == false` | Market pill "Market closed · opens Tue 9:30 AM ET". Autopilot (if running): "Waiting for the open". Chart: last session's candles, no forming candle, sub-line "… · last session · market closed". Positions, booked figures and the feed stay as they are. `v4-1440-quiet.png`. |
| **No trades yet** | `pnl.total.trades == 0`, no positions, no order events | All agents: "No trades yet". Tiles show `$0.00` in the `flat` tone (no hero, no funnel of zeros). Empty-state sentences from 5.3, 5.5, 5.6. Win rate "—". |
| **Autopilot off** | `autopilot.running == false` | Cell: "Off" + "Not running. Start it on the Desk." Chips line replaced by its empty sentence. Old cycle groups stay in the feed. No Start button on this page. |
| **News bot not run** | 5.2 table | "Not started today" + "No headlines judged today. Start it on the Desk." |
| **Demo mode** | `config.demo_mode` (from `GET /api/desk/config`, as today) | DEMO DATA badge (existing). No market or account pill. All agents pulse line: "Demo mode: prices are simulated and no broker account is connected." Positions: "Demo mode has no broker positions." Open tiles "—". Booked figures still come from `/pnl` (local portfolio fills). Chart sub-line ends "· demo data". |
| **Stream reconnecting** | websocket closed | `#conn` "Reconnecting" (blue dot). Notice `#stale` (`.notice`, `role="status"`): "**The live stream dropped.** Trying again in 4 s. Figures refresh every 5 seconds until it is back; the last one arrived at 11:42:11 ET." Polling switches to the 5 s column of 3.5. On reconnect: hide the notice, take `hello`, re-send `watch`. `v4-1440-reconnect.png`. |
| **API error** | a poll fails | One failure: nothing visible (keep the last data). Three in a row, or stream down and polls failing: `#conn` "Offline", notice: "**Cannot reach the desk.** Showing what was loaded at 11:42:11 ET. Trying again every 5 seconds." Per-panel failure (for example only `/pnl`): that panel's sub-line turns to the `down` tone: "Booked profit did not load: {error}. Retrying." Never blank a panel that has data. 401: the existing `#gate` card. |
| **Broker not connected** (not demo) | `account.connected == false` | Positions: "Positions are not available: {message}." Open tiles "—". Everything else works. |
| **Live money** | `config.account_mode == "live"` and not demo (as today) | `body.is-live`: the warning strip, the LIVE MONEY badge, amber accent (all existing). Account pill "Live account · real money". The expanded chart keeps its own LIVE MONEY bar (existing CSS). `v4-1440-livemoney-dark.png`. |
| **Loading** (first paint) | no data yet | Tiles "—", sub-lines "Loading…". No skeleton animation. |

## 7. Interactions

**Charting a symbol.** These all do the same thing: a position row (click anywhere, or its symbol
button), a symbol in a feed row or hold list, a watched-stock chip, a symbol in a scoreboard "Last" line,
a closed-trade symbol, and the top-bar search. Result: set `S.symbol`, write `?symbol=`, reload the chart,
mark the matching position rows and chip, and send a new `watch`. If the chart card's top is outside the
viewport, scroll it into view (`behavior: "smooth"`; instant under reduced motion) and move focus to the
card's `h2` (`tabindex="-1"`). From the search box and the chips, do not scroll.

**Expanded chart.** Unchanged: `[data-expand]`, `theme.js` makes the rest inert, Esc closes, focus returns
to the button. The chips, legend and both charts are inside the expanded card.

**Filters.** Scoreboard agent name and feed filter buttons are two controls for one state (`agent`).

**URL state** (all via `history.replaceState`, all restored on load, defaults omitted):

| Param | Values | Default |
|---|---|---|
| `symbol` | ticker | chosen by 5.4 |
| `tf` | `1Min 5Min 15Min 1Hour 1Day` | `5Min` |
| `days` | `1 3 5 10` | `1` |
| `agent` | `autopilot newsbot desk orders` | all |
| `sim` | `1` | off |

Keep whatever names the current round already uses for `tf` and `days`; add `agent`.

**Keyboard.**
- Tab order follows the page: top bar, booked window, scoreboard names, position rows, chart controls,
  chips, legend, feed filters, feed, closed trades.
- Everything clickable is a `<button>` or `<a>` (symbols, agent names, chips, legend chips). A position
  row's click target for the keyboard is its symbol button; the row itself is not focusable.
- Cycle groups are `<details>`: Enter or Space toggles.
- The feed scroller has `tabindex="0"` so arrow keys scroll it.
- Segmented controls and filters expose `aria-pressed`.
- The chart keeps the existing arrow-key crosshair behaviour if the current page has it; add nothing new.
- Focus ring: the shared `:focus-visible` style. Skip link stays.

**Motion.** Allowed: the pulsing dot on "Checking …" and on the checking chip, the 0.3 s rise and fade on
a new feed row, the flash on a changed price, the 0.4 s slide of the bracket ring, the progress bar width.
All of it stops under `prefers-reduced-motion` (the shared rule already removes animation and
transitions). Nothing loops except the two dots.

**Colour is never alone.** P&L has signs. Buy/Sell/Hold are words. Stop and Target are labelled at the
track ends and on the chart lines. State is always a word in a pill. Agent identity is glyph + name.

## 8. Remove from the current page

Markup (`static/agents.html`):
- `.pagehead` (title, tagline) → replaced by `.statusbar`.
- `section.brief#kpis` whole: the hero sentence `#brief-lead`, `#k-final`, `#k-final-sub`, `#brief-note`,
  `#brief-window`, the pills, and the "Who booked it" grid `#k-agents`.
- `.flow` whole: the funnel `#pipe` (`#p-sig`, `#p-ord`, `#p-fill`, `#p-closed`, `#p-booked`,
  `#pipe-note`), the Unrealized tile (`#k-unreal`, `#k-unreal-sub`) and the Simulated tile (`#k-sim-box`,
  `#k-sim`, `#k-sim-sub`). The simulation result moves into the chart caption line when Simulate is on:
  "Simulated NOT REAL: +$x over n trades".
- `#legend-hint`.
- The `title="Refreshes every 5 seconds"` on `#conn`.

JS (`static/js/agents.js`): the code that renders the above; the per-symbol feed (`#feed` filtered to one
symbol); the rule that the search box scopes the page; the 5-second-only refresh loop (replaced by 3.4
and 3.5).

CSS (`static/css/agents.css`): replace the file with the mockup's `agents-css-v4` block. `.brief`,
`.crewgrid`, `.quad` rules in `ennead-base.css` stay (the desk uses them).

Ids kept (same meaning): `gate page conn live-badge demo-badge sym-form sym sym-list days-seg tf-seg sim
c-sym c-sub legend price-chart price-msg hover pnl-chart pnl-msg pnl-sub pnl-legend pnl-hover feed
feed-sub trades-body trades-sub`.
Ids added: `statusbar mkt acct-mode asof stale board pos-body pos-sub chart-card uni feed-filter forming`.
Analyze and Judge are not on the current page; add neither. No Start/Stop, no order controls.

## 9. Build order

1. **Markup.** Rewrite `static/agents.html` body from the mockup (keep the head, the gate, the scripts,
   `/static/...` paths, `data-brand`, `data-theme-toggle`; restore `<datalist id="sym-list">`, `#price-msg`
   and `#pnl-msg`). Replace `static/css/agents.css` with the `agents-css-v4` block.
2. **State and URL.** One state object; read and write `symbol tf days agent sim`; default symbol rule.
3. **Initial load by GET**: config, account, autopilot, newsbot, events (limit 500), pnl. Paint the status
   bar, the scoreboard (booked and counts), the closed trades.
4. **Actor rule, event store, dedupe, cycle grouping** (3.1–3.3) as pure functions. Render the feed with
   filters and cycle groups.
5. **Websocket** (3.4): connect, `hello`, `event`, `autopilot`, `newsbot`, `account`; the `#conn` states;
   "Last change"; new-row highlight; the "N new · show" button.
6. **Open positions from the fallback** (section 4, client-only), and per-agent Open figures from it.
7. **Chart drill-down**: every symbol button charts; `sel` rows; scroll and focus; the chips with their
   states.
8. **Live prices**: `watch`, `quotes` → Now, track, open P&L, forming candle, sub-line. Bracket lines and
   autoscale.
9. **Polling table and fallbacks** (3.5), the stale notice, the error and demo states, visibility pause.
10. **Responsive and accessibility pass**: 1440x900, 1100x800, 760, 390, light and dark, live money;
    keyboard walk-through; reduced motion; zero horizontal overflow.
11. **Endpoint** `GET /api/desk/positions` (section 4) in `src/desk.rs`, then switch 5.3 and the Open
    figures to it, keeping the fallback for errors. Stops appear on the tracks and the chart from here.

Acceptance check against the owner's desk data: the page shows three position rows (SOXL 53, SOXL 53,
SNDK 19) under Autopilot with open P&L +$8.83; Autopilot booked $0.00 with "3 of N buys today"; You booked
-$0.90; the three autopilot buys and their orders in Live activity, with full cycle groups for the cycles
seen since the page was opened; and the "Last change" time moves
while the autopilot is checking stocks.

## 10. Files

- Spec: `/private/tmp/claude-501/s/460665992181/scratchpad/design/agents-v4.md`
- Mockup: `/private/tmp/claude-501/s/460665992181/scratchpad/design/agents-v4/mock.html` (with copies of
  `ennead-tokens.css`, `ennead-base.css`, `logo.svg`, `lightweight-charts.js`, and `shot.mjs` on port 9341)
- Screenshots, same folder: `v4-1440-light.png`, `v4-1440-dark.png`, `v4-1440-light-full.png`,
  `v4-390-light.png`, `v4-390-dark.png`, `v4-390-light-full.png`, `v4-1100-light.png`, `v4-760-light.png`,
  `v4-1440-quiet.png`, `v4-390-quiet-full.png`, `v4-1440-reconnect.png`, `v4-1440-livemoney-dark.png`
