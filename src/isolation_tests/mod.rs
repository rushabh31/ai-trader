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
//! Tests that need another workstream's code carry `#[ignore = "needs merge: <letters>"]`.
//! The integrator removes the attribute once those branches are merged (see the report and
//! `harness::app`).
//!
//! Files: `harness` (world, requests, broker fakes), `matrix` (desk routes, user A vs user
//! B), `sessions` (sessions, CSRF, lockout, roles, owner protections, headers),
//! `connections` (Settings -> Connections and the ciphertext copy), `live_gates` (live
//! truth table and order gates), `websocket` (sockets on a real listener).

mod connections;
mod harness;
mod live_gates;
mod matrix;
mod sessions;
mod websocket;
