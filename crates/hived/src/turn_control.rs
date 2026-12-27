//! HTTP handlers that stop or steer a session's running turn, and that end the
//! pause after a failed or stopped turn (M6-R1, M6-R2, M6-R3).

use crate::chat::{QueueEditError, ResumeAction, SendPromptRequest, publish_queue};
use crate::server::AppState;
use crate::store::{Session, SessionStatus};
use crate::supervisor::SupervisorError;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

fn session(svc: &AppState, sid: &str) -> Result<Session, Response> {
    match svc.store.get_session(sid) {
        Ok(Some(s)) => Ok(s),
        Ok(None) => Err(error(
            StatusCode::NOT_FOUND,
            format!("session not found: {sid}"),
        )),
        Err(e) => Err(error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

/// Cancels the turn of prompt `qid` until the drain has ended it, at most 5 s.
/// The cancel repeats, as one sent before the CLI starts does nothing.
async fn interrupt(svc: AppState, session: Session, qid: i64, mark: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut tick = 0;
    while svc.store.queued_status(qid).ok().flatten().as_deref() == Some(mark)
        && Instant::now() < deadline
    {
        if tick % 10 == 0 {
            svc.chat_driver.cancel(&session);
        }
        tick += 1;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Kills the running turn. Its text so far stays, marked stopped, and the queue pauses.
pub async fn stop_turn(State(svc): State<AppState>, Path(sid): Path<String>) -> Response {
    let s = match session(&svc, &sid) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match svc.store.mark_interrupt(&sid, "stopping", None) {
        Ok(Some(qid)) => {
            svc.approvals.cancel_session(&sid);
            interrupt(svc, s, qid, "stopping").await;
            Json(json!({ "stopped": qid })).into_response()
        }
        Ok(None) => error(StatusCode::CONFLICT, "no turn is running"),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Runs the prompt at once, ahead of the queue: a running turn is stopped first,
/// and the prompt resumes the same CLI session.
pub async fn steer_turn(
    State(svc): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<SendPromptRequest>,
) -> Response {
    let s = match session(&svc, &sid) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Ok(Some(_)) = svc.store.paused_prompt(&sid) {
        return error(StatusCode::CONFLICT, "the queue is paused: resume it first");
    }
    // Only the turn running now is interrupted, not one that starts meanwhile.
    let running = svc
        .store
        .list_queued_prompts(&sid)
        .ok()
        .and_then(|q| q.into_iter().find(|p| p.status == "running").map(|p| p.id));
    let (item, started_now) = match svc.blocking({ let sid = sid.clone(); move |s| s.submit_gui_prompt(&sid, &req) }).await {
        Ok(r) => r,
        Err(SupervisorError::BadRequest(m)) => return error(StatusCode::BAD_REQUEST, m),
        Err(SupervisorError::Conflict(m)) => return error(StatusCode::CONFLICT, m),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    crate::founder_notes::record(&svc.store, &sid, item.id);
    let _ = svc.store.move_to_front(&sid, item.id);
    publish_queue(&svc.store, &svc.events, &sid);
    if let Some(qid) = running
        && let Ok(Some(_)) = svc.store.mark_interrupt(&sid, "steering", Some(qid))
    {
        svc.approvals.cancel_session(&sid);
        tokio::spawn(interrupt(svc.clone(), s, qid, "steering"));
    }
    if started_now {
        let bg = svc.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = bg.drain_session_queue(&sid) {
                eprintln!("hived: chat queue error for {sid}: {e}");
            }
        });
    }
    (StatusCode::ACCEPTED, Json(json!({ "item": item }))).into_response()
}

/// Ends the pause with `{action: retry|continue|cancel|edit|handoff}`;
/// a handoff takes the target `cli`.
pub async fn resume_queue(
    State(svc): State<AppState>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    match session(&svc, &sid) {
        Err(r) => return r,
        Ok(s) if s.status == SessionStatus::Archived => {
            return error(StatusCode::CONFLICT, "the session is archived");
        }
        Ok(s) => {
            if let Err(e) = crate::supervisor::refuse_ended(&s) {
                return error(StatusCode::CONFLICT, e.to_string());
            }
        }
    }
    let action: ResumeAction = match serde_json::from_value(body) {
        Ok(a) => a,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    // The queue is paused: no turn adds a message or takes the prompt before `kick_queue`.
    let edited = matches!(action, ResumeAction::Edit { .. })
        .then(|| svc.store.paused_prompt(&sid).ok().flatten())
        .flatten()
        .zip(crate::founder_notes::last_message(&svc.store, &sid).ok());
    match svc.store.resume_queue(&sid, &action) {
        Ok(()) => {
            if let Some((p, last)) = edited {
                crate::founder_notes::record_after(&svc.store, &sid, p.id, last);
            }
            let items = publish_queue(&svc.store, &svc.events, &sid);
            // A sleeping session wakes, as it does for a new prompt.
            if let Err(e) = svc.blocking({ let sid = sid.clone(); move |s| s.wake_session(&sid) }).await {
                return match e {
                    SupervisorError::BadRequest(m) => error(StatusCode::BAD_REQUEST, m),
                    SupervisorError::Conflict(m) => error(StatusCode::CONFLICT, m),
                    SupervisorError::NotFound(m) => error(StatusCode::NOT_FOUND, m),
                    other => error(StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
                };
            }
            svc.kick_queue(&sid);
            Json(json!({ "items": items })).into_response()
        }
        Err(QueueEditError::NotQueued) => error(StatusCode::CONFLICT, "the queue is not paused"),
        Err(QueueEditError::NotFound) => error(StatusCode::NOT_FOUND, "prompt not found"),
        Err(QueueEditError::BadRequest(m)) => error(StatusCode::BAD_REQUEST, m),
        Err(QueueEditError::Store(m)) => error(StatusCode::INTERNAL_SERVER_ERROR, m),
    }
}
