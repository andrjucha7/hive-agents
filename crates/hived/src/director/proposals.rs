//! What a scan proposes to learn. The user approves, corrects or skips each
//! proposal; the first two make a learning.

use super::{JsonBody, changed, config, error, learnings};
use crate::server::AppState;
use crate::store::{Store, StoreResult, unix_now};
use crate::supervisor::Supervisor;
use axum::{Json, extract::{Path, State}, http::StatusCode, response::{IntoResponse, Response}};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

/// A proposal as a scan found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub session_id: String,
    pub message_id: i64,
    pub wording: String,
    pub meaning: String,
    pub scope: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proposal {
    pub id: String,
    pub session_id: String,
    pub message_id: i64,
    /// The user's original text.
    pub wording: String,
    pub meaning: String,
    /// As a learning's scope.
    pub scope: String,
    /// open | approved | corrected | skipped
    pub status: String,
    pub created_at: i64,
}

pub(super) fn init(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS director_proposals (
           id TEXT PRIMARY KEY,
           session_id TEXT NOT NULL,
           message_id INTEGER NOT NULL,
           wording TEXT NOT NULL,
           meaning TEXT NOT NULL,
           scope TEXT NOT NULL,
           status TEXT NOT NULL DEFAULT 'open',
           created_at INTEGER NOT NULL
         );",
    )
}

const COLS: &str = "id, session_id, message_id, wording, meaning, scope, status, created_at";

fn from_row(r: &Row) -> StoreResult<Proposal> {
    Ok(Proposal {
        id: r.get(0)?, session_id: r.get(1)?, message_id: r.get(2)?, wording: r.get(3)?,
        meaning: r.get(4)?, scope: r.get(5)?, status: r.get(6)?, created_at: r.get(7)?,
    })
}

/// The proposals that wait for the user, oldest first.
pub fn list_open(store: &Store) -> StoreResult<Vec<Proposal>> {
    store.with_conn(|c| {
        c.prepare(&format!("SELECT {COLS} FROM director_proposals WHERE status = 'open' ORDER BY rowid"))?
            .query_map([], from_row)?
            .collect()
    })
}

/// Stores one proposal, in the caller's transaction.
pub(super) fn insert(c: &Connection, f: &Found) -> StoreResult<Proposal> {
    c.query_row(
        &format!(
            "INSERT INTO director_proposals
               (id, session_id, message_id, wording, meaning, scope, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING {COLS}"
        ),
        params![Uuid::new_v4().to_string(), f.session_id, f.message_id, f.wording, f.meaning, f.scope, unix_now()],
        from_row,
    )
}

pub(super) fn publish(sup: &Supervisor, p: &Proposal) {
    sup.events.publish(json!({ "type": "director_proposal", "proposal": p }));
}

/// `GET /api/director/proposals`: the open ones, oldest first.
pub async fn list(State(svc): State<AppState>) -> Response {
    match list_open(&svc.store) {
        Ok(p) => Json(json!({ "proposals": p })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// What `correct` changes; the other actions take `{}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Correction {
    meaning: Option<String>,
    scope: Option<String>,
}

/// `POST /api/director/proposals/{id}/{approve|correct|skip}`
pub async fn decide(
    State(svc): State<AppState>,
    Path((id, action)): Path<(String, String)>,
    body: JsonBody<Correction>,
) -> Response {
    let fix = match body {
        Ok(Json(f)) => f,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.body_text()),
    };
    let status = match (action.as_str(), &fix) {
        ("correct", Correction { meaning: None, .. }) => {
            return error(StatusCode::BAD_REQUEST, "correct needs a meaning");
        }
        ("correct", _) => "corrected",
        ("approve" | "skip", f) if f.meaning.is_some() || f.scope.is_some() => {
            return error(StatusCode::BAD_REQUEST, "only correct takes fields");
        }
        ("approve", _) => "approved",
        ("skip", _) => "skipped",
        _ => return error(StatusCode::NOT_FOUND, format!("unknown action {action}")),
    };
    apply(&svc, &id, status, fix)
        .unwrap_or_else(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

fn apply(sup: &Supervisor, id: &str, status: &str, fix: Correction) -> StoreResult<Response> {
    let out = sup.store.with_conn(|c| {
        let tx = c.unchecked_transaction()?;
        let found = tx
            .query_row(&format!("SELECT {COLS} FROM director_proposals WHERE id = ?1"), [id], from_row)
            .optional()?;
        let Some(p) = found else {
            return Ok(Err(error(StatusCode::NOT_FOUND, "no such proposal")));
        };
        if p.status != "open" {
            return Ok(Err(error(StatusCode::CONFLICT, "the proposal is already decided")));
        }
        let learning = if status == "skipped" {
            None
        } else {
            let new = learnings::NewLearning {
                session_id: Some(p.session_id.clone()),
                message_id: Some(p.message_id),
                wording: p.wording.clone(),
                meaning: fix.meaning.unwrap_or_else(|| p.meaning.clone()),
                scope: fix.scope.unwrap_or_else(|| p.scope.clone()),
                auto: status == "approved",
            };
            match learnings::insert_in_tx(&tx, &new) {
                Ok(l) => Some(l),
                Err(e) => return Ok(Err(e.into_response())),
            }
        };
        let p = tx.query_row(
            &format!("UPDATE director_proposals SET status = ?2 WHERE id = ?1 RETURNING {COLS}"),
            [id, status],
            from_row,
        )?;
        config::bump_reviewed_in_tx(&tx, 1)?;
        tx.commit()?;
        Ok(Ok((p, learning)))
    })?;
    match out {
        Err(resp) => Ok(resp),
        Ok((p, learning)) => {
            changed(sup);
            publish(sup, &p);
            Ok(Json(json!({ "proposal": p, "learning": learning })).into_response())
        }
    }
}
