# Where this build differs from the spec

The spec is detailed, but some parts are ambiguous, some are later milestones, and some scale
targets cannot be shown on one home server. Each item says what this release does and why.

## Choices made where the spec was ambiguous

1. **Max-hold exit timing.** The spec exits at the close of session 10. This release sends a
   market order at the next session's open after the trigger, because the simulated venue and the
   daily feed only confirm closes after the bell. The exit is one session later than specified.
2. **Run idempotency scope.** Run admission is idempotent per (account, mode, key), not per actor,
   so two people replaying the same key on one account get the same run. Other commands are
   scoped by actor, account, mode, operation and key.
3. **Unknown orders.** An order whose submission was never confirmed stays `unknown` and is
   reconciled. If the venue still has no record of it after a two-minute grace, it is closed
   without a resubmit, and an alert is raised. The spec does not say how long to wait.
4. **Half-day sessions.** The scheduler runs the daily scan at `scan_time_et` (16:20 ET) on every
   session, including early closes, rather than a fixed delay after each close.
5. **Kill switch.** It blocks new entries and cancels working entry orders. Protective exits keep
   running, since stopping them would add risk.
6. **Model output.** Model roles can only hold or veto a deterministic proposal. They never set
   a price, size or limit.

## Simplified in this release

7. **Alpaca order updates** are read by REST polling, not the `trade_updates` stream.
8. **Alpaca fees** are recorded as zero. Regulatory pass-through fees are not modelled.
9. **The chart gateway polls** the event table (every 0.2 s) rather than using LISTEN/NOTIFY or a
   log such as Kafka.
10. **Quotes on the stream are synthetic.** The gateway's quote source is a seeded random walk.
    The Alpaca quote provider is used by the risk checks but is not yet wired into the stream.
11. **Signing key.** Risk authorizations are signed with an HMAC key read from
    `HARNESS_SIGNING_KEY_FILE`. Without one, each process uses a random key, so authorizations
    from another process fail verification. That fails safe but means a real deploy must mount
    the key (the compose `init` step makes one).
12. **Evals and backtests.** Arm comparison and the walk-forward backtest are scaffolding. The
    fixture tape is synthetic and not enough to judge a strategy.
13. **No Docker image has been built here.** The compose file validates, but the build machine
    had no Docker daemon.

## Out of reach on a home server

14. **Sockets per pod.** The spec targets 15,000 sockets per gateway pod. One Python process on 4
    shared vCPUs held 5,000 sockets with no leaks, but connect p99 reached 11.8 s and quotes were
    throttled to every 2 s. The planned path is the Go relay the stack notes describe, measured
    before any claim.
15. **100M+ users.** The design keeps the expensive work shared: each analysis is computed once per
    (feed, instrument, interval, price basis, strategy, snapshot, schema) and streamed to every
    authorized viewer, while only private overlays and risk are computed per account. In the test
    run, 6,000 chart subscriptions caused 15 computations. Reaching that user count still needs
    many cells, a partitioned event log, a CDN or edge fan-out for shared topics and regional
    Postgres. None of that can be shown or load-tested on one NAS.
16. **Cell certification.** The spec asks for a certified cell before scale claims. This release
    has a single cell (`cell-1`) and a single-host benchmark only.

## Not built yet (later milestones)

17. Live trading, IBKR and Robinhood adapters beyond disabled stubs. They need a linked account
    and the owner's approval.
18. The Go streaming relay.
19. The dashboard UI. A typed TypeScript client is in `clients/desk-ts` for it to use.
