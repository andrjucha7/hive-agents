//! When a loop runs next: one pure function per trigger, plus retry backoff
//! and the local day a daily cap counts in.

use chrono::{DateTime, Local, TimeZone, Utc};
use croner::Cron;
use serde::{Deserialize, Serialize};

/// What starts a loop's scheduled runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    /// Every `secs` seconds; the first run starts at once.
    Interval { secs: i64 },
    /// Like `interval`, but stops after `count` runs.
    Times { secs: i64, count: u32 },
    /// A cron expression in the IANA time zone `tz` (default UTC).
    Cron {
        expr: String,
        #[serde(default = "utc")]
        tz: String,
    },
    /// One run at unix time `at`; a time in the past runs once now.
    Once { at: i64 },
    /// Only runs started by hand.
    Manual,
    /// A run each time `event` happens, in session `session_id` or in any.
    Event {
        event: String,
        #[serde(default)]
        session_id: Option<String>,
    },
}

/// The session events an `event` trigger can wait for.
pub const EVENTS: &[&str] = &["turn_finished", "turn_failed", "session_idle"];

/// The longest interval: ten years. It keeps `now + secs` far from overflow.
pub const MAX_SECS: i64 = 10 * 366 * 86_400;

fn utc() -> String {
    "UTC".into()
}

impl Trigger {
    /// Checks the trigger; the error is the parser's message for a bad cron.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Trigger::Interval { secs } | Trigger::Times { secs, .. }
                if !(1..=MAX_SECS).contains(secs) =>
            {
                Err(format!("trigger secs must be between 1 and {MAX_SECS}"))
            }
            Trigger::Times { count: 0, .. } => Err("trigger count must be >= 1".into()),
            Trigger::Cron { expr, tz } => {
                let (cron, tz) = parse_cron(expr, tz)?;
                let now = Utc::now().with_timezone(&tz);
                cron.find_next_occurrence(&now, false)
                    .map(|_| ())
                    .map_err(|e| format!("invalid cron {expr:?}: it never fires: {e}"))
            }
            Trigger::Event { event, .. } if !EVENTS.contains(&event.as_str()) => Err(format!(
                "invalid event {event:?}; expected one of: {}",
                EVENTS.join(", ")
            )),
            _ => Ok(()),
        }
    }
}

fn parse_cron(expr: &str, tz: &str) -> Result<(Cron, chrono_tz::Tz), String> {
    let cron = expr
        .parse::<Cron>()
        .map_err(|e| format!("invalid cron {expr:?}: {e}"))?;
    let tz = tz
        .parse::<chrono_tz::Tz>()
        .map_err(|e| format!("invalid time zone {tz:?}: {e}"))?;
    Ok((cron, tz))
}

/// The next scheduled run of `trigger` after `now`, given the `runs` scheduled
/// runs it already started; `None` when it never runs again on its own.
pub fn next_run_at(trigger: &Trigger, now: i64, runs: u32) -> Option<i64> {
    match trigger {
        Trigger::Interval { secs } => Some(if runs == 0 { now } else { now + secs }),
        Trigger::Times { count, .. } if runs >= *count => None,
        Trigger::Times { secs, .. } => Some(if runs == 0 { now } else { now + secs }),
        Trigger::Cron { expr, tz } => {
            let (cron, tz) = parse_cron(expr, tz).ok()?;
            let start = Utc.timestamp_opt(now, 0).single()?.with_timezone(&tz);
            let next: DateTime<chrono_tz::Tz> = cron.find_next_occurrence(&start, false).ok()?;
            Some(next.timestamp())
        }
        Trigger::Once { at } => (runs == 0).then_some((*at).max(now)),
        Trigger::Manual | Trigger::Event { .. } => None,
    }
}

/// The first `n` scheduled runs of `trigger` from `now`, as the scheduler
/// would start them; fewer when the trigger stops.
pub fn preview_runs(trigger: &Trigger, now: i64, n: u32) -> Vec<i64> {
    let mut out = Vec::new();
    let mut at = now;
    for runs in 0..n {
        match next_run_at(trigger, at, runs) {
            Some(t) => at = t,
            None => break,
        }
        out.push(at);
    }
    out
}

/// How long to wait before retry `attempt` (1-based): 30 s, 2 min, then 10 min.
pub fn retry_backoff(attempt: u32) -> i64 {
    match attempt {
        0 | 1 => 30,
        2 => 120,
        _ => 600,
    }
}

/// The unix time at which the local day holding `now` began.
pub fn local_day_start(now: i64) -> i64 {
    let local = Local.timestamp_opt(now, 0).single().unwrap_or_default();
    let midnight = local.date_naive().and_hms_opt(0, 0, 0).unwrap_or_default();
    Local
        .from_local_datetime(&midnight)
        .earliest()
        .map(|d| d.timestamp())
        .unwrap_or(now - now.rem_euclid(86_400))
}
