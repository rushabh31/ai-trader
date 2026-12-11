<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/banner-light.svg">
  <img src="assets/banner-light.svg" alt="Ennead AI: AI agents trade your desk, your limits decide, paper trading by default" width="1000">
</picture>

### Ennead AI: AI agents trade your desk. Your limits decide.

**[Website](https://rushabh.info/ennead.ai/)** · **[Docs](https://rushabh.info/ennead.ai/docs/)** · **[Contributing](CONTRIBUTING.md)**

<p>
  <img alt="Rust" src="https://img.shields.io/badge/Rust-one_binary-B7410E?logo=rust&logoColor=white">
  <img alt="Alpaca" src="https://img.shields.io/badge/Alpaca-paper_%26_live-FFCD00">
  <img alt="Claude Code" src="https://img.shields.io/badge/Claude_Code-order_guard-5B45E0">
  <img alt="Paper by default" src="https://img.shields.io/badge/trading-paper_by_default-17A672">
  <a href="LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/license-MIT-5B45E0"></a>
</p>

</div>

---

> **Educational software.** Trading involves risk of loss. You are responsible for every order placed
> from your account.

## What it is

Ennead AI is a trading desk that runs on your own machine. It is one Rust binary; its command is
`adt`.

- **A news bot** that judges each Alpaca headline with a model (TypeSafe's Jev by default) and, if
  rules in code pass, places a bracket order with no approval step.
- **An autopilot** that combines technicals, news sentiment and dividends on a timer, inside the
  trading rules you set (or a Conservative, Balanced or Aggressive preset).
- **An order guard** for Claude Code that checks every Robinhood order and fails closed.
- **A live desk** (Home, Chart, Agents, Orders, Settings; the same five places on a phone) to
  watch, pause and stop the agents, and to trade yourself.
- **Readable chart signals**: every buy and sell an agent placed or only suggested, with the reason,
  the stop and target, and the P&L from entry to exit.
- **Your choice of providers**: connect Alpaca (paper or live), Typesafe, Anthropic (Claude) or any
  OpenAI-compatible model, and NewsAPI or Alpaca news, in Settings, with a fallback order for models.
- **A trade journal** that records every decision and scores it against the close.
- **Accounts** for the people you invite: each signs in and has their own journal, portfolios,
  autopilot and broker keys. Nobody, admins included, sees anyone else's.

Out of the box **nothing places an order**: Robinhood is review-only, the news bot is off, the
autopilot only reports, and Alpaca points at the paper account.

## See it

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/docs/public/screenshots/home-d-dark.png">
  <img src="apps/docs/public/screenshots/home-d-light.png" alt="Home: account, agents, latest signals, positions and watchlist" width="1000">
</picture>

<sub>Home in demo mode with sample trades. The figures are not real results.</sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/docs/public/screenshots/chart-d-dark.png">
  <img src="apps/docs/public/screenshots/chart-d-light.png" alt="The Chart: candles with the agents' signals, a selected signal and the order ticket" width="1000">
</picture>

<sub>The Chart with the signals overlay, in demo mode with simulated quotes.</sub>

<img src="apps/docs/public/screenshots/home-m-light.png" alt="Home on a phone, with the bottom tab bar" width="300">

<sub>The same desk on a phone.</sub>

</div>

## Quickstart

You need a recent [Rust toolchain](https://rustup.rs) and a C compiler.

```bash
git clone https://github.com/rushabh31/ennead.ai.git
cd ennead.ai
cargo build --release
export PATH="$PWD/target/release:$PATH"

# Demo: simulated market, no keys. /dev/null stands in for .env, so nothing of yours is read.
export ADT_ENV_FILE=/dev/null TRADER_JOURNAL_PATH=/tmp/adt-demo/journal.db
adt user add yourname                      # the first account is the owner; asks for a password
DESK_DEMO_MODE=true DESK_START_NEWSBOT=false adt desk
```

Open http://127.0.0.1:8000/ and sign in. The desk always asks for a password, also on your own
machine. A short welcome flow then helps you connect a broker, pick a model and choose your risk;
every step can be skipped. Add other people with `adt user add <name> --role trader` or the Admin
page; they connect their own keys in Settings → Connections. See the
[quickstart](https://rushabh.info/ennead.ai/docs/getting-started/quickstart/) for paper keys.

On tablets and desktops, press `/` to type a symbol or a command (`NVDA AN`, `BUY 5 NVDA`, `RULES`)
and `?` for the list. Old links still work: `/desk` opens Home and `/account` opens Settings.

Keys saved in Settings are encrypted with a master key. With none set, the desk creates `master.key`
(mode 0600) next to `auth.db`. `adt db backup` does not copy it, so keep a copy of your own. Docker
uses the `adt_master_key` secret file instead. A key saved in Settings wins over the same key in
`.env`.

## Your own strategies

Write a strategy as a short [Rhai](https://rhai.rs) script, or copy one of the five starter
templates (EMA cross, RSI mean reversion, Donchian breakout, MACD momentum, VWAP reversion). A
script reads one symbol's bars and votes buy, sell or hold. It can suggest its own stop and target,
held inside the bounds your trading rules allow. It cannot place an order, choose a size, or reach
files, the network or the clock.

```rust
let fast = param("fast", 9, 2, 50);
let slow = param("slow", 21, 5, 200);

fn signal() {
    if ema(fast) > ema(slow) && ema(fast, 1) <= ema(slow, 1) {
        return buy(0.7, "fast EMA crossed above slow", #{ stop: lowest(10), target: close() + 3.0 * atr(14) });
    }
    hold()
}
```

Test it on past prices in the Backtest tab, then adopt it. The autopilot weighs every adopted
strategy by how right it has been, discounts the ones that overlap, and combines them with its
built-in voices into one win chance. Each decision shows what moved the score. Adopting a strategy
never changes a trading mode, and with none adopted the autopilot works as before.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/docs/public/screenshots/backtest-d-dark.png">
  <img src="apps/docs/public/screenshots/backtest-d-light.png" alt="The Backtest tab: the strategy library, the run form and a finished run" width="1000">
</picture>

<img src="apps/docs/public/screenshots/backtest-score-d-light.png" alt="What moved the score for one trade: the base rate, each voice's vote and the win chance" width="1000">

| Page | Contents |
|---|---|
| [Writing a strategy](https://rushabh.info/ennead.ai/docs/strategies/writing/) | The script contract, the functions a script can call, `param`, votes |
| [Stops and targets](https://rushabh.info/ennead.ai/docs/strategies/levels/) | The checks on a strategy's levels, and whose levels win in a set |
| [Starter templates](https://rushabh.info/ennead.ai/docs/strategies/templates/) | The five ready strategies |
| [Backtesting](https://rushabh.info/ennead.ai/docs/strategies/backtest/) | The Backtest tab and how to read a result |
| [Importing Pine Script](https://rushabh.info/ennead.ai/docs/strategies/pine-import/) | Translating a TradingView script with your connected model |
| [Adopting](https://rushabh.info/ennead.ai/docs/strategies/adopting/) and [the score](https://rushabh.info/ennead.ai/docs/strategies/score/) | What adopting changes, and how the votes become one number |

A backtest is not a promise, and nothing here is financial advice.

## How it fits together

```
you ──► Claude Code ──► Robinhood MCP tools (quotes, account, orders)
             │               ▲
             │               └── order guard hook ─► adt guard   (before every order; fails closed)
             └──► adt scan / news / sizing / journal

Alpaca news ──► news bot ──► Jev (or your chosen model) ──► rules in code ──► bracket order or signal
timer ───────► autopilot ──► technicals + sentiment + dividend ──► your rules ──► order or signal

browser ─────► adt desk ──────► Home, Chart, Agents, Orders, Settings: everything above, live
```

## Documentation

| Page | Contents |
|---|---|
| [Quickstart](https://rushabh.info/ennead.ai/docs/getting-started/quickstart/) | Build, demo mode, paper keys |
| [Configuration](https://rushabh.info/ennead.ai/docs/getting-started/configuration/) | Every setting and its default |
| [Agents](https://rushabh.info/ennead.ai/docs/agents/) | News bot, autopilot, Claude's scheduled runs |
| [Strategies](https://rushabh.info/ennead.ai/docs/strategies/) | Writing strategies in Rhai, stops and targets, templates, backtesting, Pine import, adopting, the score |
| [Desk](https://rushabh.info/ennead.ai/docs/desk/) | The five places, reading chart signals, commands, booked-profit rules |
| [Accounts](https://rushabh.info/ennead.ai/docs/accounts/) | Welcome flow, connections and models, trading rules, users, security and backups |
| [Safety](https://rushabh.info/ennead.ai/docs/safety/) | Defaults, order guard, real money |
| [Operations](https://rushabh.info/ennead.ai/docs/operations/) | Paper automation, services, troubleshooting |
| [Reference](https://rushabh.info/ennead.ai/docs/reference/cli/) | Commands, API, architecture |

The sources are in [apps/docs/content/docs](apps/docs/content/docs). Running it in Docker:
[deploy/README.md](deploy/README.md).

## Development

```bash
cargo test                                   # unit, route and isolation tests
node scripts/smoke-multiuser.mjs 8930        # end-to-end: two users, isolation, CSRF, logout
cd apps/docs && pnpm install && pnpm dev     # the docs site
```

The previous Python version is in the git history before the Rust rewrite.

## Credits

Based on [Ap6pack/ai-day-trader-agent](https://github.com/Ap6pack/ai-day-trader-agent), rewritten in
Rust. MIT licensed; [LICENSE](LICENSE) keeps the original copyright notice. The interface follows the
Ennead design system (its earlier standalone repo is gone). Charts are drawn with
[TradingView](https://www.tradingview.com/) Lightweight Charts™ (Apache 2.0).

## Disclaimer

Educational software, not investment advice. Live trading has never been exercised against a real
account.
