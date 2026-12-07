# UI v2 build specification: Ennead look for /desk and /agents

Status: design complete, not built. Scope: `static/` only (HTML, CSS, small JS edits). No Rust or API change.

The mockups are the visual truth and this document is the build contract. Where they disagree, the
mockup wins for looks and this document wins for ids, behaviour and data.

| File | What it is |
|---|---|
| `docs/design/ui-v2-mockup/desk.html` | Desk mockup. Uses the real ids and class names. |
| `docs/design/ui-v2-mockup/agents.html` | Agents mockup. Uses the real ids and class names. |
| `docs/design/ui-v2-mockup/ui-v2.css` | The stylesheet for both. Sections 1-6 are liftable as-is; section 7 is mock-only. |
| `docs/design/ui-v2-mockup/mock.js` | Mock-only: state switches, logo, glyph paths, sample charts. It does not ship, but copy `GLYPH` and `logo()` from it, and the option values listed in section 4. |

Mockup switches (query string, also links in the dashed bar at the top): `?state=active|idle`,
`?theme=light|dark`, `?live=1`, and on agents `?sim=1`. Open the files from disk; they link
`../../../static/css/ennead-tokens.css` and the vendored lightweight-charts. The dashed
**SAMPLE DATA** bar is mock-only and is separate from the app's own `DEMO DATA` badge.

Checked at 390, 760, 1100, 1440 and 1920 in light and dark: no horizontal overflow, no console errors.

---

## 1. Decision: do not load ennead10.css; write our own sheets from its recipes

**Decision.** Keep `ennead-tokens.css` (already a verbatim copy of the token blocks). Replace
`desk.css` and `agents.css` with sheets built from the `ennead10.css` recipes, value for value.
New markup uses the Ennead class vocabulary wherever the name is free. Names that this app's
JavaScript owns keep their names and are styled to look like the Ennead equivalent.

**Why not load it verbatim.** Each of these is a real collision between `ennead10.css` and markup or
classes that `desk.js` / `agents.js` generate:

| ennead10.css rule | What this app uses the name for | Result if loaded |
|---|---|---|
| `.up{background:var(--green)}` `.dn{...}` (candle bodies) | `up` / `down` / `flat` are put on every P&L number, quote and pill | Every positive number gets a solid green background |
| `.tag{position:absolute;left:5px;right:8px;...}` (chart axis tag) | `i.tag` is the NOT BOOKED / NOT REAL safety label | The safety labels jump out of the card |
| `.ev` (evidence card), `.step` (stepper card), `.chip` (36px top-bar tile), `.stat`, `.count` | `.ev` desk feed rows (JS), `.step` pipeline, `.chip[data-a]` legend toggles (JS) | Feed rows, pipeline and legend chips all restyle wrongly |
| `.seg button[aria-pressed="true"]`, `.tab[aria-pressed="true"]` | JS toggles the class `on` (`button[data-tf]`, `[data-ind]`, `[data-f]`, `[data-tab]`, `[data-d]`, `[data-side]`) | No selected state shows anywhere |
| `.btn.primary`, `.btn.danger` | JS rewrites `className` to `btn btn-buy`, `btn btn-sell`, `btn wide btn-amber`, `btn wide btn-stop` | Primary and danger looks are lost on the next state change |
| `.tbl{overflow-x:auto}` is a wrapper `div`; bare `table`, `th,td`, `tbody tr` rules | `.tbl` sits on the `<table>`; the help dialog also has a table | Global table padding and `nowrap` hit every table, including help |
| bare `main{max-width;padding;animation}`, `dialog`, `details`, `pre`, `fieldset`, `legend` | `main` is the page grid; `#legend` is an id here, `pre.err` is the boot error | Unscoped element rules restyle app structure |
| `.cmd` is a button-like box with `kbd` | `.cmd` is a `<form>` with an `<input>` and a submit button | Input unstyled, focus ring missing |
| 671 lines, most for screens this app lacks (lanes, ladder, story, team, crew flow, ask thread, models) | not used | Dead CSS and more future collisions |

Also, `ennead10.css` is a sha256-guarded copy in another repository. A second copy here would need
overrides on top of it, which is exactly what its own DESIGN.md forbids.

**What we take verbatim (recipes, same values):** tokens; body glow; focus ring; `pulse` / `ring` /
`rise`; rail, brand, animated logo, `.navlink`, live strip, top bar; `.pagehead` (Sora 600);
`.card` / `.cardhead`; `.btn` family; `.pill` family; `.seg`; `.tab`; `.ag` glyph; `.brief`;
`.crewcell`; `.quad`; `.hbar`; `.caption`; `.kpi`; `.callcard`; `.rr`; `.fi` (as `.ev` and
`.feed-row`); `.switch` (as the Simulate checkbox); `.bottomnav`; toast; the 1180 / 1100 / 760 / 420
breakpoints; the reduced-motion rule.

**File plan.**

| New file | Content | Loaded by |
|---|---|---|
| `static/css/ennead-tokens.css` | unchanged | both |
| `static/css/ennead-base.css` | `ui-v2.css` sections 1, 2, 3 and the shared parts of 6 | both |
| `static/css/desk.css` | `ui-v2.css` section 4 and the desk parts of 6 | desk |
| `static/css/agents.css` | `ui-v2.css` section 5 and the agents parts of 6 | agents |

Do not ship section 7 (`.mockbar`, `[data-s]`).

---

## 2. Hooks that must survive

### 2.1 Ids read by JavaScript (every one must exist exactly once)

**desk.js:** analyze-btn ap-badge ap-state ap-status auto-badge auto-tabs blotter-sub chart
chart-legend chart-msg cmd cmd-form conn demo-badge desk feed feed-filter help help-close ind-seg
judge-btn live-badge login login-error login-form login-pass login-user logout news news-sym
orders-body pf-new pilot-form pilot-interval pilot-mode pilot-portfolio pilot-state pilot-status
pilot-syms pilot-toggle pos-body pos-src pos-upl q-ask q-bid q-chg q-high q-last q-low q-open q-sym
q-vol sig-time signal-body t-bp t-clock t-daypl t-equity t-mkt t-mkt-label tape-track tf-seg ticket
tk-dest tk-est tk-msg tk-qty tk-sub tk-submit tk-sym user watch-add watch-body watch-count
watch-input

**agents.js:** c-sub c-sym conn days-seg demo-badge feed feed-sub gate hover k-agents k-final
k-final-sub k-sim k-sim-box k-sim-sub k-unreal k-unreal-sub legend live-badge p-booked p-closed
p-fill p-ord p-sig page pipe-note pnl-chart pnl-hover pnl-legend pnl-sub price-chart sim sym
sym-form sym-list tf-seg trades-body trades-sub, plus **price-msg** and **pnl-msg** (used through
`message()`; not in RULES.md but a missing one throws inside `renderAll`).

**New ids this design adds** (all optional to the existing code; section 5 and 6 say who writes them):
desk: `brief-acct brief-auto brief-line brief-sub brief-last acct-strip acct-note chart-caption`,
anchors `main chart-card signal activity positions orders watch trade automation news-card`.
agents: `brief-lead brief-note brief-window main`.

The mockups show two states by duplicating some nodes with `data-s`; `mock.js` removes the unused
copy. **In the build each id appears once.**

### 2.2 Classes and structure the JS depends on

- `className` is overwritten, so style these by the listed names only, never by an extra class on the
  same element: `#conn` → `conn live|connecting|''`; `#q-last` → `q-last up|down|flat`;
  `#tk-submit` → `btn btn-buy|btn-sell`; `#pilot-toggle` → `btn wide btn-amber|btn-stop`;
  `#k-final` → `v big up|down|flat` (the hero size hangs off `#k-final`); `#k-unreal`, `#k-sim` →
  `v up|down|flat`; `#p-booked` → `up|down|flat`; watch cells → `r cell-last up`, `pill cell-pct up`.
- Toggled classes: `on`, `sel`, `flash-up`, `flash-down`, `is-live` (body), `tk-live`, `off` (legend chip), `new` (feed row).
- `#ticket` must stay inside an element with class `panel` (`closest('.panel')` toggles `tk-live`).
  This is why cards keep the class `panel` (styled identically to `.card`).
- `#conn` must contain a `<b>`; `#pilot-mode` must contain `option[value="paper"]`; `#pos-src` must
  have a first `<option>`; `.side-toggle` must exist at load; `#bot-run` and `#bot-pause` are created
  by `renderNewsbot` inside `#ap-status`.
- Selectors: `.cancel[data-id]`, `.x`, `.cell-chg .cell-last .cell-pct .cell-vol`, `.ev-s[data-sym]`,
  `.tape-item[data-sym]`, `tr[data-sym]`, `.chip[data-a]`, `button[data-f|ind|side|tab|tf|d]`.
- `theme.js`: `[data-brand]`, `[data-theme-toggle]`, `html[data-theme]`, `window.Theme`, `themechange`.
- `[hidden]{display:none!important}` stays the first rule after the reset. Many elements are shown
  and hidden only through the `hidden` attribute.

---

## 3. Shared system

### 3.1 Type, spacing, radius, shadow (all by variable; no raw hex in components)

| Role | Value |
|---|---|
| Wordmark | Sora 700, 19px, -0.035em |
| Page title `.pagehead h1` (agents only) | Sora 600, `clamp(24px,2.1vw,30px)`, 1.2, -0.022em, `--strong` |
| Brief sentence `.brief h1` | Inter 600, `clamp(24px,2.3vw,32px)`, 1.2, -0.022em; `em` second line in `--sub`, not italic |
| Hero number `#k-final` | Inter 600, `clamp(44px,5vw,64px)`, 1.05, -0.035em, `--green-t` / `--red-t` / `--strong` |
| Run head `#q-sym`, `#q-last` | 26px, 600 / 500 (22px at 760) |
| Call terms `.sig-rec` | 600, 22px, 1.25 |
| KPI value `.kpi .v`, `.step b` | 500, `clamp(20px,1.8vw,26px)`, -0.02em |
| Card title `h2`, `.sect h3` | 600, 14.5px, `--strong` |
| Body | 400, 15px/1.5; rows 13.5px; support 12-12.5px `--sub` / `--dim` |
| Control | 600, 13px (12px small, 14.5px large) |
| Micro label (table heads, quote stat labels, strategy names only) | 600, 10.5px, +0.1em, uppercase, `--dim` |
| Numerals | Inter with `font-variant-numeric: tabular-nums` on `body`. No monospace for data. |

Spacing: 6-8 inside controls; 8-10 between tiles; 12 KPI gaps; **16 between cards**; 22 under the page
head; 24-28 inside the brief. Card head `14px 18px` (min-height 57), card body `16px 18px`, table cells
`11px 12px` with 18px outer inset, feed rows `11px 18px`. `main`: `26px clamp(16px,2.6vw,36px) 96px`,
max-width 1680.

Radius: 5-7 inner seg and chart tags; 8 small buttons and inputs in card heads; **10** buttons,
inputs, chips; 12 command box, tiles, notices, status wells; 14 crew cells and caption; **16** cards
and KPIs; 20 dialog and bottom nav; **22** brief; **999** pills, tabs, tags, toast. Glyph 9 (xs 6, lg 13).

Surface and depth: card `background:var(--card); border:1px solid var(--line); box-shadow:var(--shadow)`.
Inset tiles `--well` + `--line`. Chrome (rail, top bar, bottom nav) `--chrome` + `backdrop-filter:blur(14px)`.
Brief: `1px solid var(--accent-line)` and `radial-gradient(600px 260px at 0% 0%, var(--accent-soft), transparent 70%), var(--card)`;
in light it is a plain card (`--line`, `--shadow`). Call card: accent border, corner wash,
`0 0 0 1px var(--accent-soft), 0 24px 60px -30px var(--accent)`; light `0 0 0 3px var(--accent-soft), var(--shadow)`.
Primary button: accent gradient and `0 8px 24px -10px var(--accent)`; light is flat accent.

### 3.2 Colour rules

- One accent. Violet in paper, amber only through `body.is-live` re-pointing `--accent*`. `.btn-go`
  and `.btn-amber` are legacy names for the **accent primary** recipe; they are not amber by themselves.
- Actor hue through `--c` on `.ag`, set by a class: `.a-newsbot` `--agent-news`, `.a-autopilot`
  `--agent-technical`, `.a-desk` `--agent-you`, `.a-claude` `--agent-coordinator`, `.a-other`
  `--agent-gateway`, `.a-simulation` `--dim` with a dashed outline (`.ag.sim`). Hue appears on the
  glyph, legend dot, chart marker and chart line only. Agent **names are plain text colour**
  (today's coloured names in the trades table and feed go away).
- **Amber only under `body.is-live`.** Outside live nothing is amber. Things that were amber in v1 move to
  blue (information): pending order status (`.st-new`, `.st-accepted`, `.st-pending_new`,
  `.st-partially_filled`, `.st-held`), the `#conn.connecting` dot, `lv-warning` feed rows, the news
  bot "Restarting" pill (`pill info`), the HOLD call (plain `--strong` text). `.pill.warn` and
  `.badge-live` are used only for live-money states. The simulation tag is neutral and dashed, not amber.
  Chart indicator lines: SMA20 `Theme.color('text', 0.5)`, EMA9 `Theme.color('blue')`, VWAP
  `Theme.color('teal-t')`; if `desk.js` draws any of them with the `amber` token, change it.
- Status uses semantic tints with a word: `.pill.mint|bad|warn|info|vio|teal`. P&L uses `--green-t` /
  `--red-t` text and always prints the sign.
- Buy / sell buttons: dark `--green` with `#06140E` ink, `--red` with `#1B0606`; light `--green-t` /
  `--red-t` with white (AA on 14.5px 600).
- Safety labels kept verbatim: `LIVE MONEY`, `DEMO DATA`, `NOT BOOKED`, `NOT REAL`, the live strip
  text. Simulation stays dashed everywhere (KPI border, legend chip, chart line, glyph).

### 3.3 Shell

```
.shell  grid 244px | 1fr            (#desk and #page get class "shell"; keep the ids)
  aside.rail      brand · nav (2 links) · .railfoot (desk: Commands button)
  .work
    .livestrip    shown only under body.is-live
    header.topbar .mbrand(phone) · .crumb · form.cmd · .top-right
    (desk) #tape
    main.main     max 1680, rise .25s
    nav.bottomnav phone only
```

- Rail link: 38px, radius 10, current page = accent-soft gradient + `inset 0 0 0 1px var(--accent-line)`.
  No nav group headings (two links do not need one).
- Logo: the reference's animated nine-dot mark (`lg-dot`, `lg-mid`, `lg-ring`; faster on hover).
  Replace `logo()` in `theme.js` with the version in `mock.js`. It is brand only and carries no live state.
- Top bar, left to right. Desk: crumb, `#cmd-form.cmd` (search icon, `#cmd`, `kbd` "/", small `Go`),
  then `#auto-badge`, `#ap-badge`, `#live-badge`, `#demo-badge`, `#conn`, clock chip
  (`<b id="t-clock">` + " ET"), theme `.iconbtn`, `#user`, `#logout` as an icon button with
  `aria-label="Sign out"`. Agents: crumb, `#sym-form.cmd`, `#live-badge`, `#demo-badge`, `#conn`, theme.
- `#auto-badge` / `#ap-badge` are "working now" pills: a pulsing dot in the actor hue plus the name.
- Bottom nav (≤760): floating pill, `min(360px, 100vw - 16px)` wide, centred, radius 20, 52px slots.
  Desk: Desk, Agents & P&L, Ticket (`href="#trade"`, an in-page anchor). Agents: Desk, Agents & P&L.
  No invented destinations.
- Login (`#login`), gate (`#gate`), help (`#help`): `.login-card` / `.modal-card` on `--pop`, radius 20,
  backdrop `rgba(4,5,8,.72)` + 4px blur for help; login and gate sit on `--bg`.

### 3.4 Breakpoints

| Width | Shell | Notes |
|---|---|---|
| ≥1600 | rail 244 | desk Positions and Orders sit side by side |
| 1181-1599 | rail 244 | as mocked at 1440 |
| 761-1180 | rail 72, icons only | crumb shows the page name only |
| ≤1100 | | brief and grids collapse (see each page) |
| ≤760 | rail hidden, bottom nav, `.mbrand` | command box becomes a full-width second row of the top bar (it must stay reachable); `.hide-sm` hides clock, user name, agent badges, `kbd`; `#conn` shows its dot only (text kept for screen readers); inputs 16px and 44px tall; buttons 44px |
| ≤420 | | agent cards one per row |

### 3.5 Motion

`rise` .25s on `main`, .3s on a new feed row (`.ev.new`) and the toast. `pulse` on `#conn.live`,
`.live-dot`, the working-now badges, the brief's running pill. Logo loop 4.8s. `flash-up` /
`flash-down` .7s background fade on quote cells. 150ms colour/background transitions; 1px press nudge
on buttons. The ticker tape **no longer scrolls by itself** (see 5.3). `prefers-reduced-motion`
zeroes everything. Nothing needs motion to be understood.

### 3.6 Accessibility

Focus ring `2px var(--accent-h)`, offset 2. Skip link to `#main` (`tabindex="-1"`). `aria-current="page"`
on rail and bottom nav. `aria-label` on icon-only buttons and on `#cmd`, `#sym`, `#watch-input`.
Glyphs are `aria-hidden` and always sit beside the agent's name. The win/loss bar and risk/reward bar
carry `role="img"` and an `aria-label`, and repeat the numbers as text. `#sim` gets `role="switch"`.
Recommended (optional): mirror `on` to `aria-pressed` where the JS toggles it.

---

## 4. theme.js changes

1. `logo()`: animated version from `mock.js`.
2. `chartOptions`: calmer frame. Change only the keys below. `mock.js` also sets `autoSize`,
   `handleScroll:false` and `handleScale:false` through `MOCK_ONLY`; **do not copy those**: the real
   charts keep pan and zoom, and the price chart must keep driving the profit chart.
   - `layout.background.color`: `'transparent'` (the card shows through; fixes the dark gradient seam).
   - `grid.vertLines`: `{ visible: false }`; `grid.horzLines.color`: `color('text', 0.06)`.
   - `rightPriceScale.borderVisible: false`, `timeScale.borderVisible: false`.
   - crosshair lines `color('text', 0.35)`, label background `color('strong')`.
3. Export the glyph table so both pages share it:
   `Theme.glyph(agent, size)` returns
   `<span class="ag ${size} a-${agent}" aria-hidden="true"><svg viewBox="0 0 24 24"><path d="…"/></svg></span>`
   with the `GLYPH` paths in `mock.js` (`newsbot autopilot desk claude other simulation`); unknown
   agent → `other`. `simulation` also gets class `sim`.

Chart containers keep definite heights: `#chart` 420 (330 at ≤760), `#price-chart` 380 (320),
`#pnl-chart` 220 (200).

---

## 5. /desk

Hierarchy, top to bottom: **what is happening** (brief) → **the symbol** (quote, chart, latest
activity on it) → **what the agents think and did** (signal, activity) → **what I hold** (positions,
orders). The side column holds the tools: watchlist, ticket, automation, news. Nine equal boxes become
one hero, one main column and one tool column.

### 5.1 Layout

**≥1101** (`.deskgrid`: `minmax(0,1fr) 372px`, gap 16):

```
#tape (one quiet line under the top bar)
.brief            copy (pills, sentence, latest, actions) | crew (Autopilot, News bot)
                  #acct-strip: Equity · Day P&L · Buying power · Market        (full width)
main column                                   side column (372)
  .p-chart   run head, tools, chart, caption    .p-watch   Watchlist
  .pair      .p-signal | .p-feed                .p-ticket  Order ticket   (#trade)
  .book      .p-pos, .p-orders (stacked;        .p-auto    Automation     (#automation)
             side by side at ≥1600)             .p-news    News
```

**761-1100:** `.deskgrid`, `.deskcol` and `.pair` become `display:contents`; `main.main-desk` is a
two-column grid. Brief (single column inside), chart and `.book` span both columns. Order by CSS
`order`: chart 1, signal 2, ticket 3, watchlist 4, activity 5, book 6, automation 7, news 8.

**≤760:** one column in the same order. `#tape` becomes swipeable symbol chips. A `.jump` row of pill
links (Chart, Signal, Ticket, Watchlist, Activity, Positions, Agents, News) appears under the brief;
they are plain anchors. `html{scroll-padding-top}` clears the sticky top bar.

### 5.2 Brief

Markup as in the mockup. Fields:

| Element | Source |
|---|---|
| `#brief-acct` pill | `S.config.demo_mode` → "Demo data · no broker account" (`pill vio`); else `isLive()` → "LIVE MONEY" (`pill warn`); else "Paper account" (`pill teal`). Read-only. Never a switch. |
| `#brief-auto` pill | `S.autopilot.running` → pulsing dot + "Autopilot · " + mode label (`pill mint`; `pill warn` when mode is `live`); else "Autopilot off" (`pill`). |
| `#brief-line`, `#brief-sub` | sentence table below |
| `#brief-last` | newest event `S.events[0]`: "Latest: **{actor}** · {HH:MM} ET · {symbol} · {message}". Hidden when there are no events. Actor from `actorOf` (5.6); omit the name if neutral. |
| `#acct-strip` | existing `#t-equity`, `#t-daypl`, `#t-bp`, `#t-mkt-label`, `#t-mkt`. When `!snap.connected` add class `no-acct`: the three account tiles hide and one tile shows `#acct-note` = `snap.message` ("Demo mode", "Alpaca not configured"). |
| Actions | links only: "See what they booked" → `/agents` (primary), "Autopilot & news bot" → `#automation`, "Order ticket" → `#trade`. |

Sentence, first match wins. Use `textContent`; build numbers with the existing `countdown`, `ago`, `MODE_LABEL`.

| # | Condition | `#brief-line` | `#brief-sub` |
|---|---|---|---|
| 1 | socket state is not `live` | The desk is offline. | Reconnecting to the live stream. |
| 2 | `S.autopilot.running && current_symbol` | Autopilot is analyzing {current_symbol}. | Cycle {cycles} · {trades_today} of {limits.max_trades_per_day} trades today. |
| 3 | `S.autopilot.running` | Autopilot is on watch. | Next cycle in {countdown(next_cycle_at)}. ("Starting." if no `next_cycle_at`) |
| 4 | news bot paused (`S.newsbot.paused`) and its process is not down | The news bot is paused. | It keeps judging headlines but places no orders. |
| 5 | news bot working: `process.running`, or `last_activity` within `BOT_ACTIVE_MS` | The news bot is reading headlines. | {signals_today} signals · {orders_today} of {max_trades_per_day} trades today. |
| 6 | otherwise | Your agents are idle. | Start the autopilot or the news bot to put them to work. |

If `S.autopilot.last_error` is set, append it to `#brief-sub` in a `<span class="down">` (escaped).

Crew cells (`a.crewcell[data-auto="pilot|bot"]`, `href="#automation"`; a click also calls `setAutoTab`):

| Cell | State pill | Lines |
|---|---|---|
| Autopilot (`.a-autopilot`; add `.act` on the cell and the glyph while running) | Running (`mint`) / Off | small: "Technical + Jev sentiment + dividend, every {interval}" · say: "Analyzing {sym} · cycle {n}" or "Next cycle in …" or "Not running. Set it up below." · `.hbar` width = `trades_today / max_trades_per_day` (neutral ink fill, not the actor hue) · small: "{t} of {max} trades today · min confidence {x}% · cooldown {m}m" |
| News bot (`.a-newsbot`) | Running (`mint`) / Paused (`bad`) / Stopped (`bad`) / Restarting (`info`) / "Not run by the desk" (plain) from `S.newsbot.process` and `.paused` | small: "Judges headlines with Jev · {mode label}" · say: "{signals_today} signals today · last activity {ago} ago" or "no activity yet" · `.hbar` = `orders_today / max_trades_per_day` · small: "{o} of {max} trades today" |

Only these two actors have live state, so only they get cells. No nine-agent grid.

**JS:** add `renderBrief()`; call it from `setAutopilot`, `setNewsbot`, `setAccount`, `onEvent`,
`setConn` and `tick`. `tick` runs every second, so cache the last rendered string per element and
write to the DOM only when it changes.

### 5.3 Ticker tape

`#tape` > `#tape-track` unchanged. It is now a static, horizontally scrollable single line with
faded edges (no marquee: calmer, and the watchlist is on screen anyway). At ≤760 each `.tape-item`
is a 36px chip and the row is the phone's symbol switcher. Clicking an item still loads the symbol.

### 5.4 Component map

| Card | Existing hooks | Treatment |
|---|---|---|
| **Quote + chart** `.panel.p-chart#chart-card` | `q-*`, `tf-seg`, `ind-seg`, `analyze-btn`, `judge-btn`, `chart`, `chart-legend`, `chart-msg` | `.runhead`: symbol and last at 26px, change at 12.5px; `.q-grid` is a row of six label-over-value stats (Bid, Ask, Open, High, Low, Volume). `.ph-tools`: `#tf-seg.seg`, `#ind-seg.tabs` (pill toggles, since several can be on), spacer, **Analyze** (accent primary), **Judge** (default button). Chart 420px. New `.caption#chart-caption` under the chart (5.5). |
| **Agent signal** `.panel.p-signal#signal` | `sig-time`, `signal-body` | Becomes the Ennead call card when it holds a call: `.p-signal:has(.sig)` adds accent border, wash and glow. Empty and analyzing states stay a plain card. Template edits in 5.6. |
| **Agent activity** `.panel.p-feed#activity` | `feed`, `feed-filter` | `.ev` rows in the `.fi` recipe: xs glyph, time, then symbol + tag pill + message. `lv-warning` / `lv-error` add a 3px blue / red inset rule and tint the tag. `lv-success` / `lv-buy` tint the tag green, `lv-sell` red, `lv-system` dims the message; `lv-info` is plain. Fills the height of the signal card beside it and scrolls inside; 460px max when stacked. |
| **Positions** `.panel.p-pos#positions` | `pos-src`, `pf-new`, `pos-upl`, `pos-body` | table gets classes `tbl tbl-stack tbl-pos` |
| **Orders** `.panel.p-orders#orders` | `blotter-sub`, `orders-body` | `tbl tbl-stack tbl-orders`; status `.st-*` as tag pills; `.cancel` is a 24px hit area |
| **Watchlist** `.panel.p-watch#watch` | `watch-count`, `watch-add`, `watch-input`, `watch-body` | `tbl tbl-watch`. Selected row: `--accent-soft` fill + 3px accent inset on the first cell. CHG column hidden by CSS (the % pill stays); VOL also hidden at ≤760. `.x` shows on row hover/focus, always on touch. Body scrolls at 424px. |
| **Order ticket** `.panel.p-ticket#trade` | `ticket`, `tk-*`, `.side-toggle` | Side toggle is a two-slot well; the active side tints green or red. Fields in a 2-column grid. `.tk-est` is a well row. `#tk-submit` 46px full width. `#tk-sub` is a pill in the head. `.tk-live` on the panel: amber border, `0 0 0 3px var(--amber-bg)` ring, amber sub text. |
| **Automation** `.panel.p-auto#automation` | `auto-tabs`, `pilot-state`, `ap-state`, `pilot-form`, `pilot-*`, `ap-status` | Head: title "Automation" + the state as a pill. Below: `#auto-tabs.tabs` pill tabs with xs glyphs. `#pilot-status` is a `--well` note. `#ap-status` `.kv` is a label/value list with hairlines; `.bot-actions` two equal buttons. |
| **News** `.panel.p-news#news-card` | `news-sym`, `news` | `.news-item` rows: 13.5px 500 headline, 12px meta |
| **Help** `#help` | `help-close` | dialog recipe. Add a way in: `[data-help-open]` (rail foot "Commands" button) → `$('help').hidden = false`. |

Stacked tables at ≤760 (`.tbl-stack`): each `tr` is a two-line summary row built with CSS grid and
`td:nth-child()`; small labels ("Qty", "Avg", "Last", "Filled", "Price", "In", "Out") come from CSS
`::before`. **Chosen over `data-label` attributes** because it needs no change to the four JS row
templates. The exact rules are in `ui-v2.css` section 6. Constraint: the column order in the JS
templates must not change. `td.empty[colspan]` rows span the full width.

### 5.5 Chart caption (narration)

`#chart-caption.caption`: glyph, then "**{actor}** {HH:MM} ET `{TAG}`" and the message on the next
line. Source: the newest event in `S.events` with `ev.symbol === S.symbol`. None →
"No agent activity on {symbol} yet." Render from `loadSymbol` and `onEvent`.

### 5.6 JS changes in desk.js

1. `actorOf(ev)` (the events carry no agent field, so this is deliberately conservative):
   `news_signal`, `news_skip` → `newsbot`; `autopilot`, `strategy_signal` → `autopilot`; otherwise
   by message prefix: `/^BOT\b/` → `newsbot`, `/^AUTO\b/` → `autopilot`, `/^CLAUDE\b/` → `claude`,
   `/^MANUAL\b/` → `desk`; anything else → `null` (neutral glyph: `Theme.glyph('other')` with
   `style="--c:var(--dim)"`, and no name).
2. `eventHtml`: `<div class="ev lv-… new?">{glyph xs}<span class="ev-t">…</span><span class="ev-m"><span class="ev-s" data-sym>…</span><span class="ev-tag">…</span>{message}</span></div>`.
   `.ev-s` moves inside `.ev-m`; the click handler uses `closest('.ev-s')` and keeps working.
3. `renderAnalysis`:
   - `.sig-rec` text: `{Buy|Sell|Hold} {qty} {symbol}` (only "Hold" when the call is HOLD). Keep the class `sig-rec ${rec}`.
   - Merge the two meta lines: "Confidence **70%** · **2** confirming · **0** conflicting".
   - Replace the first four `.kv` pairs with `<div class="quad">` tiles: Entry, Risk : reward (`1 : {risk_reward_ratio}`), Stop (`down`), Target (`up`).
   - Add `.rr` when entry, stop and target are all numbers:
     `risk = |entry - stop| * qty`, `reward = |target - entry| * qty`; two `<i>` with `flex:{risk}` and
     `flex:{reward}`, caption "Risk $x" / "Reward $y", `role="img"` + `aria-label`. Omit when qty is 0.
   - Remaining `.kv` pairs unchanged (Position value, Risk, RSI, MACD, SMA20, EMA20).
   `renderNewsCall`: same quad for Stop / Target when present; rest unchanged.
4. `renderBrief()` (5.2), `renderCaption()` (5.5), `[data-help-open]`, crew-cell click → `setAutoTab`.
5. `setAccount`: toggle `no-acct` on `#acct-strip`, set `#acct-note`.
6. `toast`: keep; restyled by class `toast`.

### 5.7 Copy (sentence case; safety words and command literals unchanged)

| Where (desk.js) | Now | New |
|---|---|---|
| `setConn` | STREAMING / CONNECTING / OFFLINE | Streaming / Connecting / Offline |
| `watch-count` | `N SYM` | `N symbols` |
| `setSide` | SEND BUY / SEND SELL | Send buy / Send sell |
| `setAutopilot` | START AUTOPILOT / STOP AUTOPILOT; OFF; `RUNNING · MODE` | Start autopilot / Stop autopilot; Off; Running · {mode} |
| `MODE_LABEL` | SIGNALS ONLY, LOCAL PORTFOLIO, ALPACA PAPER ORDERS | Signals only, Local portfolio, Alpaca paper orders. **Keep** `LIVE ORDERS · REAL MONEY` |
| `renderNewsbot` | START BOT / STOP BOT / PAUSE TRADING / RESUME TRADING; kv labels in caps | Start bot / Stop bot / Pause trading / Resume trading; labels in sentence case |
| `acctLabel` | ALPACA PAPER / ALPACA LIVE | Alpaca paper / **ALPACA LIVE** (keep caps for live) |
| `updateTicketMode` | PAPER · MKT · DAY | Paper · market · day. **Keep** `LIVE MONEY · MKT · DAY` |
| `tick` | MARKET · CLOSES / OPENS / (EST.); OPEN / CLOSED | Market · closes in / Market · opens in / Market (estimated); Open / Closed |
| `sig-time` | AUTOPILOT / ANALYZE / JUDGE / NEWS BOT | Autopilot / Analyze / Judge / News bot |
| `pos-upl` | U P&L | Unrealized |
| desk.html | ANALYZE, JUDGE, GO, EXIT, table heads, field labels, `+ PORTFOLIO`, `+ SYM` | Analyze, Judge, Go, (icon), sentence-case heads and labels, + Portfolio, + Add symbol |

Unchanged: `LIVE MONEY`, `DEMO DATA`, event tags (`CALL`, `ORDER`, …), order status words, `BUY` /
`SELL` / `HOLD` inside strategy rows, everything in the help table, the `LIVE` typed confirmation.

### 5.8 States

| State | Behaviour |
|---|---|
| Idle demo (what a fresh run shows) | Brief row 6; `#brief-acct` "Demo data…"; `#acct-strip.no-acct` shows "Account: Demo mode" + Market; crew cells "Off" / "Not run by the desk"; signal card plain with the empty text; positions and orders show `snap.message` in one centred row; news shows its empty line. Mocked: `desk.html?state=idle`. |
| Active | `desk.html` |
| Loading | `#conn.connecting` blue pulsing dot; brief row 1; `#chart-msg` overlay; `.analyzing` + `.spin` in the signal card; "Loading…" rows |
| Live money | `body.is-live`: striped strip, amber accent everywhere, `LIVE MONEY` badge, `#brief-acct` warn pill, `.tk-live` ticket. Mocked: `?live=1`. |
| Error | `#chart-msg` text; `#tk-msg` in `.down`; `lv-error` rows; `last_error` in the brief and in `#pilot-status`; toast |
| Long text | Brief sentence and feed messages wrap (`overflow-wrap:anywhere`); `.kv b` and quad values truncate with ellipsis and keep their `title`; AUTO universe list wraps inside the status well; long symbols (10 chars) fit the watchlist's first column |
| Many rows | Watchlist scrolls at 424px, feed inside its card, news at 420px; the page itself never scrolls sideways |

---

## 6. /agents

The page answers one question first: **what did my agents actually book?**

### 6.1 Layout

**≥1101:**

```
.pagehead   "Agents & P&L" (Sora) + one line        | Booked-profit window  #days-seg
.brief      lead + #k-final (hero) + #k-final-sub + #brief-note   | "Who booked it"  #k-agents cards
.flow       #pipe card (signals › orders › fills › closed › booked)  | Unrealized KPI | Simulated KPI (when on)
.ag-grid    .charts card (both charts)                               | .p-feed  (372)
            .p-trades (full width)
.foot
```

`.flow`: `1fr 260px`; with the simulation on (`.has-sim`, toggled with `#k-sim-box`) `1fr 230px 230px`.
`.ag-grid`: `minmax(0,1fr) 372px`; the feed stretches to the charts card's height and scrolls inside.

**≤1100:** brief single column; `.flow` two columns with the pipeline spanning both; `.ag-grid`
single column in the order charts, closed trades, feed (feed max 420px).
**≤760:** everything single column; pipeline steps become rows (label left, number right); closed
trades become stacked rows; charts 320 / 200 high.

**Both charts live in one card, one above the other, at every width.** That guarantees the same width
and time axis. Never put them side by side.

### 6.2 Controls

| Control | Place |
|---|---|
| `#sym-form` (`#sym`, `#sym-list`) | top-bar command box; full-width second row at ≤760 |
| `#days-seg` | page head, right, labelled "Booked-profit window" (it scopes every booked figure) |
| `#tf-seg` | charts card head (it only changes the candles) |
| `#sim` in `label.sim-toggle` | charts card head, drawn as a 44×26 switch + "Simulate" |
| `#legend` chips | row under the charts card head; dashed outline when `.off` |
| theme, badges, `#conn` | top bar |

### 6.3 Brief

```html
<h2 class="say"><span class="lead" id="brief-lead">Your agents booked</span>
    <span class="v big up" id="k-final">+$118.15</span></h2>
<p id="k-final-sub">3 closed trades · realized only · since Dec 6, 10:10 AM ET</p>
<p id="brief-note"><b>Autopilot</b> booked the most: +$114.00 from 2 trades (1 win, 1 loss). Nothing is still open.</p>
```

The page's only `h1` is in the page head; the brief sentence is an `h2.say` with the same look as the desk's brief `h1`.

All from `S.pnl` (already fetched by `API.getPnl`). Write in `renderKpis`:

| Element | Rule |
|---|---|
| `#brief-lead` | `total.trades === 0` → "Nothing booked yet"; `total.booked < 0` → "Your agents booked a loss of"; else "Your agents booked" |
| `#k-final`, `#k-final-sub` | unchanged code |
| `#brief-window` pill | `S.days === 1 ? 'Last 1 day' : 'Last N days'` |
| `#brief-note` | 0 trades → "Booked profit stays at $0.00 until an agent closes a position." Otherwise sentence A + sentence B. **A** (only when `Object.keys(agents).length > 1`): top = agent with the largest `booked`; if `top.booked > 0`: "**{label}** booked the most: {money} from {trades} trade(s) ({wins} win(s), {losses} loss(es))." **B**: `u = (unrealized.alpaca||0) + (unrealized.portfolios||0)`; no open figure (`alpaca == null && !portfolios`) or `u === 0` → "Nothing is still open."; else "{money(u)} is still open and not booked." |

Build `#brief-note` with DOM nodes or escaped strings. The three pills ("Realized only", "All
symbols", window) are static scope labels: the hero figure covers every symbol, the pipeline covers
the charted symbol, and the pipeline keeps saying so in `#pipe-note`. Never join the two in one sentence.

`#k-agents` card template (`renderKpis`):

```html
<div class="kpi kpi-agent">
  {Theme.glyph(a,'lg')}<span class="k">{label}</span><span class="v {cls}">{money}</span>
  <span class="hbar" role="img" aria-label="{wins} wins, {losses} losses"><i class="w" style="flex:{wins}"></i><i class="l" style="flex:{losses}"></i></span>
  <span class="s">{trades} trade(s) · {wins} win(s) · {losses} loss(es)</span>
</div>
```

Omit a bar segment when its count is 0; omit the bar when both are 0. Empty state: one card with a
neutral glyph, "Agents", "$0.00", "No closed trades yet". `#k-agents` is `display:contents` inside
`.agentgrid` (2 columns; 1 at ≤420), so one to five agents wrap into rows without layout change.

### 6.4 Component map

| Card | Hooks | Treatment |
|---|---|---|
| **Pipeline** `section.card#pipe` | `p-sig p-ord p-fill p-closed p-booked pipe-note` | Five `.step`s: number (KPI size), name, one-line meaning ("calls the agents made", "sent to the broker", "shares bought or sold", "trades opened and sold", "realized profit"). Chevrons between. The Booked step sits in a `--well` tile and takes P&L colour from the JS class. `#pipe-note` as a hairline footer. Remove the old `<i>›</i>` separators. |
| **Unrealized** `.kpi` | `k-unreal k-unreal-sub` | KPI card with the `NOT BOOKED` tag |
| **Simulated** `.kpi.kpi-sim#k-sim-box` | `k-sim k-sim-sub` | dashed border, transparent, no shadow, dashed neutral `NOT REAL` tag (it was amber in v1). JS: also toggle `.has-sim` on `.flow`. |
| **Charts** `section.panel.charts.p-candles` | `c-sym c-sub tf-seg sim legend price-chart price-msg hover` then `pnl-sub pnl-legend pnl-chart pnl-msg pnl-hover` | Head, legend row, price chart, `.caption#hover`, `.sect` "Cumulative booked profit" with `#pnl-sub` and `#pnl-legend`, profit chart, `.pnl-read#pnl-hover`. |
| **What the agents did** `.panel.p-feed` | `feed-sub feed` | `.feed-row`: glyph, then name + time, then kind tag + text |
| **Closed trades** `.panel.p-trades` | `trades-sub trades-body` | `tbl tbl-stack tbl-trades`, full width; agent cell is glyph xs + name |
| **Gate** `#gate` | | `.login-card` on `--bg` |

### 6.5 JS changes in agents.js

1. `renderKpis`: `#brief-lead`, `#brief-note`, `#brief-window`, new agent-card template (6.3).
2. `renderSimKpi`: `document.querySelector('.flow').classList.toggle('has-sim', S.sim)`.
3. `onPriceHover`. `#hover` is the caption itself and is a grid of `auto | 1fr`, so it must always
   hold exactly two children: a glyph and one text `div`. Set `innerHTML` to
   `{glyph}<div>{lines}</div>`.
   - No marker: glyph = `Theme.glyph('other')` with `style="--c:var(--dim)"`; lines =
     `<p>Hover a marker to read what the agent did there.</p>`.
   - Markers (max 6): glyph = `Theme.glyph(ms[0].agent)`; one line per marker:
     `<span class="hv"><span class="who">{label}</span><time>{clock} ET</time>{text}</span>`. When the
     markers belong to different agents, put `Theme.glyph(m.agent,'xs')` at the start of each line
     and use the neutral glyph in the first column.
4. `renderFeed` row: `<div class="feed-row {side}">{Theme.glyph(m.agent)}<div><span class="a">{label}</span><span class="t">{clock}</span><span class="m"><em>{kind}</em><b>{text}</b></span></div></div>`.
5. `renderTrades`: agent cell `<td><span class="agentcell">{Theme.glyph(t.agent,'xs')}{label}</span></td>` (drop the inline colour). Column order unchanged.
6. `renderPnl`: the total series becomes an area series so the booked line reads as "money banked":
   `addAreaSeries({ lineColor: Theme.color('strong'), topColor: Theme.color('text', 0.1), bottomColor: Theme.color('text', 0), lineWidth: 2, lineType: WithSteps, priceLineVisible:false, lastValueVisible:true, priceFormat })`.
   Agent lines stay 2px in the actor hue; simulation stays dashed `--dim`. (`ensureSeries` needs a branch for the area type.)
7. `setConn`: Synced / Loading / Offline. `pnl-legend` "SIMULATED {sym}" stays in caps.
8. Agent tooltips and chip titles unchanged. `legend` click handler unchanged.

### 6.6 States

| State | Behaviour |
|---|---|
| No trades | lead row 1, `$0.00` in `--strong`, one neutral agent card, pipeline zeros, `#pnl-msg` overlay text, feed and trades empty lines. Mocked: `agents.html?state=idle`. |
| With trades | `agents.html` |
| Simulation on | dashed KPI, dashed legend chips, dashed line, grey markers. Mocked: `?sim=1`. |
| Loading | `#conn.connecting`; `#k-sim` shows "…" |
| Error | `#price-msg` overlay; `#conn` offline (red dot); 401 → `#gate` |
| Live money | strip, amber accent, `LIVE MONEY` badge. Mocked: `?live=1`. |
| Many agents (5 + simulation) | agent cards wrap 2 per row in the brief (the brief grows; the hero stays vertically centred); legend chips wrap; profit lines keep distinct actor hues |
| Long text | `#k-final-sub`, `#k-sim-sub`, `#c-sub` wrap; feed text wraps; hero number scales with `clamp` and never truncates |
| `unmatched_sell_qty` | stays in `#trades-sub` beside the title |

---

## 7. Could not support (the app has no data for it)

| Ennead element | Why it is absent |
|---|---|
| Paper / Live switch | Account mode is read-only config. Shown as a pill and badge only. |
| "Ask the desk" box and floating button | No such endpoint. The command box keeps its real commands. |
| Nine-agent crew grid and crew mark with live states | Only the autopilot and the news bot report state. The nine dots remain the logo only. |
| Phase rail (Research › Decide › Enter › Manage › Exit) | No run or phase model. |
| Account equity chart | No equity history endpoint. |
| Opportunity radar, score bars, "next triggers" | No ranked candidates or schedule data. |
| Chart zones, pill markers, drag handles, lanes, scrubber, ladder | Charts are lightweight-charts canvases: price lines and series markers only. The stop / target price lines and the risk : reward bar carry the plan instead. |
| KPI sparklines | No per-agent series on the desk; the agents page already has the full profit chart. |
| Approve / reject buttons on the call card | The call is advisory; the real action is the order ticket next to it. |
| Mandate limit tiles | Limits exist only for the autopilot and news bot and are shown in their cells and status. |
| Agent glyphs on every desk feed row | Events carry no agent field; attribution uses type and message prefix and falls back to a neutral glyph. |
| Account avatar block in the rail | The desk has one local user; `#user` and sign-out stay in the top bar. |

---

## 8. Acceptance checklist

- Every id in 2.1 exists once; `node`-free smoke: load both pages, no console errors, in demo mode.
- Screenshots at 390, 760, 1100, 1440, 1920 in light and dark: `xOverflow=0`, and the page matches the mockups.
- Toggle theme: charts repaint, no white chart background in dark.
- `body.is-live` (force it in devtools): strip visible, accent amber, ticket ring, no violet accent left (the You actor hue stays violet).
- Keyboard: skip link, command box with `/`, every button reachable with a visible ring, help opens from the rail and closes with Esc.
- `prefers-reduced-motion`: no pulse, no logo loop, no rise.
- Phone: command box and symbol box present, bottom nav does not cover the last card (96-104px bottom padding), tables stack, inputs do not zoom.
- Safety labels present and unchanged: LIVE MONEY, DEMO DATA, NOT BOOKED, NOT REAL, live strip sentence, `LIVE` typed confirmation.
