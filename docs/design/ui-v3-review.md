# UI v3 review: /desk and /agents as a production application

Reviewer: Fable (design). Review only; no repository file was edited.
Reviewed: branch `rust-rewrite` as committed (5958d2c), `static/` served by `target/release/adt`.

## How this was checked

- Isolated instances only: 8191 (autopilot in signals mode, fresh journal), 8192 (token gate; later a copy of
  the seeded journal for populated P&L). Port 8000 was never used. All my servers are stopped.
- Headless Chrome at 1440, 1100, 760 and 390, light and dark. Screenshots are in
  `/private/tmp/claude-501/s/460665992181/scratchpad/fable-shots/` (names are quoted per finding).
- Every capture reported 0 px horizontal overflow, and no console errors except the expected
  connection-refused lines while I had a server stopped on purpose.
- Compared with the Ennead reference (`design/ref/desk-l.png`).

Three kinds of evidence are used below, and each finding says which:

| Tag | Meaning |
|---|---|
| **Seen** | Captured in a screenshot or measured in the page. |
| **Code** | Read in the source; not exercised in the browser. |
| **Emulated** | Live money has no real instance here. I added `body.is-live` and unhid `#live-badge` in the page. |

Not checked: real Tab-key traversal (scripted focus does not trigger `:focus-visible`, so I read the CSS
instead), a real live-money account, a slow network, 1920 width.

## The owner's report: "when I refresh the page the timer resets"

I could not reproduce a countdown reset. On 8191 the autopilot countdown read 4m41s, then 4m36s and 4m32s
after two reloads, still on cycle 1. It is computed from the server's `next_cycle_at`, so a reload cannot
restart it. What does reset on refresh, and may be what the owner saw:

1. **/agents timeframe, window, Simulate** all return to defaults (Seen, finding M2). "Timer" may mean
   the timeframe.
2. **The desk chart's zoom resets every 60 seconds** without any refresh (Code, finding M1).
3. **The ET clock and the Market tile show placeholders** for up to a second after each load (Seen, S14).
4. **The trades-today bar under Autopilot is an empty track at 0 of 5**, which reads as a progress timer
   that went back to zero (Seen, S3).

Worth asking the owner which of these it was. If it was a real countdown jump, the remaining cause is a
client clock that disagrees with the server; S14 has a static-only correction.

---

## Must

### M1. Desk chart zoom and pan are thrown away every 60 seconds
- **Where:** /desk, candle chart, all widths. **Code** (`desk.js` 470-500); I did not wait out a minute in the browser.
- **Wrong:** the 60 s timer calls `loadBars()`, which shows "Loading SPY 5M…" over the chart and ends in
  `drawBars(true)`. `drawBars(true)` calls `setVisibleLogicalRange` to the last 150 bars. A trader who zoomed
  in or scrolled back loses the view once a minute, with an overlay flash each time.
- **Fix:** give `loadBars` a `background` argument. The interval passes `true`; then skip `chartMessage('Loading…')`
  when `S.bars.length` is non-zero, and call `drawBars(false)`. Keep `drawBars(true)` for symbol and timeframe
  changes only. On a background failure keep the old bars, show nothing over the chart, and let the next tick retry
  (`#chart-caption` is the narration slot and is repainted, so do not use it). After three failures in a row add
  ` · not updating` to the first item of `#chart-legend`.
- **Verify:** zoom into 30 bars, wait 61 s: range unchanged, no overlay. Change timeframe: range resets.

### M2. /agents forgets timeframe, booked-profit window, Simulate and hidden agents on refresh
- **Where:** /agents, all widths. **Seen:** set 15M, 5D, Simulate on; after reload the page read 5M, 1D,
  Simulate off, and the URL was still bare `/agents`. Hidden agents live in `S.hidden` only (Code).
- **Wrong:** only the symbol is written to the URL, and writing it drops any `?sim=1` already there
  (`history.replaceState(null,'',`?symbol=…`)`).
- **Fix:** one `syncUrl()` that writes `?symbol=&tf=&days=&sim=1&hide=a,b` after every control change, and
  one `readUrl()` at start, falling back to `localStorage` (`adt_agents_view`). Validate `tf` against
  `config.timeframes`, `days` against 1/3/5/10, `hide` against the known agent keys.
  This is builder task 1; the detail to add is that `days-seg` and `#sim` must be painted from state at start,
  not from the `class="on"` in the markup.
- **On /desk (Seen):** symbol, timeframe and indicators survive. The activity filter (`#feed-filter`) and the
  expanded chart do not. Persist the filter (`adt_desk_feed`) and the expanded state (`sessionStorage`).
  **Do not persist** ticket side or quantity: an order form that reopens at Buy, 1 is correct.
- **Zoom and scroll:** chart zoom is not kept on either page and I recommend leaving it so: after a reload the
  newest bars should be in view. Page scroll is restored by the browser, but the panels fill in late, so it can
  land short; acceptable once M3 shortens the page top.
- **Verify:** set every control, reload, compare. Paste the URL in a new tab: same view.

### M3. The candle chart is below the fold on the trading page
- **Where:** /desk. **Seen** in `d1440-light-run`, `d1100-light`, `d760-light`, `d390-dark`.
- **Wrong:** the brief card is 392 px tall at 1440 and about 640 px at 1100. At 1440x900 about 200 px of
  candles are visible; at 1100x800 none; at 390 the chart starts after roughly two screens. The brief's
  content is thin for its size: one sentence, three buttons that repeat the nav, and in demo mode a 980 px
  tile that says "Demo mode". Ennead's desk opens with a one-row account strip instead (`ref/desk-l.png`).
  This reverses the brief-first order in my v2 spec (section 5.1); for a trader the chart has to win.
- **Fix (markup order in `desk.html`, ids unchanged):**
  1. Move `#acct-strip` out of `.brief` to be the first child of `main`, as a slim one-row strip
     (`padding:10px 16px`, values 16 px). See S4 for its demo state.
  2. Make the desk brief a status row: `.main-desk>.brief{padding:14px 18px;gap:10px 20px;align-items:start}`,
     `.main-desk .brief h1{font-size:19px;line-height:1.3}` with `#brief-sub` inline after the sentence,
     `#brief-last` clamped to one line (`-webkit-line-clamp:1`, full text in `title`).
  3. Remove `.brief .actions` on the desk. "See what they booked" is the Agents & P&L nav item; the other
     two are in-page anchors that the jump pills and bottom nav already cover.
  4. Crew cells: one line each at 1101 px and up (glyph, name, state pill, `say`); keep `how` and `lim` in `title`
     and in the Automation panel, where they already appear.
  5. At 760 px and below: `.main-desk>.brief{display:contents}` so its children become grid items, then
     order: pills + sentence, chart card, crew cells.
- **Target:** chart card top edge at or above 300 px at 1440x900 and 1100x800; at 390x844 the first candle is
  visible without scrolling past more than the header, tape and one sentence.
- **Same problem on /agents (Seen** in `a390-light-full`, `a760-light`, `t-idle-agents-1100`**):** at 390 the
  candles start about 1,150 px down, after the page head, the brief, a five-row pipeline and the Unrealized
  tile. At 760 px and below, lay the pipeline out as one row of five compact cells (number over label, drop
  the `small` text) and put Unrealized beside it; S12 covers the empty brief.
- **Verify:** screenshot the four widths at scroll 0 and measure `#chart-card`'s `getBoundingClientRect().top`.

### M4. On a token-protected desk, a server blip throws the trader to the sign-in screen
- **Where:** /desk with `DESK_TOKEN` set. **Seen once** (`t-offline`: server stopped under a signed-in page,
  the sign-in card replaced the desk) **and Code** (`connect()` → `ws.onclose`: when the socket never opened,
  `API.refreshAccessToken()` returns `!authRequired`, which is always false with a token, so `showLogin()`).
  A second attempt (`t-offline2`) was invalid because the headless profile had lost the token; disregard it.
- **Wrong:** a refused connection is treated as a rejected token. Positions and orders disappear behind a
  sign-in form at the moment the trader most needs to see them. The no-token desk behaves correctly
  (`d-offline`: stays up, "The desk is offline. Reconnecting to the live stream.", and `d-reconnected`: back to
  Streaming with state restored).
- **Fix:** in `onclose`, when `!opened`, call `API.getDeskConfig()`. Only a 401 leads to `showLogin()`. Any
  other failure (network error, 5xx) keeps the desk visible, sets Offline and retries with the same backoff.
  This touches the reconnect path, not how a token is checked; the builder brief says not to change
  authentication logic, so the owner should confirm.
- **Verify:** signed in on a token instance, stop the server 10 s, restart: the desk never hides and returns
  to Streaming. Then change the server's token and restart: sign-in appears.

### M5. Offline, stale prices still look live
- **Where:** /desk, tape, quote header, watchlist (**Seen** in `d-offline`); ticket estimate (**Code**: nothing
  clears `#tk-est` when the stream drops; it was outside the captured viewport).
- **Wrong:** the brief and the `#conn` chip say offline, but the tape, last price, bid/ask, watchlist and
  "Estimated cost $582.50 @ 582.50" keep their last values at full strength with nothing marking them old.
- **Fix:** `setConn` toggles `body.is-offline` when state is not `live`, and records the time of the last
  message. CSS: `body.is-offline :is(.tape,.ph-quote,.tbl-watch tbody,.tk-est){opacity:.55}`. Set `#conn`
  text to `Offline · last update 13:49:02 ET` above 760 px (the timestamp is real: it is when the last message
  arrived). At 760 px and below show only `Offline` in the chip, to fit beside the M7 label, and put the time
  in its `title` and in the brief's second line.
  In the ticket, show under the estimate: "Prices are stale while the desk is offline." Do not disable
  `#tk-submit` in static code; whether orders should be blocked offline is an owner decision.
- **Verify:** stop the server under an open desk; the four areas dim within 2 s and restore on reconnect.

### M6. Legend chips (hide an agent) cannot be reached by keyboard
- **Where:** /agents `#legend`. **Seen:** the element is `<span class="chip" data-a="…">` with a click
  handler, no `tabindex`, no `aria-pressed`. Hidden state is shown by a dashed border only.
- **Fix:** in `agents.js` render `<button type="button" class="chip" data-a="…" aria-pressed="true|false">`
  (`aria-pressed="true"` = shown). The `.chip[data-a]` selector survives. CSS: `button.chip{font:inherit;
  background:none;color:inherit}`. For the off state add a strike-through on the label so it is not
  border-style only.
- **Verify:** Tab reaches each chip, Space toggles it, the candle markers and the P&L line for that agent go.

### M7. At 760 px and below the connection state is a bare dot
- **Where:** both pages, header. **Seen** in `d760-light`, `d390-dark`: `.conn b` is visually hidden.
- **Wrong:** Streaming, Connecting and Offline differ only by the colour of an 8 px dot. That is colour-only
  status, on the device most likely to lose its connection.
- **Fix:** hide the label only when healthy:
  `@media (max-width:760px){.conn:not(.live) b{position:static;width:auto;height:auto;clip:auto}}`.
- **Verify:** at 390, stop the server: the chip reads "Offline".

---

## Should

### S1. Header and name are not yet one product
**Seen** unless noted.
- **Tab title:** after load the desk title becomes `SPY · ADT Desk` (`desk.js` 365). Use
  `` `${sym} · AI Day Trader` ``; /agents keeps `AI Day Trader · Agents & P&L`.
- **Search box moves between pages:** on /desk it starts at x=571 and is about 320 px wide; on /agents x=531
  and 460 px. Give both headers the same grid, only above the wrap breakpoint so the flex `order` rules at 1360 px and
  below keep working: `@media (min-width:1361px){.topbar{display:grid;grid-template-columns:auto auto
  minmax(240px,460px) 1fr}.top-right{justify-self:end}}`.
- **Placeholder is cut off at 1440:** "Ticker or command: AAPL, AAPI". Shorten to
  `Symbol or command (HELP for the list)`.
- **/agents has no ET clock;** /desk does. Add the same `.tchip` (the browser clock is real data).
- **"LOCAL" / "TOKEN"** next to the theme button is unexplained. Add `title="Signed in with the desk token"` /
  `title="Local desk, no token required"`, or drop the label and keep only the sign-out button.
- **Stored key `ennead-theme`** (Code, `theme.js`): rename to `adt_theme`, reading the old key once.
- **Commands** exists only on /desk nav. Fine, but then /agents needs its own hint for `/` (S10).
- **Verify:** switch between the two pages at 1440: logo, nav and search box keep the same x positions; the
  tab title carries the product name on both.

### S2. The autopilot's state is stated four times above the fold
- **Where:** /desk at 1440. **Seen:** header badge "Autopilot", brief pill "Autopilot · Signals only",
  headline "Autopilot is on watch.", crew cell "Running"; a fifth in the Automation header.
- **Fix:** keep the header badge (it stays visible while scrolling) and the crew cell. Hide `#brief-auto`
  whenever the crew cells are visible. Put the mode ("Signals only") in the crew cell's pill row.
- **Verify:** at 1440 with the autopilot running, count the places that say so above the chart: two.

### S3. The empty trades-today bar looks like a timer at zero
- **Where:** /desk crew cells. **Seen:** a full-width grey track with no fill above "0 of 5 trades today".
- **Fix:** in `renderCrew`, `bar: show && trades > 0 ? share(…) : null`. The text line already says "0 of 5".
  When shown, give the track `role="img"` and `aria-label="2 of 5 trades used today"`.
- **Verify:** fresh journal with the autopilot running: no empty track under "Next cycle in…".

### S4. Demo and no-broker states read as unfinished
- **Where:** /desk account strip, Positions, Orders, ticket. **Seen.**
- **Wrong:** a 980 px tile whose whole content is "Account / Demo mode"; Positions and Orders tables whose
  only row is "Demo mode"; a green "Send buy" above "Set ALPACA_API_KEY / ALPACA_SECRET_KEY to route Alpaca
  orders", under a header pill that says "Paper · market · day".
- **Fix (wording and layout only):**
  - Account tile when not connected: fixed width (`flex:0 0 auto`), text "No broker account (demo data)".
  - Positions empty: "No broker positions in demo mode. Pick a local portfolio above to see its positions."
  - Orders empty: "No broker orders in demo mode."
  - Ticket, only when `!alpaca_configured` and the route is Alpaca: pill reads "No broker connected", and
    the hint moves above the button as a `.caption` so it is read before pressing. Do not key this on
    `demo_mode`: the submit handler blocks Alpaca orders only when keys are missing (Code, `desk.js` 1185),
    so with keys set a demo-data desk can still send a paper order and the pill must keep saying "Paper".
    Do not change what the button does.
- **Verify:** demo instance without keys: the three empty texts and the pill read as above; with keys set the
  pill still reads "Paper · market · day".

### S5. Machine strings shown raw
- **Where:** brief "Latest", chart caption, activity feed, signal panel, /agents feed. **Seen.**
- **Examples:** `AUTO BUY @ 156.44 conf 0.40 · technical: Technical: +1 net indicators`;
  `SPY: HOLD 0 (0% conf) via technical`; `Autopilot cycle 1 complete; next in 300s`;
  `Sentiment: Jev not configured (TYPESAFE_API_KEY)`; on /agents a `FILL` tag followed by `FILL SELL 4 @ 508.00`
  and `booked -16.00` without a dollar sign.
- **Fix (reformat only, no new figures):** one `tidy(message)` used by every renderer:
  drop a repeated label (`/\b(\w+): \1:/i` → `$1:`), `conf 0.40` → `40% confidence`, `next in 300s` →
  `next in 5 min` (reuse `intervalLabel`), strip a leading word that equals the row's tag, format
  `booked -16.00` with `money()`. Wrap env-var names in `<code>` so they read as setup hints, not prose.
- **Verify:** run one autopilot cycle in signals mode: no doubled label, no raw `0.40`, no `300s` in the
  brief, caption or feed; every figure shown also appears in the raw event.

### S6. Sign-in
- **Where:** /desk sign-in. Layout is fine at 1440 and 390 (**Seen** `t-login-err`, `t-login-390`), and the
  /agents gate card is fine (`t-gate`). **Seen** (measured): after load `document.activeElement` is
  not the token field, because `showLogin()` focuses `#login-user`, a hidden input. A wrong token answers
  "Desk token required".
- **Fix:** focus `#login-pass`. Label "Access token". Map a 401 to "That token was not accepted. Check
  DESK_TOKEN on the machine running the desk." Add `role="alert"` to `#login-error`. Disable the button and
  show "Signing in…" while the request runs. Make the gate's button say "Sign in on the desk".
- **Verify:** load a token desk: the caret is in the field; a wrong token shows the new sentence.

### S7. A Hold at 0% confidence is laid out like a trade plan
- **Where:** /desk Agent signal. **Seen:** "Hold · Confidence 0%" followed by Entry, Stop, Target,
  Risk : reward tiles and "Position value $0.00 · Risk $0.00 · 0.0%".
- **Fix:** when the recommendation is HOLD or the sized quantity is 0, replace the four tiles and the two
  zero rows with one muted line, "No trade planned", and keep the strategy bars and indicator rows.
  If the owner wants the levels kept for a Hold, collapse the tiles into one `.caption` row
  ("Entry 579.17 · Stop 572.63 · Target 588.99") instead of removing them.
- **Verify:** a Hold shows no $0.00 rows; a Buy or Sell still shows the four tiles.

### S8. Volume bars run through the candles
- **Where:** /desk chart. **Seen** in `d-set` (NVDA 15M expanded): lows around 118 are drawn inside the
  volume histogram.
- **Fix:** the volume scale already uses `top:0.82`; give the candle scale the matching margin:
  `chart.priceScale('right').applyOptions({scaleMargins:{top:0.08,bottom:0.22}})`.
- **Verify:** no candle wick overlaps a volume bar at any timeframe.

### S9. Browser `prompt()` and `confirm()` dialogs
- **Where:** new portfolio (two prompts), cancel order, start paper autopilot, stop news bot. **Code.**
- **Wrong:** unstyled, unbranded, and they cannot show the theme or the live-money colour.
- **Fix:** a `.modal` + `.modal-card` dialog built like `#help`, with a title, the sentence, inputs where
  needed, and Cancel / confirm buttons; focus moves in and returns. **Keep the two REAL MONEY prompts exactly
  as they are** (typed confirmation, same wording) until the owner asks otherwise; if they are restyled
  later the typed word must stay.
- **Verify:** "+ Portfolio", cancel an order and start a paper autopilot: each opens the app's dialog, Esc
  cancels, focus returns to the button; a live order still asks for the typed LIVE.

### S10. Nothing is announced; help dialog does not hold focus
- **Where:** both pages. **Code:** there is no `aria-live` anywhere.
- **Fix:** `.toast` gets `role="status"`; `#tk-msg` gets `aria-live="polite"` (errors `role="alert"`);
  `#conn` gets `role="status"`. Help dialog: trap Tab inside `.modal-card`, return focus to the opener on
  close (today Esc blurs to `<body>`), add a close icon button top right, and style "Close" as `.btn`, not
  `.btn-ghost` (**Seen** in `d-help`: it looks like a stray link). Add rows for `Esc` and `?`. Replace
  `<GO>` with `Enter`. On /agents, pressing `/` should focus `#sym` as it focuses `#cmd` on the desk.
- **Verify:** with a screen reader, a rejected order and a dropped connection are spoken; Tab inside Commands
  never reaches the page behind it.

### S11. Times and timeframe labels use four formats
- **Seen:** `13:44 ET` (brief), `13:44:28` (feed, no zone), `12/07, 09:21` (closed trades, no zone),
  `Dec 6, 1:54 PM ET` (booked-since, 12-hour), `5Min · 142 bars · demo` beside buttons labelled `5M`.
- **Fix:** 24-hour everywhere; `HH:MM:SS` in feeds, `Dec 7, 09:21` in tables, and "ET" once in the column
  header or panel sub-line ("Times in ET"). Use the same `TF_LABEL` map in `#c-sub`.
- **Verify:** search both pages for "PM", "AM" and "5Min": none.

### S12. /agents with nothing booked
- **Where:** /agents, fresh journal. **Seen** in `a1440-light-full`, `t-idle-agents-1100`, `a760-light`.
- **Wrong:** "$0.00" appears five times above the chart; "Who booked it" holds one neutral tile ("Agents
  $0.00") with an empty half-card beside it; the right-hand feed panel is about 950 px tall for one sentence.
- **Fix:** when `p.total.trades === 0`: hide `.crewgrid` and let `.brief-copy` span the card; shrink the
  figure (`.v.big` to 28 px); in the pipe card keep the counts but mute the Booked step. Feed:
  `.p-feed .scroll:has(.empty){min-height:0}` and `.ag-grid .p-feed{align-self:start}` in that state.
- **Verify:** the candle chart's top edge is above 600 px at 1440x900 with an empty journal.

### S13. /agents when it stops updating
- **Where:** /agents. **Seen** in `a-offline`: the price chart dims and the chip says Offline, but the booked
  figure and tiles stay at full strength with no age.
- **Fix:** keep the time of the last successful refresh; when `S.failures > 0` set `#conn` to
  `Offline · last synced 13:49:10 ET` and add a pill in `.brief .pills`: "Not updating". Clear both on the
  next success.
- **Verify:** stop the server under /agents: chip and pill appear within 10 s and clear after restart.
- **Also (Code):** `#live-badge` is shown when `account_mode === 'live'` even in demo mode, while
  `body.is-live` also requires `!demo_mode`. Use the desk's `isLive()` rule for both, so the badge and the
  amber never disagree.

### S14. First second after every load
- **Where:** /desk. **Seen:** at 150 ms and 700 ms after navigation the clock reads `--:--:--` and Market
  reads `—`; by 1.5 s both are filled. `tick` is only scheduled with `setInterval`, never called at once.
- **Fix:** call `tick()` at the end of `start()`. For clock disagreement between browser and server: if the
  `/desk/config` response carries a `Date` header (not checked), read it in `desk-api.js`, keep `skewMs`, and
  have `countdown()` use `Date.now() + skewMs`. One-second precision is enough for a countdown. If the header
  is absent this needs the builder's `server_time` field.
- **Verify:** sample `#t-clock` 100 ms after load: a time, not dashes. Set the computer clock 2 minutes
  ahead: the countdown still matches the server's.

### S15. The desk page just ends
- **Where:** /desk bottom. **Seen** in `d1440-light-full`: about 100 px of blank page after Orders; /agents
  has a footer.
- **Fix:** the same `<footer class="foot">` on the desk: "Quotes and bars are simulated in demo mode. Paper
  and live orders go to Alpaca. Charts by TradingView Lightweight Charts (Apache 2.0)." Show the first
  sentence only when `demo_mode`.
- **Verify:** scroll to the end of /desk: the page closes with the footer, as /agents does.

### S16. If the page loads but its first API call fails, the page is blank
- **Where:** /desk `start()` (lines 160-166), /agents `start().catch`. **Code**; not captured.
- **Wrong:** this is the case where the HTML arrives and `/api/desk/config` then fails (server restarting,
  a 5xx, a dropped request). With the server fully down the browser shows its own error page instead.
  On the desk the failure shows a toast for 2.6 s while `#login` and `#desk` both stay hidden: an empty page
  with no way forward. On /agents the fallback appends a raw `<pre class="err">` with the exception text.
- **Fix:** one full-page state reusing `.login` + `.login-card`: logo, "Can't reach the desk", the error text
  in `.muted`, a "Try again" button (`.btn.btn-go`) that reruns `start()`, and an automatic retry every 5 s.
  Same card on /agents.
- **Verify:** block only `/api/desk/config` (DevTools request blocking, or CDP `Fetch.failRequest`) and load
  /desk: the card appears. Unblock: the desk loads on the next retry.

---

## Nice

### N1. The headline re-renders every second
`#brief-sub` ("Next cycle in 4m40s.") is 34 px text that changes each second. After M3 it is smaller, but
still give the countdown `font-variant-numeric:tabular-nums` and pad minutes (`04m40s`) so the line does not
shift width. Verify: watch the line for 70 s; its right edge does not move.

### N2. Input focus ring is faint
Inputs replace the outline with `box-shadow:0 0 0 3px var(--accent-soft)`, an 8% tint in light. The border
does change to the accent, so it passes, but use `var(--accent-line)` for the ring. Everything else relies
on `*:focus-visible{outline:2px solid var(--accent-h)}`, which is good. Verify: Tab into `#tk-qty` in light; the ring is visible at arm's length.

### N3. Watchlist rows are mouse-and-arrow only
`tr[data-sym]` has no tab stop (Seen: `tabIndex` -1). Arrow keys work globally. Give the selected row
`tabindex="0"` and load on Enter so the table is reachable by Tab. Verify: Tab lands on the selected row once.

### N4. Expanded chart
Works well at 1440 and 390 (`d-set`, `d390-full-light`), and the emulated live band shows
(`live-agents-full-dark`). Add an `F` shortcut and list it in Commands. Analyze and Judge are rightly hidden while
expanded, since their result goes to the covered signal panel. Verify: `F` opens, `Esc` closes, focus
returns to the Expand button.

### N5. Table header contrast is at the limit
`--dim` on `--panel3` computes to 4.51:1 light and 4.34:1 dark, at 10.5 px uppercase. Where a header or
label sits on `--panel3`, use `--sub` (7:1). Token contrast otherwise passes AA for text tones (`-t`
variants); the plain `--green`/`--red` are used for marks, not text. Verify: recompute the pair after the change.

### N6. Simulate chip wording
With Simulate on, the legends read "Simulation" (top) and "SIMULATED SPY" (P&L). Use one form, "Simulated ·
SPY", dashed in both. The dashed look and NOT REAL tag are intact. Verify: one wording in both legends.

### N7. Logo motion
The looping logo is the owner's choice and stops under reduced motion (rule inside the SVG). No change;
only make sure the sign-in card and header use the same size ratio to the wordmark (they do today). Verify: nothing to do.

---

## What holds up

- Light is default, dark works, and the choice survives reload. No horizontal overflow at any width tested.
- Live money (Emulated): accent turns amber, the strip and the LIVE MONEY badge show, and the expanded
  chart carries its own live band. No amber appeared without `is-live`.
- No-token reconnect: after a stop and restart the desk returned to Streaming with agent state restored.
- Actor colours are used for who, not for status; P&L always carries its sign.
- Simulation stays dashed and labelled; DEMO DATA and NOT BOOKED labels are present.

## Overlap with the builder's round-3 tasks

M2 and the expanded-chart restore are builder task 1. M4, M5, S13 and S16 extend task 3 (resilience).
S14's skew correction is a static alternative to the `server_time` field in task 1. M1, M3, M6, M7 and
the rest of the Should list are not in the builder brief.
