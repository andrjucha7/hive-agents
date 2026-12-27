//! The context meter: how full each session's context was at the end of its last turn.

pub mod policy;
pub mod settings;

use crate::events::EventHub;
use crate::server::AppState;
use crate::store::{Store, StoreResult};
use crate::stream::TurnUsage;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Context window per model family (M6-R91). A family covers its dated and
/// suffixed names ("claude-opus-5" covers "claude-opus-5-5"), not other
/// versions ("gpt-6" does not cover "gpt-6.4-sol"): those stay unknown.
const LIMITS: &[(&str, i64)] = &[
    ("claude-fable-5", 1_000_000),
    ("claude-opus-5", 1_000_000),
    ("claude-sonnet-5", 1_000_000),
    ("claude-haiku-5", 1_000_000),
    ("claude-opus-4-8", 1_000_000),
    ("claude-opus-4-7", 1_000_000),
    ("claude-opus-4-6", 200_000),
    ("claude-sonnet-4-6", 200_000),
    ("claude-opus-4-5", 200_000),
    ("claude-haiku-4-5", 200_000),
    ("gpt-6.3-astra", 272_000),
    ("gpt-6.2-astra", 272_000),
    ("gpt-6.2-sol", 500_000),
    ("gpt-6.1-sol", 500_000),
    ("gpt-6.1-terra", 500_000),
    ("gpt-6", 272_000),
    ("gpt-5.6", 272_000),
];

/// Claude's name for the 1M-token variant of a model with a smaller window.
const LONG: &str = "[1m]";

/// The context window of `model`: the longest matching family, an override before the table.
fn limit_of(model: &str, overrides: &BTreeMap<String, i64>) -> Option<i64> {
    // A provider prefix ("openai-codex/gpt-6-sol") does not change the model.
    let model = model.rsplit('/').next().unwrap_or(model);
    let covers = |family: &str| {
        model
            .strip_prefix(family)
            .is_some_and(|rest| !rest.starts_with(|c: char| c == '.' || c.is_alphanumeric()))
    };
    let own = overrides.iter().map(|(f, l)| (f.as_str(), *l));
    own.filter(|(f, _)| covers(f))
        .max_by_key(|(f, _)| f.len())
        .or_else(|| model.ends_with(LONG).then_some((LONG, 1_000_000)))
        .or_else(|| {
            let table = LIMITS.iter().copied();
            table
                .filter(|(f, _)| covers(f))
                .max_by_key(|(f, _)| f.len())
        })
        .map(|(_, limit)| limit)
}

/// The model a turn ran on: the one the CLI named, else the session's. The CLI
/// leaves out "[1m]", so that comes from the session.
fn model_of(stream: Option<String>, session: Option<String>) -> Option<String> {
    let long = session.as_ref().is_some_and(|m| m.ends_with(LONG));
    match stream {
        Some(m) if long && !m.ends_with(LONG) => Some(m + LONG),
        Some(m) => Some(m),
        None => session,
    }
}

fn ensure(c: &rusqlite::Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_context (
           session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
           context_tokens INTEGER NOT NULL, context_limit INTEGER);",
    )
}

pub(crate) fn pct(tokens: i64, limit: i64) -> Option<i64> {
    (limit > 0).then(|| {
        let p = i128::from(tokens) * 100 / i128::from(limit);
        i64::try_from(p).unwrap_or(if p < 0 { i64::MIN } else { i64::MAX })
    })
}

/// `pct` is null while the limit is unknown: the meter shows "Unavailable".
fn view(session_id: &str, tokens: Option<i64>, limit: Option<i64>) -> Value {
    let pct = tokens.zip(limit).and_then(|(t, l)| pct(t, l));
    json!({"session_id": session_id, "tokens": tokens, "limit": limit, "pct": pct})
}

/// Stores the reading of the turn that just ended and publishes `context_usage`.
/// A turn whose CLI reported nothing keeps the last reading.
pub fn record(store: &Store, events: &EventHub, session_id: &str, usage: Option<&TurnUsage>) {
    let Some(usage) = usage else { return };
    if let Err(e) = try_record(store, events, session_id, usage) {
        eprintln!("context usage of {session_id}: {e}");
    }
}

fn try_record(store: &Store, events: &EventHub, sid: &str, usage: &TurnUsage) -> StoreResult<()> {
    let session = store.get_session(sid)?.and_then(|s| s.model);
    let model = model_of(usage.model.clone(), session);
    let overrides = settings::load(store)?.limits;
    let limit = model.and_then(|m| limit_of(&m, &overrides));
    store.with_conn(|c| {
        ensure(c)?;
        c.execute(
            "INSERT OR REPLACE INTO session_context (session_id, context_tokens, context_limit)
             VALUES (?1, ?2, ?3)",
            params![sid, usage.tokens, limit],
        )
    })?;
    let mut event = view(sid, Some(usage.tokens), limit);
    event["type"] = json!("context_usage");
    events.publish(event);
    Ok(())
}

fn last(store: &Store, session_id: &str) -> StoreResult<Option<(i64, Option<i64>)>> {
    store.with_conn(|c| {
        ensure(c)?;
        c.query_row(
            "SELECT context_tokens, context_limit FROM session_context WHERE session_id = ?1",
            [session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
    })
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

/// `GET /api/sessions/{id}/context`: the last reading; all null before the first one.
/// `alert` says that it is at or above the notify threshold.
pub async fn get_context(State(svc): State<AppState>, Path(id): Path<String>) -> Response {
    let read = || -> StoreResult<Option<Value>> {
        if svc.store.get_session(&id)?.is_none() {
            return Ok(None);
        }
        let last = last(&svc.store, &id)?;
        let mut body = view(&id, last.map(|r| r.0), last.and_then(|r| r.1));
        let s = settings::load(&svc.store)?;
        body["alert"] = json!(last.is_some_and(|(t, l)| policy::alerting(&s, t, l)));
        Ok(Some(body))
    };
    match read() {
        Ok(None) => error(StatusCode::NOT_FOUND, format!("session not found: {id}")),
        Ok(Some(body)) => Json(body).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_looked_up_by_model_family() {
        let none = BTreeMap::new();
        assert_eq!(limit_of("claude-opus-5-5", &none), Some(1_000_000));
        assert_eq!(limit_of("claude-opus-5-5[1m]", &none), Some(1_000_000));
        assert_eq!(limit_of("claude-haiku-4-5-20251001", &none), Some(200_000));
        assert_eq!(limit_of("openai-codex/gpt-6-sol", &none), Some(272_000));
        assert_eq!(limit_of("gpt-6.2-sol", &none), Some(500_000));
        assert_eq!(limit_of("gpt-6.4-sol", &none), None);
        assert_eq!(limit_of("claude-opus-50", &none), None);
    }

    /// The windows Claude Code 2.1.356 reports as `modelUsage.contextWindow`.
    #[test]
    fn a_4_6_model_has_1m_tokens_only_as_its_1m_variant() {
        let none = BTreeMap::new();
        for model in ["claude-opus-4-6", "claude-sonnet-4-6"] {
            assert_eq!(limit_of(model, &none), Some(200_000), "{model}");
            let long = format!("{model}[1m]");
            assert_eq!(limit_of(&long, &none), Some(1_000_000), "{long}");
        }
        assert_eq!(limit_of("claude-opus-4-7", &none), Some(1_000_000));
    }

    #[test]
    fn the_1m_variant_comes_from_the_session_as_the_stream_drops_it() {
        let read = |stream: Option<&str>, session: Option<&str>| {
            model_of(stream.map(Into::into), session.map(Into::into))
        };
        let long = Some("claude-opus-4-6[1m]".to_string());
        assert_eq!(read(Some("claude-opus-4-6"), long.as_deref()), long);
        assert_eq!(read(Some("claude-opus-4-6"), Some("opus[1m]")), long);
        assert_eq!(read(None, long.as_deref()), long);
        let plain = Some("claude-opus-4-6".to_string());
        assert_eq!(read(plain.as_deref(), Some("gpt-6-sol")), plain);
        assert_eq!(read(plain.as_deref(), None), plain);
    }

    #[test]
    fn an_override_wins_over_the_table() {
        let own = BTreeMap::from([("gpt-6".into(), 9), ("gpt-6-sol".into(), 7)]);
        assert_eq!(limit_of("gpt-6-sol", &own), Some(7));
        assert_eq!(limit_of("gpt-6-luna", &own), Some(9));
    }
}
