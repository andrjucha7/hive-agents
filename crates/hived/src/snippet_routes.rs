//! HTTP handlers for the snippet library (M6 S7a).

use crate::server::AppState;
use crate::snippets::{CreateSnippetRequest, ImportMode, SnippetError};
use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};

type Res<T> = Result<T, SnippetError>;

pub const EXPORT_VERSION: u32 = 1;

pub fn changed(svc: &AppState) {
    svc.events.publish(json!({ "type": "snippets_changed" }));
}

pub async fn update(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<CreateSnippetRequest>,
) -> Res<Json<Value>> {
    let snippet = svc.store.update_snippet(&id, &req)?;
    changed(&svc);
    Ok(Json(json!({ "snippet": snippet })))
}

pub async fn by_slash(State(svc): State<AppState>, Path(slash): Path<String>) -> Res<Json<Value>> {
    let snippet = svc
        .store
        .get_snippet_by_slash(&slash)?
        .ok_or_else(|| SnippetError::NotFound(format!("/{slash}")))?;
    Ok(Json(json!({ "snippet": snippet })))
}

pub async fn export(State(svc): State<AppState>) -> Res<Json<Value>> {
    Ok(Json(
        json!({ "version": EXPORT_VERSION, "snippets": svc.store.export_snippets()? }),
    ))
}

#[derive(Deserialize)]
pub struct ImportRequest {
    #[serde(default = "default_version")]
    version: u32,
    mode: ImportMode,
    snippets: Vec<CreateSnippetRequest>,
}

fn default_version() -> u32 {
    EXPORT_VERSION
}

pub async fn import(
    State(svc): State<AppState>,
    Json(req): Json<ImportRequest>,
) -> Res<Json<Value>> {
    if req.version != EXPORT_VERSION {
        return Err(SnippetError::Invalid(format!(
            "unknown export version {}",
            req.version
        )));
    }
    let count = req.snippets.len();
    let renamed = svc.store.import_snippets(req.mode, req.snippets)?;
    changed(&svc);
    Ok(Json(json!({ "imported": count, "renamed": renamed })))
}
