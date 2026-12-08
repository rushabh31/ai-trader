# v5 contract: JSON shapes

The JSON of the new and extended routes in one place, with example payloads (from `v5.md` sections 2.9, 3.7 and 4.5, plus the decisions in "Phase 0 contract notes" at the end of `v5.md`). The Rust types are in `src/vault/mod.rs`, `src/judge/mod.rs`, `src/signals.rs` and `src/params.rs`. The client calls are in `static/js/desk-api.js`. Where this file and the code differ, the code wins. Report the difference to the integrator.

Every route below needs the session cookie. Writes also need `X-CSRF-Token` and a matching Origin, and a trader or admin role (a viewer gets 403), unless the route says otherwise.

## Errors

Every error body is `{"detail": "...", "code": "..."}`. The v5 codes:

| Status | `code` | Extra fields | When |
|---|---|---|---|
| 401 | `auth_required` | | no session |
| 403 | `forbidden` / `csrf` | | viewer write / CSRF or Origin |
| 409 | `conflict` | | stale `version` (trade params) |
| 422 | `invalid` | `field` (string or null) | a value out of range or not allowed |
| 429 | `rate_limited` | `Retry-After` header | `PUT` and `verify` 10/min, `selection/test` 6/min |
| 501 | `not_implemented` | | Phase 0 stub, until the owning stream lands |
| 503 | `unavailable` | | no master key |

```json
{"detail": "min_confidence must be between 0.2 and 0.95", "code": "invalid", "field": "min_confidence"}
```

In JavaScript, a rejected `API.*` promise carries `err.status`, `err.code`, `err.field`, `err.body` and `err.retryAfter`.

## Connections (section 2.9, extended)

`GET /api/account/connections`

```json
{
  "providers": [
    {"provider": "alpaca", "env": "paper", "label": "Alpaca paper", "kind": "trading", "models": [], "help_url": "https://app.alpaca.markets/signup",
     "fields": [{"name": "key_id", "label": "API key ID", "secret": true, "required": true, "placeholder": null, "default": null},
                {"name": "secret", "label": "Secret key", "secret": true, "required": true, "placeholder": null, "default": null}]},
    {"provider": "anthropic", "env": "default", "label": "Anthropic (Claude)", "kind": "model",
     "models": ["claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5"], "help_url": "https://console.anthropic.com/settings/keys",
     "fields": [{"name": "api_key", "label": "API key", "secret": true, "required": true, "placeholder": null, "default": null},
                {"name": "model", "label": "Model (optional)", "secret": false, "required": false, "placeholder": "claude-haiku-5-5", "default": "claude-haiku-5-5"}]}
  ],
  "connections": [
    {"provider": "anthropic", "env": "default", "key_hint": "ABCD", "extra": {"model": "claude-haiku-5-5"},
     "verified_at": "2026-12-08T14:02:11.000Z", "updated_at": "2026-12-08T14:02:11.000Z", "source": "vault", "models": ["claude-haiku-5-5"]}
  ],
  "managed_by_env": true,
  "master_key_configured": true,
  "demo_mode": false,
  "live_allowed": {"server": false},
  "active_env": "paper",
  "live_limits": {"server": {"max_order_usd": 500.0, "max_orders_per_day": 3, "max_daily_loss_usd": 200.0}, "user": null, "effective": {"max_order_usd": 500.0, "max_orders_per_day": 3, "max_daily_loss_usd": 200.0}},
  "selection": {"...": "the GET /api/account/selection answer"}
}
```

- `providers` has 6 cards: `alpaca/paper`, `alpaca/live`, `model`, `newsapi`, `anthropic`, `openai`, in that order. These are the 5 providers of `Provider::ALL`.
- Per connection, `source` is `"vault" | "env" | "shared"` (`vault::ConnectionSource`). Env-sourced slots appear with `key_hint` empty and `extra` `{}`.
- `managed_by_env` now means "this user has an env fallback".
- `PUT /api/account/connections/:provider/:env` accepts `anthropic/default` and `openai/default`, and the owner may now write. The `POST .../verify` and `DELETE` routes are unchanged.

## Selection (section 2.9)

`GET /api/account/selection`, also `API.selection()`:

```json
{
  "active_account": "alpaca/paper",
  "judge_chain": [
    {"provider": "anthropic", "model": "claude-haiku-5-5", "connected": true, "source": "vault"},
    {"provider": "model", "model": "jev-latest", "connected": true, "source": "env"}
  ],
  "automatic": false,
  "news_sources": ["alpaca_news", "newsapi"],
  "newsbot_allow_any_model": false
}
```

With `automatic: true`, the stored chain is empty. `judge_chain` then lists what the automatic rule resolves to: every connected model provider in catalogue order.

`PUT /api/account/selection`, also `API.setSelection(patch)`. Each key is optional:

```json
{"judge_chain": [{"provider": "anthropic", "model": "claude-sonnet-5-5"}], "news_sources": ["alpaca_news"], "newsbot_allow_any_model": false}
```

The answer is the new selection, in the GET shape. A 422 names one of these fields:

- `judge_chain`: more than 3 entries, a duplicate, or a non-model provider.
- `judge_chain[i].model`: a bad model id.
- `news_sources`: empty or unknown.

`POST /api/account/selection/test`, also `API.testSelection(symbol)`. The body `{"symbol": "NVDA"}` is optional.

```json
{"results": [
  {"provider": "anthropic", "model": "claude-haiku-5-5", "ok": true, "latency_ms": 1412,
   "judgment": {"headline": "...", "relevance": 0.93, "direction": 0.41, "direction_confidence": 0.6, "p_bearish": 0.05, "p_bullish": 0.8,
                "materiality": 0.63, "event_type": "earnings", "event_confidence": 0.8}, "error": null},
  {"provider": "model", "model": "jev-latest", "ok": false, "latency_ms": 5003, "judgment": null, "error": "Typesafe (Jev) timed out"}
]}
```

## Onboarding (section 2.9)

`GET /api/account/onboarding`, also `API.onboarding()`:

```json
{"done": false, "steps": {"broker": true, "model": false, "risk": false}, "master_key_configured": true, "demo": true}
```

`POST /api/account/onboarding/complete`, also `API.completeOnboarding()`, answers 204. A viewer may call it too.

## Trading rules (section 4.5)

`GET /api/account/trade-params`, also `API.tradeParams()`. Abridged: `params` and `defaults` carry every field of `params::TradeParams`, and `bounds` has one entry per field.

```json
{
  "params": {"min_confidence": 0.65, "max_trades_per_day": 3, "max_open_positions": 3, "sizing_method": "risk_based", "risk_per_trade_pct": 0.25, "mode": "signals", "...": "..."},
  "overrides": {"min_confidence": 0.65, "max_trades_per_day": 3, "max_open_positions": 3, "sizing_method": "risk_based", "risk_per_trade_pct": 0.25},
  "defaults": {"min_confidence": 0.5, "max_trades_per_day": 5, "max_open_positions": null, "sizing_method": "confidence", "...": "..."},
  "bounds": {
    "min_confidence": {"section": "when", "unit": "fraction", "min": 0.2, "max": 0.95, "step": 0.01, "nullable": false, "choices": [], "max_items": null, "owner_only": false, "locked": false},
    "max_open_positions": {"section": "when", "unit": "count", "min": 1.0, "max": 50.0, "step": 1.0, "nullable": true, "choices": [], "max_items": null, "owner_only": false, "locked": false},
    "sizing_method": {"section": "size", "unit": "choice", "min": null, "max": null, "step": null, "nullable": false, "choices": ["confidence", "fixed_usd", "pct_equity", "risk_based"], "max_items": null, "owner_only": false, "locked": false},
    "portfolio": {"section": "run", "unit": "choice", "choices": ["default", "swing"], "...": "..."}
  },
  "presets": {"conservative": {"min_confidence": 0.65, "...": "..."}, "balanced": {"...": "..."}, "aggressive": {"...": "..."}},
  "preset": "conservative",
  "effective_live": {"max_position_usd": 500.0, "max_trades_per_day": 3},
  "ceilings": {"max_order_usd": 500, "max_orders_per_day": 3, "max_daily_loss_usd": 200},
  "version": 7,
  "autopilot_running": false,
  "is_owner": false
}
```

- **Sections:** `when`, `size`, `exits`, `universe`, `run`, `newsbot`.
- **Units:** `fraction` (0 to 1), `percent` (0 to 100), `usd`, `count`, `minutes`, `seconds`, `multiplier`, `choice`, `symbols`, `flag`.
- **Owner-only fields:** `nb_*`, marked `owner_only: true`. Other users never see them in `params`.
- **Version:** `version` is 0 when the user has no stored row.

`PUT /api/account/trade-params`, also `API.saveTradeParams(version, overrides, preset)`:

```json
{"version": 7, "overrides": {"min_confidence": 0.7, "max_open_positions": null}, "preset": null}
```

- `null` returns a field to the server default.
- The answer has the same shape as GET, with `version` bumped.
- 409 means the `version` is stale.
- 422 comes back with `field`.

`DELETE /api/account/trade-params`, also `API.resetTradeParams()`, removes every override. The answer has the same shape as GET.

## Chart signals (section 3.7)

`GET /api/desk/agents/:symbol?timeframe=&limit=`, also `API.signals(sym, tf)` (the older `API.getAgentView` is the same call). Every existing field stays, including `bars` and the legacy `markers`. Three keys are added:

```json
{
  "signals": [{
    "id": "ap-o-9f2c11aa", "time": 1796690064, "agent": "autopilot", "side": "buy", "status": "filled", "placed": true,
    "skip_reason": null, "skip_rule": null, "mode": "paper", "confidence": 0.72, "qty": 12, "price": 120.38,
    "fill_price": 120.41, "fill_time": 1796690066, "stop": 118.2, "target": 122.6, "risk_reward": 2.0, "risk_usd": 26.52,
    "strategy": "technical",
    "reasons": [{"name": "technical", "signal": "BUY", "strength": 0.62, "text": "RSI 44 low, MACD above signal"}],
    "headline": null, "judge": null, "order_id": "9f2c11aa-...", "trade_id": "t-31",
    "text": "AUTO paper BUY 12 NVDA order 9f2c11aa"
  }, {
    "id": "ap-s-412", "time": 1796692000, "agent": "autopilot", "side": "buy", "status": "skipped", "placed": false,
    "skip_reason": "confidence 40% is under your 50% minimum", "skip_rule": "min_confidence", "mode": "paper", "confidence": 0.4,
    "qty": 0, "price": 121.0, "fill_price": null, "fill_time": null, "stop": 119.1, "target": 123.9, "risk_reward": 1.5, "risk_usd": null,
    "strategy": "technical", "reasons": [], "headline": null, "judge": null, "order_id": null, "trade_id": null, "text": "..."
  }],
  "trades": [{
    "id": "t-31", "agent": "autopilot", "qty": 12,
    "entry": {"time": 1796690066, "price": 120.41, "signal_id": "ap-o-9f2c11aa"},
    "exit": {"time": 1796691020, "price": 121.62, "signal_id": "ap-o-a81d", "reason": "target"},
    "open": false, "pnl": 14.52, "pnl_pct": 1.0, "stop": 118.2, "target": 122.6
  }],
  "levels": {"entry": 120.41, "stop": 118.2, "target": 122.6, "qty": 12}
}
```

| Field | Values |
|---|---|
| `agent` | `autopilot`, `newsbot`, `desk`, `claude`, `simulation` |
| Id prefix | `ap`, `nb`, `dk`, `cl`, `sim` |
| `status` | `signal_only`, `skipped`, `working`, `partially_filled`, `filled`, `canceled`, `failed` |
| `skip_rule` | `min_confidence`, `max_trades_per_day`, `cooldown`, `min_price`, `market_closed`, `entry_window`, `max_open_positions`, `max_position_usd`, `max_symbol_pct`, `allowed_symbols`, `blocked_symbols`, `quantity_zero`, `live_limit`, `signals_mode` |
| `mode` | `signals`, `record`, `paper`, `live` |
| `exit.reason` | `target`, `stop`, `close`, `signal`, `manual` |
| `judge` | `{"provider", "model"}` or null |

`levels` is null when nothing is held.

### Journal event `autopilot_signal` (B writes, C reads)

`signals::SIGNAL_EVENT` is `"autopilot_signal"`. The payload is `signals::AutopilotSignalPayload`:

```json
{"recommendation": "BUY", "confidence": 0.4, "quantity": 0, "price": 121.0, "risk_parameters": {"stop_loss": 119.1, "take_profit": 123.9},
 "all_signals": {"technical": {}, "sentiment": {}, "dividend": {}}, "primary_strategy": "technical", "mode": "paper",
 "placed": false, "skip_reason": "confidence 40% is under your 50% minimum", "skip_rule": "min_confidence", "order_id": null, "signal_id": "ap-s-412"}
```

## Socket events (new and changed)

| `type` | `data` | Sent when |
|---|---|---|
| `settings_changed` | `{"what": "trade_params"}` or `{"what": "selection"}` | a user's rules or selection changed. Other tabs reload the form and the Home rule summary. |
| `order_submitted`, `order_skipped`, `decision` | today's fields plus `signal_id` | as today (C adds `signal_id`) |
