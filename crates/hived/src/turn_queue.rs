//! HTTP handlers that edit a session's prompt queue. Each change is published
//! as one `queue_changed` event.

use crate::chat::{QueueEditError, publish_queue};
use crate::server::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
pub struct EditPrompt {
    pub prompt: String,
}

#[derive(Deserialize)]
pub struct Reorder {
    pub ids: Vec<i64>,
}

fn answer(svc: &AppState, sid: &str, res: Result<(), QueueEditError>) -> Response {
    let (code, msg) = match res {
        Ok(()) => {
            let items = publish_queue(&svc.store, &svc.events, sid);
            return Json(json!({ "items": items })).into_response();
        }
        Err(QueueEditError::NotFound) => (StatusCode::NOT_FOUND, "queued prompt not found".into()),
        Err(QueueEditError::NotQueued) => (StatusCode::CONFLICT, "prompt already started".into()),
        Err(QueueEditError::BadRequest(m)) => (StatusCode::BAD_REQUEST, m),
        Err(QueueEditError::Store(m)) => (StatusCode::INTERNAL_SERVER_ERROR, m),
    };
    (code, Json(json!({ "error": msg }))).into_response()
}

pub async fn edit_queued_prompt(
    State(svc): State<AppState>,
    Path((sid, qid)): Path<(String, i64)>,
    Json(req): Json<EditPrompt>,
) -> Response {
    let last = crate::founder_notes::last_message(&svc.store, &sid);
    let res = svc.store.edit_queued_prompt(&sid, qid, &req.prompt);
    if let (Ok(()), Ok(last)) = (&res, last) {
        crate::founder_notes::record_after(&svc.store, &sid, qid, last);
    }
    answer(&svc, &sid, res)
}

pub async fn reorder_queue(
    State(svc): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<Reorder>,
) -> Response {
    let res = svc.store.reorder_queued_prompts(&sid, &req.ids);
    answer(&svc, &sid, res)
}
