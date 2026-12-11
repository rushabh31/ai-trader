# User strategies, the ensemble score, and the Backtest tab

Date: 2026-12-11. Status: approved; build in progress (see `docs/superpowers/plans/2026-12-11-strategies-backtest.md`).

## 1. Intent

A user brings their own trading strategies to the desk, tests them on past prices, and
adopts the ones that hold up. Autopilot then runs every adopted strategy in parallel and
combines their votes into one score. The reason, in the user's words: "multiple strategies
running in parallel to make the signal very robust to increase the chances of profit."

The value is in the combination. One strategy is a single opinion. Several strategies,
weighted by how right each has been and discounted for how much they overlap, give a score
that can be checked against reality.

## 2. Goals, non-goals, anti-goals

Goals

1. A user writes or uploads strategies in Rhai, a small sandboxed scripting language that
   runs inside the `adt` binary.
2. A user pastes Pine Script and gets a Rhai translation (made by the model they connected
   in Settings), shown side by side, with a list of what was dropped.
3. A new top-bar tab, **Backtest**, where a user tests one strategy or a set of strategies
   on the top candidates or any symbols they pick, with full analytics and charts.
4. From a backtest result, one action adopts a strategy for autopilot.
5. Autopilot combines all adopted strategies and the built-in voices into one calibrated
   win chance (section 6).
6. A "what moved the score" section shows each strategy's exact contribution, on every
   autopilot decision and in backtests.
7. Docs site and README cover all of it.

Non-goals (this version)

- Running Pine Script natively.
- Short selling, options, more than one position per symbol.
- Scripts that place orders or set their own sizes. Scripts vote and may set their own
  stop and target (section 5.7). The desk's guard and sizing rules carry out every trade.
- Scripts reading more than one timeframe or more than one symbol.
- Replaying news or dividends on old prices.
- Sharing strategies between users.
- Tick or intrabar fills.

Anti-goals (these make it a failure even if it works)

- A script that can read keys, files, the network or the clock, or that can stall or crash
  the server.
- A backtest that looks ahead, or a score that is graded on data it learned from.
- Any change to what autopilot does for a user who has adopted no strategy.
- Adopting a strategy changing the trading mode. Review, off, paper and signals stay the
  defaults. Nothing here enables live trading.

## 3. Constraints

- Rust binary `adt`, axum, SQLite. Pages are plain HTML, CSS and JS in `static/` under a
  strict CSP: no CDN, no inline script, no eval. Charts use the vendored
  `lightweight-charts`; other charts are hand-drawn SVG or canvas.
- v8 design system (`docs/design/v8.md`, `PRODUCT.md`): top bar, hairline panels, Geist,
  indigo accent, dark default, breakpoints at 720 and 1280. Long lists use `.scroll-box`.
- Multi-user: every row is scoped by user. Viewers read, they never write.
- Pushing to `main` deploys to the user's NAS. Database changes are forward migrations
  with a tested `down`.
- Tests never touch port 8000, `.env`, or the real journal (see the repo's test isolation
  rules).

## 4. Approaches considered

| Approach | Trade-off | Outcome |
|---|---|---|
| **Rhai scripts + Pine import by translation** | Safe sandbox, pure Rust, one engine. Users learn a small API. Pine support depends on a model call and is checked by backtest. | **Picked by the user.** |
| Native Pine interpreter | Familiar to users. The largest build by far and still partial. | Rejected: cost, and partial Pine is a support burden. |
| Uploaded Rust (compiled or WASM) | Full power. Compiled code can do anything on the NAS; WASM needs the user to own a toolchain. | Rejected: unsafe or too hard to use. |
| No-code rule builder only | Easiest and safest. Cannot express anything unusual. | Rejected as the only option. Starter templates cover the easy cases instead. |

For combining strategies, the choices were: keep today's "primary plus bumps" rule (not
checkable, ignores overlap), a plain average (robust but blind to skill), or a learned,
calibrated pool (section 6). The user asked for an advanced, robust method, so the third.

## 5. Strategies

### 5.1 The script contract

A strategy is one Rhai script that defines `fn signal()`. The desk calls it once per
completed bar. It returns a vote:

```rust
// EMA cross with a trend filter
let fast = param("fast", 9, 2, 50);     // name, default, min, max
let slow = param("slow", 21, 5, 200);

fn signal() {
    if ema(fast) > ema(slow) && ema(fast, 1) <= ema(slow, 1) && close() > sma(200) {
        return buy(0.7, "fast EMA crossed above slow, above the 200 average");
    }
    if ema(fast) < ema(slow) && ema(fast, 1) >= ema(slow, 1) {
        return sell(0.6, "fast EMA crossed below slow");
    }
    hold()
}
```

Host API (all read-only, all causal: bar `i` sees bars `0..=i` only):

- Prices: `open(ago)`, `high(ago)`, `low(ago)`, `close(ago)`, `volume(ago)`; `ago`
  defaults to 0. `bar_index()`, `bars_available()`.
- Indicators, each with an optional trailing `ago`: `sma(len)`, `ema(len)`, `rsi(len)`,
  `atr(len)`, `stdev(len)`, `highest(len)`, `lowest(len)`, `vwap()`, `roc(len)`,
  `macd(fast, slow, signal)` (map with `line`, `signal`, `hist`), `bbands(len, k)` (map
  with `upper`, `mid`, `lower`), `stoch(len)`, `adx(len)`, `obv()`.
- Session: `minutes_since_open()`, `minutes_to_close()`, `day_of_week()`. These come from
  the bar's timestamp, never the wall clock.
- Position: `in_position()`, `entry_price()`. Live, this is autopilot's own position in
  the symbol (`Owned`). In a backtest it is the run's simulated position, shared by every
  strategy in the run.
- Votes: `buy(strength, reason)`, `sell(strength, reason)`, `hold()`, each with an
  optional last argument carrying `stop` and `target` prices (section 5.7). Strength is clamped
  to 0..1. A script error, a timeout, or not enough bars is an abstention with a reason.
- Inputs: `param(name, default, min, max)` declares a tunable number. Values are stored
  with the strategy and can be swept in a backtest.

Builder's call: whether `param` values are script-level constants or read through a
function, and the exact indicator list beyond the ones above, as long as every Pine
built-in used by the starter templates and by common `ta.*` calls has an equivalent.
Indicators reuse `src/technicals.rs` where one exists so live and scripted values match.
Indicator lengths are capped at 400 bars.

Timeframe: every strategy runs on the user's analysis timeframe (the existing trading
rule). There is no per-strategy timeframe. When strategies are adopted, live analysis
fetches 600 bars instead of 300 so long indicators are warm.

### 5.2 The sandbox

- Crate: `rhai` 1.x with the `sync` feature. Never the `unchecked` feature.
- Engine built without file, module-import, print-to-stdout or time access. `eval` is
  disabled.
- Limits set and tested: operations per call (`set_max_operations`), call depth,
  expression depth, string, array and map sizes, and a wall-clock cut-off through
  `on_progress`. Source is capped at 64 KB.
- Scripts are compiled once to an AST and cached by content hash.
- Tests must prove: an infinite loop is cut off, deep recursion is cut off, a giant
  allocation is refused, a panic in a script cannot take down the server, and no host
  function leaks anything but bars.

### 5.3 One evaluation path

`strategy::evaluate(ast, params, bars, i, position) -> StrategySignal` is the only way a
script runs. Live analysis calls it with `i = last completed bar`. The backtest calls it
for each bar. Indicators are precomputed once per series and read by index.

### 5.4 Pine import

`POST /api/desk/strategies/translate {pine}` sends the Pine source and the Rhai API
reference to the user's connected model (`UserData.model`). Today the model clients only
judge headlines, so this adds a plain completion call for the Anthropic and
OpenAI-compatible providers. A user with only Jev connected (a news-judgment service that
cannot write code) gets the same "connect a model" message as a user with none. The answer is Rhai source and
a list of notes. The server compiles the result; on a compile error it retries once with
the error attached. The response carries `{rhai, notes[], compiled: bool, error?}`.

- Notes always list what was dropped: sizing, shorts, alerts, plots, multi-timeframe
  calls, and any exit it could not map.
- No model connected, or the model rejects the key: a plain message that says to connect a
  model in Settings → Connections. Nothing else on the page breaks.
- A translation is saved as a draft. It is never adopted automatically. The original Pine
  is kept with the strategy.

### 5.5 Starter templates

Five ready strategies ship with the desk, as Rhai files embedded in the binary: EMA cross,
RSI mean reversion, Donchian breakout, MACD momentum, VWAP reversion. A user copies one
into their library to edit, test or adopt. This gives every user a working ensemble
without writing code.

### 5.7 A strategy's own stop and target (decided by the user)

A vote may carry price levels:

```rust
return buy(0.7, "breakout", #{ stop: lowest(20), target: close() + 3.0 * atr(14) });
// while in a position, a strategy may also raise the stop:
return hold(#{ stop: ema(21) });
```

- Either level may be left out; the user's exit rule fills the gap.
- Checks, at the trust boundary (`strategy::check_levels`, run inside `strategy::evaluate`
  so an unchecked level never leaves the sandbox): each level must be a finite number, the
  stop below and the target above the entry reference price (the vote bar's close, which
  is the analysis price live), both at least one cent away. The stop distance must sit
  inside the bounds the trading rules allow for the first stop: with ATR exits and an ATR
  to measure with, the bounds of `atr_stop_mult` (0.5 to 6 ATR); otherwise the bounds of
  `stop_loss_pct` (0.1% to 20% of the price). The target distance is held to the bounds
  of `atr_target_mult` (0.5 to 12 ATR) or `take_profit_pct` (0.1% to 50%) the same way.
  The numbers are read from `params::bound`, not repeated. A level that fails is dropped
  with a note in the vote's reason, and the user's rule is used instead. A strategy's
  levels are used as given: the volatility adjustment does not scale them.
- A backtest fills at the next bar's open, which can gap past a level that was checked
  against the close. The levels are checked again at the fill price; one that fails there
  falls back to the user's rule.
- Position size still comes from the user's sizing rule, and a script can never put more
  dollars at risk than that rule's own trade would. Under every sizing method, a strategy
  stop wider than the user's own stop shrinks the quantity by the same ratio (the rule the
  volatility adjustment already follows); a tighter stop leaves the quantity alone, so a
  script's stop never buys more shares.
- **Whose levels win in a set:** the primary voice's (the largest contribution on the
  winning side). If it gave none, the user's exit rules apply. The decision records whose
  levels were used (`risk_parameters.levels_from`: the voice key, its name and its source
  hash, and which of the two levels came from it).
- **Raising a stop while holding:** only the strategy whose levels opened the trade may
  move it, only upward, and through the same `manage_stop` and `replace_stop` path the
  dynamic ATR stops use. A raise must be a finite number above the stop in force and at
  least two cents under the price; it is rounded down to cents and has no ATR bound,
  because a higher stop only ever lowers risk. If the user's trailing or breakeven rule
  is also on, the higher stop wins. The owner travels in the order's journal event
  (`autopilot_order`, under `risk.levels_from`), so it survives a restart with no new
  table. A strategy that has since been paused, retired or edited (a different source
  hash) no longer moves the stop; the stop in force stays. The stop check runs for a user
  with strategy votes even when their trailing and breakeven rules are off. `record` mode
  has no broker stop to move, so raises apply to `paper` and `live` only. A target is
  never moved after entry.
- **Backtests** apply the same levels and rules: the entry's levels replace the rule's,
  raised stops take effect from the next bar, and exits are reported as "strategy stop"
  and "strategy target".
- **The score's yardstick does not move.** Labels (section 6.2) always use the user's own
  stop and target, so every voice is graded on the same test. For a trade that uses a
  strategy's levels, the break-even point in section 6.4 is worked out from those actual
  levels, so confidence reflects the trade that will really be placed. Confidence is then
  capped at what the user's own levels would give: the win chance was learned against the
  user's barriers, so a tight stop with a far target must not buy a script a higher
  confidence, a pass through the minimum-confidence gate or a larger size.
- Pine import maps `strategy.exit` stop and limit levels onto this, and lists anything it
  could not map (for example trailing offsets in ticks).

### 5.6 Storage and limits

New auth-database migration `0004_strategies` (with a tested `down`):

- `strategies`: id, user_id, name, description, source, pine_source (nullable), params
  (JSON), status (`draft`, `adopted`, `paused`), adopted_at, created_at, updated_at.
  Unique (user_id, name).
- `backtests`: id, user_id, name, config (JSON), status, progress, summary (JSON), result
  (JSON, the full payload), created_at, finished_at.
- `ensemble_state`: user_id, rules_key, voice key, buy and sell counts and wins,
  discounted loss, updated_at; plus one row per (user, rules_key) for the base rate, the
  calibration pair and the vote-correlation sums. `rules_key` is a hash of the timeframe,
  the exit method and the stop and target sizes: learned numbers only mean something for
  the exits they were learned under. Changing those rules starts a fresh state from the
  priors; the old rows are kept in case the user changes back.
- `ensemble_votes`: user_id, rules_key, symbol, bar time, entry reference, stop, target,
  votes (JSON), score, label (nullable until resolved), resolved_at. Unique on (user,
  rules_key, symbol, bar time): one learning sample per completed bar, however many
  autopilot cycles see that bar. This is the live learning log.

Limits: 50 strategies per user, 10 adopted at once, 64 KB per script, 20 stored backtests
per user (oldest dropped). Writes need a non-viewer role. Adopt, pause, edit-while-adopted
and delete write an audit entry and a `settings` journal event, like trading-rule changes.
Editing an adopted strategy keeps its learned weight only if the source hash is unchanged;
a changed script starts again from the prior.

## 6. The ensemble score

Pure code in a new `src/ensemble.rs`. No I/O. Every number below is a named constant.

### 6.1 What the score means

`p` = the chance that a long entered at the next bar's open reaches its target before its
stop, under the user's own exit rules. A good score is calibrated: trades scored near 70%
win about 70% of the time, out of sample.

### 6.2 The label

For each bar where at least one voice did not abstain, the label uses three barriers:
target (1), stop (0), or a time limit of `LABEL_HORIZON` bars (1 if the close is above the
entry, else 0). The barriers are the user's initial stop and target at entry: ATR
multiples or percentages, whichever exit method they use (`SimExits` learns percent exits
for this). Trailing, breakeven and volatility adjustment are not part of the label; they
change how a trade is managed, not whether the entry was good. On intraday timeframes with
the end-of-day flatten rule on, the time limit is cut at the flatten time. The stop wins
when one bar touches both, as in `simulate_with`.

Live, a label is resolved from later bars on a later cycle. The resolver fetches bars for
any symbol with open labels, even one that has left the autopilot list. A label still open
after three times the horizon is dropped.

The base rate `p0` is the discounted share of 1-labels for this user and rules_key,
shrunk toward the break-even win rate `S / (S + T)` (stop distance over stop plus target),
which is what a random entry wins against those barriers.

### 6.3 From votes to a score

Voices are the adopted strategies plus the built-in `technical`, `sentiment` and
`dividend`. Each gives a signed vote `x_i` in [-1, 1] (BUY positive, SELL negative,
strength as size). HOLD, "unavailable" and errors are abstentions and are left out.

1. **Skill.** Each voice keeps two win rates: how often the label was 1 after its BUY
   votes (`q_i⁺`) and after its SELL votes (`q_i⁻`). Each is shrunk with a Beta prior of
   `PRIOR_STRENGTH` (`m`) pseudo-trades whose mean is the base rate nudged by a small
   `PRIOR_EDGE` in log-odds: up for BUY, down for SELL. The evidence of a vote is
   `β_i = logit(q_i⁺) − logit(p0)` for a BUY and `logit(q_i⁻) − logit(p0)` for a SELL,
   times the vote's strength. BUY evidence is floored at 0 and SELL evidence capped at 0,
   so a voice that has been worse than the base rate is silenced, not inverted. A voice
   that votes at random, or always the same way, tends to exactly zero evidence. A new
   voice starts with the small prior edge, so a new ensemble behaves like a cautious
   equal-weight vote.
2. **Recency (Hedge with forgetting).** Each voice alone implies a forecast
   `σ(logit(p0) + β_i·x_i)`. Its loss on a resolved label is that forecast's log loss minus
   the log loss of forecasting `p0`. Each voice keeps a discounted sum
   `L_i ← γ·L_i + loss`. Its recency weight is `h_i = exp(−η·(L_i − mean L))`, clipped to
   [0.25, 4]. A voice that has been wrong lately fades quickly and can come back.
3. **Overlap.** From the history of votes, the correlation `ρ_ij` between voices is
   estimated and shrunk toward zero by `n / (n + m)`. Each voice is discounted by
   `d_i = 1 / Σ_j max(ρ_ij, 0)` (the sum includes itself). Three copies of one strategy
   count as one.
4. **Pool.** `L = logit(p0) + Σ_i h_i · d_i · β_i · |x_i|` (the sign is already in `β_i`).
5. **Calibrate.** `p = σ(a + c·L)`, a two-number fit made only on out-of-sample scores,
   with `c` bounded to [0.5, 2]. `c > 1` sharpens, `c < 1` softens. Until there are
   `MIN_CALIBRATION` resolved labels, `a = 0, c = 1`.

The cautious start is deliberate: research on combining forecasts finds estimated weights often lose to a plain
average when samples are small.

`sentiment` and `dividend` cannot be replayed on old bars. In backtests they abstain. Live,
they start from the prior and learn from resolved decisions. The Backtest tab states this.

### 6.4 The decision

- Direction: BUY when `L > logit(p0)`, SELL when below, HOLD when every voice abstains or
  the two are within `HOLD_BAND`.
- Two numbers are reported. `win_chance` is `p` (for a SELL, `1 − p`). `confidence` is
  the win chance measured from break-even, so it sits on the scale the desk's rules
  already use: with `p_be = S / (S + T)`, a BUY has
  `confidence = 0.5 + 0.5·(p − p_be) / (1 − p_be)` and a SELL has
  `0.5 + 0.5·(p_be − p) / p_be`, clamped to 0..1. Confidence 0.5 is exactly break-even;
  above it the expected value is positive. With a 2 ATR stop and 3 ATR target, a 55% win
  chance is confidence 0.63 and 64% is 0.70.
- Gate and sizing: unchanged code. `min_confidence` and the 0.5 and 0.7 sizing steps read
  `confidence`. One addition: a BUY with confidence below 0.5 is always skipped (negative
  expected value), with its own skip reason, even if the user set a lower minimum.
- A SELL only ever closes a position autopilot holds, as today.
- `primary_strategy` and `primary_reason`: the voice with the largest contribution on the
  winning side.

### 6.5 Contributions

`contribution_i = h_i · d_i · β_i · |x_i|`, in log-odds. The waterfall runs: base rate,
one bar per voice, one "calibration" bar (the effect of `a` and `c`), final win chance. It
sums exactly. The analysis
result gains an `ensemble` object:

```json
{"win_chance": 0.61, "confidence": 0.68, "base_rate": 0.42, "break_even": 0.40,
 "direction": "BUY", "expected_value": 0.41, "calibration_points": 1.2,
 "calibrated": true, "samples": 212,
 "voices": [{"key": "s:12", "name": "EMA cross", "kind": "strategy", "vote": 0.7,
             "signal": "BUY", "reason": "...", "skill": 0.58, "recency": 1.3,
             "overlap": 0.62, "contribution": 0.44, "points": 9.1, "abstained": false}]}
```

`points` is the voice's share of `win_chance − base_rate` in percentage points, split in
proportion to its log-odds contribution, for readers who do not think in log-odds.

### 6.6 Honest evaluation

- Walk-forward only: weights, overlap and calibration at bar `t` use labels resolved
  strictly before `t`. A label that needs bars up to `t + k` is not available until then.
  This is the purge gap.
- The backtest reports the Brier score and a reliability chart for the ensemble, against
  two baselines: the plain average of votes and the best single strategy.
- For a single run it reports the deflated Sharpe ratio, with the trial count taken as
  the number of runs the user has made of that strategy (sweep cells included). For a parameter sweep it reports
  the probability of backtest overfitting (combinatorially symmetric cross-validation).

### 6.7 When it applies

`analysis::combine_with` keeps `fuse` exactly as it is. When the user has at least one
adopted, unpaused strategy, the analysis takes the ensemble path instead and adds the
`ensemble` object. `all_signals` gains one entry per strategy. With none adopted, the
output is byte-for-byte what it is today, and the existing `fuse` tests stay untouched.

Live state: on each autopilot cycle, votes are appended to `ensemble_votes`; open labels
are resolved from fresh bars; resolved labels update `ensemble_state`. When a strategy is
adopted from a backtest, its state is seeded from that backtest's walk-forward counts,
scaled down to at most `SEED_CAP` pseudo-trades so live results can overrule it. Seeding
happens only when the backtest's rules_key matches the user's current rules. Otherwise the
strategy starts from the prior and the adopt step says why.

## 7. The backtest engine

New `src/backtest.rs`. `pnl::simulate_with` stays for the existing Trade-page simulation.

- **Inputs:** symbols, timeframe, date range, starting capital, position size (the user's
  sizing rule or a fixed percent), exits (`SimExits`, defaulting to the user's rules, and
  editable for the run), costs (commission per trade, slippage in basis points), and what
  to test: one strategy, a chosen set as an ensemble, or the user's adopted set. The
  built-in technical strategy is available as a baseline voice.
- **Two modes.** Testing one strategy alone: its BUY enters and its SELL exits directly,
  with no score and no gate, so the user sees the strategy itself. Testing a set: every
  bar goes through the walk-forward ensemble score and the same gate autopilot uses.
- **Rules:** long only, one position per symbol. A vote on bar `i` fills at the open of
  bar `i + 1`. A SELL closes the position at the next open (exit reason "signal"). Stops, targets, trailing and breakeven behave as in `simulate_with`,
  including "the raised stop applies from the next bar". Capital is split equally across
  symbols. Entry cutoff and end-of-day flatten follow the user's rules when the timeframe
  is intraday.
- **History:** `market_feed` gains a paged fetch for backtests, up to `BACKTEST_MAX_BARS`
  (20,000) per symbol, using the user's own market keys. Backtests and the live strategy path use split-adjusted
  bars, so a stock split never looks like a crash. (The existing analysis for users with
  no strategies keeps its current raw bars.) Demo mode generates the same
  depth. The page shows how far back the data really goes.
- **Jobs:** a run is a background job. `POST` returns an id; the page polls for progress
  and can cancel. One running job per user. CPU work runs off the async threads. A run
  that exceeds its time budget stops with a partial result marked as such.
- **Sweep:** up to two `param`s over a grid (at most 400 combinations).
- **Monte Carlo:** resample the trade sequence 1,000 times for an equity fan, a drawdown
  distribution and the chance of losing more than a chosen amount.

Result payload (stored in `backtests.result`): equity and drawdown series (portfolio and
per symbol), buy-and-hold series, bars and markers per symbol, the trade list (entry,
exit, reason, P&L, return, bars held, largest adverse and favourable move, score at entry,
voices at entry), and metrics:

total return, annualised return, Sharpe, Sortino, Calmar, deflated Sharpe, max drawdown
and its length, win rate, profit factor, expectancy, average win and loss, payoff ratio,
trade count, exposure, average hold, best and worst trade, longest winning and losing
runs, return versus buy and hold, monthly returns, returns by weekday and by hour, exit
reason mix; and for ensembles: Brier score, reliability bins, per-voice hit rate, weight
over time, average contribution, and the vote correlation matrix.

## 8. API

New file `src/routes_strategies.rs`, merged by the desk like `routes_params.rs`, behind
`require_session`. Writes check the role.

- `GET/POST /api/desk/strategies`, `GET/PUT/DELETE /api/desk/strategies/:id`
- `POST /api/desk/strategies/check` (compile, list params, dry-run on recent bars)
- `POST /api/desk/strategies/translate`
- `GET /api/desk/strategies/templates`
- `POST /api/desk/strategies/:id/adopt`, `/pause`, `/resume`, `/retire` (retire returns it
  to `draft`)
- `GET/POST /api/desk/backtests`, `GET/DELETE /api/desk/backtests/:id`,
  `POST /api/desk/backtests/:id/cancel`, `GET /api/desk/backtests/:id/trades.csv`
- `GET /api/desk/ensemble` (current voices, weights, calibration, recent resolved votes)
- `GET /api/desk/candidates` (the scan's ranked list, for the symbol picker), if no
  existing route already serves it.

Errors use the existing `AuthError::Invalid` shape with a `field`. Script errors return
line and column.

## 9. Screens

Design is done by Fable under the v8 system before any page code is written; the mockups
are approved by the user in the browser, then built.

### 9.1 Backtest tab (`/backtest`, new top-bar item between Agents and Portfolio)

```
┌ Strategies ──────────┐┌ Run ───────────────────────────────────────────────┐
│ + New  Import Pine   ││ Test: [EMA cross ▾] or [Set: 4 strategies ▾]       │
│ ● EMA cross  adopted ││ On:   [Top candidates ▾] NVDA AMD TSLA +           │
│ ○ RSI revert draft   ││ 15Min · Last 6 months · $25,000 · your exit rules  │
│ ○ Donchian   draft   ││                                  [ Run backtest ]  │
│ Templates ▸          │└────────────────────────────────────────────────────┘
└──────────────────────┘┌ Result ────────────────────────────────────────────┐
                        │ +12.4%  Sharpe 1.31  Max DD −6.2%  Win 54%  88 trd │
                        │ [equity curve vs buy and hold, drawdown below]     │
                        │ Overview · Trades · Chart · Score · Sweep · Risk   │
                        │                          [ Adopt for autopilot ]   │
                        └────────────────────────────────────────────────────┘
```

- **Strategies rail:** library with status, new, upload a `.rhai` file, import Pine,
  templates. Opening one shows the editor: code (a plain monospace editor with line
  numbers and error markers; no new dependency), parameters as a form, a Check button, and
  the Pine original beside it when there is one.
- **Result tabs:** Overview (headline numbers, equity and drawdown, monthly grid,
  per-symbol table); Trades (table in a scroll box, CSV export); Chart (candles with entry
  and exit markers, stop and target lines for the selected trade); Score (reliability
  chart, contribution waterfall for the selected trade, weights over time, correlation
  grid, ensemble versus baselines); Sweep (heat grid, overfitting estimate); Risk
  (Monte Carlo fan, drawdown distribution, largest adverse move scatter).
- **Compare:** pick two stored runs to see numbers and equity curves side by side.
- **Adopt:** a confirm step that states what changes ("autopilot will add this strategy's
  vote from its next cycle; your trading mode stays {mode}"), and warns when the result is
  weak (few trades, deflated Sharpe near zero, or a high overfitting estimate).
- Phone: the rail becomes a picker at the top; result tabs scroll sideways.

### 9.2 Agents page

- Autopilot panel gains "Strategies in play": each adopted strategy with its current
  weight and hit rate, a pause switch, and a link to the Backtest tab.
- Every decision in the journal gains "What moved the score": the waterfall from the base
  rate to the final score, one bar per voice, with the vote, the reason and abstentions
  listed. Decisions made without the ensemble show today's content unchanged.

### 9.3 Elsewhere

Trade page signal detail shows the same contribution section when a decision has one.
Settings is unchanged except that the minimum-confidence rule's help text explains the
score when strategies are adopted.

## 10. Docs and README

- Docs site: a new "Strategies" group: writing a strategy (the API reference), importing
  Pine, backtesting (every metric explained in plain words), how the score works (the
  method, its limits, the sources), adopting. Updates to autopilot, agents page, trading
  rules, API reference, architecture.
- README: a short section with a screenshot of the Backtest tab and the score breakdown.
- Both state plainly: a backtest is not a promise, and nothing here is financial advice.

## 11. Build and test

Built by parallel agents after a contract commit that freezes: the `StrategySignal` use,
`strategy::evaluate`, the `ensemble` object, the backtest result payload, the route list
and the migration. Workstreams: sandbox and indicators; ensemble maths; backtest engine
and metrics; storage and routes; autopilot integration; Backtest page; Agents and Trade
contribution sections; Pine import; docs and README.

Tests: unit tests for every formula in section 6 with hand-worked numbers; a look-ahead
test (changing future bars never changes a past vote, weight or score); sandbox abuse
tests; "no strategies adopted" golden test on the analysis output; migration up and down;
route tests for roles and per-user isolation; backtest determinism; the existing Rust,
smoke, multi-user, e2e, chart and screenshot suites extended to cover the new tab.

## 12. Left to the builder

- Exact constants in section 6, chosen with tests that show sane behaviour on synthetic
  data (a skilled voice gains weight, a random one falls to zero evidence, duplicates do
  not inflate the score).
- Internal data layout of the result payload beyond the fields named here.
- Chart drawing technique for the non-candle charts.
- The wording of the translation prompt.

## 13. Calls made by the author (not by the user)

1. A strategy may set its own stop and target (your decision). Sizing and orders stay
   with the desk's rules, and a strategy's stop must stay inside the bounds your rules
   allow. In a set, the strategy that contributed most to the decision sets the levels.
2. Strategies live inside the Backtest tab rather than in a separate tab.
3. Five starter templates ship with the desk.
4. The built-in technical, news and dividend voices stay in the vote once strategies are
   adopted.
5. A voice worse than chance is silenced, not traded against.
6. Two numbers, not one: "win chance" (the calibrated probability) and "confidence" (win
   chance measured from break-even). Your minimum-confidence rule and position sizing keep
   reading confidence, so their settings keep their meaning. A buy below break-even is
   always skipped.
7. Backtest fills happen at the next bar's open.
8. The editor is a plain text editor, not a full code editor.
9. Limits: 50 strategies, 10 adopted, 20 stored backtests, 20,000 bars per symbol.
10. Every strategy runs on your one analysis timeframe. No per-strategy timeframe.
11. What the score learned is tied to your timeframe and stop and target sizes. Change
    those and it starts learning again.
12. Pine import needs an Anthropic or OpenAI-compatible model connected; Jev alone cannot
    translate.
13. Scripts can ask "am I in a position" and "at what price", not "for how long".
14. Testing one strategy alone trades its raw signals; testing a set uses the score.
15. Found while planning the build of 5.7, and fixed in its text:
    - The stop bound was written as "0.5 to 8 ATR". Your rules allow 0.5 to 6 ATR for a
      first stop; 8 is the trailing stop's limit. A strategy's stop now follows the 6.
    - Only risk-based sizing kept the dollars at risk flat. Under the other three sizing
      methods a wider strategy stop would have risked more than your rule. The quantity
      now shrinks by the same ratio.
    - The target had no bound. Since confidence is measured from the actual levels, a
      script could have set a far target to look like a better bet. The target now has
      the same kind of bound as the stop, and a strategy's levels can lower confidence
      but never raise it above what your own levels give.
    - A level is checked again at the backtest fill price, because the next open can gap
      past it.
    - A raised stop has its own check (finite, upward, two cents under the price), and
      the stop check now runs for users whose trailing and breakeven rules are off.
    - The stop's owner is kept in the order's journal event, not a new table. A paused,
      retired or edited owner stops moving the stop.
16. Top-level values in a script (`let fast = param(...)`) are visible inside `signal()`
    but not inside helper functions, which is how Rhai works. A helper takes them as
    arguments or calls `param` again.
17. Section 6.3 scaled a vote's evidence by its strength twice (once in step 1, once in
    the pool). It is scaled once, in the pool: `contribution = h * d * beta * |x|`, with
    `beta` the evidence of a full-strength vote. The win counts and the base rate forget
    slowly (a named constant), so "discounted" has one meaning throughout.
18. Sizing under a strategy's levels is one rule for every sizing method (shrink for a
    wider stop, never more shares). Risk-based sizing could have re-sized from the new
    stop, but then a tight stop buys more shares and, when your position cap binds, a wide
    one risks more than your own trade would. The simpler rule cannot do either.
19. The sandbox: `rhai` is built with `sync`, `no_module` and `no_time`, and without its
    language-core package (its `sleep` would block a server thread). An indicator cache
    holds at most 64 series per bar list. A dry run stops after 5 seconds and a backtest
    after 20 seconds a symbol, with the result marked partial.
20. `rules_key` is plain text (`15Min|atr|2|3`), not a hash: it is easier to read in the
    database and collides no more often.
21. If autopilot buys a symbol a second time while holding it, the newer buy decides who
    may raise the stop (both lots' stops move together, as the trailing rule does today).
22. Backtest jobs: `POST /api/desk/backtests` answers at once with the `running` row
    and the page polls it; `"wait": true` holds the request until the run ends. A run
    ends `done`, `partial` (out of time), `cancelled` or `failed` (the row then has
    `error`). The cancel switch and progress live in memory, so a `running` row left by
    a restart reads as `failed`. Deleting a running run cancels it.
23. Backtest costs: `commission` is dollars per order (a round trip pays it twice) and
    `slippage_bps` is lost on every fill, stops and targets included. Both default to 0.
24. Backtest sizing is a fixed share of the starting capital per trade unless the run
    asks for `"sizing": "rules"`; then the user's sizing rule sizes each entry, with the
    vote's strength standing in for confidence in single mode. Size is always worked out
    from the starting capital, not the running balance, so trades do not depend on their
    order (the Monte Carlo resampling relies on that).
25. Market hours in a backtest (intraday bars only): besides the entry cutoff and the
    flatten, a vote fills only inside the regular session (09:30 to 16:00 New York,
    Monday to Friday), because live autopilot only trades while the market is open and a
    fill after hours would be held overnight. A position is closed at the close of the
    bar that reaches the flatten time, or at the next open if no bar comes before it.
    Holidays and half days are not known. The demo market never closes, so runs on it
    skip the rule unless the request says `"session": true`.
26. `start` keeps earlier bars as indicator warm-up and trades from that date; `end`
    drops later bars. `exits` in the request may change the four stop and target sizes
    for the run, inside the same bounds as the trading rules.
27. Metrics: Sharpe and Sortino come from day-over-day account returns (New York days)
    times the square root of 252. A yearly return, and so Calmar, is given only for 30
    days of data or more. The drawdown length is in days, from the high to the recovery
    or the end of the data. Returns by weekday and by hour are by entry time.
28. A stored run keeps the newest 2,000 candles a symbol (`candles`; `bars` stays the
    count it was), 1,000 points of each run curve and 300 of each symbol's.
29. Set mode: asked for as `{"mode": "set", "strategy_ids": [..]}` or `{"adopted":
    true}`. The symbols are replayed together, oldest bar first across all of them, with
    one score that starts from the priors; a label is learned only once bars already
    past have settled it. The technical voice is in unless `"technical": false`;
    sentiment and dividend have no history and are left out. The gate is the user's
    minimum confidence and break-even; the autopilot's other limits (trades a day,
    cooldown, open positions) are not replayed. Only the strategy whose levels an entry
    used may raise its stop.
30. The baselines turn a vote into a win chance on a straight line: break-even at 0,
    certain at +1, hopeless at -1. "Best single" is the strategy with the lowest Brier
    score that way. A voice's `weight` is the log-odds a full-strength BUY from it adds
    at the end of the run.
31. `analysis::decide_ensemble` is the decision both the live analysis and the set
    backtest call; `combine_ensemble` wraps it with sizing and the result object.
32. History: `"bars"` asks for a depth (100 to 20,000 a symbol). Without it a run reads
    the newest 1,000 bars, or the whole range when `start` is given (the newest 20,000
    of it). Before `start`, 400 bars' worth of clock time (times four for nights and
    weekends) is read as warm-up. With no start the fetch looks back six years. A symbol
    with no data fails the run with the reason. A stored run lists the newest 2,000
    trades a symbol (`trades_total` has the count); its numbers count them all.
33. Sweep: `"sweep": [{"param", "values"}]` or `{"param", "from", "to", "step"}`, one
    or two inputs, 2 to 400 combinations, for one strategy (not a set). The cells replay
    the bars the run itself loaded, inside 120 seconds for the whole grid; out of time,
    the sweep and the run are marked partial and no overfitting estimate is given. The
    best cell is the one with the highest Sharpe ratio.
34. Overfitting estimate: the days are cut into up to 8 blocks (fewer for short runs,
    none under 8 days), each setting is scored by its Sharpe ratio on daily returns, and
    the answer is how often the best setting in sample lands in the bottom half out of
    sample.
35. Deflated Sharpe: on daily returns. The trial count is kept in the stored runs'
    `config.trials` (this run, its sweep cells, and the most any stored run of the same
    strategy had), so it needs no new table; dropping all of a strategy's stored runs
    resets it, which flatters the number. The spread of the trials' Sharpe ratios comes
    from the sweep's cells when there is a sweep, and otherwise is what a skill-less
    ratio has over that many days. With one trial it is the probabilistic Sharpe ratio.
36. Monte Carlo runs on every run with two trades or more: 1,000 reshuffles with
    replacement, a fixed seed (the same run gives the same numbers), and the chance the
    account is ever down more than `mc_loss_pct` (default 10) of the starting capital.
37. `GET /api/desk/ensemble` reads the live state under the user's current rules: each
    voice's record (discounted counts, so they are not whole numbers), its weight, the
    base rate, the calibration and the 50 newest graded votes. `GET /api/desk/candidates`
    was added because no route served the scan's list: the owner on the server's keys
    gets the watchlist plus the screeners (no news step, so it answers quickly);
    everyone else, and demo mode, the watchlist with their own quotes, because the
    screeners read the server's keys. Both sorted by how far the symbol has moved today.
38. Seeding on adopt: every run of a stored strategy keeps `result.seed` (the rules key,
    the script hashes and each strategy's graded record). A single run grades each of
    its BUY and SELL votes against the rule's own stop and target after the replay; a
    set run keeps the walk-forward counts. Adopting takes the run named by
    `backtest_id`, else the newest usable one, and answers with `seed` saying what
    happened. A strategy that already has a live record keeps it.
39. Live labels: on intraday bars of a real market the time limit is cut at the flatten,
    with the same clock the backtest uses. A symbol that has left the autopilot's list
    has its open labels resolved from its own bars, the stalest symbol first and one
    symbol per analysis call. A vote whose bar is missing from the data is dropped once
    three horizons of newer bars exist. The strategy path reads split-adjusted bars.

## Sources

- Baron, Mellers, Tetlock, Stone, Ungar, "Two Reasons to Make Aggregated Probability Forecasts More Extreme" (2014)
- Satopää, Pemantle, Ungar, "Modeling Probability Forecasts via Information Diversity" (2016)
- "Bayesian Ensembles of Binary-Event Forecasts: When Is It Appropriate to Extremize or Anti-Extremize?" (arXiv 1705.02391)
- Freund, Schapire, the Hedge algorithm (multiplicative weights)
- Wang, Hyndman et al., "Forecast combinations: an over 50-year review" (arXiv 2205.04216)
- Diebold, Shin, "Partially-egalitarian LASSO" (2019)
- Bailey, Borwein, López de Prado, Zhu, "The Probability of Backtest Overfitting"
- Bailey, López de Prado, "The Deflated Sharpe Ratio"
- López de Prado, purged cross-validation and triple-barrier labels
- Rhai book, Safety chapter (rhai.rs/book/safety)
