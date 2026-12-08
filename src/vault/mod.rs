//! Per-user connections: encrypted provider credentials, the active account and live
//! limits (design 6.4 as generalised by Amendment 2).
//!
//! Owner: workstream B.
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
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use rand::RngCore;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::alpaca::{live_opt_in, AlpacaAccount, AlpacaEnv, AlpacaKeys, Broker, LiveLimits, UserLiveLimits};
use crate::auth::{now_ts, AuthDb, UserId, UserRecord};
use crate::config;

// --- providers and their field spec ------------------------------------------------------

/// A credential provider. Adding one = one arm here, its envs and fields below, and one
/// verify function in `verify.rs`; no schema change.
///
/// v5 (docs/design/v5.md 2.2): `Anthropic` and `Openai` are appended after the original
/// three, so the stored strings and the derived order of the first three are unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Alpaca,
    /// Typesafe System One (Jev). The stored string stays `model`.
    Model,
    Newsapi,
    /// Anthropic Messages API (Claude). Stored as `anthropic`.
    Anthropic,
    /// Any OpenAI-compatible chat completions endpoint. Stored as `openai`.
    Openai,
}

/// What a provider is for (v5, section 2.2). A second broker later is one more `Trading`
/// provider; the active one is `UserPrefs::active_broker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Trading,
    Model,
    News,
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
    /// v5: placeholder text for the input (never a real value).
    pub placeholder: Option<&'static str>,
    /// v5: the value used when the field is left empty (shown as a hint, not prefilled).
    pub default: Option<&'static str>,
}

/// One card in Settings -> Connections, as served in `GET /api/account/connections`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ProviderSpec {
    pub provider: Provider,
    pub env: Env,
    pub label: &'static str,
    pub fields: &'static [FieldSpec],
    /// v5: trading | model | news.
    pub kind: ProviderKind,
    /// v5: suggested model ids for the picker (the field also accepts any valid id).
    pub models: &'static [&'static str],
    /// v5: where to get a key ("Get a key" link), if the provider has such a page.
    pub help_url: Option<&'static str>,
}

const fn field(name: &'static str, label: &'static str, secret: bool, required: bool) -> FieldSpec {
    FieldSpec { name, label, secret, required, placeholder: None, default: None }
}

const ALPACA_FIELDS: &[FieldSpec] = &[field("key_id", "API key ID", true, true), field("secret", "Secret key", true, true)];
const MODEL_FIELDS: &[FieldSpec] = &[
    field("api_key", "API key", true, true),
    FieldSpec { placeholder: Some(verify::DEFAULT_MODEL_BASE_URL), ..field("base_url", "Base URL (optional)", false, false) },
    FieldSpec { placeholder: Some(verify::DEFAULT_MODEL), default: Some(verify::DEFAULT_MODEL), ..field("model", "Model name (optional)", false, false) },
];
const NEWSAPI_FIELDS: &[FieldSpec] = &[field("api_key", "API key", true, true)];
const ANTHROPIC_FIELDS: &[FieldSpec] = &[
    field("api_key", "API key", true, true),
    FieldSpec { placeholder: Some(ANTHROPIC_DEFAULT_MODEL), default: Some(ANTHROPIC_DEFAULT_MODEL), ..field("model", "Model (optional)", false, false) },
];
const OPENAI_FIELDS: &[FieldSpec] = &[
    field("api_key", "API key", true, true),
    FieldSpec { placeholder: Some(OPENAI_DEFAULT_BASE_URL), default: Some(OPENAI_DEFAULT_BASE_URL), ..field("base_url", "Base URL (optional)", false, false) },
    FieldSpec { placeholder: Some("model id from your provider"), ..field("model", "Model", false, true) },
];

/// v5 2.2: the default Anthropic model (fastest and cheapest, right for bulk headline judging).
pub const ANTHROPIC_DEFAULT_MODEL: &str = "claude-haiku-5-5";
/// v5 2.2: suggestions in the Anthropic model picker, default first.
pub const ANTHROPIC_MODELS: &[&str] = &["claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5"];
/// v5 2.2: the fixed Anthropic API host (no base URL field, so no SSRF handling).
pub const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
/// v5 2.2: the OpenAI-compatible base URL used when the field is empty.
pub const OPENAI_DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

impl Provider {
    /// Catalogue order (v5 2.2): also the order of the "automatic" judge chain for the
    /// model providers (Typesafe, Anthropic, OpenAI-compatible).
    pub const ALL: [Provider; 5] = [Provider::Alpaca, Provider::Model, Provider::Newsapi, Provider::Anthropic, Provider::Openai];

    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Alpaca => "alpaca",
            Provider::Model => "model",
            Provider::Newsapi => "newsapi",
            Provider::Anthropic => "anthropic",
            Provider::Openai => "openai",
        }
    }
    pub fn parse(s: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.as_str() == s)
    }
    pub fn kind(self) -> ProviderKind {
        match self {
            Provider::Alpaca => ProviderKind::Trading,
            Provider::Model | Provider::Anthropic | Provider::Openai => ProviderKind::Model,
            Provider::Newsapi => ProviderKind::News,
        }
    }
    pub fn envs(self) -> &'static [Env] {
        match self {
            Provider::Alpaca => &[Env::Paper, Env::Live],
            Provider::Model | Provider::Newsapi | Provider::Anthropic | Provider::Openai => &[Env::Default],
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
            Provider::Anthropic => ANTHROPIC_FIELDS,
            Provider::Openai => OPENAI_FIELDS,
        }
    }
    /// The field whose last 4 characters become `key_hint`.
    pub fn hint_field(self) -> &'static str {
        match self {
            Provider::Alpaca => "key_id",
            Provider::Model | Provider::Newsapi | Provider::Anthropic | Provider::Openai => "api_key",
        }
    }
    pub fn label(self, env: Env) -> &'static str {
        match (self, env) {
            (Provider::Alpaca, Env::Live) => "Alpaca live (real money)",
            (Provider::Alpaca, _) => "Alpaca paper",
            (Provider::Model, _) => "Typesafe (Jev)",
            (Provider::Newsapi, _) => "NewsAPI",
            (Provider::Anthropic, _) => "Anthropic (Claude)",
            (Provider::Openai, _) => "OpenAI-compatible",
        }
    }
    /// v5: suggested model ids (empty for non-model providers and for OpenAI-compatible,
    /// whose list comes from its `/models` after a successful check).
    pub fn models(self) -> &'static [&'static str] {
        match self {
            Provider::Model => &[verify::DEFAULT_MODEL],
            Provider::Anthropic => ANTHROPIC_MODELS,
            Provider::Alpaca | Provider::Newsapi | Provider::Openai => &[],
        }
    }
    /// v5: the provider's "get a key" page.
    pub fn help_url(self) -> Option<&'static str> {
        match self {
            Provider::Alpaca => Some("https://app.alpaca.markets/signup"),
            Provider::Model => None,
            Provider::Newsapi => Some("https://newsapi.org/register"),
            Provider::Anthropic => Some("https://console.anthropic.com/settings/keys"),
            Provider::Openai => Some("https://platform.openai.com/api-keys"),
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
        .flat_map(|p| {
            p.envs().iter().map(move |&e| ProviderSpec {
                provider: p,
                env: e,
                label: p.label(e),
                fields: p.fields(),
                kind: p.kind(),
                models: p.models(),
                help_url: p.help_url(),
            })
        })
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

// --- v5 selection types (docs/design/v5.md, sections 2.3, 2.4, 2.8) ------------------------

/// A news source the user can switch on or off (`user_prefs.news_sources`). Alpaca news uses
/// the trading keys, so it is not a credential provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewsSource {
    AlpacaNews,
    Newsapi,
}

impl NewsSource {
    /// Default: both on, tried in this order (Alpaca first, NewsAPI fills in).
    pub const ALL: [NewsSource; 2] = [NewsSource::AlpacaNews, NewsSource::Newsapi];
    pub fn as_str(self) -> &'static str {
        match self {
            NewsSource::AlpacaNews => "alpaca_news",
            NewsSource::Newsapi => "newsapi",
        }
    }
    pub fn parse(s: &str) -> Option<NewsSource> {
        NewsSource::ALL.into_iter().find(|n| n.as_str() == s)
    }
}

/// Longest judge chain (`user_prefs.judge_chain`).
pub const MAX_JUDGE_CHAIN: usize = 3;

/// One row of `user_prefs`; a user with no row gets `UserPrefs::default()`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UserPrefs {
    /// A provider of kind `Trading`; always `Alpaca` in v5.
    pub active_broker: Provider,
    /// 0 to 3 entries, each a provider of kind `Model`. Empty = automatic: every connected
    /// model provider in catalogue order.
    pub judge_chain: Vec<crate::judge::JudgeRef>,
    /// Non-empty, no duplicates, in `NewsSource::ALL` order.
    pub news_sources: Vec<NewsSource>,
    /// Decision 5: let the news bot place orders when the active judge is not Typesafe.
    pub newsbot_allow_any_model: bool,
    /// RFC 3339; None = show the welcome flow (unless a broker already resolves).
    pub onboarding_done_at: Option<String>,
    /// RFC 3339 of the last write; None when there is no row.
    pub updated_at: Option<String>,
}

impl Default for UserPrefs {
    fn default() -> Self {
        UserPrefs {
            active_broker: Provider::Alpaca,
            judge_chain: vec![],
            news_sources: NewsSource::ALL.to_vec(),
            newsbot_allow_any_model: false,
            onboarding_done_at: None,
            updated_at: None,
        }
    }
}

impl UserPrefs {
    /// True when the chain is empty (automatic selection).
    pub fn automatic(&self) -> bool {
        self.judge_chain.is_empty()
    }
}

/// Where a resolved connection's key comes from (section 2.3), as the routes spell it.
/// Maps onto `clients::KeySource` (`Vault` = `User`, `Env` = `Env`, `Shared` = `SharedServer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionSource {
    /// The user's own vault row (the owner included, from v5).
    Vault,
    /// The server environment, for the owner.
    Env,
    /// The server environment lent to a non-owner (`ADT_SHARE_SERVER_KEYS=true`, model and
    /// news kinds only).
    Shared,
}

impl ConnectionSource {
    pub fn key_source(self) -> crate::clients::KeySource {
        match self {
            ConnectionSource::Vault => crate::clients::KeySource::User,
            ConnectionSource::Env => crate::clients::KeySource::Env,
            ConnectionSource::Shared => crate::clients::KeySource::SharedServer,
        }
    }
}

/// One provider slot after the resolution order of section 2.3 (`Vault::resolved`). Holds
/// no secret: callers that need the key load it by `(provider, env)` and `source`.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ResolvedConnection {
    pub provider: Provider,
    pub env: Env,
    pub kind: ProviderKind,
    pub source: ConnectionSource,
    /// The vault row's public view when `source` is `Vault`, else None.
    pub info: Option<ConnectionInfo>,
    /// Model ids to offer: the provider's suggestions, or for OpenAI-compatible the ids
    /// stored after its last successful check (`extra_json.models`).
    pub models: Vec<String>,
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
    /// v5 decision 4 (section 2.10): `ADT_MASTER_KEY` / `ADT_MASTER_KEY_FILE` when set;
    /// otherwise, when `ADT_MASTER_KEY_AUTOGEN` is not false, `<data_dir>/master.key`
    /// (created with mode 0600 on first use, with one warning). `Ok(None)` when unset and
    /// auto-create is off. A `master.key` that is not a valid key is an error, never
    /// overwritten.
    pub fn from_env_or_file(data_dir: &std::path::Path) -> Result<Option<Self>> {
        if let Some(k) = Self::from_env()? {
            return Ok(Some(k));
        }
        if !autogen_enabled(config::secret("ADT_MASTER_KEY_AUTOGEN").as_deref())? {
            return Ok(None);
        }
        Self::load_or_create(&data_dir.join(MASTER_KEY_FILE)).map(Some)
    }

    /// Read `path`, or create it (mode 0600, `create_new`, so a concurrent start never
    /// overwrites a key another process just wrote).
    pub fn load_or_create(path: &std::path::Path) -> Result<Self> {
        use std::io::Write;
        let read = |path: &std::path::Path| -> Result<Self> {
            let text = Zeroizing::new(std::fs::read_to_string(path).map_err(|e| anyhow!("cannot read {}: {e}", path.display()))?);
            warn_if_readable_by_others(path);
            Self::from_base64(&text).map_err(|_| {
                anyhow!("{} is not a valid master key (32 bytes, base64); fix or remove it. It was not changed.", path.display())
            })
        };
        if path.exists() {
            return read(path);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| anyhow!("cannot create {}: {e}", dir.display()))?;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = match opts.open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return read(path),
            Err(e) => bail!("cannot create {}: {e}", path.display()),
        };
        let encoded = Zeroizing::new(Self::generate_base64());
        file.write_all(format!("{}\n", encoded.as_str()).as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|e| anyhow!("cannot write {}: {e}", path.display()))?;
        let msg = format!(
            "Created a master key for stored connections at {} (mode 0600). Keep a copy of this file: `adt db backup` \
             does not include it, and without it keys saved in Settings must be entered again. Set ADT_MASTER_KEY or \
             ADT_MASTER_KEY_FILE to use your own, or ADT_MASTER_KEY_AUTOGEN=false to turn this off.",
            path.display()
        );
        tracing::warn!("{msg}");
        eprintln!("warning: {msg}");
        Self::from_base64(&encoded)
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

/// The file `from_env_or_file` reads or creates next to `auth.db`.
pub const MASTER_KEY_FILE: &str = "master.key";

/// `ADT_MASTER_KEY_AUTOGEN`: unset or empty = true (decision 4); anything that is not a clear
/// yes or no is an error, so a typo never silently creates (or skips) a key.
fn autogen_enabled(v: Option<&str>) -> Result<bool> {
    match v.map(|s| s.trim().to_ascii_lowercase()) {
        None => Ok(true),
        Some(s) if s.is_empty() => Ok(true),
        Some(s) if ["1", "true", "yes", "on"].contains(&s.as_str()) => Ok(true),
        Some(s) if ["0", "false", "no", "off"].contains(&s.as_str()) => Ok(false),
        Some(_) => bail!("ADT_MASTER_KEY_AUTOGEN must be true or false"),
    }
}

fn warn_if_readable_by_others(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = std::fs::metadata(path) {
            if m.permissions().mode() & 0o077 != 0 {
                tracing::warn!("{} can be read by other users; run: chmod 600 {}", path.display(), path.display());
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

// --- errors -------------------------------------------------------------------------------

/// Typed failures the routes map to status codes. Messages never contain a secret.
#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    /// No `ADT_MASTER_KEY`: nothing can be stored or read (503).
    #[error("No master key is configured on the server (ADT_MASTER_KEY), so connections cannot be stored.")]
    NoMasterKey,
    #[error("connection not found")]
    NotFound,
    /// The request is malformed (400).
    #[error("{0}")]
    Invalid(String),
    /// The provider could not be reached or answered with an error other than 401/403
    /// (400). Already scrubbed. Says nothing about the credential itself.
    #[error("{0}")]
    Check(String),
    /// The provider answered 401/403: the credential is wrong (400). Already scrubbed.
    #[error("{0}")]
    Rejected(String),
    /// The request is valid but the state does not allow it (409).
    #[error("{0}")]
    Conflict(String),
    /// A stored row failed authentication: wrong master key, or the row was moved.
    #[error("A stored credential could not be decrypted with the current master key. Save it again.")]
    Decrypt,
}

// --- encryption ----------------------------------------------------------------------------

const NONCE_LEN: usize = 24;
/// Longest accepted field value (characters).
const MAX_FIELD_LEN: usize = 1024;

/// Binds a ciphertext to its row: moving it to another user, provider or env fails to decrypt.
fn aad(user: UserId, provider: &str, env: &str) -> String {
    format!("adt:cred:v1|{user}|{provider}|{env}")
}

fn seal(key: &MasterKey, aad: &str, plaintext: &[u8]) -> Result<([u8; NONCE_LEN], Vec<u8>)> {
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key.bytes()));
    let mut nonce = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let ct = cipher
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plaintext, aad: aad.as_bytes() })
        .map_err(|_| anyhow!("encryption failed"))?;
    Ok((nonce, ct))
}

fn open_sealed(key: &MasterKey, aad: &str, nonce: &[u8], ct: &[u8]) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    if nonce.len() != NONCE_LEN {
        return Err(VaultError::Decrypt);
    }
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key.bytes()));
    cipher
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: aad.as_bytes() })
        .map(Zeroizing::new)
        .map_err(|_| VaultError::Decrypt)
}

// --- field rules -----------------------------------------------------------------------------

/// The last characters of the hint field, shown in Settings. Short values show less (or
/// nothing) so a hint never reveals most of a key. Counted in characters, not bytes.
fn key_hint(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let n = match chars.len() {
        0..=7 => 0,
        8..=11 => 2,
        _ => 4,
    };
    chars[chars.len() - n..].iter().collect()
}

fn valid_model_name(s: &str) -> bool {
    (1..=100).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "._:/@-".contains(c))
}

/// Check and clean the PUT body against the provider's field spec. Returns every field
/// (trimmed; empty optional fields dropped) as a `Secret`. Unknown fields, missing required
/// fields, control characters and over-long values are refused. Never echoes a value.
pub fn normalize(provider: Provider, env: Env, fields: &Fields) -> Result<Secret, VaultError> {
    normalize_opts(provider, env, fields, false)
}

/// `normalize` with the admin opt-in for private model hosts (`ADT_ALLOW_PRIVATE_MODEL_HOSTS`).
pub fn normalize_opts(provider: Provider, env: Env, fields: &Fields, allow_private: bool) -> Result<Secret, VaultError> {
    if !provider.supports(env) {
        return Err(VaultError::Invalid(format!("{} has no {} connection", provider.as_str(), env.as_str())));
    }
    let spec = provider.fields();
    for name in fields.keys() {
        if !spec.iter().any(|f| f.name == name) {
            return Err(VaultError::Invalid(format!("unknown field {name:?} for {}", provider.as_str())));
        }
    }
    let mut out: BTreeMap<String, Zeroizing<String>> = BTreeMap::new();
    for f in spec {
        let value = fields.get(f.name).map(|v| v.trim()).unwrap_or("");
        if value.is_empty() {
            if f.required {
                return Err(VaultError::Invalid(format!("{} is required", f.label)));
            }
            continue;
        }
        if value.chars().count() > MAX_FIELD_LEN {
            return Err(VaultError::Invalid(format!("{} is too long", f.label)));
        }
        if value.chars().any(char::is_control) {
            return Err(VaultError::Invalid(format!("{} contains control characters", f.label)));
        }
        let value = match (provider, f.name) {
            (Provider::Model | Provider::Openai, "base_url") => verify::check_base_url_opts(value, allow_private)?,
            (Provider::Model | Provider::Anthropic | Provider::Openai, "model") if !valid_model_name(value) => {
                return Err(VaultError::Invalid(
                    "Model name may only use letters, digits and . _ : / @ - (at most 100)".into(),
                ))
            }
            _ => value.to_string(),
        };
        out.insert(f.name.to_string(), Zeroizing::new(value));
    }
    Ok(Secret { provider, env, fields: out })
}

fn is_secret_field(provider: Provider, name: &str) -> bool {
    provider.fields().iter().any(|f| f.name == name && f.secret)
}

// --- the vault --------------------------------------------------------------------------

pub struct Vault {
    db: AuthDb,
    key: Option<MasterKey>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault").field("db", &self.db.path).field("key_configured", &self.key.is_some()).finish()
    }
}

/// One stored row, still sealed.
struct Row {
    provider: String,
    env: String,
    key_hint: String,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    extra_json: String,
    verified_at: Option<String>,
    updated_at: String,
}

fn info_of(provider: Provider, env: Env, key_hint: String, extra_json: &str, verified_at: Option<String>, updated_at: String) -> ConnectionInfo {
    let extra = serde_json::from_str::<serde_json::Value>(extra_json)
        .ok()
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    ConnectionInfo { provider, env, key_hint, extra, verified_at, updated_at }
}

/// Insert or update the user's trading_settings row, setting only `active_env`.
fn put_active_env(conn: &rusqlite::Connection, user: UserId, env: AlpacaEnv) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO trading_settings (user_id, active_env, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(user_id) DO UPDATE SET active_env = excluded.active_env, updated_at = excluded.updated_at",
        params![user, env.as_str(), now_ts()],
    )?;
    Ok(())
}

/// When the live connection stops being a verified, step-up-approved one (deleted, replaced
/// unverified, failed a re-check, or freshly added), the account goes back to paper so live
/// can only resume through the password step-up and the typed confirmation.
fn back_to_paper(conn: &rusqlite::Connection, user: UserId) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE trading_settings SET active_env = 'paper', updated_at = ?2 WHERE user_id = ?1 AND active_env = 'live'",
        params![user, now_ts()],
    )?;
    Ok(())
}

impl Vault {
    /// The key is injected: production passes `MasterKey::from_env()?`, tests their own.
    pub fn new(db: AuthDb, key: Option<MasterKey>) -> Arc<Self> {
        Arc::new(Vault { db, key })
    }

    pub fn key_configured(&self) -> bool {
        self.key.is_some()
    }

    fn key(&self) -> Result<&MasterKey, VaultError> {
        self.key.as_ref().ok_or(VaultError::NoMasterKey)
    }

    fn row(&self, user: UserId, provider: Provider, env: Env) -> Result<Option<Row>> {
        let conn = self.db.connect()?;
        Ok(conn
            .query_row(
                "SELECT provider, env, key_hint, nonce, ciphertext, extra_json, verified_at, updated_at
                 FROM credentials WHERE user_id = ?1 AND provider = ?2 AND env = ?3",
                params![user, provider.as_str(), env.as_str()],
                |r| {
                    Ok(Row {
                        provider: r.get(0)?,
                        env: r.get(1)?,
                        key_hint: r.get(2)?,
                        nonce: r.get(3)?,
                        ciphertext: r.get(4)?,
                        extra_json: r.get(5)?,
                        verified_at: r.get(6)?,
                        updated_at: r.get(7)?,
                    })
                },
            )
            .optional()?)
    }

    fn unseal(&self, user: UserId, provider: Provider, env: Env, row: &Row) -> Result<Secret> {
        let key = self.key()?;
        let plain = open_sealed(key, &aad(user, &row.provider, &row.env), &row.nonce, &row.ciphertext)?;
        let secret_fields: BTreeMap<String, String> = serde_json::from_slice(&plain).map_err(|_| VaultError::Decrypt)?;
        let mut fields: BTreeMap<String, Zeroizing<String>> =
            secret_fields.into_iter().map(|(k, v)| (k, Zeroizing::new(v))).collect();
        if let Ok(serde_json::Value::Object(extra)) = serde_json::from_str::<serde_json::Value>(&row.extra_json) {
            for (k, v) in extra {
                if let serde_json::Value::String(s) = v {
                    if !is_secret_field(provider, &k) {
                        fields.entry(k).or_insert_with(|| Zeroizing::new(s));
                    }
                }
            }
        }
        Ok(Secret { provider, env, fields })
    }

    /// Encrypt and store one connection (replacing any existing one). `fields` are checked
    /// against `provider.fields()`; `verified` sets `verified_at` (false in demo mode).
    /// The provider check itself (`verify::check`) runs before this, in the route.
    pub fn save(&self, user: UserId, provider: Provider, env: Env, fields: &Fields, verified: bool) -> Result<ConnectionInfo> {
        let secret = normalize(provider, env, fields)?;
        self.save_secret(user, &secret, verified)
    }

    /// `save` for fields already normalized (the route checks the same `Secret` it stores).
    pub fn save_secret(&self, user: UserId, secret: &Secret, verified: bool) -> Result<ConnectionInfo> {
        let (provider, env) = (secret.provider, secret.env);
        let key = self.key()?;
        let hint = key_hint(secret.get(provider.hint_field()).unwrap_or(""));
        let mut sealed_fields: BTreeMap<&str, &str> = BTreeMap::new();
        let mut extra = serde_json::Map::new();
        for (name, value) in &secret.fields {
            if is_secret_field(provider, name) {
                sealed_fields.insert(name.as_str(), value.as_str());
            } else {
                extra.insert(name.clone(), serde_json::Value::String(value.to_string()));
            }
        }
        let plaintext = Zeroizing::new(serde_json::to_vec(&sealed_fields)?);
        let (nonce, ct) = seal(key, &aad(user, provider.as_str(), env.as_str()), &plaintext)?;
        let extra_json = serde_json::Value::Object(extra).to_string();
        let now = now_ts();
        let verified_at = verified.then(|| now.clone());

        let mut conn = self.db.connect()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existed: bool = tx
            .query_row(
                "SELECT 1 FROM credentials WHERE user_id = ?1 AND provider = ?2 AND env = ?3",
                params![user, provider.as_str(), env.as_str()],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        tx.execute(
            "INSERT INTO credentials (user_id, provider, env, key_hint, nonce, ciphertext, extra_json, key_version,
                                      verified_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, (SELECT COALESCE(MAX(key_version), 1) FROM credentials), ?8, ?9, ?9)
             ON CONFLICT(user_id, provider, env) DO UPDATE SET
                key_hint = excluded.key_hint, nonce = excluded.nonce, ciphertext = excluded.ciphertext,
                extra_json = excluded.extra_json, key_version = excluded.key_version,
                verified_at = excluded.verified_at, updated_at = excluded.updated_at",
            params![user, provider.as_str(), env.as_str(), hint, &nonce[..], ct, extra_json, verified_at, now],
        )?;
        if provider == Provider::Alpaca && env == Env::Live && (!verified || !existed) {
            back_to_paper(&tx, user)?;
        }
        tx.commit()?;
        Ok(info_of(provider, env, hint, &extra_json, verified_at, now))
    }

    /// Decrypt one connection. No row is `Ok(None)` (also without a master key); a row
    /// that fails to decrypt is an error, not `None`.
    pub fn load(&self, user: UserId, provider: Provider, env: Env) -> Result<Option<Secret>> {
        match self.row(user, provider, env)? {
            None => Ok(None),
            Some(row) => self.unseal(user, provider, env, &row).map(Some),
        }
    }

    /// One `ConnectionInfo` per stored row of this user, in card order.
    pub fn list(&self, user: UserId) -> Result<Vec<ConnectionInfo>> {
        let conn = self.db.connect()?;
        let mut stmt = conn.prepare(
            "SELECT provider, env, key_hint, extra_json, verified_at, updated_at FROM credentials WHERE user_id = ?1",
        )?;
        let rows = stmt.query_map(params![user], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (p, e, hint, extra, verified_at, updated_at) = row?;
            match (Provider::parse(&p), Env::parse(&e)) {
                (Some(p), Some(e)) if p.supports(e) => out.push(info_of(p, e, hint, &extra, verified_at, updated_at)),
                _ => tracing::warn!("user {user}: ignoring a stored connection with an unknown provider or env"),
            }
        }
        out.sort_by_key(|c| (c.provider, c.env));
        Ok(out)
    }

    /// The stored info for one connection, if any.
    pub fn info(&self, user: UserId, provider: Provider, env: Env) -> Result<Option<ConnectionInfo>> {
        Ok(self
            .row(user, provider, env)?
            .map(|r| info_of(provider, env, r.key_hint, &r.extra_json, r.verified_at, r.updated_at)))
    }

    /// True when the connection exists and passed a provider check.
    pub fn is_verified(&self, user: UserId, provider: Provider, env: Env) -> Result<bool> {
        Ok(self.row(user, provider, env)?.map(|r| r.verified_at.is_some()).unwrap_or(false))
    }

    pub fn delete(&self, user: UserId, provider: Provider, env: Env) -> Result<bool> {
        let mut conn = self.db.connect()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "DELETE FROM credentials WHERE user_id = ?1 AND provider = ?2 AND env = ?3",
            params![user, provider.as_str(), env.as_str()],
        )?;
        if provider == Provider::Alpaca && env == Env::Live {
            back_to_paper(&tx, user)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    /// Every connection of this user (admin password reset). The account goes back to paper.
    pub fn delete_all(&self, user: UserId) -> Result<usize> {
        let mut conn = self.db.connect()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute("DELETE FROM credentials WHERE user_id = ?1", params![user])?;
        back_to_paper(&tx, user)?;
        tx.commit()?;
        Ok(n)
    }

    /// Re-check a stored connection with `verify::check` and set `verified_at` on success.
    pub async fn verify(&self, user: UserId, provider: Provider, env: Env) -> Result<ConnectionInfo> {
        self.verify_with(&verify::HttpTransport, user, provider, env).await
    }

    /// `verify` over an injected transport (tests use a fake). When the provider rejects
    /// the credential (401/403) the row loses `verified_at` and a live account goes back to
    /// paper. When the provider is unreachable or failing (timeout, 5xx) the row is left as
    /// it was, so an outage plus a click on "check" does not stop a live account. Either
    /// failure returns the scrubbed provider error.
    pub async fn verify_with(&self, transport: &dyn verify::Transport, user: UserId, provider: Provider, env: Env) -> Result<ConnectionInfo> {
        self.verify_detail(transport, user, provider, env, false).await
    }

    /// `verify_with` with the admin opt-in for private model hosts. A successful check of an
    /// OpenAI-compatible connection also stores the model ids it listed (`extra_json.models`).
    pub async fn verify_detail(
        &self,
        transport: &dyn verify::Transport,
        user: UserId,
        provider: Provider,
        env: Env,
        allow_private: bool,
    ) -> Result<ConnectionInfo> {
        if !provider.supports(env) {
            return Err(VaultError::NotFound.into());
        }
        let secret = self.load(user, provider, env)?.ok_or(VaultError::NotFound)?;
        let outcome = verify::check_detail(transport, provider, env, &secret, allow_private).await;
        let listed = outcome.as_ref().map(|o| o.models.clone()).unwrap_or_default();
        let rejected = matches!(outcome.as_ref().err().and_then(|e| e.downcast_ref::<VaultError>()), Some(VaultError::Rejected(_)));
        if outcome.is_ok() || rejected {
            let mut conn = self.db.connect()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let verified_at = outcome.is_ok().then(now_ts);
            let n = tx.execute(
                "UPDATE credentials SET verified_at = ?4 WHERE user_id = ?1 AND provider = ?2 AND env = ?3",
                params![user, provider.as_str(), env.as_str(), verified_at],
            )?;
            if n == 0 {
                return Err(VaultError::NotFound.into());
            }
            if rejected && provider == Provider::Alpaca && env == Env::Live {
                back_to_paper(&tx, user)?;
            }
            tx.commit()?;
        }
        outcome?;
        if !listed.is_empty() {
            self.set_models(user, provider, env, &listed)?;
        }
        self.info(user, provider, env)?.ok_or_else(|| VaultError::NotFound.into())
    }

    /// The user's chosen account; default Paper.
    pub fn active_env(&self, user: UserId) -> Result<AlpacaEnv> {
        let conn = self.db.connect()?;
        let v: Option<String> = conn
            .query_row("SELECT active_env FROM trading_settings WHERE user_id = ?1", params![user], |r| r.get(0))
            .optional()?;
        Ok(v.as_deref().and_then(AlpacaEnv::parse).unwrap_or(AlpacaEnv::Paper))
    }

    /// Switching to Live requires a verified `alpaca/live` connection (checked here) and
    /// the server switch, the password step-up and the typed confirmation (checked by the route).
    pub fn set_active_env(&self, user: UserId, env: AlpacaEnv) -> Result<()> {
        let mut conn = self.db.connect()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if env == AlpacaEnv::Live {
            let verified: Option<Option<String>> = tx
                .query_row(
                    "SELECT verified_at FROM credentials WHERE user_id = ?1 AND provider = 'alpaca' AND env = 'live'",
                    params![user],
                    |r| r.get(0),
                )
                .optional()?;
            if !matches!(verified, Some(Some(_))) {
                return Err(VaultError::Conflict("Connect and verify your Alpaca live keys before switching to live.".into()).into());
            }
        }
        put_active_env(&tx, user, env)?;
        tx.commit()?;
        Ok(())
    }

    pub fn user_limits(&self, user: UserId) -> Result<UserLiveLimits> {
        let conn = self.db.connect()?;
        Ok(conn
            .query_row(
                "SELECT live_max_order_usd, live_max_orders_per_day, live_max_daily_loss_usd FROM trading_settings WHERE user_id = ?1",
                params![user],
                |r| Ok(UserLiveLimits { max_order_usd: r.get(0)?, max_orders_per_day: r.get(1)?, max_daily_loss_usd: r.get(2)? }),
            )
            .optional()?
            .unwrap_or_default())
    }

    /// Values above the server ceiling (`ALPACA_LIVE_*`) are refused.
    pub fn set_user_limits(&self, user: UserId, limits: &UserLiveLimits) -> Result<()> {
        self.set_user_limits_within(user, limits, &LiveLimits::from_env())
    }

    /// `set_user_limits` against explicit ceilings. Each value must be finite, not negative
    /// and at most the ceiling; `None` means "use the server value".
    pub fn set_user_limits_within(&self, user: UserId, limits: &UserLiveLimits, ceiling: &LiveLimits) -> Result<()> {
        let check_f = |name: &str, v: Option<f64>, max: f64| -> Result<(), VaultError> {
            match v {
                Some(x) if !x.is_finite() || x < 0.0 => Err(VaultError::Invalid(format!("{name} must be a number of at least 0"))),
                Some(x) if x > max => Err(VaultError::Invalid(format!("{name} {x} is above the server limit {max}"))),
                _ => Ok(()),
            }
        };
        check_f("max_order_usd", limits.max_order_usd, ceiling.max_order_usd)?;
        check_f("max_daily_loss_usd", limits.max_daily_loss_usd, ceiling.max_daily_loss_usd)?;
        match limits.max_orders_per_day {
            Some(n) if n < 0 => return Err(VaultError::Invalid("max_orders_per_day must be at least 0".into()).into()),
            Some(n) if n > ceiling.max_orders_per_day => {
                return Err(VaultError::Invalid(format!(
                    "max_orders_per_day {n} is above the server limit {}",
                    ceiling.max_orders_per_day
                ))
                .into())
            }
            _ => {}
        }
        let conn = self.db.connect()?;
        conn.execute(
            "INSERT INTO trading_settings (user_id, live_max_order_usd, live_max_orders_per_day, live_max_daily_loss_usd, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(user_id) DO UPDATE SET live_max_order_usd = excluded.live_max_order_usd,
                live_max_orders_per_day = excluded.live_max_orders_per_day,
                live_max_daily_loss_usd = excluded.live_max_daily_loss_usd, updated_at = excluded.updated_at",
            params![user, limits.max_order_usd, limits.max_orders_per_day, limits.max_daily_loss_usd, now_ts()],
        )?;
        Ok(())
    }

    /// The broker for this user right now. Owner without a stored Alpaca connection:
    /// `AlpacaAccount::from_env()`, unchanged. Everyone else, the owner with stored Alpaca
    /// keys included (v5 2.3): the stored keys for the active env (live only with a verified
    /// live connection and the server switch), or an unconfigured account. A decryption
    /// failure yields an unconfigured account and an error log. Never the env keys for a
    /// non-owner, and never stored keys mixed with the env's paper/live decision.
    pub fn broker_for(&self, user: &UserRecord) -> Arc<dyn Broker> {
        if user.is_owner() && !self.owner_uses_stored_alpaca(user.id) {
            return Arc::new(AlpacaAccount::from_env());
        }
        Arc::new(self.account_for(user.id, user.is_active(), live_opt_in(), &LiveLimits::from_env()))
    }

    /// For the owner: true once a stored Alpaca connection exists. A database error keeps
    /// today's env account (logged).
    pub fn owner_uses_stored_alpaca(&self, owner: UserId) -> bool {
        match self.has_alpaca_row(owner) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("user {owner}: cannot read stored connections, keeping the server account: {e:#}");
                false
            }
        }
    }

    /// `broker_for` for a non-owner with the server switch and ceilings injected (tests).
    pub fn account_for(&self, user: UserId, active: bool, server_live_switch: bool, ceilings: &LiveLimits) -> AlpacaAccount {
        let unconfigured = || AlpacaAccount::with_parts(None, AlpacaEnv::Paper, false, false, ceilings, &UserLiveLimits::default());
        if !active {
            return unconfigured();
        }
        let built = (|| -> Result<AlpacaAccount> {
            let env = self.active_env(user)?;
            let limits = self.user_limits(user)?;
            let (keys, verified) = match self.row(user, Provider::Alpaca, env.into())? {
                None => (None, false),
                Some(row) => {
                    let secret = self.unseal(user, Provider::Alpaca, env.into(), &row)?;
                    (secret.alpaca_keys(), row.verified_at.is_some())
                }
            };
            Ok(AlpacaAccount::with_parts(keys, env, verified, server_live_switch, ceilings, &limits))
        })();
        match built {
            Ok(a) => a,
            Err(e) => {
                tracing::error!("user {user}: Alpaca connection unusable, trading disabled: {e}");
                unconfigured()
            }
        }
    }

    /// Re-encrypt every row under the current key; `old` decrypts. Returns rows rewritten.
    /// All or nothing (one immediate transaction). Rows that already open under the current
    /// key are left alone, so a re-run after an interruption is safe.
    pub fn rotate(&self, old: &MasterKey) -> Result<usize> {
        let new = self.key()?;
        if bool::from(new.bytes().ct_eq(old.bytes())) {
            bail!("the old and new master keys are the same");
        }
        let mut conn = self.db.connect()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        type SealedRow = (i64, String, String, Vec<u8>, Vec<u8>);
        let rows: Vec<SealedRow> = {
            let mut stmt = tx.prepare("SELECT user_id, provider, env, nonce, ciphertext FROM credentials")?;
            let it = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
            it.collect::<rusqlite::Result<_>>()?
        };
        let mut rewritten = 0;
        for (user, provider, env, nonce, ct) in rows {
            let a = aad(user, &provider, &env);
            let plain = match open_sealed(old, &a, &nonce, &ct) {
                Ok(p) => p,
                Err(_) if open_sealed(new, &a, &nonce, &ct).is_ok() => continue,
                Err(_) => bail!(
                    "a stored connection (user {user}, {provider}/{env}) opens with neither key; nothing was changed"
                ),
            };
            let (n2, ct2) = seal(new, &a, &plain)?;
            tx.execute(
                "UPDATE credentials SET nonce = ?4, ciphertext = ?5, key_version = key_version + 1
                 WHERE user_id = ?1 AND provider = ?2 AND env = ?3",
                params![user, provider, env, &n2[..], ct2],
            )?;
            rewritten += 1;
        }
        tx.commit()?;
        Ok(rewritten)
    }
}

// --- v5: server environment keys (section 2.3) ---------------------------------------------

/// The server environment's provider keys, read once (`from_env`) or built by a test. The
/// second step of the resolution order: the owner's fallback, and what
/// `ADT_SHARE_SERVER_KEYS=true` lends to others for the model and news kinds.
#[derive(Clone, Debug, Default)]
pub struct ServerKeys {
    /// `ALPACA_API_KEY` / `ALPACA_SECRET_KEY` are set; `ALPACA_TRADING_BASE_URL` decides which env.
    pub alpaca_env: Option<AlpacaEnv>,
    /// `TYPESAFE_API_KEY` (+ `TYPESAFE_BASE_URL`, `TYPESAFE_MODEL`) as a `model/default` secret.
    pub typesafe: Option<Secret>,
    /// `NEWS_API_KEY`.
    pub newsapi: Option<Secret>,
    /// `ANTHROPIC_API_KEY` (+ `ADT_ANTHROPIC_MODEL`).
    pub anthropic: Option<Secret>,
    /// `OPENAI_API_KEY` (+ `OPENAI_BASE_URL`, `ADT_OPENAI_MODEL`).
    pub openai: Option<Secret>,
}

fn env_secret(provider: Provider, pairs: &[(&str, Option<String>)]) -> Option<Secret> {
    let fields: Fields = pairs.iter().filter_map(|(k, v)| v.clone().map(|v| (k.to_string(), v))).collect();
    fields.contains_key("api_key").then(|| Secret::new(provider, Env::Default, &fields))
}

impl ServerKeys {
    pub fn from_env() -> Self {
        let s = config::secret;
        ServerKeys {
            alpaca_env: crate::http::alpaca_configured().then(|| if crate::alpaca::is_live() { AlpacaEnv::Live } else { AlpacaEnv::Paper }),
            typesafe: env_secret(
                Provider::Model,
                &[
                    ("api_key", s("TYPESAFE_API_KEY")),
                    ("base_url", s("TYPESAFE_BASE_URL")),
                    ("model", s("TYPESAFE_MODEL").or_else(|| s("TYPESAFE_DEFAULT_MODEL"))),
                ],
            ),
            newsapi: env_secret(Provider::Newsapi, &[("api_key", s("NEWS_API_KEY"))]),
            anthropic: env_secret(Provider::Anthropic, &[("api_key", s("ANTHROPIC_API_KEY")), ("model", s("ADT_ANTHROPIC_MODEL"))]),
            openai: env_secret(
                Provider::Openai,
                &[("api_key", s("OPENAI_API_KEY")), ("base_url", s("OPENAI_BASE_URL")), ("model", s("ADT_OPENAI_MODEL"))],
            ),
        }
    }

    /// The env secret of a model or news provider (never Alpaca: its keys stay in `alpaca.rs`).
    pub fn secret(&self, provider: Provider) -> Option<&Secret> {
        match provider {
            Provider::Alpaca => None,
            Provider::Model => self.typesafe.as_ref(),
            Provider::Newsapi => self.newsapi.as_ref(),
            Provider::Anthropic => self.anthropic.as_ref(),
            Provider::Openai => self.openai.as_ref(),
        }
    }

    /// True when the environment configures this slot.
    pub fn has(&self, provider: Provider, env: Env) -> bool {
        match provider {
            Provider::Alpaca => self.alpaca_env.map(Env::from) == Some(env),
            p => self.secret(p).is_some(),
        }
    }

    /// True when any provider is configured in the environment.
    pub fn any(&self) -> bool {
        self.alpaca_env.is_some() || Provider::ALL.into_iter().any(|p| self.secret(p).is_some())
    }
}

/// The model ids to offer for a slot: the stored list (OpenAI-compatible, after a check),
/// the configured model first, then the provider's suggestions; no duplicates.
fn offered_models(provider: Provider, configured: Option<&str>, stored: Option<&serde_json::Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |m: &str| {
        if crate::judge::valid_model_id(m) && !out.iter().any(|x| x == m) {
            out.push(m.to_string());
        }
    };
    if let Some(m) = configured {
        push(m);
    }
    if let Some(serde_json::Value::Array(a)) = stored {
        for m in a.iter().filter_map(serde_json::Value::as_str) {
            push(m);
        }
    }
    for m in provider.models() {
        push(m);
    }
    out
}

// --- v5 selection (section 2.3, 2.4, 2.8) -------------------------------------------------------

fn parse_chain(raw: &str, user: UserId) -> Vec<crate::judge::JudgeRef> {
    match serde_json::from_str::<Vec<crate::judge::JudgeRef>>(raw) {
        Ok(c) if crate::judge::check_chain(&c).is_ok() => c,
        _ => {
            tracing::warn!("user {user}: stored judge chain is not valid; using automatic selection");
            vec![]
        }
    }
}

fn parse_sources(raw: &str) -> Vec<NewsSource> {
    let mut got: Vec<NewsSource> = serde_json::from_str::<Vec<String>>(raw)
        .unwrap_or_default()
        .iter()
        .filter_map(|s| NewsSource::parse(s))
        .collect();
    got.sort();
    got.dedup();
    if got.is_empty() {
        NewsSource::ALL.to_vec()
    } else {
        got
    }
}

impl Vault {
    /// The user's `user_prefs` row, or `UserPrefs::default()` when there is none. A stored
    /// value that does not parse falls back to its default (logged, never fatal).
    pub fn prefs(&self, user: UserId) -> Result<UserPrefs> {
        let conn = self.db.connect()?;
        let row = conn
            .query_row(
                "SELECT active_broker, judge_chain, news_sources, newsbot_allow_any_model, onboarding_done_at, updated_at
                 FROM user_prefs WHERE user_id = ?1",
                params![user],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((broker, chain, sources, allow_any, onboarding, updated)) = row else {
            return Ok(UserPrefs::default());
        };
        let active_broker = Provider::parse(&broker).filter(|p| p.kind() == ProviderKind::Trading).unwrap_or(Provider::Alpaca);
        Ok(UserPrefs {
            active_broker,
            judge_chain: parse_chain(&chain, user),
            news_sources: parse_sources(&sources),
            newsbot_allow_any_model: allow_any != 0,
            onboarding_done_at: onboarding,
            updated_at: Some(updated),
        })
    }

    /// Insert or replace the user's `user_prefs` row (sets `updated_at`). Validation of the
    /// chain and the sources is the caller's (the selection route), not this store's; a
    /// chain longer than `MAX_JUDGE_CHAIN` is still refused here as a last guard.
    pub fn set_prefs(&self, user: UserId, prefs: &UserPrefs) -> Result<()> {
        if prefs.judge_chain.len() > MAX_JUDGE_CHAIN {
            return Err(VaultError::Invalid(format!("at most {MAX_JUDGE_CHAIN} judges")).into());
        }
        let chain = serde_json::to_string(&prefs.judge_chain)?;
        let mut sources = prefs.news_sources.clone();
        sources.sort();
        sources.dedup();
        let sources = serde_json::to_string(&sources.iter().map(|s| s.as_str()).collect::<Vec<_>>())?;
        let conn = self.db.connect()?;
        conn.execute(
            "INSERT INTO user_prefs (user_id, active_broker, judge_chain, news_sources, newsbot_allow_any_model, onboarding_done_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(user_id) DO UPDATE SET active_broker = excluded.active_broker, judge_chain = excluded.judge_chain,
                news_sources = excluded.news_sources, newsbot_allow_any_model = excluded.newsbot_allow_any_model,
                onboarding_done_at = excluded.onboarding_done_at, updated_at = excluded.updated_at",
            params![
                user,
                prefs.active_broker.as_str(),
                chain,
                sources,
                prefs.newsbot_allow_any_model as i64,
                prefs.onboarding_done_at,
                now_ts()
            ],
        )?;
        Ok(())
    }

    /// Every provider slot this user can use, in catalogue order, after the resolution
    /// order of section 2.3 (own vault row, then server env for the owner or, when `share`
    /// is true, for a non-owner's model and news kinds; trading never falls back for a
    /// non-owner). Slots that resolve to nothing are left out. The single implementation of
    /// that order: routes, `JudgeChain::for_user` and onboarding all call this.
    pub fn resolved(&self, user: &UserRecord, share: bool) -> Result<Vec<ResolvedConnection>> {
        self.resolved_with(user, share, &ServerKeys::from_env())
    }

    /// `resolved` against explicit server keys (tests never read the process environment).
    ///
    /// The owner's Alpaca slots fall back to the environment only while the owner has no
    /// Alpaca row at all, which is the same rule `broker_for` and `clients::MarketData`
    /// use, so quotes, orders and this list always name the same account.
    pub fn resolved_with(&self, user: &UserRecord, share: bool, keys: &ServerKeys) -> Result<Vec<ResolvedConnection>> {
        let rows = self.list(user.id)?;
        let owner = user.is_owner();
        let owner_alpaca_rows = rows.iter().any(|c| c.provider == Provider::Alpaca);
        let mut out = Vec::new();
        for spec in provider_specs() {
            let (p, e) = (spec.provider, spec.env);
            if let Some(info) = rows.iter().find(|c| c.provider == p && c.env == e) {
                let models = offered_models(p, info.extra.get("model").and_then(serde_json::Value::as_str), info.extra.get("models"));
                out.push(ResolvedConnection { provider: p, env: e, kind: p.kind(), source: ConnectionSource::Vault, info: Some(info.clone()), models });
                continue;
            }
            let source = match p.kind() {
                ProviderKind::Trading if owner && !owner_alpaca_rows && keys.has(p, e) => Some(ConnectionSource::Env),
                ProviderKind::Trading => None,
                _ if !keys.has(p, e) => None,
                _ if owner => Some(ConnectionSource::Env),
                _ if share => Some(ConnectionSource::Shared),
                _ => None,
            };
            if let Some(source) = source {
                let configured = keys.secret(p).and_then(|s| s.get("model"));
                out.push(ResolvedConnection { provider: p, env: e, kind: p.kind(), source, info: None, models: offered_models(p, configured, None) });
            }
        }
        Ok(out)
    }

    /// True when this user has any stored Alpaca connection. For the owner this switches
    /// trading and market data from the server environment to the stored keys (2.3).
    pub fn has_alpaca_row(&self, user: UserId) -> Result<bool> {
        Ok(self.list(user)?.iter().any(|c| c.provider == Provider::Alpaca))
    }

    /// Store the model ids a check returned (`extra_json.models`, OpenAI-compatible) without
    /// touching the sealed fields. No row is `NotFound`.
    pub fn set_models(&self, user: UserId, provider: Provider, env: Env, models: &[String]) -> Result<()> {
        let conn = self.db.connect()?;
        let extra: Option<String> = conn
            .query_row(
                "SELECT extra_json FROM credentials WHERE user_id = ?1 AND provider = ?2 AND env = ?3",
                params![user, provider.as_str(), env.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        let extra = extra.ok_or(VaultError::NotFound)?;
        let mut obj = match serde_json::from_str::<serde_json::Value>(&extra) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
        obj.insert("models".into(), serde_json::json!(models));
        conn.execute(
            "UPDATE credentials SET extra_json = ?4 WHERE user_id = ?1 AND provider = ?2 AND env = ?3",
            params![user, provider.as_str(), env.as_str(), serde_json::Value::Object(obj).to_string()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::auth::testing::{add_user, auth_in};
    use crate::auth::{AuthState, Role};

    pub const TEST_KEY_ID: &str = "PKTESTKEYID0042ABCD";
    pub const TEST_SECRET: &str = "sk-very-secret-value-0xDEADBEEF";

    pub fn alpaca_fields() -> Fields {
        let mut f = Fields::new();
        f.insert("key_id".into(), TEST_KEY_ID.into());
        f.insert("secret".into(), TEST_SECRET.into());
        f
    }

    pub fn test_key() -> MasterKey {
        MasterKey::from_base64(&MasterKey::generate_base64()).unwrap()
    }

    pub fn key_copy(k: &MasterKey) -> MasterKey {
        MasterKey::from_base64(&base64::engine::general_purpose::STANDARD.encode(k.bytes())).unwrap()
    }

    /// An auth db with two non-owner traders, and a vault over it.
    pub fn setup(dir: &std::path::Path, key: Option<MasterKey>) -> (AuthState, Arc<Vault>, UserId, UserId) {
        let auth = auth_in(dir);
        let a = add_user(&auth, "alice", Role::Trader).user.id;
        let b = add_user(&auth, "bob", Role::Trader).user.id;
        let vault = Vault::new(auth.db.clone(), key);
        (auth, vault, a, b)
    }

    fn server() -> LiveLimits {
        LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 }
    }

    #[test]
    fn provider_spec_is_complete_and_serializes() {
        let specs = provider_specs();
        let keys: Vec<(&str, &str)> = specs.iter().map(|s| (s.provider.as_str(), s.env.as_str())).collect();
        // docs/design/v5.md 7.5: the catalogue has 5 providers (6 cards) since v5.
        assert_eq!(
            keys,
            vec![
                ("alpaca", "paper"),
                ("alpaca", "live"),
                ("model", "default"),
                ("newsapi", "default"),
                ("anthropic", "default"),
                ("openai", "default")
            ]
        );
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
    fn catalogue_lists_five_providers_with_kinds() {
        // v5 2.2: five providers, stored strings unchanged for the first three.
        assert_eq!(Provider::ALL.len(), 5);
        let names: Vec<&str> = Provider::ALL.iter().map(|p| p.as_str()).collect();
        assert_eq!(names, ["alpaca", "model", "newsapi", "anthropic", "openai"]);
        let kinds: Vec<ProviderKind> = Provider::ALL.iter().map(|p| p.kind()).collect();
        use ProviderKind::*;
        assert_eq!(kinds, [Trading, Model, News, Model, Model]);
        assert_eq!(serde_json::to_value(Provider::Openai).unwrap(), "openai");
        assert_eq!(serde_json::from_value::<Provider>(serde_json::json!("anthropic")).unwrap(), Provider::Anthropic);
        for p in [Provider::Anthropic, Provider::Openai] {
            assert_eq!(p.envs(), &[Env::Default]);
            assert_eq!(p.hint_field(), "api_key");
            assert!(p.fields().iter().all(|f| f.secret == (f.name == "api_key")), "only the key is secret");
        }
        assert_eq!(Provider::Anthropic.models()[0], ANTHROPIC_DEFAULT_MODEL);
        assert!(Provider::Openai.fields().iter().any(|f| f.name == "model" && f.required));
        let specs = serde_json::to_value(provider_specs()).unwrap();
        let anthropic = specs.as_array().unwrap().iter().find(|s| s["provider"] == "anthropic").unwrap();
        assert_eq!(anthropic["kind"], "model");
        assert_eq!(anthropic["models"][0], "claude-haiku-5-5");
        assert!(anthropic["help_url"].is_string());
        assert_eq!(anthropic["fields"][1]["default"], "claude-haiku-5-5");
        assert!(specs[0]["fields"][0]["placeholder"].is_null());
        // The new providers' fields are checked like the Typesafe ones.
        let f = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Fields>();
        assert!(normalize(Provider::Openai, Env::Default, &f(&[("api_key", "sk-123456789012")])).is_err(), "model is required");
        assert!(normalize(Provider::Openai, Env::Default, &f(&[("api_key", "sk-123456789012"), ("model", "bad model")])).is_err());
        assert!(normalize(Provider::Openai, Env::Default, &f(&[("api_key", "k"), ("model", "m"), ("base_url", "http://10.0.0.1")])).is_err());
        let ok = normalize(Provider::Anthropic, Env::Default, &f(&[("api_key", "sk-ant-123456789012"), ("model", "claude-sonnet-5-5")])).unwrap();
        assert_eq!(ok.get("model"), Some("claude-sonnet-5-5"));
        // Defaults for a user with no prefs row.
        let d = UserPrefs::default();
        assert!(d.automatic() && !d.newsbot_allow_any_model && d.onboarding_done_at.is_none());
        assert_eq!(d.news_sources, NewsSource::ALL.to_vec());
        assert_eq!(serde_json::to_value(&d.news_sources).unwrap(), serde_json::json!(["alpaca_news", "newsapi"]));
        assert_eq!(serde_json::to_value(ConnectionSource::Shared).unwrap(), "shared");
    }

    #[test]
    fn secrets_and_keys_never_print() {
        let s = Secret::new(Provider::Alpaca, Env::Paper, &alpaca_fields());
        assert_eq!(s.alpaca_keys().unwrap().key_id.as_str(), TEST_KEY_ID);
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("very-secret") && !dbg.contains(TEST_KEY_ID), "{dbg}");
        let k = MasterKey::from_base64(&MasterKey::generate_base64()).unwrap();
        assert_eq!(format!("{k:?}"), "MasterKey(<redacted>)");
        assert!(MasterKey::from_base64("c2hvcnQ=").is_err());
        assert!(MasterKey::from_base64("not base64 at all!").is_err());
    }

    #[test]
    fn round_trip_keeps_extra_and_never_stores_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, a, _) = setup(dir.path(), Some(test_key()));
        let info = vault.save(a, Provider::Alpaca, Env::Paper, &alpaca_fields(), true).unwrap();
        assert_eq!(info.key_hint, "ABCD");
        assert!(info.verified_at.is_some());
        let s = vault.load(a, Provider::Alpaca, Env::Paper).unwrap().unwrap();
        let k = s.alpaca_keys().unwrap();
        assert_eq!((k.key_id.as_str(), k.secret.as_str()), (TEST_KEY_ID, TEST_SECRET));

        let mut m = Fields::new();
        m.insert("api_key".into(), "model-key-123456789".into());
        m.insert("base_url".into(), "https://models.example.com/".into());
        m.insert("model".into(), "jev-2".into());
        let info = vault.save(a, Provider::Model, Env::Default, &m, false).unwrap();
        assert_eq!(info.extra, serde_json::json!({"base_url": "https://models.example.com", "model": "jev-2"}));
        assert!(info.verified_at.is_none());
        let s = vault.load(a, Provider::Model, Env::Default).unwrap().unwrap();
        assert_eq!(s.get("api_key"), Some("model-key-123456789"));
        assert_eq!(s.get("base_url"), Some("https://models.example.com"));
        assert_eq!(s.get("model"), Some("jev-2"));

        // The database file never holds a secret in clear.
        let conn = auth.db.connect().unwrap();
        let mut stmt = conn.prepare("SELECT key_hint, ciphertext, extra_json FROM credentials").unwrap();
        let rows: Vec<(String, Vec<u8>, String)> =
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect();
        for (hint, ct, extra) in rows {
            let all = format!("{hint}{}{extra}", String::from_utf8_lossy(&ct));
            for s in [TEST_KEY_ID, TEST_SECRET, "model-key-123456789"] {
                assert!(!all.contains(s));
            }
        }
        let list = vault.list(a).unwrap();
        assert_eq!(list.iter().map(|c| (c.provider, c.env)).collect::<Vec<_>>(), vec![(Provider::Alpaca, Env::Paper), (Provider::Model, Env::Default)]);
        let json = serde_json::to_string(&list).unwrap();
        assert!(!json.contains(TEST_SECRET) && !json.contains(TEST_KEY_ID) && !json.contains("model-key"), "{json}");
    }

    #[test]
    fn ciphertext_moved_to_another_user_provider_or_env_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, a, b) = setup(dir.path(), Some(test_key()));
        vault.save(a, Provider::Alpaca, Env::Paper, &alpaca_fields(), true).unwrap();
        let conn = auth.db.connect().unwrap();
        let copy = |user: UserId, provider: &str, env: &str| {
            conn.execute(
                "INSERT OR REPLACE INTO credentials (user_id, provider, env, key_hint, nonce, ciphertext, extra_json, verified_at, created_at, updated_at)
                 SELECT ?1, ?2, ?3, key_hint, nonce, ciphertext, extra_json, verified_at, created_at, updated_at
                 FROM credentials WHERE user_id = ?4 AND provider = 'alpaca' AND env = 'paper'",
                params![user, provider, env, a],
            )
            .unwrap();
        };
        copy(b, "alpaca", "paper");
        copy(a, "alpaca", "live");
        copy(a, "newsapi", "default");
        for (u, p, e) in [(b, Provider::Alpaca, Env::Paper), (a, Provider::Alpaca, Env::Live), (a, Provider::Newsapi, Env::Default)] {
            let err = vault.load(u, p, e).unwrap_err();
            assert!(matches!(err.downcast_ref::<VaultError>(), Some(VaultError::Decrypt)), "{err}");
        }
        // The original still opens.
        assert!(vault.load(a, Provider::Alpaca, Env::Paper).unwrap().is_some());
        // A moved row never becomes B's broker keys.
        let acct = vault.account_for(b, true, true, &server());
        assert!(!acct.configured());
        assert_eq!(acct.mode(), None);
    }

    #[test]
    fn wrong_master_key_fails_and_no_key_is_503_material() {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, a, _) = setup(dir.path(), Some(test_key()));
        vault.save(a, Provider::Newsapi, Env::Default, &Fields::from([("api_key".to_string(), "newsapi-key-0000111".to_string())]), true).unwrap();
        let other = Vault::new(auth.db.clone(), Some(test_key()));
        let err = other.load(a, Provider::Newsapi, Env::Default).unwrap_err();
        assert!(matches!(err.downcast_ref::<VaultError>(), Some(VaultError::Decrypt)));
        let keyless = Vault::new(auth.db.clone(), None);
        assert!(!keyless.key_configured());
        let err = keyless.save(a, Provider::Alpaca, Env::Paper, &alpaca_fields(), false).unwrap_err();
        assert!(matches!(err.downcast_ref::<VaultError>(), Some(VaultError::NoMasterKey)));
        let err = keyless.load(a, Provider::Newsapi, Env::Default).unwrap_err();
        assert!(matches!(err.downcast_ref::<VaultError>(), Some(VaultError::NoMasterKey)));
        // No row, no key: just None (clients.rs relies on this).
        assert!(keyless.load(a, Provider::Model, Env::Default).unwrap().is_none());
        // Listing and deleting need no key.
        assert_eq!(keyless.list(a).unwrap().len(), 1);
        assert!(keyless.delete(a, Provider::Newsapi, Env::Default).unwrap());
    }

    #[test]
    fn fields_are_validated() {
        let bad = |p: Provider, e: Env, pairs: &[(&str, &str)]| {
            let f: Fields = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            normalize(p, e, &f).unwrap_err()
        };
        assert!(matches!(bad(Provider::Alpaca, Env::Paper, &[("key_id", "PK1234567890")]), VaultError::Invalid(_)));
        assert!(matches!(bad(Provider::Alpaca, Env::Default, &[("key_id", "a"), ("secret", "b")]), VaultError::Invalid(_)));
        assert!(matches!(bad(Provider::Newsapi, Env::Default, &[("api_key", "k"), ("evil", "x")]), VaultError::Invalid(_)));
        assert!(matches!(bad(Provider::Newsapi, Env::Default, &[("api_key", "line\nbreak")]), VaultError::Invalid(_)));
        for url in ["http://models.example.com", "https://localhost", "https://127.0.0.1", "https://[::1]/", "https://u:p@h.example.com", "https://169.254.169.254", "https://x.internal", "not a url"] {
            let e = bad(Provider::Model, Env::Default, &[("api_key", "k123456789012"), ("base_url", url)]);
            assert!(matches!(e, VaultError::Invalid(_)), "{url}");
        }
        assert!(matches!(bad(Provider::Model, Env::Default, &[("api_key", "k"), ("model", "a b")]), VaultError::Invalid(_)));
        // Error messages never echo a value.
        let e = bad(Provider::Newsapi, Env::Default, &[("api_key", "SECRETVALUE\u{7}")]);
        assert!(!e.to_string().contains("SECRETVALUE"));
        // Hints count characters and stay short for short keys.
        assert_eq!(key_hint("ééééééééééééABCD"), "ABCD");
        assert_eq!(key_hint("short"), "");
        assert_eq!(key_hint("12345678"), "78");
    }

    #[test]
    fn rotation_re_encrypts_every_row_and_is_rerunnable() {
        let dir = tempfile::tempdir().unwrap();
        let old = test_key();
        let (auth, vault, a, b) = setup(dir.path(), Some(key_copy(&old)));
        vault.save(a, Provider::Alpaca, Env::Paper, &alpaca_fields(), true).unwrap();
        vault.save(b, Provider::Alpaca, Env::Live, &alpaca_fields(), true).unwrap();
        vault.save(b, Provider::Newsapi, Env::Default, &Fields::from([("api_key".to_string(), "newsapi-key-0000111".to_string())]), false).unwrap();
        let before: Vec<Vec<u8>> = {
            let c = auth.db.connect().unwrap();
            let mut s = c.prepare("SELECT ciphertext FROM credentials ORDER BY user_id, provider, env").unwrap();
            let v = s.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
            v
        };
        let new = test_key();
        let rotated = Vault::new(auth.db.clone(), Some(key_copy(&new)));
        assert_eq!(rotated.rotate(&old).unwrap(), 3);
        assert_eq!(rotated.rotate(&old).unwrap(), 0, "a re-run skips rows already under the new key");
        let c = auth.db.connect().unwrap();
        let after: Vec<(Vec<u8>, i64)> = {
            let mut s = c.prepare("SELECT ciphertext, key_version FROM credentials ORDER BY user_id, provider, env").unwrap();
            let v = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect();
            v
        };
        for ((ct, ver), old_ct) in after.iter().zip(&before) {
            assert_ne!(ct, old_ct);
            assert_eq!(*ver, 2);
        }
        assert!(rotated.load(a, Provider::Alpaca, Env::Paper).unwrap().is_some());
        assert!(rotated.load(b, Provider::Newsapi, Env::Default).unwrap().is_some());
        assert!(vault.load(a, Provider::Alpaca, Env::Paper).is_err(), "the old key no longer opens");
        // Same key twice is refused; a row under neither key aborts the whole rotation.
        assert!(rotated.rotate(&key_copy(&new)).is_err());
        let third = Vault::new(auth.db.clone(), Some(test_key()));
        assert!(third.rotate(&test_key()).is_err());
        assert!(rotated.load(a, Provider::Alpaca, Env::Paper).unwrap().is_some(), "an aborted rotation changes nothing");
    }

    #[test]
    fn active_env_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let (_auth, vault, a, b) = setup(dir.path(), Some(test_key()));
        assert_eq!(vault.active_env(a).unwrap(), AlpacaEnv::Paper);
        // Live needs a verified live connection.
        assert!(vault.set_active_env(a, AlpacaEnv::Live).is_err());
        vault.save(a, Provider::Alpaca, Env::Live, &alpaca_fields(), false).unwrap();
        let err = vault.set_active_env(a, AlpacaEnv::Live).unwrap_err();
        assert!(matches!(err.downcast_ref::<VaultError>(), Some(VaultError::Conflict(_))));
        vault.save(a, Provider::Alpaca, Env::Live, &alpaca_fields(), true).unwrap();
        vault.set_active_env(a, AlpacaEnv::Live).unwrap();
        assert_eq!(vault.active_env(a).unwrap(), AlpacaEnv::Live);
        assert_eq!(vault.active_env(b).unwrap(), AlpacaEnv::Paper);
        // A verified re-save keeps live; an unverified one drops back to paper.
        vault.save(a, Provider::Alpaca, Env::Live, &alpaca_fields(), true).unwrap();
        assert_eq!(vault.active_env(a).unwrap(), AlpacaEnv::Live);
        vault.save(a, Provider::Alpaca, Env::Live, &alpaca_fields(), false).unwrap();
        assert_eq!(vault.active_env(a).unwrap(), AlpacaEnv::Paper);
        // Deleting the live connection drops back to paper too.
        vault.save(a, Provider::Alpaca, Env::Live, &alpaca_fields(), true).unwrap();
        vault.set_active_env(a, AlpacaEnv::Live).unwrap();
        assert!(vault.delete(a, Provider::Alpaca, Env::Live).unwrap());
        assert_eq!(vault.active_env(a).unwrap(), AlpacaEnv::Paper);
        // Keys removed behind the vault's back (the admin reset statement), then re-added:
        // a fresh insert never resumes live without the step-up.
        vault.save(a, Provider::Alpaca, Env::Live, &alpaca_fields(), true).unwrap();
        vault.set_active_env(a, AlpacaEnv::Live).unwrap();
        _auth.db.connect().unwrap().execute("DELETE FROM credentials WHERE user_id = ?1", params![a]).unwrap();
        vault.save(a, Provider::Alpaca, Env::Live, &alpaca_fields(), true).unwrap();
        assert_eq!(vault.active_env(a).unwrap(), AlpacaEnv::Paper);
        assert_eq!(vault.delete_all(a).unwrap(), 1);

        let ceiling = server();
        let tight = UserLiveLimits { max_order_usd: Some(100.0), max_orders_per_day: Some(1), max_daily_loss_usd: None };
        vault.set_user_limits_within(a, &tight, &ceiling).unwrap();
        assert_eq!(vault.user_limits(a).unwrap(), tight);
        assert_eq!(vault.user_limits(b).unwrap(), UserLiveLimits::default());
        for over in [
            UserLiveLimits { max_order_usd: Some(501.0), ..Default::default() },
            UserLiveLimits { max_orders_per_day: Some(4), ..Default::default() },
            UserLiveLimits { max_daily_loss_usd: Some(f64::INFINITY), ..Default::default() },
            UserLiveLimits { max_order_usd: Some(-1.0), ..Default::default() },
        ] {
            let err = vault.set_user_limits_within(a, &over, &ceiling).unwrap_err();
            assert!(matches!(err.downcast_ref::<VaultError>(), Some(VaultError::Invalid(_))), "{over:?}");
        }
        assert_eq!(vault.user_limits(a).unwrap(), tight, "a refused change leaves the limits as they were");
    }

    #[test]
    fn broker_for_follows_the_live_rules() {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, a, b) = setup(dir.path(), Some(test_key()));
        let ceiling = server();
        // No keys: unconfigured, never the env keys.
        let acct = vault.account_for(a, true, true, &ceiling);
        assert!(!acct.configured() && acct.mode().is_none());
        // Paper keys: paper.
        vault.save(a, Provider::Alpaca, Env::Paper, &alpaca_fields(), false).unwrap();
        assert_eq!(vault.account_for(a, true, true, &ceiling).mode(), Some("paper"));
        // Live chosen with a verified live connection: live only with the server switch.
        vault.save(a, Provider::Alpaca, Env::Live, &alpaca_fields(), true).unwrap();
        vault.set_active_env(a, AlpacaEnv::Live).unwrap();
        assert_eq!(vault.account_for(a, true, true, &ceiling).mode(), Some("live"));
        let off = vault.account_for(a, true, false, &ceiling);
        assert_eq!(off.mode(), None, "switch off: not live and not paper");
        // User limits tighten the live account.
        vault.set_user_limits_within(a, &UserLiveLimits { max_order_usd: Some(50.0), ..Default::default() }, &ceiling).unwrap();
        assert_eq!(vault.account_for(a, true, true, &ceiling).live_limits().max_order_usd, 50.0);
        // Inactive users and other users get nothing.
        assert!(!vault.account_for(a, false, true, &ceiling).configured());
        assert!(!vault.account_for(b, true, true, &ceiling).configured());
        // Undecryptable keys: unconfigured.
        let wrong = Vault::new(auth.db.clone(), Some(test_key()));
        assert!(!wrong.account_for(a, true, true, &ceiling).configured());
    }

    fn record(auth: &AuthState, id: UserId) -> crate::auth::UserRecord {
        auth.user(id).unwrap().unwrap()
    }

    fn api(key: &str) -> Fields {
        [("api_key".to_string(), key.to_string())].into_iter().collect()
    }

    fn every_env_key() -> ServerKeys {
        ServerKeys {
            alpaca_env: Some(AlpacaEnv::Paper),
            typesafe: Some(Secret::new(Provider::Model, Env::Default, &api("env-typesafe"))),
            newsapi: Some(Secret::new(Provider::Newsapi, Env::Default, &api("env-news"))),
            anthropic: Some(Secret::new(Provider::Anthropic, Env::Default, &api("env-anthropic"))),
            openai: None,
        }
    }

    #[test]
    fn prefs_default_round_trip_and_tolerate_bad_rows() {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, a, b) = setup(dir.path(), Some(test_key()));
        let d = vault.prefs(a).unwrap();
        assert_eq!(d, UserPrefs::default());
        assert!(d.automatic() && d.updated_at.is_none());
        let mut p = d.clone();
        p.judge_chain = vec![crate::judge::JudgeRef::new(Provider::Anthropic, "claude-sonnet-5-5")];
        p.news_sources = vec![NewsSource::Newsapi];
        p.newsbot_allow_any_model = true;
        vault.set_prefs(a, &p).unwrap();
        let got = vault.prefs(a).unwrap();
        assert_eq!((got.judge_chain.clone(), got.news_sources.clone(), got.newsbot_allow_any_model), (p.judge_chain.clone(), p.news_sources.clone(), true));
        assert!(got.updated_at.is_some());
        assert_eq!(vault.prefs(b).unwrap(), UserPrefs::default(), "one user's prefs are not another's");
        // A fourth judge is refused by the store.
        let mut long = p.clone();
        long.judge_chain = (0..4).map(|i| crate::judge::JudgeRef::new(Provider::Openai, format!("m{i}"))).collect();
        assert!(vault.set_prefs(a, &long).is_err());
        // Rows that do not parse fall back to the defaults.
        auth.db
            .connect()
            .unwrap()
            .execute("UPDATE user_prefs SET judge_chain = 'nope', news_sources = '[\"x\"]' WHERE user_id = ?1", params![a])
            .unwrap();
        let got = vault.prefs(a).unwrap();
        assert!(got.automatic());
        assert_eq!(got.news_sources, NewsSource::ALL.to_vec());
    }

    #[test]
    fn resolution_order_truth_table() {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, a, _) = setup(dir.path(), Some(test_key()));
        let owner = record(&auth, crate::auth::OWNER_ID);
        let alice = record(&auth, a);
        let keys = every_env_key();
        let src = |r: &[ResolvedConnection], p: Provider, e: Env| r.iter().find(|c| c.provider == p && c.env == e).map(|c| c.source);
        // Owner, nothing stored: env for every key the server has.
        let r = vault.resolved_with(&owner, false, &keys).unwrap();
        assert_eq!(src(&r, Provider::Alpaca, Env::Paper), Some(ConnectionSource::Env));
        assert_eq!(src(&r, Provider::Alpaca, Env::Live), None);
        assert_eq!(src(&r, Provider::Model, Env::Default), Some(ConnectionSource::Env));
        assert_eq!(src(&r, Provider::Anthropic, Env::Default), Some(ConnectionSource::Env));
        assert_eq!(src(&r, Provider::Openai, Env::Default), None);
        // Owner's own row wins; one Alpaca row ends the env fallback for both Alpaca slots.
        vault.save(crate::auth::OWNER_ID, Provider::Anthropic, Env::Default, &api("owner-own"), true).unwrap();
        vault.save(crate::auth::OWNER_ID, Provider::Alpaca, Env::Live, &alpaca_fields(), true).unwrap();
        let r = vault.resolved_with(&owner, false, &keys).unwrap();
        assert_eq!(src(&r, Provider::Anthropic, Env::Default), Some(ConnectionSource::Vault));
        assert_eq!(src(&r, Provider::Alpaca, Env::Live), Some(ConnectionSource::Vault));
        assert_eq!(src(&r, Provider::Alpaca, Env::Paper), None);
        // Non-owner: nothing without sharing; with sharing, model and news only, never trading
        // and never the owner's own rows.
        assert!(vault.resolved_with(&alice, false, &keys).unwrap().is_empty());
        let r = vault.resolved_with(&alice, true, &keys).unwrap();
        assert_eq!(src(&r, Provider::Model, Env::Default), Some(ConnectionSource::Shared));
        assert_eq!(src(&r, Provider::Newsapi, Env::Default), Some(ConnectionSource::Shared));
        assert_eq!(src(&r, Provider::Anthropic, Env::Default), Some(ConnectionSource::Shared), "the env key, not the owner's row");
        assert!(r.iter().all(|c| c.provider != Provider::Alpaca && c.info.is_none()));
        // The user's own row wins over a shared key.
        vault.save(a, Provider::Newsapi, Env::Default, &api("alice-news"), true).unwrap();
        let r = vault.resolved_with(&alice, true, &keys).unwrap();
        assert_eq!(src(&r, Provider::Newsapi, Env::Default), Some(ConnectionSource::Vault));
        // No server keys at all: only the user's rows.
        let r = vault.resolved_with(&alice, true, &ServerKeys::default()).unwrap();
        assert_eq!(r.len(), 1);
        assert!(!format!("{r:?}").contains("alice-news") && !format!("{r:?}").contains("env-news"));
    }

    #[test]
    fn owner_broker_follows_a_stored_alpaca_row() {
        let dir = tempfile::tempdir().unwrap();
        let (_auth, vault, _, _) = setup(dir.path(), Some(test_key()));
        assert!(!vault.owner_uses_stored_alpaca(crate::auth::OWNER_ID));
        vault.save(crate::auth::OWNER_ID, Provider::Alpaca, Env::Paper, &alpaca_fields(), true).unwrap();
        assert!(vault.owner_uses_stored_alpaca(crate::auth::OWNER_ID));
        let acct = vault.account_for(crate::auth::OWNER_ID, true, false, &server());
        assert!(acct.configured());
    }

    #[test]
    fn master_key_file_is_created_once_private_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join(MASTER_KEY_FILE);
        let k1 = MasterKey::load_or_create(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let k2 = MasterKey::load_or_create(&path).unwrap();
        assert_eq!(k1.bytes(), k2.bytes(), "the second start reuses the key");
        std::fs::write(&path, "not a key").unwrap();
        let err = MasterKey::load_or_create(&path).err().unwrap().to_string();
        assert!(err.contains("not a valid master key"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not a key", "a bad file is never overwritten");
        assert_eq!(autogen_enabled(None).unwrap(), true);
        assert_eq!(autogen_enabled(Some("")).unwrap(), true);
        assert_eq!(autogen_enabled(Some("False")).unwrap(), false);
        assert!(autogen_enabled(Some("maybe")).is_err());
    }

    #[test]
    fn master_key_env_wins_and_autogen_false_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(MASTER_KEY_FILE);
        let off = crate::alpaca::tests::with_env(
            &[("ADT_MASTER_KEY", None), ("ADT_MASTER_KEY_FILE", None), ("ADT_MASTER_KEY_AUTOGEN", Some("false"))],
            || MasterKey::from_env_or_file(dir.path()).unwrap(),
        );
        assert!(off.is_none() && !file.exists());
        let env_key = MasterKey::generate_base64();
        let got = crate::alpaca::tests::with_env(
            &[("ADT_MASTER_KEY", Some(env_key.as_str())), ("ADT_MASTER_KEY_FILE", None), ("ADT_MASTER_KEY_AUTOGEN", None)],
            || MasterKey::from_env_or_file(dir.path()).unwrap(),
        );
        assert_eq!(got.unwrap().bytes(), MasterKey::from_base64(&env_key).unwrap().bytes());
        assert!(!file.exists(), "an env key never creates master.key");
        let auto = crate::alpaca::tests::with_env(
            &[("ADT_MASTER_KEY", None), ("ADT_MASTER_KEY_FILE", None), ("ADT_MASTER_KEY_AUTOGEN", None)],
            || MasterKey::from_env_or_file(dir.path()).unwrap(),
        );
        assert!(auto.is_some() && file.exists());
    }
}
