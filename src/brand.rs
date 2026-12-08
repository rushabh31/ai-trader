//! The product name and every user-facing string built from it (docs/design/v5.md, section 1).
//!
//! Owner: v5 Phase 0. Frozen after Phase 0: renaming the product means editing the values
//! here (and `static/js/brand.js`), nothing else in Rust. What must NOT follow the name is
//! listed in section 1.4: the binary and crate (`adt`), env var names, cookie names, DB
//! paths, the credential AAD, order tags, the systemd unit file name, the User-Agent.

/// Display name and wordmark: one word, capital D and capital P.
pub const APP_NAME: &str = "DeskPilot";
/// Short name (PWA, browser tab).
pub const APP_SHORT_NAME: &str = "DeskPilot";
/// Tagline under the wordmark (login card, banners).
pub const APP_TAGLINE: &str = "AI agents trade your desk. Your limits decide.";
/// The command line. Permanent: the order-guard hook runs `target/release/adt`.
pub const CLI_NAME: &str = "adt";

/// `adt --help` first line (clap `about`). Starts with "DeskPilot command line" (section 1.2).
/// A literal because clap's derive needs a constant expression.
pub const CLI_ABOUT: &str =
    "DeskPilot command line: news judgments, Alpaca automation, a live desk and a booked-profit chart";

/// Title of desktop notifications (`adt autopilot` runs).
pub const NOTIFY_TITLE: &str = APP_NAME;
/// `Description=` of the systemd unit (`adt desk service`). The unit file name is unchanged.
pub const SERVICE_DESCRIPTION: &str = "DeskPilot desk (news bot + autopilot + dashboard)";
/// First comment line of the crontab that `adt autopilot cron` prints.
pub const CRON_HEADER: &str = "# DeskPilot (add with `crontab -e`). Times are US/Eastern, weekdays.";

/// `<Page> · DeskPilot`, the format of every page title (section 1.2).
#[allow(dead_code)] // contract helper for the desk and front-end streams
pub fn page_title(page: &str) -> String {
    let page = page.trim();
    if page.is_empty() {
        APP_NAME.to_string()
    } else {
        format!("{page} · {APP_NAME}")
    }
}

/// The JSON the desk serves in `/api/desk/config` as `brand`, so a page can check that its
/// `brand.js` matches the server (both come from this file's values).
pub fn as_json() -> serde_json::Value {
    serde_json::json!({
        "name": APP_NAME,
        "short_name": APP_SHORT_NAME,
        "tagline": APP_TAGLINE,
        "cli": CLI_NAME,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_design() {
        assert_eq!(APP_NAME, "DeskPilot");
        assert_eq!(CLI_NAME, "adt", "the binary name is permanent (order-guard hook)");
        assert!(CLI_ABOUT.starts_with("DeskPilot command line"));
        assert!(SERVICE_DESCRIPTION.starts_with(APP_NAME));
        assert!(CRON_HEADER.contains(APP_NAME));
        assert_eq!(NOTIFY_TITLE, APP_NAME);
        assert_eq!(page_title("Settings"), "Settings · DeskPilot");
        assert_eq!(page_title("NVDA 120.38"), "NVDA 120.38 · DeskPilot");
        assert_eq!(page_title("  "), "DeskPilot");
        assert_eq!(as_json()["name"], APP_NAME);
    }

    /// Every user-facing Rust string now comes from here: no source file outside the docs
    /// and the old changelog still says the old name, and `brand.js` carries the same values.
    #[test]
    fn brand_constants_are_used_everywhere() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let old = ["AI day trader", "AI Day Trader", "ai day trader"];
        let mut offenders = vec![];
        let mut stack = vec![root.join("src"), root.join("static").join("js")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                if !matches!(ext, "rs" | "js") || path.ends_with("brand.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                if old.iter().any(|o| text.contains(o)) {
                    offenders.push(path.display().to_string());
                }
            }
        }
        assert!(offenders.is_empty(), "old product name still in: {offenders:?}");

        let js = std::fs::read_to_string(root.join("static/js/brand.js")).unwrap();
        for (key, value) in [("name", APP_NAME), ("shortName", APP_SHORT_NAME), ("tagline", APP_TAGLINE), ("cli", CLI_NAME)] {
            assert!(js.contains(&format!("{key}: '{value}'")), "brand.js {key} must be {value:?}");
        }
        // The service unit and the CLI use the constants.
        let unit = crate::desk::service_unit("/usr/local/bin/adt", std::path::Path::new("/srv/adt"));
        assert!(unit.contains(&format!("Description={SERVICE_DESCRIPTION}")), "{unit}");
        use clap::CommandFactory;
        let about = crate::Cli::command().get_about().map(|a| a.to_string()).unwrap_or_default();
        assert_eq!(about, CLI_ABOUT);
    }
}
