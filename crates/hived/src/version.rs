//! API-version handshake: a client sends the API version it speaks in
//! `X-Hive-Api`, and one older than `MIN_CLIENT_API` gets a 426. This is the
//! only version check that refuses a request.

use axum::Json;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// The API version this daemon speaks.
pub const API_VERSION: u32 = 1;
/// The oldest client API version this daemon still serves.
pub const MIN_CLIENT_API: u32 = 1;

const API_HEADER: &str = "x-hive-api";

/// Refuses clients that are too old. A missing or unreadable header passes:
/// the web app this daemon serves and old builds do not send one.
pub async fn require_client_api(req: Request, next: Next) -> Response {
    let client = req
        .headers()
        .get(API_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u32>().ok());
    if client.is_some_and(|v| v < MIN_CLIENT_API) {
        return (
            StatusCode::UPGRADE_REQUIRED,
            Json(json!({
                "api_version": API_VERSION,
                "min_client_api": MIN_CLIENT_API,
            })),
        )
            .into_response();
    }
    next.run(req).await
}
