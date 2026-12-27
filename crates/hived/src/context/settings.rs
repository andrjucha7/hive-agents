//! The Context & handoff settings: when to warn and compact, what starts a
//! handoff, and what the handoff document looks like. Stored only; the handoff
//! and compaction slices act on them.

use super::error;
use crate::policy::ALLOWED_CLIS;
use crate::server::AppState;
use crate::store::{Store, StoreResult};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Follows skills/handoff/SKILL.md.
const TEMPLATE: &str = "\
Write a handoff document summarising the current conversation so a fresh agent can continue the work.

Include a \"Suggested skills\" section, naming which skills the next agent should use.

Do not duplicate content already captured in other artifacts (specs, plans, ADRs, issues, commits, diffs). Reference them by path or URL instead.

Redact any sensitive information, such as API keys, passwords, or personally identifiable information.
";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Percent,
    Tokens,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContextSettings {
    /// Which pair of thresholds counts.
    pub mode: Mode,
    pub notify_pct: i64,
    pub compact_pct: i64,
    pub notify_tokens: Option<i64>,
    pub compact_tokens: Option<i64>,
    /// Per CLI: compact inside the CLI instead of handing off (M6-R93).
    pub native_compaction: BTreeMap<String, bool>,
    pub on_cli_switch: bool,
    pub on_context_limit: bool,
    pub on_usage_exhausted: bool,
    pub template: String,
    pub instructions: String,
    /// Context window per model family, before the built-in table (M6-R91).
    pub limits: BTreeMap<String, i64>,
}

impl Default for ContextSettings {
    fn default() -> Self {
        Self {
            mode: Mode::Percent,
            notify_pct: 70,
            compact_pct: 85,
            notify_tokens: None,
            compact_tokens: None,
            native_compaction: native_defaults(),
            on_cli_switch: true,
            on_context_limit: true,
            on_usage_exhausted: true,
            template: TEMPLATE.into(),
            instructions: String::new(),
            limits: BTreeMap::new(),
        }
    }
}

fn native_defaults() -> BTreeMap<String, bool> {
    let clis = ALLOWED_CLIS.iter();
    clis.map(|c| (c.to_string(), *c == "claude")).collect()
}

impl ContextSettings {
    fn validate(&self) -> Result<(), String> {
        let pct = 1..=100;
        if !pct.contains(&self.notify_pct) || !pct.contains(&self.compact_pct) {
            return Err("notify_pct and compact_pct must be 1 to 100".into());
        }
        if self.notify_pct >= self.compact_pct {
            return Err("notify_pct must be lower than compact_pct".into());
        }
        let tokens = [self.notify_tokens, self.compact_tokens];
        if tokens.iter().flatten().any(|t| *t < 1) {
            return Err("notify_tokens and compact_tokens must be more than 0".into());
        }
        match tokens {
            [Some(n), Some(c)] if n >= c => {
                return Err("notify_tokens must be lower than compact_tokens".into());
            }
            [Some(_), Some(_)] => {}
            _ if self.mode == Mode::Tokens => {
                return Err("mode tokens needs notify_tokens and compact_tokens".into());
            }
            _ => {}
        }
        let mut clis = self.native_compaction.keys();
        if let Some(cli) = clis.find(|c| !ALLOWED_CLIS.contains(&c.as_str())) {
            return Err(format!("unknown cli in native_compaction: {cli:?}"));
        }
        if self.limits.iter().any(|(f, l)| f.is_empty() || *l < 1) {
            return Err("limits need a model name and more than 0 tokens".into());
        }
        Ok(())
    }
}

pub fn load(store: &Store) -> StoreResult<ContextSettings> {
    let sql = "SELECT value FROM daemon_settings WHERE key = 'context'";
    let raw: Option<String> = store.with_conn(|c| c.query_row(sql, [], |r| r.get(0)).optional())?;
    Ok(raw
        .and_then(|r| serde_json::from_str(&r).ok())
        .unwrap_or_default())
}

fn save(store: &Store, s: &ContextSettings) -> StoreResult<usize> {
    let raw = serde_json::to_string(s).unwrap_or_default();
    let sql = "INSERT OR REPLACE INTO daemon_settings (key, value) VALUES ('context', ?1)";
    store.with_conn(|c| c.execute(sql, [raw]))
}

/// `GET /api/settings/context`
pub async fn get_settings(State(svc): State<AppState>) -> Response {
    match load(&svc.store) {
        Ok(s) => Json(s).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// `PUT /api/settings/context`: replaces all settings; a field left out gets its
/// default. 400 for thresholds out of range or order, an unknown CLI or field.
pub async fn put_settings(State(svc): State<AppState>, body: axum::body::Bytes) -> Response {
    let mut s: ContextSettings = match serde_json::from_slice(&body) {
        Ok(s) => s,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    if let Err(e) = s.validate() {
        return error(StatusCode::BAD_REQUEST, e);
    }
    for (cli, on) in native_defaults() {
        s.native_compaction.entry(cli).or_insert(on);
    }
    match save(&svc.store, &s) {
        Ok(_) => Json(s).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
