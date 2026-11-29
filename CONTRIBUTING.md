# Contributing

Thanks for helping. A few ground rules keep the desk safe:

- **Paper first.** Changes must not enable live trading, add a way to arm a live account, or let a
  model set prices, sizes or limits.
- **No secrets in code, tests or logs.** Read keys from `*_FILE` paths or the environment.
- **Tests with every change.** `python -m pytest` must pass against a disposable database (see
  [docs/development.md](docs/development.md)). Money paths (risk, dispatcher, journal,
  reconciliation) need a test for the failure case, not just the happy path.
- **Keep services independent.** A new feature belongs to one service; shared code goes in
  `harness.common` or `harness.contracts`.

## Workflow

1. Open an issue first for anything larger than a fix, so we can agree on the shape.
2. Branch from `main`, keep commits focused, and describe the before and after in the pull request.
3. Update the docs in `docs/` when behaviour or configuration changes.

## Style

Python 3.11+, type hints, small functions, plain names. The dashboard is one dependency-free HTML
file; keep it that way unless there is a strong reason.
