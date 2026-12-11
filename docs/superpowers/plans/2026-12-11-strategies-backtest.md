# Build plan: user strategies, the ensemble score, the Backtest tab

Spec: `docs/superpowers/specs/2026-12-11-strategies-backtest-design.md`. Branch:
`confidence-score`. Never pushed, never `main`.

Each phase is tested on its own and ends with `cargo build`, `cargo test`, `cargo clippy`
and one local commit. Defaults stay review / off / paper / signals. With no strategy
adopted, autopilot's output does not change in any phase.

The first three phases are the vertical slice for section 5.7 (a strategy's own stop and
target): a script can vote with levels, the levels are checked at the trust boundary, and
both the backtest and the live autopilot exits honour them.

## Status

| # | Phase | Status |
|---|---|---|
| 1 | Strategy engine: sandbox, host API, votes with levels, level checks | done |
| 2 | Backtest exits for one strategy, using its levels | done |
| 3 | Live exits: levels on the order, sizing, raising the stop, owner in the journal | done |
| 4 | Storage and routes: migration `0004_strategies`, library, check, adopt, templates | done |
| 5a | Ensemble score maths (`src/ensemble.rs`), pure and tested | done |
| 5b | The live analysis path: adopted strategies vote, levels reach the order, the score learns | done (see "Left over from phase 5") |
| 6 | Backtest engine in full: set mode, metrics, jobs, sweep, Monte Carlo, paged history | pending |
| 7 | Backtest tab UI, Agents and Trade "what moved the score" | pending |
| 8 | Pine import | pending |
| 9 | Docs site and README | pending |

## Phase 1: strategy engine (`src/strategy.rs`, `src/series.rs`)

- `Cargo.toml`: `rhai` 1.x, features `sync`, `no_module`, `no_time` (never `unchecked`).
- `series.rs`: `Series::new(bars)`. Indicator series are computed once, on first use, and
  read by index. Each value at bar `j` depends on bars `0..=j` only. sma, ema, rsi, atr,
  stdev, highest, lowest, vwap, roc, macd, bbands, stoch, adx, obv. Lengths capped at 400.
  Tests: sma, ema, rsi, atr and macd equal `technicals.rs` on every prefix.
- `strategy.rs`:
  - One shared `Engine`: raw engine plus the core, logic, math, array, map and string
    packages. `eval` disabled, print and debug swallowed, no module resolver. Limits:
    operations, call depth, expression depth, string, array and map sizes, wall clock
    through `on_progress`. Source capped at 64 KB.
  - `compile(source) -> Compiled` (AST cached by SHA-256 of the source; errors carry line
    and column). `declared_params(compiled)` lists `param` declarations.
  - `evaluate(compiled, params, series, i, position, atr_exits) -> StrategySignal`: the
    only way a script runs. An error, a timeout, a panic or missing bars is an abstention
    (`HOLD`, `abstained: true`, with the reason).
  - `check_levels`: the 5.7 checks, with bounds read from `params::bound`. Runs inside
    `evaluate`. Flat: entry levels. In a position: the stop is a raise request
    (`stops::raise_to` finishes the check against the stop in force).
- Tests: the spec's example script; every rejection path (stop above entry, target below,
  under one cent away, stop outside 0.5 to 6 ATR, outside the percent bounds, target out
  of bounds, NaN, infinity, a string); infinite loop, deep recursion, giant allocation,
  `eval`, `import`, a panic in a host call; look-ahead (changing future bars never changes
  a past vote).

## Phase 2: backtest exits (`src/backtest.rs`)

- `run_single(bars, compiled, params, cfg) -> Value`: one strategy alone. A vote on bar
  `i` fills at the open of `i + 1`. BUY enters, SELL exits ("signal"). Stops, targets,
  trailing and breakeven as in `pnl::simulate_with`, stop first when one bar touches both.
- Levels: the entry's levels replace the rule's, checked again at the fill price. A raise
  from `hold(#{stop})` applies from the next bar, upward only, the higher of it and the
  user's trailing or breakeven stop. Exit reasons "strategy stop" and "strategy target".
- Sizing: `sizing::shrink_for_wider_stop`, shared with the live path.
- `SimExits` learns percent exits (also needed by the label in phase 5).
- One call beyond the spec: a bar that opens under the stop sells at that open, not at
  the stop (`simulate_with` sells at the stop).
- Tests: levels used; fallback when a level fails at the fill; raise from the next bar;
  never lowered; wider stop buys fewer shares; determinism; no look-ahead.

## Phase 3: live exits (`src/analysis.rs`, `src/autotrader.rs`, `src/stops.rs`)

- `analysis::apply_levels(result, voice_key, voice)`: for a BUY, puts the voice's checked
  levels into `risk_parameters`, resizes (risk-based from the new stop; otherwise shrink
  when wider), and records `levels_from`. Pure.
- `autotrader`: the bracket order already reads `risk_parameters`. The order's journal
  event carries `risk.levels_from`. `manage_stop` takes the owner's raise from the
  analysis (`all_signals[owner].stop`), checks the owner key and source hash against the
  last buy's journal event, and replaces the stop with the higher of the raise and the
  user's rule. The stop check also runs when the analysis carries a strategy raise and
  the trailing and breakeven rules are off.
- Tests (injected `Analyze`, `FakeBroker`): bracket uses the strategy's levels; the journal
  records the owner; the owner raises; a non-owner does not; a changed hash does not; a
  lower stop is refused; higher of rule and strategy wins; works after a "restart" (a new
  `AutoTrader` on the same journal); no strategy in the analysis means today's behaviour.

## Phase 4: storage and routes

- Migration `0004_strategies` (up and tested down): `strategies`, `backtests`,
  `ensemble_state`, `ensemble_votes`.
- `src/strategies.rs` store; `src/routes_strategies.rs`: library CRUD, `check`,
  `templates`, adopt / pause / resume / retire, roles, limits, audit and `settings`
  journal events. Five starter templates embedded from `strategies/*.rhai`.
- `POST /api/desk/backtests` runs phase 2's engine synchronously on demo or user bars
  until phase 6 turns it into a job.

## Phase 5: ensemble and the live path

- `src/ensemble.rs`: pure maths of section 6 with hand-worked tests. Confidence from the
  actual levels, capped at what the user's own levels give (5.7).
- `UserData::analyze`: with an adopted strategy, 600 split-adjusted bars, one vote per
  strategy, the ensemble path, `apply_levels` with the primary voice, `ensemble` object.
  Autopilot passes its own position to the scripts. Votes logged, labels resolved, state
  updated. Golden test: no strategies adopted gives today's bytes.

### Left over from phase 5

Built: with at least one adopted, unpaused strategy the autopilot's analysis takes the
ensemble path (`UserData::analyze_fn_with_strategies`, `analysis::combine_ensemble`);
with none it is today's path. Votes are logged once per bar, resolved labels are learned
from, the state is stored per user and rules. Not built yet, each small and separate:

- The label resolver only looks at the symbol being analysed. A symbol that leaves the
  autopilot list keeps its open labels until it comes back; they should be resolved by
  fetching its bars, and dropped after three times the horizon.
- The label's time limit is not cut at the end-of-day flatten on intraday timeframes.
- Split-adjusted bars for the strategy path (it reads the same raw bars as today).
- Seeding a newly adopted strategy from its backtest (`State::seed` exists and is tested;
  the adopt route does not call it, because the set backtest of phase 6 produces the
  walk-forward counts).
- In `record` mode a script's `entry_price()` is the last price, not the portfolio's cost.
- `GET /api/desk/ensemble` (current voices, weights, calibration, recent resolved votes).
- The analysis treats the newest bar as completed, as the built-in technical voice does.
- The desk's ANALYZE button (`/api/desk/analyze`) still shows the analysis without
  strategies; only the autopilot's analysis includes them.

## Phase 6: backtest engine in full

Set mode through the walk-forward score, costs, the user's sizing rule, entry cutoff and
flatten, paged history to 20,000 bars, background jobs with progress and cancel, sweep,
Monte Carlo, all metrics, deflated Sharpe, overfitting estimate, CSV export.

Also: `POST /api/desk/backtests` runs in the request today (up to 10 symbols, 1,000
bars each). It becomes a job with progress and cancel here, and gains `trades.csv` and
`GET /api/desk/candidates`.

### Phase 6 build note

Build order, one commit each on `confidence-score`:

1. Jobs: every run is a background job with progress and cancel; `trades.csv`.
2. Costs, the user's sizing rule, entry cutoff and flatten, date range, metrics.
3. Set mode through the walk-forward score.
4. Paged history to 20,000 bars, with a cap on what a run stores.
5. Sweep, Monte Carlo, deflated Sharpe, overfitting estimate.
6. `GET /api/desk/ensemble` and `GET /api/desk/candidates`.

Rule for every step: phase 7's page is built against the shapes below, so a response
only ever gains keys. A request body that is valid today gives today's numbers (no costs,
a fixed percent per trade, the whole loaded range). A test in `routes_strategies.rs` pins
these key sets as "at least".

Shapes at `534b5fe` (before phase 6):

- `POST /api/desk/backtests`, body `{strategy_id | source, symbols, timeframe?, capital?,
  position_pct?, params?}` -> `{id, name, status: "done", config, summary, result}`.
- `GET /api/desk/backtests` -> `{backtests: [row]}`, a row being `{id, name, config,
  status, progress, summary, created_at, finished_at}` (no `result`).
- `GET /api/desk/backtests/:id` -> the row plus `result`. `DELETE` -> `{deleted, id}`.
- `config`: `{mode: "single", strategy_id, strategy, symbols, timeframe, capital,
  position_pct, params}`.
- `summary`: `{symbols, trades, wins, booked, total_return_pct, win_rate, bars}`.
- `result`: `{symbols: [{symbol, result}]}`, the inner `result` being one symbol's run:
  `{simulated, mode, partial, strategy_hash, capital, position_pct, bars, votes,
  abstained, skipped_entries, stops_raised, booked, total_return_pct, trades, wins,
  losses, win_rate, markers, equity}`.
- A trade: `{entry_time, entry_price, exit_time, exit_price, qty, pnl, return_pct,
  bars_held, exit_reason, stop, target, strategy_stop, strategy_target, reason}`.
- `equity`: `[{time, value}]`, the booked profit after each exit. A marker is
  `pnl::Marker` (`{time, agent, kind, side, price, text}`).

## Phase 7: screens

Backtest tab (`/backtest`) in the v8 system, the editor, result tabs, compare, adopt.
Agents "Strategies in play" and "What moved the score". Trade page contribution section.
The spec asks for mockups approved in the browser first.

## Phase 8: Pine import

Plain completion call for the Anthropic and OpenAI-compatible clients, translate route,
one retry on a compile error, notes of what was dropped, drafts only.

## Phase 9: docs and README
