//! Settings from the project `.env` and the environment.
//!
//! As in the Python version, values in `.env` win over variables already exported in
//! the shell: a stale export must never silently shadow the key or limit in `.env`.
//! `ADT_ENV_FILE` points at a different env file (tests and dry runs use this so they
//! never pick up the real account settings), and `ADT_PROJECT_ROOT` sets the project
//! directory (static files, `data/`).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{bail, Result};

pub const MODES: [&str; 2] = ["review", "live"];

static ROOT: OnceLock<PathBuf> = OnceLock::new();

/// The project directory: `ADT_PROJECT_ROOT`, else the nearest ancestor of the current
/// directory (then of the executable) that holds `static/home.html`, else the current directory.
pub fn project_root() -> &'static Path {
    ROOT.get_or_init(|| {
        if let Some(root) = std::env::var_os("ADT_PROJECT_ROOT") {
            return PathBuf::from(root);
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        find_root(&cwd, std::env::current_exe().ok().as_deref())
    })
}

/// The marker page that identifies the project root (v5: the Home page).
const ROOT_MARKER: &str = "home.html";

/// The nearest ancestor of `cwd`, then of `exe`, that holds `static/home.html`; else `cwd`.
fn find_root(cwd: &Path, exe: Option<&Path>) -> PathBuf {
    let has_marker = |p: &Path| p.join("static").join(ROOT_MARKER).is_file();
    if let Some(found) = cwd.ancestors().find(|p| has_marker(p)) {
        return found.to_path_buf();
    }
    if let Some(found) = exe.and_then(|e| e.ancestors().find(|p| has_marker(p))) {
        return found.to_path_buf();
    }
    cwd.to_path_buf()
}

pub fn env_path() -> PathBuf {
    match std::env::var_os("ADT_ENV_FILE") {
        Some(p) => PathBuf::from(p),
        None => project_root().join(".env"),
    }
}

/// Parse KEY=VALUE lines, handling `export`, quotes and trailing comments.
pub fn parse_env_text(text: &str) -> Vec<(String, String)> {
    let mut values = Vec::new();
    for raw in text.lines() {
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') || !line.contains('=') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim_start();
        }
        let (key, value) = line.split_once('=').unwrap_or((line, ""));
        let key = key.trim();
        let mut value = value.trim().to_string();
        if value.starts_with('\'') || value.starts_with('"') {
            let quote = value.chars().next().unwrap();
            let inner = &value[1..];
            value = match inner.find(quote) {
                Some(end) => inner[..end].to_string(),
                None => inner.to_string(),
            };
        } else if let Some(at) = value.find(" #") {
            value = value[..at].trim_end().to_string();
        }
        if !key.is_empty() {
            values.push((key.to_string(), value));
        }
    }
    values
}

pub fn parse_env_file(path: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(path).map(|t| parse_env_text(&t)).unwrap_or_default()
}

/// Load the env file into the process environment, overriding existing values.
/// Call before any threads start.
pub fn load_env() {
    for (k, v) in parse_env_file(&env_path()) {
        std::env::set_var(k, v);
    }
}

/// A trimmed, non-empty environment value. When `NAME` is unset or empty, falls back to
/// the trimmed contents of the file named by `NAME_FILE` (Docker secrets, for example
/// `ADT_MASTER_KEY_FILE=/run/secrets/adt_master_key`). A non-empty `NAME` always wins.
pub fn secret(name: &str) -> Option<String> {
    secret_with(name, |k| std::env::var(k).ok(), |p| std::fs::read_to_string(p).ok())
}

/// `secret` over injected lookups, so the fallback is testable without touching process env.
fn secret_with(
    name: &str,
    var: impl Fn(&str) -> Option<String>,
    read_file: impl Fn(&Path) -> Option<String>,
) -> Option<String> {
    let clean = |v: String| Some(v.trim().to_string()).filter(|v| !v.is_empty());
    if let Some(v) = var(name).and_then(clean) {
        return Some(v);
    }
    let file = var(&format!("{name}_FILE")).and_then(clean)?;
    match read_file(Path::new(&file)) {
        Some(text) => clean(text),
        None => {
            // The path only, never the contents.
            tracing::warn!("{name}_FILE points at {file:?}, which cannot be read");
            None
        }
    }
}

pub fn env_str(name: &str, default: &str) -> String {
    secret(name).unwrap_or_else(|| default.to_string())
}

/// Lenient float: unset or unparseable falls back to the default.
pub fn env_f64(name: &str, default: f64) -> f64 {
    secret(name).and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Lenient integer (accepts "5" and "5.0").
pub fn env_i64(name: &str, default: i64) -> i64 {
    secret(name)
        .and_then(|v| v.parse::<i64>().ok().or_else(|| v.parse::<f64>().ok().map(|f| f as i64)))
        .unwrap_or(default)
}

pub fn env_bool(name: &str) -> bool {
    matches!(env_str(name, "false").to_lowercase().as_str(), "1" | "true" | "yes")
}

/// Strict float: unparseable is an error (settings that guard money must not silently default).
pub fn strict_f64(env: &HashMap<String, String>, name: &str, default: f64) -> Result<f64> {
    match env.get(name).map(|v| v.trim()).filter(|v| !v.is_empty()) {
        None => Ok(default),
        Some(v) => v.parse().map_err(|_| anyhow::anyhow!("{name} must be a number, got {v:?}")),
    }
}

pub fn strict_i64(env: &HashMap<String, String>, name: &str, default: i64) -> Result<i64> {
    match env.get(name).map(|v| v.trim()).filter(|v| !v.is_empty()) {
        None => Ok(default),
        Some(v) => v.parse().map_err(|_| anyhow::anyhow!("{name} must be a whole number, got {v:?}")),
    }
}

pub fn get<'a>(env: &'a HashMap<String, String>, name: &str, default: &'a str) -> &'a str {
    env.get(name).map(|v| v.trim()).filter(|v| !v.is_empty()).unwrap_or(default)
}

pub fn process_env() -> HashMap<String, String> {
    std::env::vars().collect()
}

pub fn symbol_list(raw: &str) -> Vec<String> {
    raw.split(',').map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty()).collect()
}

/// Hard limits enforced by the order guard. Dollar amounts, not percentages:
/// the guard sees only the order, not the account balance.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Limits {
    pub mode: String,
    pub max_order_usd: f64,
    pub max_orders_per_day: i64,
    pub review_window_minutes: i64,
    pub allowed_symbols: BTreeSet<String>,
    pub allow_options: bool,
    pub allow_crypto: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            mode: "review".into(),
            max_order_usd: 500.0,
            max_orders_per_day: 3,
            review_window_minutes: 15,
            allowed_symbols: BTreeSet::new(),
            allow_options: false,
            allow_crypto: false,
        }
    }
}

pub fn load_limits_from(env: &HashMap<String, String>) -> Result<Limits> {
    let mode = get(env, "TRADER_MODE", "review").to_lowercase();
    if !MODES.contains(&mode.as_str()) {
        bail!("TRADER_MODE must be one of {:?}, got {:?}", MODES, mode);
    }
    let b = |n: &str| matches!(get(env, n, "false").to_lowercase().as_str(), "1" | "true" | "yes");
    Ok(Limits {
        mode,
        max_order_usd: strict_f64(env, "TRADER_MAX_ORDER_USD", 500.0)?,
        max_orders_per_day: strict_i64(env, "TRADER_MAX_ORDERS_PER_DAY", 3)?,
        review_window_minutes: strict_i64(env, "TRADER_REVIEW_WINDOW_MINUTES", 15)?,
        allowed_symbols: symbol_list(get(env, "TRADER_ALLOWED_SYMBOLS", "")).into_iter().collect(),
        allow_options: b("TRADER_ALLOW_OPTIONS"),
        allow_crypto: b("TRADER_ALLOW_CRYPTO"),
    })
}

pub fn load_limits() -> Result<Limits> {
    load_limits_from(&process_env())
}

/// Soft sizing rules used when proposing trades (fractions of account equity).
#[derive(Debug, Clone, serde::Serialize)]
pub struct Sizing {
    pub max_position_pct: f64,
    pub max_symbol_pct: f64,
    pub stop_loss_pct: f64,
}

impl Default for Sizing {
    fn default() -> Self {
        Sizing { max_position_pct: 0.10, max_symbol_pct: 0.25, stop_loss_pct: 3.0 }
    }
}

pub fn load_sizing() -> Result<Sizing> {
    let env = process_env();
    Ok(Sizing {
        max_position_pct: strict_f64(&env, "MAX_POSITION_PERCENTAGE", 0.10)?,
        max_symbol_pct: strict_f64(&env, "MAX_PORTFOLIO_ALLOCATION", 0.25)?,
        stop_loss_pct: strict_f64(&env, "STOP_LOSS_PCT", 3.0)?,
    })
}

pub fn journal_path() -> PathBuf {
    let raw = secret("TRADER_JOURNAL_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| project_root().join("data").join("journal.db"));
    if raw.is_absolute() {
        raw
    } else {
        project_root().join(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_root_is_found_from_a_subdirectory_by_the_home_page() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let sub = root.join("apps").join("docs");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(root.join("static")).unwrap();
        // The retired v4 page no longer marks the root.
        std::fs::write(root.join("static").join("desk.html"), "").unwrap();
        assert_eq!(find_root(&sub, None), sub, "desk.html must not mark the root");
        std::fs::write(root.join("static").join("home.html"), "").unwrap();
        assert_eq!(find_root(&sub, None), root);
        assert_eq!(find_root(&root, None), root);
        // Elsewhere, the executable's ancestors are tried next, then the current directory.
        let other = tempfile::tempdir().unwrap();
        let exe = root.join("target").join("release").join("adt");
        assert_eq!(find_root(other.path(), Some(&exe)), root);
        assert_eq!(find_root(other.path(), None), other.path());
    }

    #[test]
    fn parses_env_lines() {
        let text = "# c\nexport A=1\nB = 'x # y'\nC=\"q\"\nD=val # comment\nE=\nnoequals\n";
        let v: HashMap<_, _> = parse_env_text(text).into_iter().collect();
        assert_eq!(v["A"], "1");
        assert_eq!(v["B"], "x # y");
        assert_eq!(v["C"], "q");
        assert_eq!(v["D"], "val");
        assert_eq!(v["E"], "");
        assert!(!v.contains_key("noequals"));
    }

    #[test]
    fn secret_falls_back_to_name_file() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("adt_master_key");
        std::fs::write(&key_file, "  from-file-value\n").unwrap();
        let file_str = key_file.to_string_lossy().to_string();
        let read = |p: &Path| std::fs::read_to_string(p).ok();

        // Only NAME_FILE set: the trimmed file contents.
        let env: HashMap<String, String> = [("ADT_TEST_SECRET_FILE".to_string(), file_str.clone())].into();
        assert_eq!(secret_with("ADT_TEST_SECRET", |k| env.get(k).cloned(), read).as_deref(), Some("from-file-value"));

        // A non-empty NAME wins over the file.
        let mut env2 = env.clone();
        env2.insert("ADT_TEST_SECRET".into(), " direct ".into());
        assert_eq!(secret_with("ADT_TEST_SECRET", |k| env2.get(k).cloned(), read).as_deref(), Some("direct"));

        // An empty NAME still falls back.
        let mut env3 = env.clone();
        env3.insert("ADT_TEST_SECRET".into(), "   ".into());
        assert_eq!(secret_with("ADT_TEST_SECRET", |k| env3.get(k).cloned(), read).as_deref(), Some("from-file-value"));

        // Missing file, empty file, or neither set: None.
        let missing: HashMap<String, String> =
            [("ADT_TEST_SECRET_FILE".to_string(), dir.path().join("nope").to_string_lossy().to_string())].into();
        assert_eq!(secret_with("ADT_TEST_SECRET", |k| missing.get(k).cloned(), read), None);
        let empty_file = dir.path().join("empty");
        std::fs::write(&empty_file, "\n").unwrap();
        let empty: HashMap<String, String> =
            [("ADT_TEST_SECRET_FILE".to_string(), empty_file.to_string_lossy().to_string())].into();
        assert_eq!(secret_with("ADT_TEST_SECRET", |k| empty.get(k).cloned(), read), None);
        assert_eq!(secret_with("ADT_TEST_SECRET", |_| None, read), None);
    }

    #[test]
    fn limits_defaults_and_validation() {
        let env = HashMap::new();
        let l = load_limits_from(&env).unwrap();
        assert_eq!(l.mode, "review");
        assert_eq!(l.max_order_usd, 500.0);
        let mut env = HashMap::new();
        env.insert("TRADER_MODE".into(), "yolo".into());
        assert!(load_limits_from(&env).is_err());
        env.insert("TRADER_MODE".into(), "LIVE".into());
        env.insert("TRADER_ALLOWED_SYMBOLS".into(), "aapl, msft,".into());
        let l = load_limits_from(&env).unwrap();
        assert_eq!(l.mode, "live");
        assert!(l.allowed_symbols.contains("AAPL") && l.allowed_symbols.contains("MSFT"));
    }
}
