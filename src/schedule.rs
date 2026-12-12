//! The autopilot schedule: a weekly window, in New York time, in which the desk starts a
//! user's autopilot on its own and stops it again.
//!
//! One row per user in `auth.db` (`autopilot_schedules`, migration 0003). The desk's loop
//! (`Desk::schedule_tick`) asks `decide` what to do for each switched-on schedule.
//!
//! Rules:
//! - A schedule never runs in live mode: live needs a fresh confirmation on every start.
//! - The start is tried once per window. A failed start is reported, not retried.
//! - The stop time stops only a run the schedule started.
//! - A stop by hand inside the window holds until the next window (`skip_date`).

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::auth::UserId;
use crate::autotrader::RunConfig;
use crate::timeutil::MARKET_TZ;

/// Modes a schedule may start. Never "live".
pub const MODES: [&str; 3] = ["signals", "record", "paper"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    pub enabled: bool,
    /// 1 = Monday .. 7 = Sunday.
    pub days: Vec<u32>,
    /// HH:MM, New York time.
    pub start: String,
    /// HH:MM, New York time, after `start`.
    pub stop: String,
    pub symbols: Vec<String>,
    pub interval_seconds: i64,
    pub mode: String,
    #[serde(default = "default_portfolio")]
    pub portfolio: String,
}

fn default_portfolio() -> String {
    "default".into()
}

fn hhmm(v: &str) -> Result<NaiveTime> {
    NaiveTime::parse_from_str(v.trim(), "%H:%M").map_err(|_| anyhow!("Times must look like 09:30"))
}

impl Schedule {
    /// The checked, tidied schedule (sorted days, upper-case symbols, zero-padded times).
    pub fn validate(mut self) -> Result<Self> {
        if self.mode == "live" {
            bail!("A schedule cannot start live mode: live trades real money and needs your confirmation each time you start it");
        }
        if !MODES.contains(&self.mode.as_str()) {
            bail!("mode must be one of {:?}", MODES);
        }
        self.days.sort_unstable();
        self.days.dedup();
        if self.days.is_empty() || self.days.iter().any(|d| !(1..=7).contains(d)) {
            bail!("Pick at least one day");
        }
        let (start, stop) = (hhmm(&self.start)?, hhmm(&self.stop)?);
        if start >= stop {
            bail!("The stop time must be after the start time");
        }
        self.start = start.format("%H:%M").to_string();
        self.stop = stop.format("%H:%M").to_string();
        if self.portfolio.trim().is_empty() || self.portfolio.len() > 40 {
            bail!("portfolio: 1 to 40 characters");
        }
        let run = self.run().validate()?;
        self.symbols = run.symbols;
        Ok(self)
    }

    /// What the autopilot is started with.
    pub fn run(&self) -> RunConfig {
        RunConfig { symbols: self.symbols.clone(), interval_seconds: self.interval_seconds, mode: self.mode.clone(), portfolio: self.portfolio.clone() }
    }

    /// Where `now` falls for this schedule: (the New York date, inside the window, at or
    /// past today's stop time on a scheduled day).
    fn at(&self, now: DateTime<Utc>) -> (NaiveDate, bool, bool) {
        let local = now.with_timezone(&MARKET_TZ);
        let (date, time) = (local.date_naive(), local.time());
        let today = self.days.contains(&local.weekday().number_from_monday());
        match (hhmm(&self.start), hhmm(&self.stop)) {
            (Ok(start), Ok(stop)) if today => (date, time >= start && time < stop, time >= stop),
            _ => (date, false, false),
        }
    }

    pub fn in_window(&self, now: DateTime<Utc>) -> bool {
        self.enabled && self.at(now).1
    }
}

/// What the loop has already done for one user on one New York date. Kept on the desk, not
/// on the user's runtime: a runtime is dropped when keys or roles change, and that deliberate
/// stop must not be undone by the next tick.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mark {
    pub date: Option<NaiveDate>,
    pub start_done: bool,
    /// The run in progress was started by the schedule (so a save restarts it with the new settings).
    pub by_schedule: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Nothing,
}

/// One tick for one switched-on schedule. Updates `mark`; the caller sets `by_schedule`
/// when a `Start` succeeds.
pub fn decide(s: &Schedule, skip: Option<NaiveDate>, now: DateTime<Utc>, mark: &mut Mark, running: bool) -> Action {
    if !s.enabled {
        return Action::Nothing;
    }
    let (date, inside, _) = s.at(now);
    if mark.date != Some(date) {
        *mark = Mark { date: Some(date), ..Mark::default() };
    }
    if inside && !mark.start_done {
        mark.start_done = true;
        // Stopped by hand today, or the user's own run is going: leave it alone.
        return if skip == Some(date) || running { Action::Nothing } else { Action::Start };
    }
    // A schedule that is on owns the hours: outside them nothing runs, whoever started it.
    if !inside && running {
        mark.by_schedule = false;
        return Action::Stop;
    }
    Action::Nothing
}

/// Why nothing may run for `user` at `now`: their schedule is on and it is outside its hours.
pub fn closed(conn: &Connection, user: UserId, now: DateTime<Utc>) -> Result<Option<String>> {
    Ok(load(conn, user)?
        .filter(|(s, _)| s.enabled && !s.in_window(now))
        .map(|(s, _)| format!("Your schedule is on and this is outside its hours ({} to {} New York time)", s.start, s.stop)))
}

/// `closed` for the owner, for code with no desk around it (the command line, a news bot
/// started from cron). No desk database (an env-only setup) means no schedule.
pub fn owner_closed(now: DateTime<Utc>) -> Option<String> {
    let path = crate::auth::auth_db_path();
    if !path.exists() {
        return None;
    }
    let conn = crate::auth::AuthDb::open_with(&path, false).and_then(|db| db.connect()).ok()?;
    closed(&conn, crate::auth::OWNER_ID, now).ok().flatten()
}

/// The New York date of `now`.
pub fn market_date(now: DateTime<Utc>) -> NaiveDate {
    now.with_timezone(&MARKET_TZ).date_naive()
}

// --- storage -------------------------------------------------------------------------------

type Row = (i64, i64, String, String, String, String, i64, String, String, Option<String>);

fn from_row(r: Row) -> Result<(UserId, Schedule, Option<NaiveDate>)> {
    let (user, enabled, days, start, stop, symbols, interval_seconds, mode, portfolio, skip) = r;
    let s = Schedule {
        enabled: enabled != 0,
        days: serde_json::from_str(&days)?,
        start,
        stop,
        symbols: serde_json::from_str(&symbols)?,
        interval_seconds,
        mode,
        portfolio,
    };
    Ok((user, s, skip.and_then(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok())))
}

const COLUMNS: &str = "user_id, enabled, days, start_time, stop_time, symbols, interval_seconds, mode, portfolio, skip_date";

fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
}

/// The user's schedule and the date they last stopped a scheduled run by hand.
pub fn load(conn: &Connection, user: UserId) -> Result<Option<(Schedule, Option<NaiveDate>)>> {
    let row = conn.query_row(&format!("SELECT {COLUMNS} FROM autopilot_schedules WHERE user_id = ?1"), params![user], read_row).optional()?;
    row.map(|r| from_row(r).map(|(_, s, skip)| (s, skip))).transpose()
}

/// Every switched-on schedule. A row that no longer parses is skipped with a warning.
pub fn enabled(conn: &Connection) -> Result<Vec<(UserId, Schedule, Option<NaiveDate>)>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM autopilot_schedules WHERE enabled = 1 ORDER BY user_id"))?;
    let rows: Vec<Row> = stmt.query_map([], read_row)?.collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let user = r.0;
            from_row(r).map_err(|e| tracing::warn!("user {user}: unreadable autopilot schedule: {e}")).ok()
        })
        .collect())
}

/// Insert or replace the user's schedule. Clears `skip_date`: a saved schedule applies now.
pub fn save(conn: &Connection, user: UserId, s: &Schedule) -> Result<()> {
    conn.execute(
        "INSERT INTO autopilot_schedules (user_id, enabled, days, start_time, stop_time, symbols, interval_seconds, mode, portfolio, skip_date, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10)
         ON CONFLICT(user_id) DO UPDATE SET enabled = excluded.enabled, days = excluded.days, start_time = excluded.start_time,
           stop_time = excluded.stop_time, symbols = excluded.symbols, interval_seconds = excluded.interval_seconds,
           mode = excluded.mode, portfolio = excluded.portfolio, skip_date = NULL, updated_at = excluded.updated_at",
        params![
            user,
            s.enabled as i64,
            serde_json::to_string(&s.days)?,
            s.start,
            s.stop,
            serde_json::to_string(&s.symbols)?,
            s.interval_seconds,
            s.mode,
            s.portfolio,
            crate::auth::now_ts()
        ],
    )?;
    Ok(())
}

/// The user stopped the autopilot by hand on `date`: no scheduled start for the rest of it.
pub fn set_skip(conn: &Connection, user: UserId, date: NaiveDate) -> Result<()> {
    conn.execute("UPDATE autopilot_schedules SET skip_date = ?2 WHERE user_id = ?1", params![user, date.format("%Y-%m-%d").to_string()])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sched() -> Schedule {
        Schedule {
            enabled: true,
            days: vec![1, 2, 3, 4, 5],
            start: "09:30".into(),
            stop: "16:00".into(),
            symbols: vec!["AUTO".into()],
            interval_seconds: 300,
            mode: "paper".into(),
            portfolio: "default".into(),
        }
    }

    /// New York wall time on a date.
    fn ny(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        MARKET_TZ.with_ymd_and_hms(y, m, d, h, min, 0).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn live_and_bad_windows_are_refused() {
        let live = Schedule { mode: "live".into(), ..sched() };
        assert!(live.validate().unwrap_err().to_string().contains("cannot start live"));
        assert!(Schedule { start: "16:00".into(), ..sched() }.validate().is_err(), "start must be before stop");
        assert!(Schedule { start: "9am".into(), ..sched() }.validate().is_err());
        assert!(Schedule { days: vec![], ..sched() }.validate().is_err());
        assert!(Schedule { days: vec![0], ..sched() }.validate().is_err());
        assert!(Schedule { days: vec![8], ..sched() }.validate().is_err());
        assert!(Schedule { interval_seconds: 5, ..sched() }.validate().is_err(), "the autopilot's own limits apply");
        assert!(Schedule { symbols: vec![], ..sched() }.validate().is_err());
        let ok = Schedule { days: vec![5, 1, 1], start: "9:30".into(), symbols: vec!["nvda".into()], ..sched() }.validate().unwrap();
        assert_eq!((ok.days, ok.start.as_str(), ok.symbols), (vec![1, 5], "09:30", vec!["NVDA".to_string()]));
    }

    #[test]
    fn the_window_is_new_york_time_in_summer_and_winter() {
        let s = sched();
        // Wednesday 9 December 2026 (EST) and Wednesday 8 July 2026 (EDT).
        for (y, m, d) in [(2026, 12, 9), (2026, 7, 8)] {
            assert!(!s.in_window(ny(y, m, d, 9, 29)));
            assert!(s.in_window(ny(y, m, d, 9, 30)));
            assert!(s.in_window(ny(y, m, d, 15, 59)));
            assert!(!s.in_window(ny(y, m, d, 16, 0)));
        }
        assert!(!s.in_window(ny(2026, 12, 12, 10, 0)), "Saturday is not picked");
        assert!(!Schedule { enabled: false, ..sched() }.in_window(ny(2026, 12, 9, 10, 0)));
    }

    #[test]
    fn starts_once_per_window_and_stops_every_run_outside_it() {
        let s = sched();
        let mut m = Mark::default();
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 9, 0), &mut m, false), Action::Nothing);
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 9, 30), &mut m, false), Action::Start);
        m.by_schedule = true;
        // Stopped by hand, or the start failed: no second try in the same window.
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 9, 31), &mut m, false), Action::Nothing);
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 12, 0), &mut m, true), Action::Nothing);
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 16, 0), &mut m, true), Action::Stop);
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 16, 1), &mut m, false), Action::Nothing);
        // The next day starts again.
        assert_eq!(decide(&s, None, ny(2026, 12, 10, 9, 30), &mut m, false), Action::Start);

        // A run started by hand is left alone inside the hours and stopped outside them:
        // after the stop time, before the start time, and on a day that is not picked.
        let mut own = Mark::default();
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 9, 30), &mut own, true), Action::Nothing);
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 16, 0), &mut own, true), Action::Stop);
        assert_eq!(decide(&s, None, ny(2026, 12, 10, 8, 0), &mut own, true), Action::Stop);
        assert_eq!(decide(&s, None, ny(2026, 12, 12, 10, 0), &mut own, true), Action::Stop, "a Saturday");
        // `closed` says why, and only outside the hours of a schedule that is on.
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrate(&mut conn).unwrap();
        save(&conn, 1, &s).unwrap();
        assert!(closed(&conn, 1, ny(2026, 12, 9, 20, 0)).unwrap().unwrap().contains("09:30 to 16:00"));
        assert_eq!(closed(&conn, 1, ny(2026, 12, 9, 10, 0)).unwrap(), None);
        assert_eq!(closed(&conn, 2, ny(2026, 12, 9, 20, 0)).unwrap(), None, "no schedule saved");
        save(&conn, 1, &Schedule { enabled: false, ..sched() }).unwrap();
        assert_eq!(closed(&conn, 1, ny(2026, 12, 9, 20, 0)).unwrap(), None);
        // A schedule that is off stops nothing.
        assert_eq!(decide(&Schedule { enabled: false, ..sched() }, None, ny(2026, 12, 9, 20, 0), &mut own, true), Action::Nothing);
    }

    #[test]
    fn a_restart_inside_the_window_starts_unless_stopped_by_hand_today() {
        let s = sched();
        let now = ny(2026, 12, 9, 11, 0);
        assert_eq!(decide(&s, None, now, &mut Mark::default(), false), Action::Start);
        assert_eq!(decide(&s, Some(market_date(now)), now, &mut Mark::default(), false), Action::Nothing);
        let yesterday = market_date(now).pred_opt();
        assert_eq!(decide(&s, yesterday, now, &mut Mark::default(), false), Action::Start, "yesterday's stop does not hold today");
        // After the window a restarted desk (no marks) still stops whatever is running.
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 17, 0), &mut Mark::default(), true), Action::Stop);
        assert_eq!(decide(&s, None, ny(2026, 12, 9, 17, 0), &mut Mark::default(), false), Action::Nothing);
        assert_eq!(decide(&Schedule { enabled: false, ..sched() }, None, now, &mut Mark::default(), false), Action::Nothing);
    }

    #[test]
    fn rows_round_trip_and_only_switched_on_ones_are_listed() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrate(&mut conn).unwrap();
        assert!(load(&conn, 1).unwrap().is_none());
        save(&conn, 1, &sched()).unwrap();
        assert_eq!(load(&conn, 1).unwrap(), Some((sched(), None)));
        let day = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        set_skip(&conn, 1, day).unwrap();
        assert_eq!(enabled(&conn).unwrap(), vec![(1, sched(), Some(day))]);
        // Saving again clears the hand stop; switching off removes it from the loop's list.
        save(&conn, 1, &Schedule { enabled: false, ..sched() }).unwrap();
        assert_eq!(load(&conn, 1).unwrap().unwrap().1, None);
        assert!(enabled(&conn).unwrap().is_empty());
    }
}
