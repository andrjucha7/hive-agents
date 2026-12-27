pub mod act;
pub mod answers;
pub mod config;
pub mod instructions;
pub mod learnings;
pub mod proposals;
pub mod runner;
pub mod scan;

use crate::store::{unix_now, Session, SessionStatus, Store};
use crate::supervisor::Supervisor;
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

/// Tells every client to read the Director's settings and learnings again.
fn changed(sup: &Supervisor) {
    sup.events.publish(json!({ "type": "director_changed" }));
}

/// The old rule routes: the Director no longer restarts sessions (M6-R94).
pub async fn gone() -> Response {
    error(StatusCode::GONE, "director rules are gone: see /api/director/learnings")
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

/// A request body that must be sent as JSON. The content type check keeps a
/// cross-site form post out: a browser sends JSON only after a preflight.
type JsonBody<T> = Result<Json<T>, JsonRejection>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectorRule {
    pub id: String,
    pub pattern: String,
    pub answer: String,
    pub approved: bool,
    pub hit_count: u32,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateDirectorRule {
    pub pattern: String,
    pub answer: String,
    #[serde(default)]
    pub approved: bool,
}

impl Store {
    pub fn init_director_tables(&self) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS director_rules (
                   id TEXT PRIMARY KEY,
                   pattern TEXT NOT NULL,
                   answer TEXT NOT NULL,
                   approved INTEGER NOT NULL DEFAULT 0,
                   hit_count INTEGER NOT NULL DEFAULT 0,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );",
            )?;
            config::init(conn)?;
            learnings::init(conn)?;
            instructions::init(conn)?;
            proposals::init(conn)?;
            scan::init(conn)?;
            answers::init(conn)
        })
    }

    fn row_to_rule(r: &rusqlite::Row<'_>) -> rusqlite::Result<DirectorRule> {
        Ok(DirectorRule {
            id: r.get(0)?,
            pattern: r.get(1)?,
            answer: r.get(2)?,
            approved: r.get::<_, i64>(3)? != 0,
            hit_count: r.get(4)?,
            created_at: r.get(5)?,
            updated_at: r.get(6)?,
        })
    }

    pub fn create_director_rule(&self, req: &CreateDirectorRule) -> Result<DirectorRule, String> {
        if req.pattern.trim().is_empty() {
            return Err("pattern is required".into());
        }
        if req.answer.trim().is_empty() {
            return Err("answer is required".into());
        }
        let id = Uuid::new_v4().to_string();
        let now = unix_now();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO director_rules (id, pattern, answer, approved, hit_count, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5)",
                params![id, req.pattern.trim(), req.answer.trim(), req.approved as i64, now],
            )
        })
        .map_err(|e| e.to_string())?;
        self.get_director_rule(&id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "failed to load created rule".into())
    }

    pub fn get_director_rule(&self, id: &str) -> rusqlite::Result<Option<DirectorRule>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, pattern, answer, approved, hit_count, created_at, updated_at
                 FROM director_rules WHERE id = ?1",
                params![id],
                Self::row_to_rule,
            )
            .optional()
        })
    }

    pub fn list_director_rules(&self) -> rusqlite::Result<Vec<DirectorRule>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, pattern, answer, approved, hit_count, created_at, updated_at
                 FROM director_rules ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map([], Self::row_to_rule)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
    }



}

fn is_candidate_stop(s: &Session) -> Option<&str> {
    if !matches!(
        s.status,
        SessionStatus::Stopped | SessionStatus::Failed | SessionStatus::GaveUp
    ) {
        return None;
    }
    let reason = s.stop_reason.as_deref()?.trim();
    if reason.is_empty() {
        return None;
    }
    Some(reason)
}

pub fn director_pending(sup: &Supervisor) -> Result<Vec<Session>, String> {
    let sessions = sup.list_sessions().map_err(|e| e.to_string())?;
    Ok(sessions
        .into_iter()
        .filter(|s| is_candidate_stop(s).is_some())
        .collect())
}
