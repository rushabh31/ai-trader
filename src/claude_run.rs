//! Run the trading agents unattended with Claude Code (`adt autopilot ...`).
//!
//! `run`, `score` and `review` start `claude -p` non-interactively in this project, so the
//! order guard hook and the day-trader skill load as usual. Claude gets only read-only
//! Robinhood tools, review_equity_order, and this project's own `adt` commands. It is never
//! given the order-placing tools, and in review mode the guard blocks them anyway.
//! Reports are saved under data/runs/.
//!
//! This is the Claude/Robinhood path. Robinhood is reachable only through Claude's MCP tools,
//! so it cannot be driven from compiled code; the fully automatic path is the Alpaca news bot
//! and the desk autopilot.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};
use serde_json::{json, Value};

use crate::config::{self, secret};
use crate::{alpaca, http, scan};

const DEFAULT_ROBINHOOD_SERVER: &str = "claude_ai_Robinhood";
const CLAUDE_TIMEOUT: Duration = Duration::from_secs(20 * 60);

pub const ROBINHOOD_READ_TOOLS: [&str; 11] = [
    "get_portfolio", "get_equity_positions", "get_equity_quotes", "get_equity_historicals",
    "get_equity_technical_indicators", "get_equity_fundamentals", "get_equity_analyst_ratings",
    "get_equity_tradability", "get_earnings_calendar", "get_earnings_results", "review_equity_order",
];

const COMMAND_RULES: &str = "Run each project command on its own, exactly as `adt <command> ...`: no `source`,
no virtualenv activation, no `cd`, and no `&&`, `;` or pipes. The `adt` binary is already first on
PATH. Any other command form is denied in this unattended run.";

fn robinhood_server() -> String {
    secret("TRADER_ROBINHOOD_SERVER").unwrap_or_else(|| DEFAULT_ROBINHOOD_SERVER.into())
}

pub fn trader_commands() -> Vec<String> {
    ["status", "news *", "sizing *", "journal *"].iter().map(|c| format!("Bash(adt {c})")).collect()
}

pub fn allowed_tools(server: &str) -> Vec<String> {
    let mut t: Vec<String> = ROBINHOOD_READ_TOOLS.iter().map(|x| format!("mcp__{server}__{x}")).collect();
    t.extend(trader_commands());
    t
}

fn review_tools() -> Vec<String> {
    ["journal *", "status"].iter().map(|c| format!("Bash(adt {c})")).collect()
}

fn find_claude() -> Option<PathBuf> {
    if let Some(p) = secret("TRADER_CLAUDE_BIN") {
        return Some(p.into());
    }
    std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths).map(|d| d.join("claude")).find(|p| p.is_file()))
}

pub fn claude_command(prompt: &str, tools: &[String]) -> Vec<String> {
    let claude = find_claude().map(|p| p.display().to_string()).unwrap_or_else(|| "claude".into());
    vec![claude, "-p".into(), prompt.into(), "--permission-mode".into(), "dontAsk".into(), "--allowedTools".into(), tools.join(","), "--output-format".into(), "json".into()]
}

/// Put this binary's directory first so `adt ...` resolves to the build that is running.
fn claude_path() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = vec![];
    if let Some(d) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        dirs.push(d);
    }
    dirs.extend(std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default());
    std::env::join_paths(dirs).unwrap_or_default()
}

async fn market_clock() -> Option<Value> {
    if !http::alpaca_configured() {
        return None;
    }
    alpaca::market_clock().await.ok()
}

async fn market_is_open(now: DateTime<Utc>) -> bool {
    if let Some(c) = market_clock().await {
        return c.get("is_open").and_then(Value::as_bool).unwrap_or(false);
    }
    // Fallback without Alpaca: regular hours on weekdays (ignores holidays).
    let local = now.with_timezone(&chrono_tz::America::New_York);
    let minutes = local.hour() * 60 + local.minute();
    !matches!(local.weekday(), Weekday::Sat | Weekday::Sun) && (9 * 60 + 30..16 * 60).contains(&minutes)
}

fn et(now: DateTime<Utc>, fmt: &str) -> String {
    now.with_timezone(&chrono_tz::America::New_York).format(fmt).to_string()
}

fn run_prompt(shortlist: &Value, mode: &str, account: Option<String>, now: DateTime<Utc>) -> String {
    let account_line = match account {
        Some(a) => format!("Robinhood account for review_equity_order: {a} (from the user's configuration)."),
        None => "No Robinhood account is configured (TRADER_ROBINHOOD_ACCOUNT): skip review_equity_order and note that in the report.".into(),
    };
    format!(
        "/day-trader\n\nAutopilot run at {} ET. Nobody is watching this session: do not\nask questions. Anything that needs the user goes in the report.\n{COMMAND_RULES}\nMode: {mode}. {account_line}\nNever call a place_*_order or exercise tool in an autopilot run, whatever the mode.\n\nShortlist from `adt scan`, ranked. material_news means Jev found a relevant, material\nheadline from the last 24 hours; percent_change is today's move.\n{}\n\nFor each symbol in order, follow playbook steps 3 to 5 (analyze, decide, size, review, journal).\nJournal every decision, passes included, with `adt journal decide`. Skip a symbol if its data is unavailable and say why.\n\nFinish with a short Markdown report: a table of symbol, action, entry, stop, target, confidence and a\none-line thesis, then anything the user should look at.",
        et(now, "%Y-%m-%d %H:%M"),
        serde_json::to_string_pretty(shortlist).unwrap_or_default()
    )
}

fn score_prompt() -> String {
    format!("/day-trader\n\nAutopilot scoring run after the close. Nobody is watching this session: do not ask questions.\n{COMMAND_RULES}\nFollow playbook step 6 for every row from `adt journal pending`, using the closing price of\neach decision's trading day from get_equity_historicals. Then run `adt journal summary` and\nfinish with a short Markdown report of what was scored and the summary figures.")
}

fn review_prompt() -> String {
    format!("/day-trader\n\nAutopilot review run after scoring. Nobody is watching this session: do not ask questions.\n{COMMAND_RULES}\nYou are reviewing the automated news bot (adt newsbot). Use `adt journal summary`,\n`adt journal list --limit 200` and `adt journal events --limit 500`.\nNewsbot decisions have a thesis starting with \"[newsbot]\" and mode \"newsbot-off\" or \"newsbot-paper\";\nnewsbot_signal and newsbot_order events carry each signal's probabilities, relevance, materiality,\nevent type, latency and why a trade was blocked.\n\nWrite a short Markdown report:\n1. Today and to date: signals, trades, scored hit rate and average signed return, split by event\n   type and by probability bucket (0.75-0.85, 0.85-0.95, 0.95+).\n2. Latency: median and worst Jev and total times.\n3. Proposed changes to NEWSBOT_* thresholds, each with the evidence and the sample size. Say plainly\n   when the sample is too small to justify a change. Do not edit any file; the user applies changes.")
}

async fn invoke_claude(prompt: &str, run_dir: &Path, tools: &[String]) -> Result<Value> {
    let command = claude_command(prompt, tools);
    std::fs::write(run_dir.join("prompt.md"), prompt)?;
    let mut cmd = tokio::process::Command::new(&command[0]);
    cmd.args(&command[1..]).current_dir(config::project_root()).env("PATH", claude_path()).kill_on_drop(true);
    let out = match tokio::time::timeout(CLAUDE_TIMEOUT, cmd.output()).await {
        Ok(r) => r?,
        Err(_) => anyhow::bail!("claude timed out after {} minutes", CLAUDE_TIMEOUT.as_secs() / 60),
    };
    std::fs::write(run_dir.join("claude.stderr.log"), &out.stderr)?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let output: Value = serde_json::from_str(&stdout).unwrap_or_else(|_| json!({"result": stdout, "is_error": true}));
    std::fs::write(run_dir.join("claude.json"), serde_json::to_string_pretty(&output)?)?;
    let report = output.get("result").and_then(Value::as_str).unwrap_or("(no result)").to_string();
    std::fs::write(run_dir.join("report.md"), report)?;
    let code = out.status.code().unwrap_or(-1);
    Ok(json!({
        "exit_code": code,
        "is_error": output.get("is_error").and_then(Value::as_bool).unwrap_or(false) || code != 0,
        "cost_usd": output.get("total_cost_usd"),
        "denials": output.get("permission_denials"),
        "report": run_dir.join("report.md").display().to_string(),
    }))
}

fn notify(title: &str, body: &str) {
    if let Some(p) = std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths).map(|d| d.join("notify-send")).find(|p| p.is_file())) {
        let _ = std::process::Command::new(p).arg(title).arg(body).status();
    }
}

fn new_run_dir(kind: &str, now: DateTime<Utc>) -> Result<PathBuf> {
    let dir = config::project_root().join("data").join("runs").join(format!("{}-{kind}", et(now, "%Y%m%d-%H%M%S")));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn failed(outcome: &Value) -> bool {
    outcome["is_error"].as_bool().unwrap_or(true)
}

pub async fn cmd_run(force: bool, dry_run: bool) -> Result<i32> {
    let now = Utc::now();
    if let Some(why) = crate::schedule::owner_closed(now) {
        println!("{}", json!({"skipped": why}));
        return Ok(0);
    }
    if !force && !market_is_open(now).await {
        println!("{}", json!({"skipped": "market closed"}));
        return Ok(0);
    }
    let result = scan::scan(now).await;
    let shortlist = result["shortlist"].clone();
    let limits = config::load_limits()?;
    let prompt = run_prompt(&shortlist, &limits.mode, secret("TRADER_ROBINHOOD_ACCOUNT"), now);
    let tools = allowed_tools(&robinhood_server());
    if dry_run {
        println!("{}", serde_json::to_string_pretty(&json!({"scan": result, "command": claude_command(&prompt, &tools)}))?);
        return Ok(0);
    }
    let run_dir = new_run_dir("run", now)?;
    std::fs::write(run_dir.join("scan.json"), serde_json::to_string_pretty(&result)?)?;
    let symbols: Vec<String> = shortlist.as_array().map(|a| a.iter().filter_map(|c| c["symbol"].as_str().map(str::to_string)).collect()).unwrap_or_default();
    if symbols.is_empty() {
        std::fs::write(run_dir.join("report.md"), "Scan found no candidates.")?;
        println!("{}", json!({"run_dir": run_dir.display().to_string(), "shortlist": []}));
        return Ok(0);
    }
    let outcome = invoke_claude(&prompt, &run_dir, &tools).await?;
    notify(crate::brand::NOTIFY_TITLE, if failed(&outcome) { "Autopilot run failed" } else { "Report ready" });
    let mut out = json!({"run_dir": run_dir.display().to_string(), "shortlist": symbols});
    out.as_object_mut().unwrap().extend(outcome.as_object().cloned().unwrap_or_default());
    println!("{out}");
    Ok(if failed(&outcome) { 1 } else { 0 })
}

async fn simple(kind: &str, prompt: String, tools: Vec<String>, ok: &str, bad: &str) -> Result<i32> {
    let now = Utc::now();
    if let Some(why) = crate::schedule::owner_closed(now) {
        println!("{}", json!({"skipped": why}));
        return Ok(0);
    }
    let run_dir = new_run_dir(kind, now)?;
    let outcome = invoke_claude(&prompt, &run_dir, &tools).await?;
    notify(crate::brand::NOTIFY_TITLE, if failed(&outcome) { bad } else { ok });
    let mut out = json!({"run_dir": run_dir.display().to_string()});
    out.as_object_mut().unwrap().extend(outcome.as_object().cloned().unwrap_or_default());
    println!("{out}");
    Ok(if failed(&outcome) { 1 } else { 0 })
}

pub async fn cmd_score() -> Result<i32> {
    simple("score", score_prompt(), allowed_tools(&robinhood_server()), "Scoring done", "Scoring run failed").await
}

pub async fn cmd_review() -> Result<i32> {
    simple("review", review_prompt(), review_tools(), "Daily review ready", "Review run failed").await
}

pub async fn cmd_check() -> Result<i32> {
    let claude = find_claude();
    let info = json!({
        "claude": claude.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "NOT FOUND (set TRADER_CLAUDE_BIN)".into()),
        "robinhood_server": robinhood_server(),
        "robinhood_account": if secret("TRADER_ROBINHOOD_ACCOUNT").is_some() { "set" } else { "missing" },
        "mode": config::load_limits()?.mode,
        "market_clock": market_clock().await,
    });
    println!("{}", serde_json::to_string_pretty(&info)?);
    if let Some(c) = claude {
        println!("\nMCP servers Claude Code sees (tool names are mcp__<server>__<tool>):");
        let _ = tokio::process::Command::new(c).args(["-p", "/mcp"]).current_dir(config::project_root()).env("PATH", claude_path()).status().await;
    }
    Ok(0)
}

pub fn cmd_cron() -> i32 {
    let root = config::project_root();
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "adt".into());
    let log = root.join("data/autopilot.log");
    let newsbot_log = root.join("data/newsbot.log");
    let path_line = match find_claude().and_then(|p| p.parent().map(|d| d.display().to_string())) {
        Some(d) => format!("PATH={d}:/usr/local/bin:/usr/bin:/bin"),
        None => "# PATH=<dir containing claude>:/usr/bin:/bin".into(),
    };
    let line = |schedule: &str, command: String, logfile: &Path| format!("{schedule}  cd {} && {command} >> {} 2>&1", root.display(), logfile.display());
    let header = crate::brand::CRON_HEADER;
    println!(
        "{header}\nCRON_TZ=America/New_York\n{path_line}\n# News bot: stream from just before the open until it is stopped at 16:35.\n{}\n# Close all paper positions before the close.\n{}\n# Claude scores the day's decisions, then reviews the bot's results.\n{}\n{}\n# Optional: Claude analyzes the scan shortlist during the day (review mode, no orders).\n# {}\n# Or skip cron entirely: `{exe} desk` runs the news bot and the autopilot itself (see README).",
        line("25 9 * * 1-5", format!("timeout 7h10m {exe} newsbot run"), &newsbot_log),
        line("50 15 * * 1-5", format!("{exe} newsbot flatten"), &newsbot_log),
        line("20 16 * * 1-5", format!("{exe} autopilot score"), &log),
        line("40 16 * * 1-5", format!("{exe} autopilot review"), &log),
        line("45 9,11,13,15 * * 1-5", format!("{exe} autopilot run"), &log),
    );
    0
}
