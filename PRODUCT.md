# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users
Retail traders who are new to algorithmic trading. They self-host the desk (or are invited onto one
by the owner), connect a paper broker account first, and watch AI agents trade on their behalf during
US market hours, sometimes trading by hand too. They need to understand what each agent did, why it
did it, and whether their limits held, without already knowing the vocabulary of brackets, stops and
sizing.

Secondary: the owner/admin who installs the binary and invites other people (`adt user add`, Admin page).

## Product Purpose
Ennead AI is a trading desk that runs on the user's own machine as one Rust binary (`adt`). AI agents
(a news bot, an autopilot, and Claude Code behind an order guard) propose or place orders inside
trading rules the user sets. Success means a new trader can see, at a glance, what the agents are
doing and why, trust that nothing exceeds their limits, and act (pause, stop, trade, change rules)
quickly.

Two web surfaces:
- **The desk** (`static/`, served by `adt desk`): Home, Trade (chart + order ticket), Portfolio, Agents,
  Settings, Admin, Login, Welcome (first-run flow). Same five main places on a phone.
- **The docs site** (`apps/docs`, Next.js + Fumadocs): a home/landing page and the documentation.

## Positioning
"AI agents trade your desk. Your limits decide." Self-hosted, one binary, paper by default; every
agent decision is recorded in a journal with its reason and scored against the close; rules live in
code and fail closed. Each user's keys, journal and portfolios are isolated, admins included.

## Operating Context
- Used during market hours on desktop/tablet next to a broker, and on a phone to check on agents.
- Keyboard command bar on tablet/desktop: `/` for symbols and commands (`NVDA AN`, `BUY 5 NVDA`,
  `RULES`), `?` for the list.
- Demo mode (`DESK_DEMO_MODE=true`) shows simulated prices and sample trades; screenshots in docs come
  from it via `scripts/shots.mjs`.
- Providers: Alpaca (paper or live), Typesafe/Jev, Anthropic, any OpenAI-compatible model, NewsAPI or
  Alpaca news, configured in Settings → Connections.

## Capabilities and Constraints
- Safety defaults must not change: Robinhood review-only, news bot off, autopilot reports only, Alpaca
  on paper. Live trading stays locked behind a typed LIVE confirmation with reasons shown.
- Paper vs Live must always be unmistakable; Live means real money.
- Gain/loss always carries an arrow and a sign, never colour alone; a colour-blind palette
  (`html[data-cb=on]`) must keep working.
- Light and dark themes; dark is the default (owner decision, 2026-12-09).
- Existing element ids and class names are relied on by page JS and scripts (`scripts/shots.mjs`,
  `scripts/test-chart-signals.mjs`, `scripts/smoke-v5.mjs`): add, don't rename or remove.
- Text never under 12px; touch targets at least 44px on phone.
- Plain HTML/CSS/JS served by the Rust binary (no frontend build step); charts by TradingView
  Lightweight Charts (vendored).
- Never render sample activity outside demo mode; real data only.

## Brand Commitments
- Name: "Ennead AI"; CLI `adt`.
- Logo and wordmark (user-approved, 2026-12-09): the "Nine" mark, nine cells with six lit as three
  rising bars, and a lowercase "ennead ai" wordmark with "ai" in the accent colour. Defined in
  `docs/design/v8/desk-mockup.html`; `static/img/logo.svg` still holds the old candle mark until the build.
- Voice: plain, short, factual English; says exactly what will and won't happen ("Nothing is sent
  until you confirm on the next step.").
- Required notice: educational software, trading involves risk of loss.
- Look (user-pinned, 2026-12-09): a real trading-app terminal in the school of Robinhood, Binance and
  Stripe. Candlestick chart first; dense, clear market information; their craft level is the bar.
  Earlier concept directions (Forecast, Cells, Pulse Catalog, Axis and others) were rejected.

## Evidence on Hand
- Demo-mode screenshots: `apps/docs/public/screenshots/` (labelled as not real results).
- Previous design specs: `docs/design/v5.md`, `v6.md`, `v7.md` and their reference files.
- No real performance results, testimonials, customers or user counts exist. Live trading has never
  been exercised against a real account. Do not fabricate any of these.

## Product Principles
1. **Explain every agent action.** Who acted, what they did, why, and what limit applied, always one
   glance or one tap away.
2. **Dense but legible.** Show more of the desk at once than a consumer app would, while teaching the
   newcomer in place (plain labels, inline explanations) rather than in separate help.
3. **Safety is visible, not buried.** Paper/Live, agent on/off and rule limits are always on screen.
4. **Fewer steps to the common act.** Trade, pause, stop, change a rule: each should be short and
   reversible until the final confirm.
5. **Honest numbers.** Demo is labelled, nothing is invented, signs and arrows accompany colour.

## Accessibility & Inclusion
WCAG AA contrast, colour-blind palette, keyboard access including the command bar, 12px text floor,
44px phone targets, reduced-motion respected.
