//! Cross-user isolation matrix, session/CSRF/lockout and live-gate tests (design section 11,
//! plus Amendment 2: user A cannot list, verify, use or delete user B's connections, and a
//! ciphertext copied to another user, provider or env fails to decrypt).
//!
//! Owner: workstream E.
//!
//! Every test drives the whole HTTP stack (`harness::app`, the one place that names the
//! desk router) with `tower::ServiceExt::oneshot`, in a temp directory, with
//! `AuthConfig::for_tests()`, an injected master key and a `testutil::FakeBroker` per user.
//! The process environment is set once per test through `alpaca::tests::with_env`, so the
//! owner's journal and every `users/<dir>/journal.db` land in the temp directory; the
//! harness asserts that before a test body runs.
//!
//! Files: `harness` (world, requests, broker fakes), `matrix` (desk routes, user A vs user
//! B), `sessions` (sessions, CSRF, lockout, roles, owner protections, headers),
//! `connections` (Settings -> Connections and the ciphertext copy), `live_gates` (live
//! truth table and order gates), `websocket` (sockets on a real listener).
//!
//! v5 (docs/design/v5.md 7.4 stream H): `v5_guards` (session, CSRF, roles and pages for every
//! new route), `selection`, `trade_params`, `onboarding`, `signals` (user A against user B on
//! each new route, 422 field errors, audit), `providers` (model keys never leave the server,
//! internal base URLs refused at the route, sharing never exposes the owner's own keys), and
//! v5 additions in `live_gates` (user rules only tighten) and `websocket` (`settings_changed`
//! reaches only its own user). Tests that need another stream's code carry
//! `#[ignore = "needs merge: <letters>"]`; the integrator removes the attribute after merging.

mod connections;
mod harness;
mod live_gates;
mod matrix;
mod onboarding;
mod providers;
mod selection;
mod sessions;
mod signals;
mod trade_params;
mod v5_guards;
mod websocket;
