//! Per-user connections: encrypted provider credentials, the active account and live
//! limits (design 6.4 as generalised by Amendment 2).
//!
//! Owner: workstream B. Phase 0 lands the contract: the `Provider`/`Env` enums with the
//! per-provider field spec (real), `MasterKey` (real), `ConnectionInfo`, `Secret`, and the
//! `Vault` method signatures with fail-closed stub bodies (nothing is stored, nothing is
//! returned, every broker is unconfigured except the owner's env account).
//!
//! Encryption (D15, amended): XChaCha20-Poly1305, random 24-byte nonce per row, AAD
//! `adt:cred:v1|<user_id>|<provider>|<env>`, plaintext = JSON object of the SECRET fields.
//! Non-secret fields go to `credentials.extra_json` in clear.
//! All SQL on `credentials` and `trading_settings` lives in this module (one exception,
//! section 6.5: A's admin reset runs `DELETE FROM credentials WHERE user_id = ?`).
#![allow(dead_code)]

pub mod cli;
pub mod routes;
pub mod verify;

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use base64::Engine;
use rand::RngCore;
use zeroize::Zeroizing;

use crate::alpaca::{AlpacaAccount, AlpacaEnv, AlpacaKeys, Broker, UserLiveLimits};
use crate::auth::{AuthDb, UserId, UserRecord};
use crate::config;

// --- providers and their field spec ------------------------------------------------------

/// A credential provider. Adding one = one arm here, its envs and fields below, and one
/// verify function in `verify.rs`; no schema change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Alpaca,
    Model,
    Newsapi,
}

/// Which slot of a provider. Alpaca uses `paper`/`live`; single-slot providers use `default`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Env {
    Paper,
    Live,
    Default,
}

/// One input on a provider card. `secret` fields are encrypted and never returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct FieldSpec {
    pub name: &'static str,
    pub label: &'static str,
    pub secret: bool,
    pub required: bool,
}

/// One card in Settings -> Connections, as served in `GET /api/account/connections`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ProviderSpec {
    pub provider: Provider,
    pub env: Env,
    pub label: &'static str,
    pub fields: &'static [FieldSpec],
}

const ALPACA_FIELDS: &[FieldSpec] = &[
    FieldSpec { name: "key_id", label: "API key ID", secret: true, required: true },
    FieldSpec { name: "secret", label: "Secret key", secret: true, required: true },
];
const MODEL_FIELDS: &[FieldSpec] = &[
    FieldSpec { name: "api_key", label: "API key", secret: true, required: true },
    FieldSpec { name: "base_url", label: "Base URL (optional)", secret: false, required: false },
    FieldSpec { name: "model", label: "Model name (optional)", secret: false, required: false },
];
const NEWSAPI_FIELDS: &[FieldSpec] = &[FieldSpec { name: "api_key", label: "API key", secret: true, required: true }];

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Alpaca, Provider::Model, Provider::Newsapi];

    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Alpaca => "alpaca",
            Provider::Model => "model",
            Provider::Newsapi => "newsapi",
        }
    }
    pub fn parse(s: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.as_str() == s)
    }
    pub fn envs(self) -> &'static [Env] {
        match self {
            Provider::Alpaca => &[Env::Paper, Env::Live],
            Provider::Model | Provider::Newsapi => &[Env::Default],
        }
    }
    pub fn supports(self, env: Env) -> bool {
        self.envs().contains(&env)
    }
    pub fn fields(self) -> &'static [FieldSpec] {
        match self {
            Provider::Alpaca => ALPACA_FIELDS,
            Provider::Model => MODEL_FIELDS,
            Provider::Newsapi => NEWSAPI_FIELDS,
        }
    }
    /// The field whose last 4 characters become `key_hint`.
    pub fn hint_field(self) -> &'static str {
        match self {
            Provider::Alpaca => "key_id",
            Provider::Model | Provider::Newsapi => "api_key",
        }
    }
    pub fn label(self, env: Env) -> &'static str {
        match (self, env) {
            (Provider::Alpaca, Env::Live) => "Alpaca live (real money)",
            (Provider::Alpaca, _) => "Alpaca paper",
            (Provider::Model, _) => "Model (headline judgments)",
            (Provider::Newsapi, _) => "NewsAPI",
        }
    }
}

impl Env {
    pub fn as_str(self) -> &'static str {
        match self {
            Env::Paper => "paper",
            Env::Live => "live",
            Env::Default => "default",
        }
    }
    pub fn parse(s: &str) -> Option<Env> {
        match s {
            "paper" => Some(Env::Paper),
            "live" => Some(Env::Live),
            "default" => Some(Env::Default),
            _ => None,
        }
    }
    pub fn alpaca(self) -> Option<AlpacaEnv> {
        match self {
            Env::Paper => Some(AlpacaEnv::Paper),
            Env::Live => Some(AlpacaEnv::Live),
            Env::Default => None,
        }
    }
}

impl From<AlpacaEnv> for Env {
    fn from(e: AlpacaEnv) -> Self {
        match e {
            AlpacaEnv::Paper => Env::Paper,
            AlpacaEnv::Live => Env::Live,
        }
    }
}

/// Every card, in display order.
pub fn provider_specs() -> Vec<ProviderSpec> {
    Provider::ALL
        .into_iter()
        .flat_map(|p| p.envs().iter().map(move |&e| ProviderSpec { provider: p, env: e, label: p.label(e), fields: p.fields() }))
        .collect()
}

// --- values ---------------------------------------------------------------------------

/// The body of `PUT /api/account/connections/:provider/:env`: field name -> value.
pub type Fields = BTreeMap<String, String>;

/// What the browser may see about one stored connection. Never a secret.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ConnectionInfo {
    pub provider: Provider,
    pub env: Env,
    pub key_hint: String,
    /// Non-secret fields only (object).
    pub extra: serde_json::Value,
    pub verified_at: Option<String>,
    pub updated_at: String,
}

/// A decrypted credential: every field (secret and non-secret) of one connection.
/// Values are zeroized on drop; `Debug` prints field names only.
#[derive(Clone)]
pub struct Secret {
    pub provider: Provider,
    pub env: Env,
    fields: BTreeMap<String, Zeroizing<String>>,
}

impl Secret {
    pub fn new(provider: Provider, env: Env, fields: &Fields) -> Self {
        Secret {
            provider,
            env,
            fields: fields.iter().map(|(k, v)| (k.clone(), Zeroizing::new(v.clone()))).collect(),
        }
    }
    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(|v| v.as_str()).filter(|v| !v.is_empty())
    }
    /// For `Provider::Alpaca`: the key pair, if both halves are present.
    pub fn alpaca_keys(&self) -> Option<AlpacaKeys> {
        if self.provider != Provider::Alpaca {
            return None;
        }
        Some(AlpacaKeys {
            key_id: Zeroizing::new(self.get("key_id")?.to_string()),
            secret: Zeroizing::new(self.get("secret")?.to_string()),
        })
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secret")
            .field("provider", &self.provider)
            .field("env", &self.env)
            .field("fields", &self.fields.keys().collect::<Vec<_>>())
            .finish()
    }
}

// --- the master key ----------------------------------------------------------------------

/// 32 bytes from `ADT_MASTER_KEY` (base64), or the file named by `ADT_MASTER_KEY_FILE`.
pub struct MasterKey(Zeroizing<[u8; 32]>);

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKey(<redacted>)")
    }
}

impl MasterKey {
    /// `Ok(None)` when unset; an error when set but malformed (never echoes the value).
    pub fn from_env() -> Result<Option<Self>> {
        match config::secret("ADT_MASTER_KEY") {
            None => Ok(None),
            Some(v) => Self::from_base64(&v).map(Some).map_err(|_| anyhow!("ADT_MASTER_KEY must be 32 bytes, base64")),
        }
    }
    pub fn from_base64(s: &str) -> Result<Self> {
        let raw = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(s.trim())
                .map_err(|_| anyhow!("master key is not valid base64"))?,
        );
        if raw.len() != 32 {
            bail!("master key must decode to 32 bytes, got {}", raw.len());
        }
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&raw);
        Ok(MasterKey(key))
    }
    pub fn generate_base64() -> String {
        let mut key = Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.fill_bytes(key.as_mut());
        base64::engine::general_purpose::STANDARD.encode(key.as_ref())
    }
    pub(crate) fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

// --- the vault --------------------------------------------------------------------------

pub struct Vault {
    db: AuthDb,
    key: Option<MasterKey>,
}

fn not_yet() -> anyhow::Error {
    anyhow!("connections are not implemented yet (workstream B)")
}

impl Vault {
    /// The key is injected: production passes `MasterKey::from_env()?`, tests their own.
    pub fn new(db: AuthDb, key: Option<MasterKey>) -> Arc<Self> {
        Arc::new(Vault { db, key })
    }

    pub fn key_configured(&self) -> bool {
        self.key.is_some()
    }

    /// Encrypt and store one connection (replacing any existing one). `fields` are checked
    /// against `provider.fields()`; `verified` sets `verified_at` (false in demo mode).
    /// The provider check itself (`verify::check`) runs before this, in the route.
    pub fn save(&self, user: UserId, provider: Provider, env: Env, fields: &Fields, verified: bool) -> Result<ConnectionInfo> {
        let _ = (user, provider, env, fields, verified);
        Err(not_yet())
    }

    /// Decrypt one connection. A row that fails to decrypt is an error, not `None`.
    pub fn load(&self, user: UserId, provider: Provider, env: Env) -> Result<Option<Secret>> {
        let _ = (user, provider, env);
        Ok(None)
    }

    /// One `ConnectionInfo` per stored row of this user.
    pub fn list(&self, user: UserId) -> Result<Vec<ConnectionInfo>> {
        let _ = user;
        Ok(vec![])
    }

    pub fn delete(&self, user: UserId, provider: Provider, env: Env) -> Result<bool> {
        let _ = (user, provider, env);
        Ok(false)
    }

    /// Every connection of this user (admin password reset).
    pub fn delete_all(&self, user: UserId) -> Result<usize> {
        let _ = user;
        Ok(0)
    }

    /// Re-check a stored connection with `verify::check` and set `verified_at` on success.
    pub async fn verify(&self, user: UserId, provider: Provider, env: Env) -> Result<ConnectionInfo> {
        let _ = (user, provider, env);
        Err(not_yet())
    }

    /// The user's chosen account; default Paper.
    pub fn active_env(&self, user: UserId) -> Result<AlpacaEnv> {
        let _ = user;
        Ok(AlpacaEnv::Paper)
    }

    /// Switching to Live requires a verified `alpaca/live` connection (checked here) and
    /// the password step-up plus `confirm_live` (checked by the route).
    pub fn set_active_env(&self, user: UserId, env: AlpacaEnv) -> Result<()> {
        let _ = (user, env);
        Err(not_yet())
    }

    pub fn user_limits(&self, user: UserId) -> Result<UserLiveLimits> {
        let _ = user;
        Ok(UserLiveLimits::default())
    }

    /// Values above the server ceiling are refused.
    pub fn set_user_limits(&self, user: UserId, limits: &UserLiveLimits) -> Result<()> {
        let _ = (user, limits);
        Err(not_yet())
    }

    /// The broker for this user right now. Owner: `AlpacaAccount::from_env()`. Others: the
    /// stored keys for the active env (live only with a verified live connection), or an
    /// unconfigured account. A decryption failure yields an unconfigured account and an error log.
    pub fn broker_for(&self, user: &UserRecord) -> Arc<dyn Broker> {
        if user.is_owner() {
            return Arc::new(AlpacaAccount::from_env());
        }
        Arc::new(AlpacaAccount::for_user(None, AlpacaEnv::Paper, false, UserLiveLimits::default()))
    }

    /// Re-encrypt every row under the current key; `old` decrypts. Returns rows rewritten.
    pub fn rotate(&self, old: &MasterKey) -> Result<usize> {
        let _ = old;
        Err(not_yet())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_spec_is_complete_and_serializes() {
        let specs = provider_specs();
        let keys: Vec<(&str, &str)> = specs.iter().map(|s| (s.provider.as_str(), s.env.as_str())).collect();
        assert_eq!(keys, vec![("alpaca", "paper"), ("alpaca", "live"), ("model", "default"), ("newsapi", "default")]);
        for p in Provider::ALL {
            assert_eq!(Provider::parse(p.as_str()), Some(p));
            assert!(p.fields().iter().any(|f| f.name == p.hint_field() && f.secret));
        }
        let v = serde_json::to_value(&specs[2]).unwrap();
        assert_eq!(v["provider"], "model");
        assert_eq!(v["fields"][1]["name"], "base_url");
        assert_eq!(v["fields"][1]["secret"], false);
        assert!(!Provider::Model.supports(Env::Live));
    }

    #[test]
    fn secrets_and_keys_never_print() {
        let mut f = Fields::new();
        f.insert("key_id".into(), "PKVISIBLE1234".into());
        f.insert("secret".into(), "very-secret-value".into());
        let s = Secret::new(Provider::Alpaca, Env::Paper, &f);
        assert_eq!(s.alpaca_keys().unwrap().key_id.as_str(), "PKVISIBLE1234");
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("very-secret") && !dbg.contains("PKVISIBLE"), "{dbg}");
        let k = MasterKey::from_base64(&MasterKey::generate_base64()).unwrap();
        assert_eq!(format!("{k:?}"), "MasterKey(<redacted>)");
        assert!(MasterKey::from_base64("c2hvcnQ=").is_err());
    }
}
