//! The use of a sign-in by a request, and the list of signed-in devices.

use crate::passkey::{build_session_cookie, device_id, extract_cookie_token};
use crate::server::{ApiError, AppState, extract_request_token, unauthorized};
use crate::store::unix_now;
use crate::supervisor::SupervisorError;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde_json::{Value, json};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/auth/devices", get(list).delete(sign_out_all))
        .route("/api/auth/devices/{id}", delete(sign_out))
}

/// Lets a request with a valid sign-in through and notes the use.
pub(crate) async fn pass(svc: AppState, token: String, req: Request, next: Next) -> Response {
    let label = device_label(text(req.headers(), header::USER_AGENT));
    let sign_in = match svc.store.use_auth_session(&token, Some(&label)) {
        Ok(Some(sign_in)) => sign_in,
        Ok(None) => return unauthorized("invalid or expired passkey session"),
        // Not a 401: the app would ask for a new sign-in.
        Err(e) => return ApiError::from(SupervisorError::from(e)).into_response(),
    };
    let by_cookie = extract_cookie_token(text(req.headers(), header::COOKIE)).as_ref() == Some(&token);
    let mut resp = next.run(req).await;
    // Every answer carries the end of the sign-in: a socket can have moved it, and sets no cookie.
    // An answer that sets the cookie itself, as a sign-out does, keeps its own.
    if by_cookie && !resp.headers().contains_key(header::SET_COOKIE) {
        let left = sign_in.ends_at - unix_now();
        if left > 0 {
            set_cookie(&svc, &mut resp, &token, left);
        }
    }
    resp
}

fn set_cookie(svc: &AppState, resp: &mut Response, token: &str, max_age: i64) {
    let cookie = build_session_cookie(token, svc.auth.secure_cookie(), max_age);
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, value);
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
}

fn text(headers: &HeaderMap, name: header::HeaderName) -> &str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// A name for the device from its User-Agent. The Mac app sends none.
fn device_label(agent: &str) -> String {
    let find = |names: &[(&str, &'static str)]| names.iter().find(|(k, _)| agent.contains(k)).map(|(_, n)| *n);
    // In this order: Chrome names Safari too, and Edge names both.
    let browser = find(&[
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("Chrome/", "Chrome"),
        ("CriOS/", "Chrome"),
        ("Safari/", "Safari"),
    ]);
    let system = find(&[
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Mac OS X", "macOS"),
        ("Windows", "Windows"),
        ("Linux", "Linux"),
    ]);
    match (browser, system, agent.split([' ', '/']).next()) {
        (Some(browser), Some(system), _) => format!("{browser} on {system}"),
        (Some(name), None, _) => name.into(),
        (None, _, Some(name)) if !name.is_empty() => name.chars().take(40).collect(),
        _ => "Hive app".into(),
    }
}

async fn list(State(svc): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let mine = extract_request_token(&headers).map(|t| device_id(&t));
    let devices: Vec<Value> = svc
        .store
        .list_auth_sessions()
        .map_err(SupervisorError::from)?
        .into_iter()
        .map(|d| {
            json!({
                "id": d.id,
                "label": d.label,
                "began": d.began,
                "last_used": d.last_used,
                "ends_at": d.ends_at,
                "current": mine.as_ref() == Some(&d.id),
            })
        })
        .collect();
    Ok(Json(json!({ "devices": devices })))
}

async fn sign_out(
    State(svc): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    if !svc.store.revoke_device(&id).map_err(SupervisorError::from)? {
        return Err(SupervisorError::NotFound(id).into());
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    if extract_request_token(&headers).is_some_and(|t| device_id(&t) == id) {
        set_cookie(&svc, &mut resp, "", 0);
    }
    Ok(resp)
}

async fn sign_out_all(State(svc): State<AppState>) -> Result<Response, ApiError> {
    svc.store.revoke_all_devices().map_err(SupervisorError::from)?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    set_cookie(&svc, &mut resp, "", 0);
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::device_label;

    #[test]
    fn a_device_is_named_after_its_browser_and_system() {
        let mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36";
        assert_eq!(device_label(mac), "Chrome on macOS");
        assert_eq!(device_label(&format!("{mac} Edg/140.0")), "Edge on macOS");
        let android = "Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 Chrome/140.0 Mobile Safari/537.36";
        assert_eq!(device_label(android), "Chrome on Android");
        assert_eq!(device_label("Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0"), "Firefox on Linux");
        assert_eq!(device_label("curl/8.5.0"), "curl");
        assert_eq!(device_label(""), "Hive app");
    }
}
