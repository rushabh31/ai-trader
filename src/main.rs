//! adt: the Ennead AI command line (see `brand.rs`), as one fast Rust binary.
//!
//! Subcommands (they replace the old `python -m trader.<module>` commands):
//!   adt status | scan | news | sizing | analysis | journal | portfolios
//!   adt newsbot run|replay|flatten      adt autopilot run|score|review|check|cron
//!   adt desk [serve|service]            adt guard   (PreToolUse hook; reads the hook JSON on stdin)
//!   adt user ... | auth ... | db ... | health   (multi-user: accounts, master key, auth.db, Docker health)
//!
//! v5: the product name lives in `brand.rs`; the command stays `adt` (docs/design/v5.md 1.2).
//!
//! Multi-user build: this file is frozen after Phase 0. Each subcommand dispatches to a
//! module owned by one workstream (see docs/design/multi-user-auth.md, section 8).

mod alpaca;
mod analysis;
mod auth;
mod autotrader;
mod backtest;
mod backtest_stats;
mod brand;
mod claude_run;
mod clients;
mod config;
mod db;
mod desk;
mod desk_v2;
mod dividends;
mod ensemble;
mod guard;
mod http;
mod jev;
mod judge;
mod journal;
mod market_feed;
mod net;
mod news_sources;
mod newsbot;
mod params;
mod pnl;
mod portfolios;
mod routes_onboarding;
mod routes_params;
mod routes_pine;
mod routes_selection;
mod routes_strategies;
mod scan;
mod schedule;
mod series;
mod signals;
mod sizing;
mod status;
mod strategies;
mod strategy;
mod stops;
mod supervisor;
mod technicals;
mod tenants;
mod timeutil;
mod util;
mod vault;
#[cfg(test)]
mod isolation_tests;
#[cfg(test)]
mod testutil;

use anyhow::Result;
use chrono::Utc;
use clap::{Parser, Subcommand};
use serde_json::{json, Value};

use crate::journal::Journal;
use crate::portfolios::{PortfolioError, Portfolios};

#[derive(Parser)]
#[command(name = "adt", version, about = brand::CLI_ABOUT)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the trading mode, limits and which credentials are set (never prints secrets)
    Status,
    /// Rank today's in-play symbols
    Scan {
        /// include every candidate considered
        #[arg(long)]
        all: bool,
    },
    /// Score recent news for a symbol with Jev
    News {
        symbol: String,
        /// print one JSON object
        #[arg(long)]
        json: bool,
        /// score made-up sample headlines instead of fetching news
        #[arg(long)]
        sample: bool,
    },
    /// Check or size a trade against the sizing rules
    Sizing {
        #[arg(long)]
        symbol: String,
        #[arg(long, value_parser = ["buy", "sell"])]
        side: String,
        #[arg(long)]
        price: f64,
        /// Account equity
        #[arg(long)]
        equity: f64,
        /// Proposed quantity to check
        #[arg(long)]
        quantity: Option<i64>,
        #[arg(long, default_value_t = 0.0)]
        position_value: f64,
        #[arg(long)]
        shares_held: Option<i64>,
        #[arg(long)]
        buying_power: Option<f64>,
    },
    /// Multi-strategy analysis for one symbol
    Analysis {
        symbol: String,
        /// capital to size against (default TRADING_CAPITAL)
        #[arg(long)]
        capital: Option<f64>,
        /// shares currently held
        #[arg(long, default_value_t = 0.0)]
        held: f64,
    },
    /// The decision and event journal
    Journal {
        #[command(subcommand)]
        command: JournalCmd,
    },
    /// Paper portfolios kept in the journal database
    Portfolios {
        #[command(subcommand)]
        command: PortfolioCmd,
    },
    /// The Alpaca news bot
    Newsbot {
        #[command(subcommand)]
        command: NewsbotCmd,
    },
    /// Run the trading agents unattended with Claude Code
    Autopilot {
        #[command(subcommand)]
        command: AutopilotCmd,
    },
    /// The live desk: starts the agents, serves /desk and the /agents chart
    Desk {
        /// serve (default), or `service` to print a systemd user unit
        #[arg(value_parser = ["serve", "service"], default_value = "serve")]
        action: String,
    },
    /// Place ONE market order on the Alpaca PAPER account (refuses a live account)
    Order {
        symbol: String,
        #[arg(long, value_parser = ["buy", "sell"])]
        side: String,
        #[arg(long, default_value_t = 1)]
        qty: i64,
    },
    /// Show one Alpaca order's status with the account's cash and equity (read only)
    OrderStatus { id: String },
    /// Booked (realized) profit from Alpaca fills, as the /agents page computes it (read only)
    Pnl {
        #[arg(long, default_value_t = 1.0)]
        days: f64,
    },
    /// Order guard hook: reads one PreToolUse event on stdin
    Guard,
    /// Desk accounts: add, list, passwd, disable, enable, role, sessions
    User(auth::cli::UserArgs),
    /// Connection encryption key: keygen, rotate-key
    Auth(vault::cli::AuthArgs),
    /// auth.db migrations and backups: migrate, status, check, downgrade, backup
    Db(db::cli::DbArgs),
    /// Exit 0 when the desk on DESK_PORT answers /healthz (Docker HEALTHCHECK)
    Health,
}

#[derive(Subcommand)]
enum JournalCmd {
    /// Record a buy/sell/pass decision
    Decide {
        #[arg(long)]
        symbol: String,
        #[arg(long, value_parser = ["buy", "sell", "pass"])]
        action: String,
        /// Price when the decision was made
        #[arg(long)]
        price: f64,
        #[arg(long)]
        confidence: Option<f64>,
        /// One or two sentences on why
        #[arg(long)]
        thesis: Option<String>,
    },
    /// Show recent decisions
    List {
        #[arg(long, default_value_t = 20)]
        limit: i64,
    },
    /// Show recent reviews and guard decisions
    Events {
        #[arg(long, default_value_t = 20)]
        limit: i64,
    },
    /// Unscored decisions made before today (US/Eastern)
    Pending,
    /// Record the closing price for a decision's day
    Outcome {
        #[arg(long)]
        id: i64,
        #[arg(long)]
        price: f64,
    },
    /// Hit rate and returns of scored decisions
    Summary,
}

#[derive(Subcommand)]
enum PortfolioCmd {
    List,
    Create {
        name: String,
        /// starting cash (default TRADING_CAPITAL)
        #[arg(long)]
        cash: Option<f64>,
    },
    Show { name: String },
    Delete { name: String },
}

#[derive(Subcommand)]
enum NewsbotCmd {
    /// Stream Alpaca news and trade it per NEWSBOT_* settings
    Run,
    /// Apply the rules to recent headlines; never trades or journals
    Replay {
        symbol: String,
        #[arg(long, default_value_t = 24.0)]
        hours: f64,
    },
    /// Paper: close all positions. Live: close only the bot's own shares
    Flatten,
}

#[derive(Subcommand)]
enum AutopilotCmd {
    /// Scan and have Claude analyze the shortlist
    Run {
        /// run even if the market is closed
        #[arg(long)]
        force: bool,
        /// scan and print the Claude command only
        #[arg(long)]
        dry_run: bool,
    },
    /// Score pending decisions after the close
    Score,
    /// Claude reviews the news bot's results and proposes tuning
    Review,
    /// Show autopilot setup
    Check,
    /// Print suggested crontab lines
    Cron,
}

fn pretty(v: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn print_rows<T: serde::Serialize>(rows: &[T]) -> Result<()> {
    for r in rows {
        println!("{}", serde_json::to_string(r)?);
    }
    Ok(())
}

const SAMPLE_TITLES: [&str; 2] = [
    "{sym} beats quarterly earnings estimates and raises full-year guidance",
    "10 stocks to watch this week, including {sym}",
];

async fn run_news(symbol: String, as_json: bool, sample: bool) -> Result<i32> {
    let symbol = symbol.to_uppercase();
    if !jev::is_configured() {
        eprintln!("TYPESAFE_API_KEY is not set.");
        return Ok(1);
    }
    let (articles, source) = if sample {
        let a: Vec<news_sources::Article> = SAMPLE_TITLES
            .iter()
            .enumerate()
            .map(|(i, t)| news_sources::Article { title: t.replace("{sym}", &symbol), url: Some(format!("sample://{}", i + 1)), ..Default::default() })
            .collect();
        (a, Some("sample".to_string()))
    } else {
        let a = news_sources::get_news_articles(&symbol).await;
        let src = a.first().map(|x| if x.provider.is_empty() { "newsapi".to_string() } else { x.provider.clone() });
        (a, src)
    };
    let result = if articles.is_empty() {
        json!({"symbol": symbol, "source": null, "category": null, "score": null, "rationale": "No news articles found; nothing to score.", "articles": []})
    } else {
        let agg = jev::analyze_news(&symbol, &articles, None, jev::MAX_ARTICLES).await?;
        let mut judged = agg.articles.clone();
        judged.sort_by(|a, b| b.weight.partial_cmp(&a.weight).unwrap_or(std::cmp::Ordering::Equal));
        let shown: Vec<Value> = judged
            .iter()
            .map(|j| json!({"headline": j.headline, "published_at": j.published_at, "relevance": j.relevance, "direction": j.direction,
                            "materiality": j.materiality, "event_type": j.event_type, "weight": j.weight}))
            .collect();
        json!({"symbol": symbol, "source": source, "category": agg.category, "score": agg.score, "evidence_weight": agg.evidence_weight,
               "rationale": agg.rationale, "articles": shown})
    };
    if as_json {
        println!("{result}");
        return Ok(0);
    }
    if source.as_deref() == Some("sample") {
        println!("Using made-up sample headlines (--sample); this score is not real news.");
    }
    if articles.is_empty() {
        println!("{symbol}: no news articles found; nothing to score. Use --sample to check Jev with made-up headlines.");
        return Ok(0);
    }
    println!("Fetched {} articles from {}.", articles.len(), source.unwrap_or_default());
    println!(
        "{symbol}: {} score={:+.3} evidence={:.2}",
        result["category"].as_str().unwrap_or(""),
        result["score"].as_f64().unwrap_or(0.0),
        result["evidence_weight"].as_f64().unwrap_or(0.0)
    );
    println!("Rationale: {}\n", result["rationale"].as_str().unwrap_or(""));
    for a in result["articles"].as_array().into_iter().flatten() {
        println!("{a}");
    }
    Ok(0)
}

/// One market order on the Alpaca paper account. Never touches a live account, whatever the
/// configuration says, and is journaled like a desk-ticket order (`desk-` order id prefix).
async fn run_order(symbol: String, side: String, qty: i64) -> Result<i32> {
    let symbol = symbol.trim().to_uppercase();
    match alpaca::account_mode() {
        Ok("paper") => {}
        Ok(other) => {
            eprintln!("adt order places paper orders only; this account is {other}. Nothing was sent.");
            return Ok(2);
        }
        Err(e) => {
            eprintln!("Alpaca account unusable: {e}. Nothing was sent.");
            return Ok(2);
        }
    }
    let payload = alpaca::market_order_payload(&symbol, &side, qty)?;
    let clock = alpaca::market_clock().await.ok();
    if let Some(c) = &clock {
        eprintln!("market open: {} (next open {})", c["is_open"], c["next_open"]);
    }
    let order = match alpaca::submit_order(&payload).await {
        Ok(o) => o,
        Err(e) => {
            eprintln!("Alpaca rejected the order: {e}");
            return Ok(1);
        }
    };
    let id = order.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let journal = Journal::open_default()?;
    journal.log_event(
        crate::journal::Event::new("desk_order")
            .tool("adt order")
            .symbol(Some(&symbol))
            .side(Some(&side))
            .quantity(Some(qty as f64))
            .detail(format!("{symbol} paper market order {} {}", order["status"].as_str().unwrap_or("submitted"), util::trunc(&id, 8)))
            .payload(json!({"submitted": true, "order": order, "request": payload, "account": "paper"})),
    )?;
    // Show how it settles: a fill, or still waiting (outside market hours).
    let mut latest = order;
    for _ in 0..10 {
        if matches!(latest["status"].as_str(), Some("filled" | "canceled" | "rejected" | "expired")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if let Ok(o) = alpaca::get_order(&id).await {
            latest = o;
        }
    }
    pretty(&json!({
        "id": id,
        "symbol": symbol,
        "side": side,
        "qty": qty,
        "status": latest["status"],
        "filled_qty": latest["filled_qty"],
        "filled_avg_price": latest["filled_avg_price"],
        "client_order_id": latest["client_order_id"],
        "account": "paper",
    }))?;
    Ok(0)
}

async fn run_portfolios(cmd: PortfolioCmd) -> Result<i32> {
    let journal = Journal::open_default()?;
    let store = Portfolios::open(&journal.path)?;
    let outcome: Result<()> = async {
        match cmd {
            PortfolioCmd::List => {
                store.ensure_default()?;
                let all: Vec<_> = store.names()?.iter().map(|n| store.get(n)).collect::<Result<_>>()?;
                pretty(&all)?;
            }
            PortfolioCmd::Create { name, cash } => pretty(&store.create(&name, cash.unwrap_or_else(portfolios::default_capital))?)?,
            PortfolioCmd::Show { name } => {
                let p = store.get(&name)?;
                let symbols: Vec<String> = p.holdings.iter().map(|h| h.symbol.clone()).collect();
                let prices = if symbols.is_empty() { Default::default() } else { market_feed::last_prices(&symbols).await };
                let mut v = store.valuation(&name, &prices)?;
                v["recent_fills"] = json!(store.fills(&name, 20)?);
                pretty(&v)?;
            }
            PortfolioCmd::Delete { name } => {
                store.delete(&name)?;
                pretty(&json!({"deleted": name}))?;
            }
        }
        Ok(())
    }
    .await;
    match outcome {
        Ok(()) => Ok(0),
        Err(e) if e.downcast_ref::<PortfolioError>().is_some() => {
            println!("{}", json!({"error": e.to_string()}));
            Ok(1)
        }
        Err(e) => Err(e),
    }
}

fn run_journal(cmd: JournalCmd) -> Result<i32> {
    let journal = Journal::open_default()?;
    match cmd {
        JournalCmd::Decide { symbol, action, price, confidence, thesis } => {
            let id = journal.add_decision(&symbol, &action, price, confidence, thesis.as_deref(), None, None)?;
            println!("{}", json!({"recorded_decision_id": id}));
        }
        JournalCmd::List { limit } => print_rows(&journal.decisions(limit)?)?,
        JournalCmd::Events { limit } => print_rows(&journal.events(limit)?)?,
        JournalCmd::Pending => print_rows(&journal.unscored_decisions(timeutil::market_midnight(Utc::now()))?)?,
        JournalCmd::Outcome { id, price } => {
            let Some(row) = journal.decision(id)? else {
                println!("{}", json!({"error": format!("no decision {id}")}));
                return Ok(1);
            };
            journal.set_outcome(id, price, row.price, None)?;
            println!("{}", serde_json::to_string(&journal.decision(id)?)?);
        }
        JournalCmd::Summary => pretty(&journal.summary()?)?,
    }
    Ok(0)
}

async fn dispatch(cmd: Cmd) -> Result<i32> {
    match cmd {
        Cmd::Status => pretty(&status::status()?)?,
        Cmd::Scan { all } => {
            let mut result = scan::scan(Utc::now()).await;
            if !all {
                result.as_object_mut().map(|o| o.remove("all"));
            }
            pretty(&result)?;
        }
        Cmd::News { symbol, json, sample } => return run_news(symbol, json, sample).await,
        Cmd::Sizing { symbol, side, price, equity, quantity, position_value, shares_held, buying_power } => {
            let rules = config::load_sizing()?;
            pretty(&sizing::size_trade(&symbol, &side, price, equity, quantity, position_value, shares_held, buying_power, &rules)?)?;
        }
        Cmd::Analysis { symbol, capital, held } => {
            let capital = capital.unwrap_or_else(analysis::default_capital);
            pretty(&analysis::analyze(&symbol.to_uppercase(), Some(capital), held, "TRADING_CAPITAL").await?)?;
        }
        Cmd::Order { symbol, side, qty } => return run_order(symbol, side, qty).await,
        Cmd::OrderStatus { id } => {
            let o = alpaca::get_order(&id).await?;
            let account = alpaca::account().await?;
            pretty(&json!({
                "order": {"symbol": o["symbol"], "side": o["side"], "qty": o["qty"], "status": o["status"],
                          "filled_qty": o["filled_qty"], "filled_avg_price": o["filled_avg_price"], "filled_at": o["filled_at"]},
                "account": {"cash": account["cash"], "equity": account["equity"], "long_market_value": account["long_market_value"]},
            }))?;
        }
        Cmd::Pnl { days } => {
            let since = pnl::since_days(days.clamp(0.01, 90.0));
            let (orders, broker) = desk::alpaca_fills(since).await;
            let (booked, unmatched) = pnl::booked_from_orders(&orders);
            let mut out = pnl::summarize(booked, since.timestamp());
            out["broker"] = broker;
            out["unmatched_sell_qty"] = json!(unmatched);
            pretty(&out)?;
        }
        Cmd::Journal { command } => return run_journal(command),
        Cmd::Portfolios { command } => return run_portfolios(command).await,
        Cmd::Newsbot { command } => {
            return Ok(match command {
                NewsbotCmd::Flatten => {
                    pretty(&newsbot::flatten().await?)?;
                    0
                }
                NewsbotCmd::Replay { symbol, hours } => match newsbot::load_settings() {
                    Ok(s) => match newsbot::replay(&symbol, hours, &s).await {
                        Ok(()) => 0,
                        Err(e) => {
                            eprintln!("{e}");
                            2
                        }
                    },
                    Err(e) => {
                        eprintln!("{e}");
                        2
                    }
                },
                NewsbotCmd::Run => match newsbot::load_settings() {
                    Ok(s) => newsbot::run(s).await,
                    Err(e) => {
                        eprintln!("{e}");
                        2
                    }
                },
            });
        }
        Cmd::Autopilot { command } => {
            return match command {
                AutopilotCmd::Run { force, dry_run } => claude_run::cmd_run(force, dry_run).await,
                AutopilotCmd::Score => claude_run::cmd_score().await,
                AutopilotCmd::Review => claude_run::cmd_review().await,
                AutopilotCmd::Check => claude_run::cmd_check().await,
                AutopilotCmd::Cron => Ok(claude_run::cmd_cron()),
            };
        }
        Cmd::Desk { action } => {
            if action == "service" {
                desk::print_service();
                return Ok(0);
            }
            return Ok(desk::serve().await);
        }
        Cmd::User(args) => return auth::cli::run(args),
        Cmd::Auth(args) => return vault::cli::run(args),
        Cmd::Db(args) => return db::cli::run(args),
        Cmd::Health => return db::cli::health().await,
        Cmd::Guard => unreachable!("handled before the runtime starts"),
    }
    Ok(0)
}

fn main() {
    config::load_env();
    let cli = Cli::parse();
    if matches!(cli.command, Cmd::Guard) {
        // The hook path stays synchronous: no runtime, no logging, just the verdict.
        std::process::exit(guard::main());
    }
    let level = match &cli.command {
        Cmd::Desk { .. } | Cmd::Newsbot { .. } => "info",
        _ => "warn",
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level)))
        .with_writer(std::io::stderr)
        .try_init();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    let code = runtime.block_on(async {
        match dispatch(cli.command).await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {e:#}");
                1
            }
        }
    });
    std::process::exit(code);
}
