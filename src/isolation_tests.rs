//! Cross-user isolation matrix, session/CSRF/lockout and live-gate tests (design section 11,
//! plus Amendment 2: user A cannot list, verify, use or delete user B's connections, and a
//! ciphertext copied to another user, provider or env fails to decrypt).
//!
//! Owner: workstream E. Phase 0: empty. Drive `desk::router` with `tower::ServiceExt::oneshot`,
//! a temp directory, `auth::testing::auth_in`, `AuthConfig::for_tests()`, an injected master
//! key and a `testutil::FakeBroker` per user via a `tenants::BrokerFactory`.
