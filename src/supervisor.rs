//! Keeps the news bot running as a child process of the desk (DESK_START_NEWSBOT).
//!
//! The bot runs as its own process (`adt newsbot run`), exactly as from a terminal, so a
//! crash in one cannot take down the other. If it exits it is restarted with a growing
//! delay (5 s up to 5 min). Exit code 2 means a setup problem (missing keys,
//! NEWSBOT_EXECUTION not matching the account): reported and not retried. Output goes to
//! data/newsbot.log.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::newsbot::SETUP_ERROR_EXIT;
use crate::{config, timeutil};

const MIN_BACKOFF: f64 = 5.0;
const MAX_BACKOFF: f64 = 300.0;
/// A run this long counts as healthy: the next crash restarts after the minimum delay.
const HEALTHY_SECONDS: f64 = 600.0;

pub type OnChange = Arc<dyn Fn(Value) + Send + Sync>;

struct Inner {
    child: Option<tokio::process::Child>,
    pid: Option<u32>,
    wanted: bool,
    restarts: u64,
    started_at: Option<DateTime<Utc>>,
    last_exit: Option<i32>,
    error: Option<String>,
    backoff: f64,
    retry_at: Option<DateTime<Utc>>,
}

pub struct NewsbotProcess {
    pub log_path: PathBuf,
    command: Vec<String>,
    on_change: OnChange,
    inner: Mutex<Inner>,
}

impl NewsbotProcess {
    pub fn new(log_path: PathBuf, command: Option<Vec<String>>, on_change: OnChange) -> Arc<Self> {
        let command = command.unwrap_or_else(|| {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "adt".into());
            vec![exe, "newsbot".into(), "run".into()]
        });
        Arc::new(NewsbotProcess {
            log_path,
            command,
            on_change,
            inner: Mutex::new(Inner {
                child: None,
                pid: None,
                wanted: false,
                restarts: 0,
                started_at: None,
                last_exit: None,
                error: None,
                backoff: MIN_BACKOFF,
                retry_at: None,
            }),
        })
    }

    fn running_locked(inner: &mut Inner) -> bool {
        match inner.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    pub fn running(&self) -> bool {
        Self::running_locked(&mut self.inner.lock())
    }

    pub fn start(&self) -> Value {
        {
            let mut i = self.inner.lock();
            i.wanted = true;
            i.error = None;
            i.retry_at = None;
            if !Self::running_locked(&mut i) {
                self.spawn_locked(&mut i);
            }
        }
        self.changed();
        self.status()
    }

    pub async fn stop(&self) -> Value {
        let child = {
            let mut i = self.inner.lock();
            i.wanted = false;
            i.retry_at = None;
            i.pid = None;
            i.child.take()
        };
        if let Some(mut c) = child {
            #[cfg(unix)]
            if let Some(pid) = c.id() {
                // SIGTERM first so the bot can close its stream cleanly.
                let _ = std::process::Command::new("kill").arg("-TERM").arg(pid.to_string()).status();
            }
            match tokio::time::timeout(std::time::Duration::from_secs(10), c.wait()).await {
                Ok(_) => {}
                Err(_) => {
                    let _ = c.kill().await;
                }
            }
        }
        self.changed();
        self.status()
    }

    fn spawn_locked(&self, i: &mut Inner) {
        if let Some(p) = self.log_path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let open = || std::fs::OpenOptions::new().create(true).append(true).open(&self.log_path);
        let (Ok(mut log), Ok(err)) = (open(), open()) else {
            i.error = Some(format!("cannot open {}", self.log_path.display()));
            i.wanted = false;
            return;
        };
        use std::io::Write;
        let _ = writeln!(log, "\n--- {} starting: news bot ---", timeutil::iso(Utc::now()));
        let mut cmd = tokio::process::Command::new(&self.command[0]);
        cmd.args(&self.command[1..])
            .current_dir(config::project_root())
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(err))
            .kill_on_drop(true);
        match cmd.spawn() {
            Ok(child) => {
                i.pid = child.id();
                i.child = Some(child);
                i.started_at = Some(Utc::now());
                tracing::info!("News bot started (pid {:?}); output in {}", i.pid, self.log_path.display());
            }
            Err(e) => {
                i.error = Some(format!("could not start the news bot: {e}"));
                i.wanted = false;
            }
        }
    }

    /// Notice an exit and restart (with backoff) unless stopped or misconfigured.
    pub fn check(&self) {
        let mut changed = false;
        {
            let mut i = self.inner.lock();
            if !i.wanted {
                return;
            }
            if let Some(child) = i.child.as_mut() {
                let code = match child.try_wait() {
                    Ok(None) => return,
                    Ok(Some(status)) => status.code().unwrap_or(-1),
                    Err(_) => -1,
                };
                i.child = None;
                i.pid = None;
                i.last_exit = Some(code);
                let ran = i.started_at.map(|s| timeutil::secs_between(Utc::now(), s)).unwrap_or(0.0);
                if code == SETUP_ERROR_EXIT {
                    i.wanted = false;
                    let tail = self.log_tail(3);
                    i.error = Some(format!(
                        "news bot setup error (exit 2): {}",
                        if tail.is_empty() { format!("see {}", self.log_path.display()) } else { tail }
                    ));
                    tracing::error!("{}", i.error.as_deref().unwrap_or(""));
                } else {
                    i.backoff = if ran >= HEALTHY_SECONDS { MIN_BACKOFF } else { (i.backoff * 2.0).min(MAX_BACKOFF) };
                    i.retry_at = Some(Utc::now() + Duration::milliseconds((i.backoff * 1000.0) as i64));
                    tracing::warn!("News bot exited with code {code} after {ran:.0}s; restarting in {:.0}s", i.backoff);
                }
                changed = true;
            } else if let Some(at) = i.retry_at {
                if Utc::now() >= at {
                    i.retry_at = None;
                    i.restarts += 1;
                    self.spawn_locked(&mut i);
                    changed = true;
                }
            }
        }
        if changed {
            self.changed();
        }
    }

    pub async fn watch(self: Arc<Self>) {
        loop {
            self.check();
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }

    pub fn log_tail(&self, lines: usize) -> String {
        let Ok(text) = std::fs::read_to_string(&self.log_path) else { return String::new() };
        let body: Vec<&str> =
            text.trim().lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("--- ")).collect();
        body[body.len().saturating_sub(lines)..].join(" | ")
    }

    pub fn status(&self) -> Value {
        let mut i = self.inner.lock();
        let running = Self::running_locked(&mut i);
        json!({
            "managed": i.wanted || running || i.error.is_some(),
            "running": running,
            "pid": if running { i.pid } else { None },
            "started_at": if running { i.started_at.map(timeutil::iso) } else { None },
            "restarts": i.restarts,
            "last_exit": i.last_exit,
            "restart_at": i.retry_at.map(timeutil::iso),
            "error": i.error,
            "log": self.log_path.display().to_string(),
        })
    }

    fn changed(&self) {
        (self.on_change)(self.status());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn setup_error_is_not_retried_and_crash_is() {
        let d = tempfile::tempdir().unwrap();
        let p = NewsbotProcess::new(d.path().join("bot.log"), Some(vec!["sh".into(), "-c".into(), "echo missing keys; exit 2".into()]), Arc::new(|_| {}));
        p.start();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        p.check();
        let s = p.status();
        assert_eq!(s["running"], false);
        assert_eq!(s["last_exit"], 2);
        assert!(s["error"].as_str().unwrap().contains("missing keys"), "{s}");
        assert!(s["restart_at"].is_null());

        let p = NewsbotProcess::new(d.path().join("bot2.log"), Some(vec!["sh".into(), "-c".into(), "exit 1".into()]), Arc::new(|_| {}));
        p.start();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        p.check();
        let s = p.status();
        assert_eq!(s["last_exit"], 1);
        assert!(!s["restart_at"].is_null());
        assert!(s["error"].is_null());
        p.stop().await;
        assert_eq!(p.status()["managed"], false);
    }
}
