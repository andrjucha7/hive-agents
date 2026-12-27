//! The Inbox: what needs the user's eye, mirrored from the event hub by the
//! recorder (approvals, questions, failures). Answering stays on the
//! approval and queue routes; the inbox only mirrors and can dismiss.

pub mod activity;
pub mod notify_prefs;
pub mod recorder;

use crate::events::EventHub;
use crate::server::AppState;
use crate::store::{Store, StoreResult, unix_now};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InboxItem {
    pub id: i64,
    /// approval | question | failure
    pub kind: String,
    /// approval | turn | loop | usage | director
    pub source: String,
    pub source_id: String,
    pub session_id: Option<String>,
    pub project: Option<String>,
    pub title: String,
    pub body: String,
    /// open | resolved | dismissed
    pub status: String,
    pub created_at: i64,
    pub resolved_at: Option<i64>,
}

/// An item to record. `once`: never record this source again, even after it
/// was resolved; otherwise only while an item for it is still open.
#[derive(Debug, Clone, Default)]
pub struct NewItem {
    pub kind: String,
    pub source: String,
    pub source_id: String,
    pub session_id: Option<String>,
    pub project: Option<String>,
    pub title: String,
    pub body: String,
    pub once: bool,
}

const COLS: &str = "id, kind, source, source_id, session_id, project, title, body, status, created_at, resolved_at";

fn row(r: &rusqlite::Row) -> rusqlite::Result<InboxItem> {
    Ok(InboxItem {
        id: r.get(0)?,
        kind: r.get(1)?,
        source: r.get(2)?,
        source_id: r.get(3)?,
        session_id: r.get(4)?,
        project: r.get(5)?,
        title: r.get(6)?,
        body: r.get(7)?,
        status: r.get(8)?,
        created_at: r.get(9)?,
        resolved_at: r.get(10)?,
    })
}

pub struct Inbox {
    store: Arc<Store>,
    events: Arc<EventHub>,
}

impl Inbox {
    pub fn new(store: Arc<Store>, events: Arc<EventHub>) -> Self {
        let _ = store.with_conn(|c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS inbox_items (
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   kind TEXT NOT NULL CHECK (kind IN ('approval', 'question', 'failure')),
                   source TEXT NOT NULL, source_id TEXT NOT NULL,
                   session_id TEXT, project TEXT, title TEXT NOT NULL, body TEXT NOT NULL,
                   status TEXT NOT NULL CHECK (status IN ('open', 'resolved', 'dismissed')),
                   created_at INTEGER NOT NULL, resolved_at INTEGER
                 );
                 CREATE INDEX IF NOT EXISTS inbox_source ON inbox_items(source, source_id);",
            )
        });
        Self { store, events }
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    fn changed(&self, item: &InboxItem) {
        self.events
            .publish(json!({"type": "inbox_changed", "item": item}));
    }

    pub fn get(&self, id: i64) -> StoreResult<Option<InboxItem>> {
        let sql = format!("SELECT {COLS} FROM inbox_items WHERE id = ?1");
        self.store
            .with_conn(|c| c.query_row(&sql, [id], row).optional())
    }

    /// Records `n` unless its source is already recorded; returns the new item.
    pub fn record(&self, n: NewItem) -> StoreResult<Option<InboxItem>> {
        let id = self.store.with_conn(|c| {
            let seen: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM inbox_items WHERE source = ?1 AND source_id = ?2
                   AND (?3 OR status = 'open'))",
                params![n.source, n.source_id, n.once],
                |r| r.get(0),
            )?;
            if seen {
                return Ok(None);
            }
            c.execute(
                "INSERT INTO inbox_items (kind, source, source_id, session_id, project, title,
                   body, status, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,'open',?8)",
                params![
                    n.kind,
                    n.source,
                    n.source_id,
                    n.session_id,
                    n.project,
                    n.title,
                    n.body,
                    unix_now()
                ],
            )?;
            Ok(Some(c.last_insert_rowid()))
        })?;
        let Some(id) = id else { return Ok(None) };
        let item = self.get(id)?;
        if let Some(i) = &item {
            self.changed(i);
        }
        Ok(item)
    }

    /// Moves the open items matching `filter` (a SQL condition on ?3, ?4 ...
    /// bound to `args`) to `status`, and publishes each change.
    fn close(
        &self,
        filter: &str,
        args: Vec<SqlValue>,
        status: &str,
    ) -> StoreResult<Vec<InboxItem>> {
        let sql = format!(
            "UPDATE inbox_items SET status = ?1, resolved_at = ?2
             WHERE status = 'open' AND {filter} RETURNING {COLS}"
        );
        let mut all = vec![SqlValue::from(status.to_string()), unix_now().into()];
        all.extend(args);
        let items: Vec<InboxItem> = self.store.with_conn(|c| {
            let mut stmt = c.prepare(&sql)?;
            stmt.query_map(params_from_iter(all), row)?.collect()
        })?;
        items.iter().for_each(|i| self.changed(i));
        Ok(items)
    }

    /// Resolves the open item of one source.
    pub fn resolve_source(&self, source: &str, source_id: &str) -> StoreResult<Vec<InboxItem>> {
        let args = vec![source.to_string().into(), source_id.to_string().into()];
        self.close("source = ?3 AND source_id = ?4", args, "resolved")
    }

    /// Resolves the open turn failures of `session_id`: its queue was resumed or cancelled.
    pub fn resolve_session_failures(&self, session_id: &str) -> StoreResult<Vec<InboxItem>> {
        let filter = "kind = 'failure' AND source = 'turn' AND session_id = ?3";
        self.close(filter, vec![session_id.to_string().into()], "resolved")
    }

    /// Dismisses an open item. Ok(None) when it does not exist or is not open.
    pub fn dismiss(&self, id: i64) -> StoreResult<Option<InboxItem>> {
        let items = self.close("id = ?3", vec![id.into()], "dismissed")?;
        Ok(items.into_iter().next())
    }

    /// Items, newest first, filtered by status and kind when given.
    pub fn list(&self, status: Option<&str>, kind: Option<&str>) -> StoreResult<Vec<InboxItem>> {
        let sql = format!(
            "SELECT {COLS} FROM inbox_items WHERE (?1 IS NULL OR status = ?1)
             AND (?2 IS NULL OR kind = ?2) ORDER BY created_at DESC, id DESC"
        );
        self.store.with_conn(|c| {
            let mut stmt = c.prepare(&sql)?;
            stmt.query_map(params![status, kind], row)?.collect()
        })
    }
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

#[derive(Deserialize)]
pub struct ListQuery {
    status: Option<String>,
    kind: Option<String>,
}

fn inbox(svc: &AppState) -> Inbox {
    Inbox::new(svc.store.clone(), svc.events.clone())
}

/// `GET /api/inbox?status=&kind=`: newest first; an empty filter means any.
pub async fn list_inbox(State(svc): State<AppState>, Query(q): Query<ListQuery>) -> Response {
    let some = |s: Option<String>| s.filter(|s| !s.is_empty());
    let (status, kind) = (some(q.status), some(q.kind));
    match inbox(&svc).list(status.as_deref(), kind.as_deref()) {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// `POST /api/inbox/{id}/dismiss`: 404 for an unknown item, 409 when it is not open.
pub async fn dismiss_item(State(svc): State<AppState>, Path(id): Path<i64>) -> Response {
    let inbox = inbox(&svc);
    match inbox.dismiss(id) {
        Ok(Some(item)) => Json(json!({ "item": item })).into_response(),
        Ok(None) => match inbox.get(id) {
            Ok(Some(i)) => error(StatusCode::CONFLICT, format!("already {}", i.status)),
            Ok(None) => error(StatusCode::NOT_FOUND, format!("inbox item not found: {id}")),
            Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        },
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
