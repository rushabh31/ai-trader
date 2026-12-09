# Edge confidence: what was built and what the data said

Branch `confidence/edge-model`, 2026-12-09. The design follows below, unchanged except where
this section says the build differs.

## What today's confidence is

`technicals::score` adds RSI distance from 50 (contrarian), the MACD gap and the distance from
the 20-bar averages (both in ATRs), times a gain of 1.4. `analysis::fuse` then adds 0.10 for each
strategy that agrees and takes off 0.15 for each that disagrees, with a floor of 0.20. The
autopilot buys when that number clears `min_confidence` (0.65 / 0.50 / 0.45). It is a ranking
score: it is not a probability of anything, it was never checked against outcomes, and costs are
not in it.

## What the backtest found

The app's own bracket (entry at the next 15-minute bar, 2 ATR stop, 3 ATR target, out before the
close) on regular-session 15-minute bars of three index proxies. R = the amount risked to the
stop; the median stop was 30 to 50 bps away, so 6 bps of costs is about 0.15R.

Expected result per trade, 6 bps round trip (t-stat clustered by day):

| | S&P 500, 2010–18 (2,008 days) | Nasdaq 100, 2005–20 (3,822) | Russell 2000, 2005–20 (3,819) |
|---|---|---|---|
| Every candidate bar | −0.18R (t −13) | −0.12R (t −12) | −0.09R (t −9) |
| Today's BUYs, any confidence | −0.13R (t −4.8) | −0.09R (t −5.1) | −0.07R (t −3.9) |
| Today's BUYs ≥ 0.50 (Balanced) | −0.10R (t −3.2) | −0.06R (t −2.6) | −0.06R (t −2.6) |
| Today's BUYs ≥ 0.65 (Conservative) | −0.06R (t −1.1) | −0.07R (t −1.7) | −0.08R (t −2.1) |

At 2 bps the Balanced BUYs are +0.01R to +0.02R with t under 1: not distinguishable from zero.
Higher legacy confidence bands do not reliably do better (on the Russell proxy the 0.7–1.0 band
was the worst). The new model, fitted walk-forward and judged on the last 30% of days, finds no
setup that clears its costs at 6 or 12 bps on any of the three, so its verdict is `no_edge` and in
`enforce` mode it places no entries. That is the honest result on this data, and it agrees with
the trend-following research doc: no intraday rule here keeps an edge after costs.

Limits of this evidence: index proxies (CFD-style index prices), not the single stocks the app
trades; no historical quotes, so costs are assumed rather than measured; finished bars, while the
app (before this branch) scored a still-forming bar; survivorship and today's universe are not
modelled. It is enough to say today's rule has not earned trust. It is not enough to say a
refit on his own symbols will also find nothing: that needs Alpaca history.

## What this branch adds

- `scripts/fit_edge.py`: labels every past candidate with the app's own bracket, fits the model
  walk-forward, writes `models/edge/edge-15Min-2x3.json` with an out-of-sample verdict. Data from
  Alpaca (`--alpaca AAPL,MSFT,...`, keys from the environment) or minute CSVs (`--minute-csv`).
  `--parity` writes the fixture the Rust test checks against.
- `models/edge/edge-15Min-2x3.json`: the index-proxy fit, status `no_edge`. It is a placeholder
  until a refit on Alpaca history of the traded symbols; it goes stale after 45 days by design.
- `src/edge.rs`: features from finished regular-session bars only, the bucket lookup, live cost
  from the quote (spread, at least one cent, plus `EDGE_EXTRA_COST_BPS`), and
  `confidence = Phi(EV after costs / sd)`. Missing, stale, malformed or mismatched models give a
  status other than `ok` and a confidence of 0.
- `analysis.rs` / `clients.rs`: fetch 1,000 bars when edge mode is on (the technical score still
  uses the newest 300, so its numbers are unchanged), add `edge` and `confidence_kind` to the
  result and a clause to `reason`. In `enforce`, a BUY's `confidence` is the edge confidence,
  today's number moves to `legacy_confidence`, and a passing BUY is sized down to quarter Kelly
  if that is smaller.
- `autotrader.rs`: in `enforce`, a BUY without a passing edge is skipped with the new rule
  `no_edge`; SELLs keep the legacy floor. The estimate is stored with each journaled signal so
  advise mode can be checked against real outcomes later.

Settings are server environment variables for now, not per-user rules (the design's
`params.rs` fields and presets are a later step):

| Variable | Default | Meaning |
|---|---|---|
| `EDGE_MODE` | `advise` | `off` = exactly today; `advise` = computed and shown, gates nothing; `enforce` = gates BUYs |
| `EDGE_MIN_CONFIDENCE` | 0.90 | Minimum P(EV after costs > 0) |
| `EDGE_MIN_R` | 0.03 | Minimum EV after costs, in R |
| `EDGE_KELLY_FRACTION` | 0.25 | Share of Kelly to risk, capped by `risk_per_trade_pct` |
| `EDGE_EXTRA_COST_BPS` | 3 | Slippage and fees on top of the quoted spread |
| `EDGE_DEFAULT_SPREAD_BPS` | 3 | Spread when no quote is available |
| `EDGE_MODEL_DIR` | `models/edge` | Where model files are read |

Not done here, and worth deciding separately: the UI wording in 2.11, per-user presets, dividend
and sentiment handling in edge mode, `adjustment=all` for analysis bars, the nightly outcome
labelling, the legacy floor that also blocks SELLs, and "live forces enforce".

---

# Ennead AI: a confidence number that means something

Design for replacing the hand-tuned confidence score with a measured one.
Written 2026-12-09 against commit `801c87a`. Companion file: `fit_edge_sketch.py` (runnable reference for the fit and the scoring).

## The short version

- Today's confidence is a score, not a probability. Nothing ties it to whether trades make money, and costs are not in it.
- The replacement answers one checkable question: **how sure are we that this exact trade, as the autopilot will execute it, has positive expected value after costs?**
- It is built from past outcomes of the same bracket trade (entry at the next bar's open, the user's ATR stop and target, flatten before the close), fitted with a small ridge logistic model, calibrated in ten buckets, and pulled hard toward "no edge" when data is thin.
- The autopilot buys only when that confidence clears the preset level (95% / 90% / 80%) and the expected value clears a small minimum. Size follows the edge (quarter Kelly at most, capped by the risk rules already in the app).
- **The most likely result of the first fit is "no edge".** A random walk loses exactly its costs on this bracket, and the app's own research doc found no day-trading rule that survives costs. The design treats that as a valid answer: the app then says "no edge found" and places no entries. That is the system working, not failing.

The single most useful thing to do first is Step 0 in section 4: measure what today's BUY signals have actually been worth. It takes the same script and an hour.

---

## 1. What is wrong with today's method

Each point was checked against the code.

**1. The number is not a probability of anything.** `technicals::score` adds `0.5·clamp((50−RSI)/20) + 0.25·clamp(MACD gap / 0.1 ATR) + 0.25·clamp(distance from the 20-averages / 0.5 ATR)` and multiplies by `GAIN = 1.4`. The weights, the "full" distances and the gain were chosen by hand. A "65%" does not mean 65 of 100 such trades win, or anything else you could check against results.

**2. The thresholds were placed on noise.** The ignored test `strength_spread` generates random-walk bars and prints where BUY strengths land "to place the presets". The code comment says the gain exists so "the spread reaches the 50% / 65% rule levels". So the presets pass a chosen share of signals, including signals from data with no edge by construction. A threshold tuned that way selects how often you trade, not how good the trades are.

**3. The inputs fight each other and count the same thing three times.** RSI is read contrarian (low RSI is a buy), while MACD and price-above-average are trend-following. On a falling stock RSI says buy while the other two say sell, so a BUY's raw sum "rarely passes 0.5" (the code's own words) and the gain papers over it. RSI(14), MACD(12,26,9) and price versus a 20-bar average are also all smoothed functions of the same recent closes. They are highly correlated, so "three indicators agree" is far less than three independent pieces of evidence, and SMA20 and EMA20 are nearly the same number.

**4. The fusion rule is arithmetic on labels.** `fuse` picks a leader by fixed priority (dividend, then technical, then news), then adds 0.1 per agreeing strategy (cap 0.95) or subtracts 0.15 per disagreeing one (floor 0.2). Adding fixed amounts to a score assumes the signals are independent and equally informative, which nobody measured. If one strategy agrees and another disagrees, the disagreement is ignored entirely (the `confirming > 0` branch wins). The 0.2 floor means a trade two strategies argue against still shows 20%.

**5. Costs are not in it.** No spread, slippage or fees anywhere in the decision. On a 15-minute chart a 2 ATR stop is roughly 40 to 70 bps away for a liquid stock, and a round trip costs roughly 4 to 10 bps, so costs are about 0.05 to 0.2 of the amount risked on every trade. That is the same size as any edge a simple rule could plausibly have. On 1-minute bars the stop is 10 to 16 bps away and costs eat 0.3 to 0.6 of the risk: untradeable, yet the same score is shown.

**6. It ignores the payoff, so a fixed probability threshold is wrong even in principle.** With a stop of `s` ATR and a target of `t` ATR, a trade that only ends at a barrier breaks even at win rate `p* = (1 + c) / (1 + t/s)` where `c` is cost in units of risk. Balanced (2/3 ATR) breaks even near 40% before costs and 44% after; Conservative (1.5/3) near 33% and 37%. The presets change the stop and target and therefore the break-even, but compare the same score to 0.65 / 0.50 / 0.45. And under a driftless random walk the chance of hitting +3 before −2 is exactly 2/5 = the break-even, so **the no-skill expectation of this bracket is minus its costs**. That is the baseline any signal has to beat.

**7. It does not describe the trade that is placed.** The trade is: market buy at the next moment, stop and target computed from the last bar's close (not the fill), everything flattened about 10 minutes before the close. Many trades end at the flatten, not at a barrier, and a signal late in the day has little time to reach a 3 ATR target. Time of day is not an input.

**8. Dividend capture leads, but cannot be captured.** A stock within 7 days of its ex-date with a yield of 6% or more becomes the top-priority BUY at strength 0.3 to 0.7. The autopilot flattens its positions before every close (`maybe_flatten`), so it never holds through an ex-date and never receives the dividend. Separately, prices fall by about the dividend on the ex-date, so the capture has roughly zero expectancy before costs and taxes.

**9. Sizing uses the score twice.** `position_size_with` picks a tier from confidence (min, mid or max percent) and then multiplies by confidence again. Size has no relation to expected value or to the distance to the stop.

**10. Smaller defects that distort the inputs.**
- `alpaca_bars` requests bars up to "now", so the newest bar is still forming. Indicators are computed on a partial bar; any backtest on finished bars would not match live.
- Bars are `adjustment=raw`, so a split or an ex-dividend drop looks like a price move to every indicator.
- The default feed is IEX, a few percent of market volume. Fine for prices on liquid names, poor for volume features.
- The 300-bar window runs across overnight gaps, so ATR and MACD mix overnight and intraday moves.
- In `blocked`, the `confidence < min_confidence` check comes before the BUY-only gates, so it also blocks SELLs. A technical SELL at 0.55 with bullish news becomes 0.40 and is not executed at the Balanced preset. (The bracket still protects the position, but the comment in `technicals.rs` says an exit can never be blocked.)

**11. Nothing is ever checked.** The journal's `decisions` table has `outcome_price` and `outcome_return` columns, but no code compares confidence to outcome. Without that loop no version of the score can improve or be caught being wrong.

---

## 2. The proposed method

### 2.1 What "confidence" will mean

For a candidate BUY at the close of a finished bar, define the trade exactly as the autopilot executes it:

- enter at the next bar's open;
- stop at `close − stop_mult × ATR`, target at `close + target_mult × ATR` (levels from the signal close, as `order_payload` does);
- if neither is hit, exit at the pre-close flatten;
- subtract round-trip costs.

Measure the result in **R**, the amount risked: `R = (exit − entry − costs) / (stop_mult × ATR)`. A full stop is about −1R, a full target is `+target_mult/stop_mult` R (1.5R at Balanced), a flatten exit is somewhere between.

The model produces three numbers for each candidate:

| Number | Meaning | How you check it |
|---|---|---|
| **Win chance** `p_win` | Probability the trade ends with net R > 0 | Of all trades shown "51%", about 51% should win (reliability curve) |
| **Expected value** `EV` | Average net R per trade for setups like this, with an 80% band | Realized average R of those trades should sit inside the band |
| **Confidence** | Probability that EV after costs is above zero | Trades taken at confidence ≥ 90% should show positive realized EV out of sample |

**The `confidence` field becomes the third number.** Reasons: (a) it is the quantity the trade rule needs; (b) win chance alone misleads, because the same 48% is a good trade at one stop/target setting and a losing one at another; (c) it keeps the existing gate `confidence >= threshold` meaningful across presets, timeframes and stop/target settings. Win chance and EV are shown beside it.

### 2.2 Labels: triple barrier with the app's own exits

One training row per candidate bar: a finished regular-session bar from the entry start to the entry cutoff, thinned to one per symbol per cooldown period (30 minutes at Balanced) so rows resemble what the autopilot can actually take.

Label rules (in `fit_edge_sketch.py: features_and_labels`):

- Entry = open of the next bar. Levels from the signal bar's close and ATR(14).
- Walk forward bar by bar to the flatten time. If a bar's low touches the stop, exit at `min(stop, bar open)` (a gap through the stop fills at the open). Otherwise if the high touches the target, exit at the target. **If one bar touches both, count the stop** (pessimistic; bars cannot tell us the order).
- Otherwise exit at the first bar at or after the flatten time.
- Store gross R and cost in R separately. `y = 1` if net R > 0.

A model is specific to (timeframe, stop_mult, target_mult, flatten and cutoff minutes), because those define the trade. Fit one per preset on 15Min to start. If the user's settings match no fitted model, the status is "no model for these settings" and no confidence is claimed.

### 2.3 Costs

Per trade, in bps of price, round trip:

```
cost_bps = spread_bps + 2 × slippage_bps + stop_slippage_bps × P(stop) + fees_bps
cost_R   = cost_bps / (stop_mult × ATR in bps)
```

- **Live:** `spread_bps` from the quote the app already has (bid/ask), floored at one cent divided by price. IEX quotes are wider than the national best, which errs on the safe side. Defaults: `slippage_bps = 1`, `stop_slippage_bps = 2`, `fees_bps = 0.5` (Alpaca is commission-free; regulatory sell fees are a fraction of a bp, check current rates).
- **Backtest:** no historical quotes on the free plan, so assume `spread_bps = max(2, 0.01 / price × 10,000)` (at least one cent, at least 2 bps). Every result is reported at 1×, 2× and 3× this cost. An edge that disappears at 2× is not an edge.

The calibration table stores **gross** EV. The live cost of the specific symbol is subtracted at scoring time, so a wide-spread stock automatically needs a bigger gross edge. `cost_R` rises as the stop tightens, which is why short timeframes fail: the model will say so with numbers.

### 2.4 Features

Ten inputs, all known at the close of the signal bar, all scale-free. Standardized with training-window mean and sd, clipped to ±3.

| # | Feature | Definition | Status |
|---|---|---|---|
| 1 | `rsi_c` | (RSI14 − 50) / 20 | have |
| 2 | `macd_h` | MACD histogram / ATR | have |
| 3 | `ema_d` | (close − EMA20) / ATR | have |
| 4 | `mom_open` | (close − today's open) / (ATR × √bars since open) | cheap |
| 5 | `trend_d` | 20-day return / (daily sd × √20), from daily bars | cheap, 1 cached call per symbol per day |
| 6 | `vol_regime` | ln(ATR / median ATR of the last 100 bars) | cheap |
| 7 | `gap` | (today's open − yesterday's close) / daily ATR | cheap |
| 8 | `t_left` | fraction of the session left before the flatten | cheap |
| 9 | `mkt_mom` | feature 4 computed on SPY | cheap, 1 extra symbol |
| 10 | `rel_vol` | ln(volume so far today / average by this time of day, 10 days) | cheap but noisy on IEX; drop if the coefficient is unstable across folds |

Dropped: SMA20 (duplicate of EMA20), the vote steps and the RSI 30/45/55/70 bands (thresholds on a continuous input throw information away), SMA50 and EMA9 on intraday bars (more of the same smoothing), the dividend signal (section 2.8).

No sign is assumed. RSI gets whatever coefficient the data supports: negative (contrarian), positive (momentum) or about zero. That ends the RSI-versus-MACD fight by measurement. One interaction is worth testing later and only as a pre-registered second trial: `trend_d × rsi_c` (pullback in an uptrend).

Two input fixes are required for live to match training: drop the still-forming bar before computing features, and request split- and dividend-adjusted bars (`adjustment=all`) for indicators.

### 2.5 The model

**Ridge logistic regression on `y`**, then a **binned calibration table**. Nothing fancier.

```
score = b0 + Σ wj × zj                    (zj = standardized feature j)
fit:    minimize  −loglik(y | score) + (λ/2) Σ wj²     (intercept not penalised)
```

The penalty pulls every weight toward zero, which is toward "the features tell us nothing and every trade has the base-rate win chance". `λ` is fixed before looking at results (start at 1% of the row count on standardized features, which is strong) or chosen once on the first training window by log-loss with the one-standard-error rule in favour of more shrinkage.

Why logistic and not trees or a neural net: about 10 parameters, a signal-to-noise ratio near zero, and effective sample sizes in the low thousands. Flexible models will fit noise here, and a linear score is trivial to port to Rust and to explain in the UI ("what moved this score").

**Calibration table.** The raw logistic output is not trusted as a probability. Instead:

1. Collect out-of-fold scores from the walk-forward (section 2.6). Every score comes from a model that never saw that day.
2. Cut the scores into 10 equal-count buckets.
3. In each bucket compute the win rate, the mean gross R, and its standard error **with trading days as clusters** (trades on the same day share the market's move and are not independent).
4. Make win rate and mean R non-decreasing in the score with isotonic pooling (pool adjacent violators). A bucket whose neighbours contradict it gets averaged with them.
5. Shrink each bucket's mean toward no edge:

```
prior:      gross EV ~ Normal(0, τ²),  τ = 0.05 R
data:       bucket mean m, clustered standard error se
posterior:  mean μ = (m / se²) / (1/τ² + 1/se²),   sd σ = (1/τ² + 1/se²)^(−1/2)
```

   A bucket with fewer than 200 trades or 40 distinct days gets no data weight at all: it is the prior.

At run time: `EV = μ − cost_R`, band = `EV ± 1.28σ` (80%), and

```
confidence = Φ((μ − cost_R) / σ)
```

**Why τ = 0.05R.** It says that before seeing data, a setup's true gross edge is probably within ±0.1R of zero. With costs near 0.1R that gives a prior chance of about 2% that any given bucket is profitable after costs. That matches the evidence: most intraday rules have nothing. It is still beatable: a bucket with 1,000 effectively independent trades and a realized +0.08R net reaches about 90% confidence; with 300 trades the same result reaches only about 30%. That is the right behaviour: 300 trades cannot distinguish +0.08R from luck (standard error about 0.055R).

**Sample sizes.** The sd of R on this bracket is about 0.95 (measured on the simulated bars: about 35% of trades stop out, 19% reach the target, the rest exit at the flatten). To see an edge of `e` at two standard errors you need about `(2 × 0.95 / e)²` independent trades: 1,450 for 0.05R, 360 for 0.1R. Overlapping trades on the same day count for less than one each; the day-clustered standard error handles that. Minimum to fit at all: 250 trading days and 20,000 candidate rows across at least 20 symbols. Below that the script writes `status: "insufficient_data"`.

### 2.6 Fitting and refitting

- **Data:** 15-minute bars, regular session, adjusted, for the autopilot's universe plus SPY, 24 months or more. Record the symbol list in the model file. (Using today's universe for past dates is a mild survivorship bias. Note it; do not pretend it away.)
- **Walk-forward:** train on the prior 250 trading days, predict the next 21, roll forward 21. Standardization constants come from the training window only.
- **Purging comes free:** every position is flattened before the close, so no label crosses a day boundary. Splitting on whole days means no training label overlaps a test label. Add a one-day embargo between train and test for features that look back across the boundary.
- **Three periods, used once each:** walk-forward scores from the first 70% of out-of-fold days build the calibration table ("selection"). The last 30% ("confirmation") is used only for the verdict in section 3.
- **Shipped model:** coefficients refit on the most recent 250 days, plus the calibration table.
- **Refit** monthly, offline. A model older than 45 days is stale and is treated as no model.

### 2.7 News sentiment

The honest position: **its weight cannot be learned from history today.** There are no stored historical judgments, and re-judging old headlines with an LLM is contaminated, because the model may know what the stock did next.

So news enters as a log-odds addition with a weight that starts at zero and is learned from the app's own forward data:

```
score' = score + w_news × n,     n = Jev aggregate score in [−1, 1] (already shrunk by evidence), 0 if no headlines
w_news ~ Normal(0, 0.25²) prior, posterior from journaled outcomes
```

- From day one, journal every candidate decision (placed or not) with its features, technical score, `n`, relevance, materiality, `p_bullish`, `p_bearish`. A nightly job labels each one from the bars that followed, using the same triple-barrier function. **Labels do not require a trade to have been placed**, so data accumulates every cycle, in signals-only mode too.
- When there are at least 300 labelled candidates with news on at least 60 days, fit the one-parameter logistic with `score` as a fixed offset. Use the posterior mean of `w_news`. Until then `w_news = 0`: news is displayed, and changes no confidence.
- Independent of the weight, news may act as a **veto**: a headline that passes the news bot's own gate on the bearish side (relevance ≥ 0.8, materiality ≥ 0.6, `p_bearish` ≥ 0.75) blocks new longs in that symbol for the day. A veto can only remove trades. It is risk control and claims no edge.

The news bot keeps its own gates. Its `p_bullish ≥ 0.75` is the judge's opinion of direction, not a measured win chance; the same journaling and labelling will show within a few months whether those trades have positive net R, and the same table and gate can then be applied to it.

### 2.8 Dividends

Removed from confidence. Fixed weight zero. The intraday bracket cannot capture a dividend, and the capture has no measured edge. The dividend facts (yield, next ex-date) stay on the analysis card as information. If dividend capture is wanted, it is a separate overnight strategy with its own label (hold through the ex-date, return including the dividend) and its own test.

### 2.9 The trade rule

BUY when all hold:

```
model status is "ok" and not stale and matches the user's exit settings
confidence = Φ((μ − cost_R) / σ)  ≥  min_edge_confidence
EV = μ − cost_R                   ≥  min_edge_r
no bearish-news veto
```

The first condition is the same as "the lower confidence bound of EV after costs is above zero", at the level the preset sets. All existing gates (market open, entry window, cooldown, trade cap, price floor, position limits) stay as they are.

Exits in edge mode are the bracket and the flatten only. The legacy technical SELL does not close autopilot positions, because an early exit the model was not fitted on changes the trade it is describing. Whether an early-exit rule adds value is a separate test for later. In legacy mode, SELL is exempted from the confidence gate (fixes critique 10, last bullet).

### 2.10 Position size

Risk a fraction of equity proportional to the edge, at a quarter of the Kelly amount at most, inside the caps the app already has:

```
kelly_risk = EV / E[R²]                      (E[R²] ≈ 0.9 for this bracket; stored in the model)
risk_frac  = min(risk_per_trade_pct, kelly_fraction × kelly_risk)        kelly_fraction ≤ 0.25
qty        = floor(equity × risk_frac / (entry − stop)),  then the existing max_position_pct / max_position_usd caps
```

`EV` here is the shrunk posterior mean, so thin evidence already sizes small. A quarter, because Kelly assumes the edge is known exactly and overbetting an overestimated edge is far more costly than underbetting. New `sizing_method: "edge"`. The other methods stay; `confidence` sizing stays for legacy mode only.

A plain fact about scale: with a 0.7% stop and a 10% position cap, the amount at risk is 0.07% of equity. On a $5,000 account that is $3.50 per trade. A genuine edge of +0.05R is worth about 18 cents per trade. Five trades a day is under a dollar a day, a few percent a year, and that is if the edge is real. The value of this work is mostly in not paying costs on trades that have no edge.

### 2.11 What the UI shows and what the presets become

Signal card, model present:

> **BUY · 93% confidence of an edge**
> Win chance 51% (break-even 48%) · Expected +0.06R (+4 bps) after 6 bps costs · 80% band +0.01R to +0.11R · from 2,310 similar past setups

No edge:

> **No edge found** · Expected −0.07R after costs. Similar past setups lost their costs. Not trading.

No model:

> **Signal strength 58% (not calibrated)** · No tested model for these settings. Signals only.

Break-even shown is `L / (W + L)` with `W`, `L` the average net win and loss in R from the training sample (stored in the model), which accounts for flatten exits: about 48% at Balanced, not the 40% of the barrier-only formula, because flatten exits make the average win smaller than the full target. It is a guide for the reader; the gate uses EV, not this comparison. The legacy score keeps the key `confidence` only when `confidence_kind` is `"legacy"`, and the UI labels it "signal strength".

Presets:

| | Conservative | Balanced | Aggressive |
|---|---|---|---|
| `min_edge_confidence` (replaces `min_confidence` in edge mode) | 0.95 | 0.90 | 0.80 |
| `min_edge_r` | 0.05 | 0.03 | 0.02 |
| `sizing_method` | edge | edge | edge |
| `kelly_fraction` | 0.10 | 0.25 | 0.25 |
| `risk_per_trade_pct` (cap) | 0.25 | 0.50 | 1.00 |
| stops, targets, caps, windows | unchanged | unchanged | unchanged |

"Aggressive" means accepting more uncertainty about the edge and risking more per trade. It never means trading without one. `min_confidence` remains in stored params and applies to legacy scores only.

---

## 3. How we will know it works

All tests are on the confirmation period, which the fit never touched, with costs included.

**Go/no-go for a model to be allowed to trade (`status: "ok"`). All must hold:**

1. **Expectancy:** trades that pass the Balanced gate have mean net R > 0 with a day-clustered t-statistic ≥ the hurdle in point 5, and a day-block bootstrap 90% interval (resample whole days, 5,000 draws) that excludes zero.
2. **Cost robustness:** the same trades still have mean net R > 0 at 2× costs.
3. **Calibration:** Brier score of `p_win` below the Brier score of the constant base-rate forecast (skill > 0). Reliability curve: in each bucket with ≥ 200 trades, realized win rate within two standard errors of predicted.
4. **Enough trades:** at least 200 gated trades over at least 40 days in the confirmation period.
5. **Multiple testing:** the model file carries `trials`, the count of specifications ever evaluated on this confirmation period (feature sets, λ, windows, stop/target variants all count). The t hurdle is `Φ⁻¹(1 − 0.025 / trials)`: 1.96 for one trial, 2.81 for ten, 3.29 for fifty. Also report the deflated Sharpe ratio of the gated daily P&L: `DSR = Φ((SR − SR0) √(T−1) / √(1 − γ3·SR + (γ4−1)/4·SR²))`, with `SR0 = √V[SR] × ((1−γ)Φ⁻¹(1−1/N) + γΦ⁻¹(1−1/(Ne)))`, N = trials, γ ≈ 0.5772, T days, γ3 and γ4 the skew and kurtosis of daily returns. Require DSR ≥ 0.95. Each time a new confirmation period is cut, `trials` resets.
6. **Stability:** the sign of the gated EV is the same in each half of the confirmation period and positive in at least 60% of symbols with ≥ 20 trades. One symbol or one month carrying the whole result is a fail.

**Baselines reported beside it, always:** every candidate bar (the no-skill baseline, expected to be about minus costs); today's rule's BUY signals; today's rule at each preset threshold.

**If any test fails, the default is honest:** the script writes `status: "no_edge"` with the statistics, the app shows "No edge found", the autopilot places no entries, and signals remain visible as uncalibrated. The system does not invent a number.

**Live monitoring after a model is allowed to trade:**
- Paper first: at least 100 paper trades with realized mean net R inside the predicted band before live is allowed.
- Every closed trade is journaled with its predicted `p_win`, EV and realized net R (from actual fills).
- **Kill switch:** after 50 or more trades since the last refit, if realized mean net R is more than two standard errors below predicted, or cumulative realized R is below −10R, status becomes `"degraded"` and entries stop until a refit passes.
- Realized slippage (fill versus next-bar open, stop fill versus stop price) is compared with the cost assumptions monthly and the defaults are updated.

**The reference sketch passes its own controls** (`fit_edge_sketch.py`, simulated bars, 6 bps costs):

| Data | No-skill EV | Best bucket, net | Gate passes | Verdict |
|---|---|---|---|---|
| Random walk, 30 symbols × 500 days | −0.069R (costs 0.077R) | −0.071R, confidence 0.000 | 0 trades | no edge |
| Same with an all-day drift planted | +0.004R | +0.72R, confidence 1.000 | 12,362 trades, EV +0.38R, t = 17 | edge found |

A weaker plant (bar-to-bar autocorrelation of 0.25, far beyond anything in real prices) produced only +0.02R net in the top bucket, confidence 0.72, and was not approved. A long-only bracket harvests little from short-lived effects, and the method will not approve what it cannot distinguish from luck.

### What cannot be known

- **Whether an edge exists.** Likely not, for these inputs on 15-minute bars. The design's job is to find out cheaply and say so.
- **Whether a measured edge persists.** Markets change; a passed test is evidence, not a guarantee. The refit, staleness and kill-switch rules limit the damage.
- **True historical costs.** No historical quotes, IEX-only data. Hence the 2× cost test and live slippage tracking.
- **Order within a bar.** Assumed worst case (stop first).
- **Paper fills versus live fills.** Alpaca paper fills are optimistic. Live size starts small.
- **News value**, until months of forward data exist.
- **Account rules.** Day-trade limits for small margin accounts have been under revision; check the rule that applies to the account before running several round trips a day. Not verified here.

---

## 4. Implementation plan

About one day for a strong engineer. Order matters: Step 0 first, because its answer may change priorities.

### Step 0 (1 hour): measure today's rule

Run `scripts/fit_edge.py --baseline`: for 24 months of 15-minute bars, replicate `technical_signal` on each finished bar, label every BUY with the triple barrier, and print trade count, win rate, mean net R with a day-clustered t-stat, by preset threshold. This tells you what the current confidence has been worth.

### New: `scripts/fit_edge.py` (offline, 3 hours)

Turn `fit_edge_sketch.py` into the real script: replace `simulate()` with an Alpaca history loader (read-only data keys from the environment, regular session only, `adjustment=all`, cached to parquet or CSV on disk), add features 5, 7, 9, 10, the cost tiers, the bootstrap and the DSR. numpy only. Flags: `--timeframe`, `--stop`, `--target`, `--flatten-min`, `--cutoff-min`, `--symbols`, `--baseline`, `--out`. Always writes a model file, whatever the verdict.

### New: model file `models/edge/edge-<timeframe>-<stop>x<target>.json`

Committed to git (small, reviewable, versioned). Path overridable with `EDGE_MODEL_DIR`.

```json
{
  "schema": 1,
  "version": "2026-12-09T21:00:00Z-3f2a",
  "status": "no_edge",
  "fitted_at": "2026-12-09T21:00:00Z",
  "trade": {"timeframe": "15Min", "stop_mult": 2.0, "target_mult": 3.0, "flatten_minutes": 10, "entry_cutoff_minutes": 15},
  "training": {"from": "2024-12-02", "to": "2026-12-04", "symbols": ["AAPL", "..."], "rows": 163470, "days": 500},
  "features": ["rsi_c", "macd_h", "ema_d", "mom_open", "trend_d", "vol_regime", "gap", "t_left", "mkt_mom", "rel_vol"],
  "mean": [], "sd": [], "intercept": -0.24, "coef": [],
  "lambda": 1634.7, "prior_sd_r": 0.05, "ref_cost_r": 0.077, "r2_mean": 0.93, "avg_win_r": 0.90, "avg_loss_r": 0.82,
  "w_news": 0.0, "w_news_n": 0,
  "buckets": [{"score_max": -0.31, "n": 5775, "days": 350, "p_win": 0.42, "gross_ev_r": -0.007, "ev_sd_r": 0.02}],
  "oos": {"trials": 1, "gated_n": 0, "gated_ev_r": null, "t": null, "ev_2x_cost_r": null, "boot_ci90_r": null,
          "brier": 0.2475, "brier_base": 0.2476, "dsr": null, "baseline_all_ev_r": -0.069, "baseline_legacy_ev_r": null}
}
```

### New: `src/edge.rs` (2 hours)

```rust
pub struct EdgeModel { /* serde of the file above */ }
pub enum EdgeStatus { Ok, NoEdge, NoModel, Stale, Unsupported, Degraded, InsufficientData }
pub struct EdgeEstimate { pub status: EdgeStatus, pub confidence: f64, pub p_win: f64, pub p_breakeven: f64,
    pub ev_r: f64, pub ev_bps: f64, pub ev_lo_r: f64, pub ev_hi_r: f64, pub cost_bps: f64, pub cost_r: f64,
    pub bucket_n: u32, pub r2_mean: f64, pub model_version: String, pub contributions: Vec<(String, f64)> }

pub fn model_for(tf: &str, p: &AnalysisParams) -> Option<Arc<EdgeModel>>   // cached, reloaded on file mtime change
pub fn finished(bars: &[Bar], bar_seconds: i64, now: DateTime<Utc>) -> &[Bar]   // drops the forming bar
pub fn features(bars: &[Bar], ind: &Indicators, ctx: &DayContext, now: DateTime<Utc>) -> Option<Vec<f64>>
pub fn cost_bps(bid: Option<f64>, ask: Option<f64>, price: f64, p: &AnalysisParams) -> f64
pub fn estimate(m: &EdgeModel, x: &[f64], news: f64, cost_r: f64, now: DateTime<Utc>) -> EdgeEstimate
pub fn label_bracket(bars: &[Bar], i: usize, stop_mult: f64, target_mult: f64, flatten_idx: usize) -> Option<f64>  // gross R
```

`estimate` returns `confidence = 0.0` for every status except `Ok`. `DayContext` holds today's open, yesterday's close, daily ATR and 20-day trend (from the existing `1Day` bars, cached per symbol per day) and SPY's `mom_open`. Any missing input, non-finite value or schema mismatch returns `NoModel`. The module never panics and never guesses.

### Changes to existing files (2 hours)

| File | Change |
|---|---|
| `src/analysis.rs` | `analyze_with`: trim to finished bars, build `DayContext`, get the quote, call `edge::estimate`. `combine_with` takes `Option<EdgeEstimate>`. In edge mode: `recommendation` is BUY only if the rule in 2.9 passes, else HOLD; `confidence` is the estimate's. `fuse` stays for legacy mode and for the reason text. `position_size_with`: new `SizingMethod::Edge` arm; SELL sizing unchanged. |
| `src/technicals.rs` | No behaviour change. `score` stays as the legacy signal strength. |
| `src/params.rs` | New fields with bounds: `edge_mode` (`off` / `advise` / `enforce`), `min_edge_confidence` (0.50 to 0.99), `min_edge_r` (0 to 0.5), `kelly_fraction` (0 to 0.25), `slippage_bps` (0 to 20). `SizingMethod::Edge`. Presets per 2.11. `min_confidence` kept. |
| `src/autotrader.rs` | `blocked`: in `enforce`, BUY is blocked with new `SkipRule::NoEdge` (reason from the status, e.g. "no edge: expected −0.07R after costs") unless the estimate passes; SELL is exempt from the confidence gate; in edge mode the legacy SELL does not act on autopilot positions. `record_signal`: store the `edge` object and the feature vector in the event payload. Live mode forces `enforce`. |
| `src/signals.rs` | `SkipRule::NoEdge`; pass `edge` through to the chart signal as optional fields. |
| `src/market_feed.rs` | `adjustment=all` for analysis bars; expose bid/ask to the analysis. |
| `src/dividends.rs` | Unchanged; its signal is no longer an input to confidence in edge mode. |
| `src/journal.rs` | No schema change. New event kind `edge_outcome` (payload: signal id, gross R, net R, exit reason). A nightly task labels pending signals with `edge::label_bracket`. |
| `scripts/fit_news_weight.py` | Later: reads the journal, fits `w_news`, patches the model file. |
| UI and docs | Card text per 2.11; rules page per the preset table; `trading-rules.mdx`, `autopilot.mdx`. |

### Backward compatibility

- Every existing JSON key stays with its type: `recommendation`, `signal`, `confidence` (0..1), `quantity`, `primary_strategy`, `reason`, `all_signals`, `risk_parameters`, the journal's `confidence` column, chart signal `confidence`.
- Added keys only: `confidence_kind` (`"edge"` or `"legacy"`) and `edge` (`{status, p_win, p_breakeven, ev_r, ev_bps, ev_band_r, cost_bps, bucket_n, model_version}`). Old clients ignore them.
- `edge_mode: "off"` reproduces today's behaviour exactly, including the existing tests.

### Safe degradation

| Situation | Shown | Autopilot entries |
|---|---|---|
| Model `ok`, fresh, settings match | calibrated confidence | by the rule in 2.9 |
| Model `no_edge` | "No edge found" plus the measured EV | none |
| No file, unreadable, schema mismatch, missing feature | legacy score as "signal strength (not calibrated)" | none in `enforce` |
| Older than 45 days | same as no file, "model out of date" | none in `enforce` |
| Settings match no model (custom stop/target, other timeframe) | same, "no tested model for these settings" | none in `enforce` |
| Kill switch tripped | "paused: results below expectation" | none |

Rollout: ship with `advise` for paper and record modes for one to two weeks (computes, journals and labels everything, gates nothing) so live scoring can be compared with the backtest on the same days; then `enforce`. Live is `enforce` from the start.

### Tests to add

- `edge::label_bracket`: stop hit; target hit; both in one bar counts as stop; gap through the stop fills at the open; flatten exit; signal on the last allowed bar.
- **Parity:** a fixture of bars, the Python features, score and estimate written to JSON by the script; Rust must match to 1e-9 (same pattern as `technicals_reference.rs`).
- `estimate`: bucket boundaries; higher cost lowers confidence monotonically; statuses `NoEdge`, `Stale`, `Unsupported`, `NoModel` all give confidence 0; NaN feature gives `NoModel`; thin bucket equals the prior.
- `finished`: drops a forming bar, keeps a complete one.
- `autotrader`: `NoEdge` blocks a BUY in `enforce`; `advise` journals but does not block; a SELL is never blocked by confidence; live forces `enforce`; `edge_mode: off` leaves every current test green.
- Sizing: zero EV sizes zero; never above `kelly_fraction` × Kelly; never above the existing caps.
- Script self-test in CI: the random-walk run must end `no_edge` and the planted run must end `ok`.

---

## 5. Fitting and scoring in brief

The full runnable version is `fit_edge_sketch.py` (about 220 lines, numpy only).

```python
# ---- label one candidate (signal bar i, same day ends at flatten bar) ----
stop, target, risk = close[i] - S*atr[i], close[i] + T*atr[i], S*atr[i]
entry = open[i+1]
for j in bars from i+1 to the flatten bar:
    if low[j]  <= stop:   exit = min(stop, open[j]); break     # stop first if both touched
    if high[j] >= target: exit = target; break
else: exit = open[flatten bar]
gross_R = (exit - entry) / risk
cost_R  = cost_bps/1e4 * entry / risk
y       = (gross_R - cost_R) > 0

# ---- walk-forward, whole days, 1-day embargo ----
for each 21-day test block after the first 250 days:
    train = the 250 days before it, minus the last day
    z     = clip((X - mean_train) / sd_train, -3, 3)
    w     = ridge_logistic(z[train], y[train], lam)            # Newton steps
    score[test] = w0 + z[test] @ w

# ---- calibration table on the first 70% of out-of-fold days ----
for each score decile b:
    m, se = day_clustered_mean_and_se(gross_R in b)
p_win[b], m[b] = isotonic over buckets
mu[b]    = (m/se^2) / (1/tau^2 + 1/se^2)                       # tau = 0.05; prior only if n<200 or days<40
sigma[b] = (1/tau^2 + 1/se^2) ** -0.5

# ---- verdict on the last 30% (looked at once) ----
gated = trades with Phi((mu[b] - cost_R) / sigma[b]) >= 0.90 and mu[b] - cost_R >= min_edge_r
ok = n(gated) >= 200 and t_clustered(net_R[gated]) >= hurdle(trials) \
     and mean(net_R[gated] at 2x cost) > 0 and brier < brier_base and DSR >= 0.95 and stable
status = "ok" if ok else "no_edge"

# ---- scoring one live candidate (src/edge.rs) ----
z     = clip((x - model.mean) / model.sd, -3, 3)
s     = model.intercept + z @ model.coef + model.w_news * news
b     = first bucket with s <= score_max
ev    = b.gross_ev_r - cost_R
conf  = Phi(ev / b.ev_sd_r) if model.status == "ok" and fresh else 0
buy   = conf >= min_edge_confidence and ev >= min_edge_r
risk_frac = min(risk_cap, kelly_fraction * ev / model.r2_mean)
```
