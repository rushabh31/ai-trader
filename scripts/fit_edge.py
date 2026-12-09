#!/usr/bin/env python3
"""Fit the autopilot's edge model: a calibrated confidence that a BUY has positive expected
value after costs, for the bracket trade the autopilot actually places.

See docs/design/edge-confidence.md for the method. In short:

  label   triple barrier with the app's own exits: entry at the next 15-minute bar's open,
          stop STOP x ATR and target TARGET x ATR from the signal close (the stop counts first
          when one bar touches both), otherwise out at the 15:45 bar's open (pre-close flatten)
  model   ridge logistic regression on 8 scale-free features, walk-forward (250 days train,
          21 days test, 1-day embargo), then 10 calibration buckets whose average result is
          shrunk toward "no edge" (prior sd 0.05R) and needs 200 trades over 40 days to count
  verdict on the last 30% of out-of-sample days, looked at once: the trades the Balanced gate
          would take must make money after costs (day-clustered t above the multiple-testing
          hurdle), still make money at 2x costs, beat the base rate on Brier score and be
          positive in both halves. Anything else writes status "no_edge".

Data sources (regular-session bars only; extended hours are dropped):

  --minute-csv DIR     1-minute CSVs (histdata `YYYYMMDD HHMMSS;o;h;l;c;v` in fixed EST, or
                       Oanda `time,close,high,low,open,volume` in UTC), resampled to 15 minutes.
                       Repeat the flag for several instruments.
  --alpaca SYMBOLS     Alpaca market data (read-only; keys from ALPACA_API_KEY / ALPACA_SECRET_KEY
                       or ALPACA_KEY_ID / ALPACA_SECRET), 15-minute bars, split- and
                       dividend-adjusted, with --years of history. Cached under --cache.

  python3 scripts/fit_edge.py --alpaca AAPL,MSFT,NVDA,... --years 3 --out models/edge/edge-15Min-2x3.json
  python3 scripts/fit_edge.py --minute-csv data/spx --minute-csv data/nas100 --out /tmp/edge.json
  python3 scripts/fit_edge.py ... --parity src/edge_parity.json   # fixture for the Rust test

Needs numpy (and pandas for --minute-csv). The fitted model always gets written, whatever
the verdict: an honest "no_edge" file is a valid result.
"""
import argparse, datetime as dt, glob, json, math, os, sys, time, urllib.parse, urllib.request
from statistics import NormalDist
import numpy as np

SCHEMA = 1
BARS_PER_DAY = 26           # 9:30 to 16:00 in 15-minute bars
FLATTEN_BAR = 25            # out at the open of the 15:45 bar (flatten ~10 min before the close)
LAST_SIGNAL_BAR = 23        # signal bar closing at 15:30 at the latest (15-minute entry cutoff)
TREND_DAYS = 10
VOL_LOOKBACK = 100
FEATURES = ["rsi_c", "macd_h", "ema_d", "mom_open", "trend_d", "vol_regime", "gap", "t_left"]
PRIOR_SD_R = 0.05
MIN_BUCKET_N, MIN_BUCKET_DAYS = 200, 40
GATE = {"min_confidence": 0.90, "min_ev_r": 0.03}     # the Balanced gate the verdict is judged on


# ---------------------------------------------------------------- loading
class Series:
    """Regular-session 15-minute bars of one instrument, full sessions only."""
    def __init__(self, name, dates, o, h, l, c):
        self.name, self.dates = name, dates                   # dates: one per session
        self.o, self.h, self.l, self.c = (np.asarray(x, float) for x in (o, h, l, c))


def load_minute_csv(folder):
    import pandas as pd
    paths = sorted(glob.glob(os.path.join(folder, "**", "*.csv"), recursive=True))
    if not paths:
        sys.exit(f"no CSV files under {folder}")
    with open(paths[0]) as fh:
        oanda = fh.readline().startswith("time,")
    frames = []
    for p in paths:
        if oanda:
            frames.append(pd.read_csv(p).rename(columns={"time": "ts", "open": "o", "high": "h", "low": "l", "close": "c"}))
        else:
            frames.append(pd.read_csv(p, sep=";", header=None, names=["ts", "o", "h", "l", "c", "v"]))
    df = pd.concat(frames)
    if oanda:
        t = pd.to_datetime(df["ts"]).dt.tz_localize("UTC")
    else:  # histdata: Eastern Standard Time without daylight saving, i.e. fixed UTC-5
        t = (pd.to_datetime(df["ts"], format="%Y%m%d %H%M%S") + pd.Timedelta(hours=5)).dt.tz_localize("UTC")
    t = t.dt.tz_convert("America/New_York")
    df = df.set_index(pd.DatetimeIndex(t))[["o", "h", "l", "c"]].astype(float).sort_index()
    df = df[~df.index.duplicated()]
    mins = df.index.hour * 60 + df.index.minute
    df = df[(mins >= 570) & (mins < 960)]
    bars = df.resample("15min", label="left", closed="left").agg({"o": "first", "h": "max", "l": "min", "c": "last"}).dropna()
    return to_series(os.path.basename(folder.rstrip("/")), [(ts.date(), (ts.hour * 60 + ts.minute - 570) // 15, r.o, r.h, r.l, r.c)
                                                          for ts, r in bars.iterrows()])


def to_series(name, rows):
    """rows: (date, bar index in session, o, h, l, c), any order. Keeps full sessions only."""
    by_day = {}
    for d, b, o, h, l, c in rows:
        by_day.setdefault(d, {})[b] = (o, h, l, c)
    dates, O, H, L, C = [], [], [], [], []
    for d in sorted(by_day):
        day = by_day[d]
        if sorted(day) != list(range(BARS_PER_DAY)):
            continue
        dates.append(d)
        for b in range(BARS_PER_DAY):
            o, h, l, c = day[b]; O.append(o); H.append(h); L.append(l); C.append(c)
    return Series(name, dates, O, H, L, C)


def load_alpaca(symbol, years, cache):
    key = os.environ.get("ALPACA_API_KEY") or os.environ.get("ALPACA_KEY_ID")
    sec = os.environ.get("ALPACA_SECRET_KEY") or os.environ.get("ALPACA_SECRET")
    if not (key and sec):
        sys.exit("set ALPACA_API_KEY and ALPACA_SECRET_KEY (read-only market data is enough)")
    base = os.environ.get("ALPACA_DATA_BASE_URL", "https://data.alpaca.markets").rstrip("/")
    feed = os.environ.get("ALPACA_DATA_FEED", "iex")
    os.makedirs(cache, exist_ok=True)
    path = os.path.join(cache, f"{symbol}-15Min-{years}y-{feed}.json")
    if os.path.exists(path) and time.time() - os.path.getmtime(path) < 86400:
        raw = json.load(open(path))
    else:
        end = dt.datetime.now(dt.timezone.utc) - dt.timedelta(minutes=20)
        start = end - dt.timedelta(days=int(365.25 * years))
        raw, token = [], None
        while True:
            q = {"timeframe": "15Min", "start": start.strftime("%Y-%m-%dT%H:%M:%SZ"), "end": end.strftime("%Y-%m-%dT%H:%M:%SZ"),
                 "limit": "10000", "adjustment": "all", "feed": feed, "sort": "asc"}
            if token:
                q["page_token"] = token
            req = urllib.request.Request(f"{base}/v2/stocks/{symbol}/bars?{urllib.parse.urlencode(q)}",
                                         headers={"APCA-API-KEY-ID": key, "APCA-API-SECRET-KEY": sec})
            data = json.load(urllib.request.urlopen(req, timeout=60))
            raw += [[b["t"], b["o"], b["h"], b["l"], b["c"]] for b in data.get("bars") or []]
            token = data.get("next_page_token")
            if not token:
                break
            time.sleep(0.35)  # stay under the free plan's 200 requests a minute
        json.dump(raw, open(path, "w"))
    try:
        from zoneinfo import ZoneInfo
    except ImportError:
        sys.exit("Python 3.9+ needed (zoneinfo)")
    ny = ZoneInfo("America/New_York")
    rows = []
    for t, o, h, l, c in raw:
        ts = dt.datetime.fromisoformat(t.replace("Z", "+00:00")).astimezone(ny)
        m = ts.hour * 60 + ts.minute
        if 570 <= m < 960 and m % 15 == 0:
            rows.append((ts.date(), (m - 570) // 15, o, h, l, c))
    return to_series(symbol, rows)


# ---------------------------------------------------------------- indicators (technicals.rs)
def ema_series(x, n):
    """technicals::ema_series aligned to x: value at index i uses x[..=i]; NaN before n-1."""
    out = np.full(len(x), np.nan)
    if len(x) < n:
        return out
    k = 2 / (n + 1); out[n - 1] = np.mean(x[:n])
    for i in range(n, len(x)):
        out[i] = x[i] * k + out[i - 1] * (1 - k)
    return out


def wilder(x, n):
    """Wilder smoothing of x[1:] seeded with mean(x[1:n+1]) (as rsi() and atr() do)."""
    out = np.full(len(x), np.nan)
    if len(x) <= n:
        return out
    out[n] = np.mean(x[1:n + 1])
    for i in range(n + 1, len(x)):
        out[i] = (out[i - 1] * (n - 1) + x[i]) / n
    return out


def indicator_series(o, h, l, c):
    d = np.diff(c, prepend=c[0])
    ag, al = wilder(np.maximum(d, 0), 14), wilder(np.maximum(-d, 0), 14)
    with np.errstate(divide="ignore", invalid="ignore"):
        rsi = np.where(al == 0, np.where(ag > 0, 100.0, 50.0), 100 - 100 / (1 + ag / al))
    rsi[np.isnan(ag)] = np.nan
    pc = np.concatenate([[c[0]], c[:-1]])
    tr = np.maximum(h - l, np.maximum(np.abs(h - pc), np.abs(l - pc)))
    atr = wilder(tr, 14)
    macd = ema_series(c, 12) - ema_series(c, 26)
    sig = np.full(len(c), np.nan)
    if len(c) >= 26:
        sig[25:] = ema_series(macd[25:], 9)
    return rsi, atr, macd - sig, ema_series(c, 20)


def features_at(s, i, ind):
    """The feature vector at bar i (its close), or None. Mirrors src/edge.rs `features`."""
    rsi, atr, hist, e20 = ind
    day, b = divmod(i, BARS_PER_DAY)
    a = atr[i]
    if day <= TREND_DAYS or i < VOL_LOOKBACK + 15 or not (a > 0) or np.isnan(hist[i]) or np.isnan(rsi[i]) or np.isnan(e20[i]):
        return None
    day0 = day * BARS_PER_DAY
    closes = s.c[BARS_PER_DAY - 1::BARS_PER_DAY]                  # each session's last close
    prior = np.log(closes[day - TREND_DAYS - 1:day])              # TREND_DAYS + 1 closes before today
    rets = np.diff(prior)
    sd = rets.std()
    med = np.median(atr[i - VOL_LOOKBACK:i])
    if not (sd > 0 and med > 0):
        return None
    return [(rsi[i] - 50) / 20,
            hist[i] / a,
            (s.c[i] - e20[i]) / a,
            (s.c[i] - s.o[day0]) / (a * math.sqrt(b + 1)),
            (prior[-1] - prior[0]) / (sd * math.sqrt(TREND_DAYS)),
            math.log(a / med),
            (s.o[day0] - s.c[day0 - 1]) / (a * math.sqrt(BARS_PER_DAY)),
            (FLATTEN_BAR - b) / BARS_PER_DAY]


def label(s, i, atr_i, stop_mult, target_mult):
    """Gross result in R of the bracket from signal bar i, and how it ended."""
    day0 = (i // BARS_PER_DAY) * BARS_PER_DAY
    c = s.c[i]
    stop, target, risk = c - stop_mult * atr_i, c + target_mult * atr_i, stop_mult * atr_i
    entry = s.o[i + 1]
    for j in range(i + 1, day0 + FLATTEN_BAR):
        if s.l[j] <= stop:
            return (min(stop, s.o[j]) - entry) / risk, "stop"
        if s.h[j] >= target:
            return (max(target, s.o[j]) - entry) / risk, "target"
    return (s.o[day0 + FLATTEN_BAR] - entry) / risk, "flatten"


def build_rows(series, stop_mult, target_mult, day_index):
    rows = []
    for s in series:
        ind = indicator_series(s.o, s.h, s.l, s.c)
        for i in range(len(s.c)):
            day, b = divmod(i, BARS_PER_DAY)
            if b > LAST_SIGNAL_BAR - 1 or b % 2:                     # one candidate per 30 minutes
                continue
            x = features_at(s, i, ind)
            if x is None:
                continue
            gross, why = label(s, i, ind[1][i], stop_mult, target_mult)
            rows.append((day_index[s.dates[day]], gross, stop_mult * ind[1][i] / s.c[i] * 1e4, why, *x))
    if not rows:
        sys.exit("no candidate rows: not enough history")
    A = np.array([r[:3] + r[4:] for r in rows], float)
    return A[:, 0].astype(int), A[:, 1], A[:, 2], np.array([r[3] for r in rows]), A[:, 3:]


# ---------------------------------------------------------------- statistics
def day_clustered(r, day):
    if len(r) == 0:
        return float("nan"), float("nan"), 0
    days, inv = np.unique(day, return_inverse=True)
    s, k = np.bincount(inv, r), np.bincount(inv)
    m = r.mean(); D = len(days)
    se = math.sqrt(D / max(D - 1, 1) * ((s - m * k) ** 2).sum()) / len(r)
    return float(m), float(se), int(D)


def block_bootstrap_ci(r, day, draws=5000, seed=1):
    if len(r) == 0:
        return None
    rng = np.random.default_rng(seed)
    days, inv = np.unique(day, return_inverse=True)
    s, k = np.bincount(inv, r), np.bincount(inv)
    idx = rng.integers(0, len(days), (draws, len(days)))
    m = s[idx].sum(1) / k[idx].sum(1)
    return [round(float(np.quantile(m, 0.05)), 4), round(float(np.quantile(m, 0.95)), 4)]


def fit_logit(X, y, lam):
    w = np.zeros(X.shape[1]); P = np.eye(X.shape[1]) * lam; P[0, 0] = 0
    for _ in range(50):
        p = 1 / (1 + np.exp(-X @ w))
        step = np.linalg.solve(X.T @ (X * (p * (1 - p))[:, None]) + P, X.T @ (y - p) - P @ w)
        w += step
        if np.abs(step).max() < 1e-9:
            break
    return w


def design(F, mu, sd):
    return np.column_stack([np.ones(len(F)), ((F - mu) / sd).clip(-3, 3)])


def walk_forward(day, F, y, train_days, test_days, lam_frac, embargo=1):
    score = np.full(len(y), np.nan)
    start = day.min() + train_days
    while start <= day.max():
        tr = (day >= start - train_days) & (day < start - embargo)
        te = (day >= start) & (day < start + test_days)
        if tr.sum() > 200 and te.any():
            mu, sd = F[tr].mean(0), F[tr].std(0) + 1e-12
            score[te] = design(F[te], mu, sd) @ fit_logit(design(F[tr], mu, sd), y[tr], lam_frac * tr.sum())
        start += test_days
    return score


def pava(v, w):
    blocks = [[x, wt, 1] for x, wt in zip(v, w)]
    i = 0
    while i < len(blocks) - 1:
        if blocks[i][0] > blocks[i + 1][0] + 1e-12:
            a, b = blocks[i], blocks.pop(i + 1)
            blocks[i] = [(a[0] * a[1] + b[0] * b[1]) / (a[1] + b[1]), a[1] + b[1], a[2] + b[2]]
            i = max(i - 1, 0)
        else:
            i += 1
    return np.concatenate([[b[0]] * b[2] for b in blocks])


def phi(z):
    return 0.5 * (1 + math.erf(z / math.sqrt(2)))


def calibration_table(score, gross, y, day, n_buckets=10):
    edges = np.quantile(score, np.linspace(0, 1, n_buckets + 1)[1:-1])
    b = np.searchsorted(edges, score)
    stats = [day_clustered(gross[b == k], day[b == k]) + (int((b == k).sum()), float(y[b == k].mean())) for k in range(n_buckets)]
    n = np.array([s[3] for s in stats], float)
    ev_iso, p_iso = pava([s[0] for s in stats], n), pava([s[4] for s in stats], n)
    table = []
    for k, (m, se, D, nk, _) in enumerate(stats):
        thin = nk < MIN_BUCKET_N or D < MIN_BUCKET_DAYS or not se > 0
        prec = 1 / PRIOR_SD_R ** 2 + (0 if thin else 1 / se ** 2)
        post = (0 if thin else ev_iso[k] / se ** 2) / prec
        table.append({"score_max": round(float(edges[k]), 6) if k < n_buckets - 1 else None, "n": nk, "days": D,
                      "p_win": round(float(p_iso[k]), 4), "raw_gross_ev_r": round(m, 4), "raw_se_r": round(se, 4),
                      "gross_ev_r": round(float(post), 4), "ev_sd_r": round(float(prec ** -0.5), 4)})
    return table


def lookup(table, s):
    for row in table:
        if row["score_max"] is None or s <= row["score_max"]:
            return row


def estimate(model, x, cost_r):
    """What src/edge.rs `estimate` returns for one candidate (the parts the gate uses)."""
    z = np.clip((np.asarray(x) - model["mean"]) / model["sd"], -3, 3)
    s = model["intercept"] + float(z @ np.asarray(model["coef"]))
    row = lookup(model["buckets"], s)
    ev = row["gross_ev_r"] - cost_r
    return {"score": s, "p_win": row["p_win"], "ev_r": ev, "confidence": phi(ev / row["ev_sd_r"])}


# ---------------------------------------------------------------- main
def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--minute-csv", action="append", default=[])
    ap.add_argument("--alpaca", default="")
    ap.add_argument("--years", type=float, default=3.0)
    ap.add_argument("--cache", default=os.path.expanduser("~/.cache/ennead-edge"))
    ap.add_argument("--stop", type=float, default=2.0)
    ap.add_argument("--target", type=float, default=3.0)
    ap.add_argument("--cost-bps", type=float, default=6.0, help="reference round-trip cost for labels and the verdict")
    ap.add_argument("--train-days", type=int, default=250)
    ap.add_argument("--test-days", type=int, default=21)
    ap.add_argument("--lambda-frac", type=float, default=0.01, help="ridge penalty as a share of the training rows")
    ap.add_argument("--trials", type=int, default=1, help="specifications ever judged on this confirmation period")
    ap.add_argument("--data-note", default="", help="free text stored with the model (where the data came from)")
    ap.add_argument("--out", required=True)
    ap.add_argument("--parity", help="also write a Rust parity fixture here")
    a = ap.parse_args()

    series = [load_minute_csv(p) for p in a.minute_csv]
    series += [load_alpaca(sym.strip().upper(), a.years, a.cache) for sym in a.alpaca.split(",") if sym.strip()]
    if not series:
        sys.exit("give --minute-csv or --alpaca")
    all_dates = sorted({d for s in series for d in s.dates})
    day_index = {d: k for k, d in enumerate(all_dates)}
    day, gross, risk_bps, why, F = build_rows(series, a.stop, a.target, day_index)
    cost_r = a.cost_bps / risk_bps
    net = gross - cost_r
    y = (net > 0).astype(float)
    print(f"{len(series)} instruments, {len(all_dates)} sessions {all_dates[0]}..{all_dates[-1]}, {len(y)} candidates; "
          f"median stop {np.median(risk_bps):.0f} bps; cost {a.cost_bps} bps = {np.mean(cost_r):.3f}R")

    score = walk_forward(day, F, y, a.train_days, a.test_days, a.lambda_frac)
    oof = ~np.isnan(score)
    if oof.sum() < 1000:
        verdict, table, oos = "insufficient_data", [], {"reason": "fewer than 1,000 out-of-sample candidates"}
    else:
        cut = np.quantile(day[oof], 0.7)
        sel, conf = oof & (day <= cut), oof & (day > cut)
        table = calibration_table(score[sel], gross[sel], y[sel], day[sel])
        rows = [lookup(table, v) for v in score[conf]]
        ev = np.array([r["gross_ev_r"] for r in rows]) - cost_r[conf]
        cf = np.array([phi(e / r["ev_sd_r"]) for e, r in zip(ev, rows)])
        gate = (cf >= GATE["min_confidence"]) & (ev >= GATE["min_ev_r"])
        p_hat = np.array([r["p_win"] for r in rows])
        base = y[sel].mean()
        brier, brier0 = float(((p_hat - y[conf]) ** 2).mean()), float(((base - y[conf]) ** 2).mean())
        g_net, g_day = net[conf][gate], day[conf][gate]
        m, se, D = day_clustered(g_net, g_day)
        m2 = day_clustered(g_net - cost_r[conf][gate], g_day)[0]
        mid = np.median(day[conf])
        halves = [day_clustered(g_net[g_day <= mid], g_day[g_day <= mid])[0], day_clustered(g_net[g_day > mid], g_day[g_day > mid])[0]]
        hurdle = NormalDist().inv_cdf(1 - 0.025 / max(a.trials, 1))
        t = m / se if se > 0 else float("nan")
        checks = {"enough_trades": bool(len(g_net) >= 200 and D >= 40), "t_above_hurdle": bool(t >= hurdle),
                  "positive_at_2x_cost": bool(m2 > 0), "brier_beats_base_rate": bool(brier < brier0),
                  "positive_in_both_halves": bool(all(h > 0 for h in halves))}
        verdict = "ok" if all(checks.values()) else "no_edge"
        all_m, all_se, _ = day_clustered(net[conf], day[conf])
        oos = {"selection_days": int(len(np.unique(day[sel]))), "confirmation_days": int(len(np.unique(day[conf]))),
               "trials": a.trials, "t_hurdle": round(float(hurdle), 2), "gate": GATE,
               "gated_n": int(len(g_net)), "gated_days": D,
               "gated_ev_r": None if np.isnan(m) else round(m, 4), "gated_t": None if np.isnan(t) else round(float(t), 2),
               "gated_ev_r_2x_cost": None if np.isnan(m2) else round(float(m2), 4),
               "gated_ci90_r": block_bootstrap_ci(g_net, g_day),
               "brier": round(brier, 5), "brier_base": round(brier0, 5),
               "max_confidence": round(float(cf.max()), 4),
               "all_candidates_ev_r": round(all_m, 4), "all_candidates_t": round(all_m / all_se, 2), "checks": checks}
        print(json.dumps(oos, indent=1))
    # Shipped coefficients: the most recent training window.
    recent = day > day.max() - a.train_days
    mu, sd = F[recent].mean(0), F[recent].std(0) + 1e-12
    w = fit_logit(design(F[recent], mu, sd), y[recent], a.lambda_frac * recent.sum())
    win, loss = net[net > 0], -net[net <= 0]
    stamp = dt.datetime.now(dt.timezone.utc).replace(microsecond=0)
    model = {
        "schema": SCHEMA,
        "version": stamp.strftime("%Y%m%dT%H%M%SZ"),
        "status": verdict,
        "fitted_at": stamp.isoformat().replace("+00:00", "Z"),
        "trade": {"timeframe": "15Min", "stop_mult": a.stop, "target_mult": a.target, "flatten_bar": FLATTEN_BAR,
                  "last_signal_bar": LAST_SIGNAL_BAR},
        "training": {"from": str(all_dates[0]), "to": str(all_dates[-1]), "instruments": [s.name for s in series],
                     "sessions": len(all_dates), "rows": int(len(y)), "data_note": a.data_note,
                     "ref_cost_bps": a.cost_bps, "lambda_frac": a.lambda_frac,
                     "exits": {k: round(float(np.mean(why == k)), 3) for k in ("stop", "target", "flatten")}},
        "features": FEATURES,
        "mean": [round(float(v), 8) for v in mu], "sd": [round(float(v), 8) for v in sd],
        "intercept": round(float(w[0]), 8), "coef": [round(float(v), 8) for v in w[1:]],
        "buckets": table,
        "r2_mean": round(float(np.mean(net ** 2)), 4),
        "avg_win_r": round(float(win.mean()), 4) if len(win) else None,
        "avg_loss_r": round(float(loss.mean()), 4) if len(loss) else None,
        "oos": oos,
    }
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    with open(a.out, "w") as fh:
        json.dump(model, fh, indent=1)
        fh.write("\n")
    print(f"status {verdict}; wrote {a.out}")
    if a.parity:
        write_parity(series[0], model, a.parity)


def write_parity(s, model, path):
    """A window of bars as the app would see it (the last 400 regular-session bars ending at a
    candidate) with the features and estimate computed on that window alone."""
    n = 26 * 16
    i_end = len(s.c) - 1 - (BARS_PER_DAY - 9)        # a bar in the morning of the last session
    lo = i_end - n + 1
    lo -= lo % BARS_PER_DAY                           # window starts on a session's first bar
    w = Series(s.name, s.dates[lo // BARS_PER_DAY:], s.o[lo:i_end + 1], s.h[lo:i_end + 1], s.l[lo:i_end + 1], s.c[lo:i_end + 1])
    ind = indicator_series(w.o, w.h, w.l, w.c)
    x = features_at(w, len(w.c) - 1, ind)
    est = estimate(model, x, 0.1)
    from zoneinfo import ZoneInfo
    ny = ZoneInfo("America/New_York")
    def epoch(k):
        d = w.dates[k // BARS_PER_DAY]
        m = 570 + 15 * (k % BARS_PER_DAY)
        return int(dt.datetime(d.year, d.month, d.day, m // 60, m % 60, tzinfo=ny).timestamp())
    bars = [{"t": epoch(k), "b": k % BARS_PER_DAY, "o": float(w.o[k]), "h": float(w.h[k]),
             "l": float(w.l[k]), "c": float(w.c[k])} for k in range(len(w.c))]
    json.dump({"bars": bars, "features": x, "cost_r": 0.1, "estimate": est, "model": model}, open(path, "w"))
    print(f"parity fixture: {path} ({len(bars)} bars)")


if __name__ == "__main__":
    main()
