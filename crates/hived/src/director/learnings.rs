//! What the Director learned. The wording is the user's original text and never
//! changes; the meaning and the scope can be edited.

use super::{JsonBody, changed, error};
use crate::server::AppState;
use crate::store::{SessionRole, Store, StoreResult, unix_now};
use crate::supervisor::Supervisor;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Learning {
    pub id: String,
    /// "chat" (from a session), "manual" or "rule" (an old Director rule).
    pub source: String,
    pub session_id: Option<String>,
    pub message_id: Option<i64>,
    pub wording: String,
    pub meaning: String,
    /// "global", "project:<name>" or "role:<role>".
    pub scope: String,
    pub uses: u32,
    /// Saved by a scan, not taught by the user.
    pub auto: bool,
    /// In the current Director instructions.
    pub promoted: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewLearning {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub message_id: Option<i64>,
    pub wording: String,
    pub meaning: String,
    pub scope: String,
    #[serde(default)]
    pub auto: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LearningEdit {
    pub meaning: Option<String>,
    pub scope: Option<String>,
}

#[derive(Debug)]
pub enum LearningError {
    Invalid(String),
    NotFound,
    Store(rusqlite::Error),
}

impl From<rusqlite::Error> for LearningError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(e)
    }
}

impl IntoResponse for LearningError {
    fn into_response(self) -> Response {
        match self {
            Self::Invalid(e) => error(StatusCode::BAD_REQUEST, e),
            Self::NotFound => error(StatusCode::NOT_FOUND, "no such learning"),
            Self::Store(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    }
}

type Res<T> = Result<T, LearningError>;

fn invalid<T>(msg: &str) -> Res<T> {
    Err(LearningError::Invalid(msg.into()))
}

fn filled(name: &str, text: &str) -> Res<()> {
    if text.trim().is_empty() {
        return invalid(&format!("{name} is required"));
    }
    Ok(())
}

fn check_scope(scope: &str) -> Res<()> {
    let ok = match scope.split_once(':') {
        None => scope == "global",
        Some(("project", p)) => !p.trim().is_empty(),
        Some(("role", r)) => SessionRole::parse(r).is_some(),
        Some(_) => false,
    };
    if !ok {
        return invalid("scope must be global, project:<name> or role:<queen|worker|guard|chat>");
    }
    Ok(())
}

/// Creates the table and moves each approved old rule into it once: `migrated`
/// stays set when the learning is deleted. A rule approved through the old
/// routes moves at the next start.
pub(super) fn init(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS learnings (
           id TEXT PRIMARY KEY,
           source TEXT NOT NULL,
           session_id TEXT,
           message_id INTEGER,
           wording TEXT NOT NULL,
           meaning TEXT NOT NULL,
           scope TEXT NOT NULL,
           uses INTEGER NOT NULL DEFAULT 0,
           auto INTEGER NOT NULL DEFAULT 0,
           created_at INTEGER NOT NULL,
           updated_at INTEGER NOT NULL
         );",
    )?;
    let tx = c.unchecked_transaction()?;
    let has_flag = tx
        .prepare("SELECT 1 FROM pragma_table_info('director_rules') WHERE name = 'migrated'")?
        .exists([])?;
    if !has_flag {
        tx.execute_batch(
            "ALTER TABLE director_rules ADD COLUMN migrated INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    tx.execute_batch(
        "INSERT INTO learnings (id, source, wording, meaning, scope, uses, created_at, updated_at)
           SELECT id, 'rule', answer,
             'When a session stops with \"' || pattern || '\", answer: ' || answer,
             'global', hit_count, created_at, updated_at
           FROM director_rules WHERE approved = 1 AND migrated = 0;
         UPDATE director_rules SET migrated = 1 WHERE approved = 1;",
    )?;
    tx.commit()
}

const SELECT: &str = "SELECT id, source, session_id, message_id, wording, meaning, scope, uses, \
    auto, id IN (SELECT value FROM json_each((SELECT learning_ids FROM director_instructions \
    ORDER BY version DESC LIMIT 1))), created_at, updated_at FROM learnings";

fn from_row(r: &Row) -> StoreResult<Learning> {
    Ok(Learning {
        id: r.get(0)?,
        source: r.get(1)?,
        session_id: r.get(2)?,
        message_id: r.get(3)?,
        wording: r.get(4)?,
        meaning: r.get(5)?,
        scope: r.get(6)?,
        uses: r.get(7)?,
        auto: r.get(8)?,
        promoted: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

/// All learnings, newest first.
pub fn list_learnings(store: &Store) -> StoreResult<Vec<Learning>> {
    store.with_conn(|c| {
        c.prepare(&format!("{SELECT} ORDER BY created_at DESC, rowid DESC"))?
            .query_map([], from_row)?
            .collect()
    })
}

pub(super) fn read_learning(c: &Connection, id: &str) -> Res<Learning> {
    c.query_row(&format!("{SELECT} WHERE id = ?1"), [id], from_row)
        .optional()?
        .ok_or(LearningError::NotFound)
}

/// Counts one answer of the Director that used the learning.
pub(super) fn used(c: &Connection, id: &str) -> StoreResult<()> {
    c.execute("UPDATE learnings SET uses = uses + 1 WHERE id = ?1", [id]).map(|_| ())
}

pub fn get_learning(store: &Store, id: &str) -> Res<Learning> {
    store.with_conn(|c| Ok(read_learning(c, id)))?
}

pub(super) fn insert_in_tx(c: &Connection, new: &NewLearning) -> Res<Learning> {
    filled("wording", &new.wording)?;
    filled("meaning", &new.meaning)?;
    check_scope(&new.scope)?;
    if new.message_id.is_some() && new.session_id.is_none() {
        return invalid("message_id needs a session_id");
    }
    let source = if new.session_id.is_some() {
        "chat"
    } else {
        "manual"
    };
    let id = Uuid::new_v4().to_string();
    c.execute(
        "INSERT INTO learnings (id, source, session_id, message_id, wording, meaning, scope,
           auto, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        params![
            id, source, new.session_id, new.message_id, new.wording, new.meaning, new.scope,
            new.auto, unix_now()
        ],
    )?;
    read_learning(c, &id)
}

pub fn create_learning(sup: &Supervisor, new: &NewLearning) -> Res<Learning> {
    let l = sup.store.with_conn(|c| Ok(insert_in_tx(c, new)))??;
    changed(sup);
    Ok(l)
}

pub fn edit_learning(sup: &Supervisor, id: &str, edit: &LearningEdit) -> Res<Learning> {
    if let Some(m) = &edit.meaning {
        filled("meaning", m)?;
    }
    if let Some(s) = &edit.scope {
        check_scope(s)?;
    }
    let n = sup.store.with_conn(|c| {
        c.execute(
            "UPDATE learnings SET meaning = COALESCE(?2, meaning), scope = COALESCE(?3, scope),
               updated_at = ?4 WHERE id = ?1",
            params![id, edit.meaning, edit.scope, unix_now()],
        )
    })?;
    if n == 0 {
        return Err(LearningError::NotFound);
    }
    changed(sup);
    get_learning(&sup.store, id)
}

pub fn delete_learning(sup: &Supervisor, id: &str) -> Res<()> {
    let n = sup
        .store
        .with_conn(|c| c.execute("DELETE FROM learnings WHERE id = ?1", [id]))?;
    if n == 0 {
        return Err(LearningError::NotFound);
    }
    changed(sup);
    Ok(())
}

fn parsed<T>(body: JsonBody<T>) -> Res<T> {
    body.map(|Json(t)| t)
        .map_err(|e| LearningError::Invalid(e.body_text()))
}

/// `GET /api/director/learnings`
pub async fn list(State(svc): State<AppState>) -> Res<Response> {
    let all = list_learnings(&svc.store)?;
    Ok(Json(json!({ "learnings": all })).into_response())
}

/// `POST /api/director/learnings`
pub async fn create(State(svc): State<AppState>, body: JsonBody<NewLearning>) -> Res<Response> {
    let l = create_learning(&svc, &parsed(body)?)?;
    Ok((StatusCode::CREATED, Json(json!({ "learning": l }))).into_response())
}

/// `GET /api/director/learnings/{id}`
pub async fn get(State(svc): State<AppState>, Path(id): Path<String>) -> Res<Response> {
    let l = get_learning(&svc.store, &id)?;
    Ok(Json(json!({ "learning": l })).into_response())
}

/// `PUT /api/director/learnings/{id}`: 400 for any field but meaning and scope.
pub async fn update(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    body: JsonBody<LearningEdit>,
) -> Res<Response> {
    let l = edit_learning(&svc, &id, &parsed(body)?)?;
    Ok(Json(json!({ "learning": l })).into_response())
}

/// `DELETE /api/director/learnings/{id}`
pub async fn delete(State(svc): State<AppState>, Path(id): Path<String>) -> Res<StatusCode> {
    delete_learning(&svc, &id)?;
    Ok(StatusCode::NO_CONTENT)
}
