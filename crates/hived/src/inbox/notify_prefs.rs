//! Notification settings: which kinds notify and the quiet hours (M6-R37).
//! Notifications stay inside hive; nothing is sent out.

use crate::server::AppState;
use crate::store::{Store, StoreResult};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Duration, LocalResult, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Kinds {
    pub approval: bool,
    pub question: bool,
    pub failure: bool,
    pub usage: bool,
    pub turn_done: bool,
    #[serde(rename = "loop")]
    pub loops: bool,
}

impl Default for Kinds {
    fn default() -> Self {
        Self {
            approval: true,
            question: true,
            failure: true,
            usage: true,
            turn_done: false,
            loops: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QuietHours {
    pub enabled: bool,
    /// "HH:MM" in `tz`.
    pub start: String,
    pub end: String,
    pub tz: String,
}

impl Default for QuietHours {
    fn default() -> Self {
        Self {
            enabled: false,
            start: "22:00".into(),
            end: "07:00".into(),
            tz: "UTC".into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotifyPrefs {
    pub kinds: Kinds,
    pub quiet_hours: QuietHours,
}

struct Window {
    start: NaiveTime,
    end: NaiveTime,
    tz: Tz,
}

fn hhmm(s: &str) -> Result<NaiveTime, String> {
    NaiveTime::parse_from_str(s, "%H:%M").map_err(|_| format!("not a time HH:MM: {s:?}"))
}

impl QuietHours {
    fn window(&self) -> Result<Window, String> {
        let tz: Tz = self
            .tz
            .parse()
            .map_err(|_| format!("unknown time zone: {:?}", self.tz))?;
        let (start, end) = (hhmm(&self.start)?, hhmm(&self.end)?);
        if start == end {
            return Err("quiet hours start and end must differ".into());
        }
        Ok(Window { start, end, tz })
    }

    /// Checks the times and the time zone.
    pub fn validate(&self) -> Result<(), String> {
        self.window().map(|_| ())
    }

    /// When quiet at `now`: the instant the quiet hours end. Wall-clock times
    /// in `tz`; a window with start > end crosses midnight.
    pub fn quiet_until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if !self.enabled {
            return None;
        }
        let w = self.window().ok()?;
        let local = now.with_timezone(&w.tz).naive_local();
        let t = local.time();
        let quiet = if w.start < w.end {
            w.start <= t && t < w.end
        } else {
            t >= w.start || t < w.end
        };
        if !quiet {
            return None;
        }
        let day = if t < w.end {
            local.date()
        } else {
            local.date() + Duration::days(1)
        };
        let mut end = day.and_time(w.end);
        // An end inside a DST gap does not exist: it ends when the clock jumps past it.
        // An end in the repeated hour is its first pass still ahead.
        loop {
            match w.tz.from_local_datetime(&end) {
                LocalResult::Single(e) => return Some(e.with_timezone(&Utc)),
                LocalResult::Ambiguous(a, b) => {
                    let e = if a.with_timezone(&Utc) > now { a } else { b };
                    return Some(e.with_timezone(&Utc));
                }
                LocalResult::None => end += Duration::minutes(1),
            }
        }
    }
}

fn ensure(c: &rusqlite::Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS notify_prefs (id INTEGER PRIMARY KEY CHECK (id = 1),
           json TEXT NOT NULL);",
    )
}

pub fn load(store: &Store) -> StoreResult<NotifyPrefs> {
    let raw: Option<String> = store.with_conn(|c| {
        ensure(c)?;
        c.query_row("SELECT json FROM notify_prefs WHERE id = 1", [], |r| {
            r.get(0)
        })
        .optional()
    })?;
    Ok(raw
        .and_then(|r| serde_json::from_str(&r).ok())
        .unwrap_or_default())
}

pub fn save(store: &Store, p: &NotifyPrefs) -> StoreResult<()> {
    let raw = serde_json::to_string(p).unwrap_or_default();
    store.with_conn(|c| {
        ensure(c)?;
        c.execute(
            "INSERT OR REPLACE INTO notify_prefs (id, json) VALUES (1, ?1)",
            [raw],
        )?;
        Ok(())
    })
}

fn view(p: &NotifyPrefs, now: DateTime<Utc>) -> Response {
    let until = p.quiet_hours.quiet_until(now);
    Json(json!({
        "kinds": p.kinds, "quiet_hours": p.quiet_hours,
        "quiet_now": until.is_some(),
        "quiet_until": until.map(|u| u.to_rfc3339()),
    }))
    .into_response()
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

/// `GET /api/settings/notifications`: the settings with `quiet_now` and `quiet_until`.
pub async fn get_prefs(State(svc): State<AppState>) -> Response {
    match load(&svc.store) {
        Ok(p) => view(&p, Utc::now()),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// `PUT /api/settings/notifications`: 400 for an unknown time zone, a bad
/// time or a window whose start equals its end.
pub async fn put_prefs(State(svc): State<AppState>, body: axum::body::Bytes) -> Response {
    let p: NotifyPrefs = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    if let Err(e) = p.quiet_hours.validate() {
        return error(StatusCode::BAD_REQUEST, e);
    }
    match save(&svc.store, &p) {
        Ok(()) => view(&p, Utc::now()),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qh(start: &str, end: &str, tz: &str) -> QuietHours {
        QuietHours {
            enabled: true,
            start: start.into(),
            end: end.into(),
            tz: tz.into(),
        }
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn until(q: &QuietHours, now: &str) -> Option<String> {
        q.quiet_until(at(now)).map(|u| u.to_rfc3339())
    }

    #[test]
    fn a_daytime_window_is_quiet_only_inside_it() {
        let q = qh("12:00", "13:30", "UTC");
        assert_eq!(until(&q, "2026-03-02T11:59:00Z"), None);
        assert_eq!(
            until(&q, "2026-03-02T12:00:00Z").as_deref(),
            Some("2026-03-02T13:30:00+00:00")
        );
        assert_eq!(until(&q, "2026-03-02T13:30:00Z"), None);
    }

    #[test]
    fn a_window_across_midnight_ends_the_next_morning() {
        let q = qh("22:00", "07:00", "Europe/Zurich");
        // 23:00 local (UTC+1 in winter) ends at 07:00 local the next day.
        assert_eq!(
            until(&q, "2026-01-10T22:00:00Z").as_deref(),
            Some("2026-01-11T06:00:00+00:00")
        );
        // 05:00 local ends the same morning.
        assert_eq!(
            until(&q, "2026-01-11T04:00:00Z").as_deref(),
            Some("2026-01-11T06:00:00+00:00")
        );
        assert_eq!(until(&q, "2026-01-11T12:00:00Z"), None);
    }

    #[test]
    fn disabled_quiet_hours_are_never_quiet() {
        let mut q = qh("00:00", "23:59", "UTC");
        q.enabled = false;
        assert_eq!(until(&q, "2026-01-11T12:00:00Z"), None);
    }

    #[test]
    fn dst_days_use_the_wall_clock() {
        let q = qh("22:00", "07:00", "Europe/Zurich");
        // Spring forward on 2026-03-29: 07:00 local is UTC+2 = 05:00Z.
        assert_eq!(
            until(&q, "2026-03-28T23:00:00Z").as_deref(),
            Some("2026-03-29T05:00:00+00:00")
        );
        // Fall back on 2026-10-25: 07:00 local is UTC+1 = 06:00Z.
        assert_eq!(
            until(&q, "2026-10-24T21:00:00Z").as_deref(),
            Some("2026-10-25T06:00:00+00:00")
        );
    }

    #[test]
    fn an_end_inside_the_dst_gap_ends_when_the_clock_jumps() {
        // 02:30 does not exist in Zurich on 2026-03-29; the clock jumps 02:00 -> 03:00.
        let q = qh("01:00", "02:30", "Europe/Zurich");
        assert_eq!(
            until(&q, "2026-03-29T00:30:00Z").as_deref(),
            Some("2026-03-29T01:00:00+00:00")
        );
    }

    #[test]
    fn an_end_in_the_repeated_hour_is_never_in_the_past() {
        // Fall back on 2026-10-25: 02:00-03:00 local happens twice (00:00Z-01:00Z CEST, 01:00Z-02:00Z CET).
        let q = qh("22:00", "02:30", "Europe/Zurich");
        // First pass, 02:10 CEST: ends at 02:30 CEST.
        assert_eq!(
            until(&q, "2026-10-25T00:10:00Z").as_deref(),
            Some("2026-10-25T00:30:00+00:00")
        );
        // Second pass, 02:10 CET: ends at 02:30 CET, not at the 02:30 already gone.
        assert_eq!(
            until(&q, "2026-10-25T01:10:00Z").as_deref(),
            Some("2026-10-25T01:30:00+00:00")
        );
    }

    #[test]
    fn validation_rejects_bad_zones_times_and_empty_windows() {
        assert!(qh("22:00", "07:00", "Mars/Base").validate().is_err());
        assert!(qh("22:00", "22:00", "UTC").validate().is_err());
        assert!(qh("7:00pm", "07:00", "UTC").validate().is_err());
        assert!(qh("22:00", "07:00", "America/New_York").validate().is_ok());
    }

    #[test]
    fn defaults_follow_od_14() {
        let p = NotifyPrefs::default();
        assert!(p.kinds.approval && p.kinds.question && p.kinds.failure && p.kinds.usage);
        assert!(!p.kinds.turn_done && !p.kinds.loops && !p.quiet_hours.enabled);
    }
}
