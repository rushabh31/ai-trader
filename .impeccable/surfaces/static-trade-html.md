---
version: 1
slug: "static-trade-html"
primary_target: "static/trade.html"
related_targets: ["static/agents.html","static/home.html"]
---

# Trade terminal (static/trade.html)

Mode: Operate. Audience: retail traders new to algorithmic trading, watching agents during market hours.
Job: see the live candles, see what each agent decided and why from pick to exit, and trade by hand.
Constraints: real data only outside demo; top-of-book quote only (no depth feed); Paper/Live always visible;
gain/loss with arrow and sign; ids and classes in the shipped page are added, never renamed.
Prototype: docs/design/v8/desk-mockup.html. Unresolved: default theme (light or dark); which flows feel clunky.

## Direction contract

THESIS: One terminal screen where the candlestick chart and the agent's decision journey are read together; it refuses the card dashboard with a greeting and big stat tiles.

OWN-WORLD: Category-standard trading terminal. Hairline-divided panels on a near-black (or white) ground, no shadows or card gaps; indigo for action and selection, green/red for direction with arrows, teal for Paper, amber only for Live; one sans with tabular figures and a mono for prices.

STORY: The trader sees price, sees each strategy's reading under the same time axis, picks a decision and follows it step by step (picked, read, scored, rules, sized, order, filled, holding, exit, scored at close), then acts from the ticket.

FIRST VIEWPORT: Top bar nav, no rail. Symbol strip with last price, bid/ask and account figures. Left and widest: candle chart with EMA/SMA, entry, stop and target zone, then strategy lanes and a tabbed positions/orders/history table. Middle: agent status and the decision journey. Right: top-of-book quote, order ticket with the Review button, news.

FORM: trading terminal, three columns. seed: none (pinned). User's words: "look at how robinhood, stripe, binance, etc are designed", "show the Agents journey for each trading decision it is making until exit, proper live candlechart with all our strategies ploted to show how agents are doing, order book, history orders, current portfoloio, news".

FINISH: unreviewed and undocumented is unfinished; this build ends with the finish review, the verdict, DESIGN.md, and every shipping raster carrying its provenance
