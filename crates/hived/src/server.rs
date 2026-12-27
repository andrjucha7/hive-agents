use crate::chat::{SendPromptRequest, SleepSettings};
use crate::dashboard::{
    add_box_previews, founder_command, scan_projects, BugRoundRequest, ProjectOverview, BUG_MAX,
};
use crate::director::director_pending;
use crate::file_ops;
use crate::gitdiff::inspect_git_diff;
use crate::loops::LoopSpec;
use crate::passkey::{
    build_session_cookie, extract_cookie_token, verify_cf_access_jwt_exp, FinishLoginRequest,
    FinishRegisterRequest, RegisterError,
};
use crate::policy::{GateAction, SwitchKind, UpsertRolePolicy};
use crate::snippets::{CreateSnippetRequest, SnippetError, SnippetFilter};
use crate::store::{unix_now, SessionStatus};
use crate::supervisor::{StartSessionRequest, Supervisor, SupervisorError};
use crate::version::{API_VERSION, MIN_CLIENT_API, require_client_api};
use crate::workspaces::{BrowseQuery, BrowsedFolder, CreateWorkspaceRequest};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::extract::DefaultBodyLimit;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;

pub const DEFAULT_LISTEN: &str = "127.0.0.1:7879";

pub type AppState = Arc<Supervisor>;

/// Parse a listen address and enforce loopback-only binding (127.0.0.1 or ::1).
pub fn parse_loopback_addr(raw: Option<&str>) -> Result<SocketAddr, String> {
    let s = raw.unwrap_or(DEFAULT_LISTEN);
    let addr: SocketAddr = s
        .parse()
        .map_err(|e| format!("invalid HIVED_LISTEN {s:?}: {e}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "hived only binds to loopback (127.0.0.1 or ::1), refused {addr}"
        ));
    }
    Ok(addr)
}

pub fn router(svc: AppState) -> Router {
    let protected = Router::new()
        .route("/api/status", get(status))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/{id}", get(get_session))
        .route("/api/sessions/{id}/stop", post(stop_session))
        .route("/api/sessions/{id}/restart", post(restart_session))
        .route("/api/sessions/{id}/sleep", post(sleep_session))
        .route("/api/sessions/{id}/wake", post(wake_session))
        .route("/api/sessions/{id}/archive", post(archive_session))
        .route("/api/sessions/{id}/messages", get(get_session_messages))
        .route(
            "/api/sessions/{id}/tui",
            post(crate::tui::start).delete(crate::tui::stop),
        )
        .route(
            "/api/sessions/{id}/prompt",
            post(post_session_prompt)
                .layer(middleware::from_fn_with_state(svc.clone(), crate::tui::hold)),
        )
        .route("/api/sessions/{id}/diff", get(get_session_diff))
        .route("/api/sessions/{id}/files", get(get_session_files))
        .route("/api/git/diff", get(get_git_diff))
        .merge(crate::terminal::routes(svc.terminals.clone()))
        .route(
            "/api/sessions/{id}/queue/{qid}",
            axum::routing::delete(cancel_queued_prompt)
                .patch(crate::turn_queue::edit_queued_prompt),
        )
        .route(
            "/api/sessions/{id}/queue/reorder",
            post(crate::turn_queue::reorder_queue),
        )
        // Stop, steer and pause on failure (M6-R1, M6-R2, M6-R3).
        .route(
            "/api/sessions/{id}/turn/stop",
            post(crate::turn_control::stop_turn),
        )
        .route(
            "/api/sessions/{id}/turn/steer",
            post(crate::turn_control::steer_turn)
                .layer(middleware::from_fn_with_state(svc.clone(), crate::tui::hold)),
        )
        .route(
            "/api/sessions/{id}/queue/resume",
            post(crate::turn_control::resume_queue),
        )
        // Permission rules and grants (M6-R10, M6-R11).
        .route(
            "/api/permissions",
            get(crate::permissions::get_rules).put(crate::permissions::put_rule),
        )
        .route(
            "/api/sessions/{id}/permissions",
            get(crate::permissions::session_permissions),
        )
        .route(
            "/api/permissions/grants",
            get(crate::permissions::list_grants).post(crate::permissions::create_grant),
        )
        .route(
            "/api/permissions/grants/{id}",
            axum::routing::delete(crate::permissions::revoke_grant),
        )
        .route("/api/approvals", get(crate::permissions::approvals::list_approvals))
        .route(
            "/api/approvals/{id}",
            post(crate::permissions::approvals::answer_approval),
        )
        .route("/api/inbox", get(crate::inbox::list_inbox))
        .route("/api/inbox/{id}/dismiss", post(crate::inbox::dismiss_item))
        .route("/api/activity", get(crate::inbox::activity::list_activity))
        .route(
            "/api/settings/notifications",
            get(crate::inbox::notify_prefs::get_prefs).put(crate::inbox::notify_prefs::put_prefs),
        )
        .route("/api/sessions/{id}/context", get(crate::context::get_context))
        .route("/api/sessions/{id}/handoff", post(crate::handoff::post_handoff))
        .route("/api/sessions/{id}/fork", post(crate::fork::post_fork))
        .route(
            "/api/settings/context",
            get(crate::context::settings::get_settings).put(crate::context::settings::put_settings),
        )
        .route(
            "/api/clis/permissions",
            get(crate::cli_perms::list_cli_permissions),
        )
        .route("/api/workspaces", get(list_workspaces).post(create_workspace))
        .route("/api/workspaces/{id}/files", get(get_workspace_files))
        .route("/api/folders", get(browse_folders))
        // Editor file operations, bounded to the root (M6-R5).
        .route(
            "/api/sessions/{id}/fs/{op}",
            get(file_ops::session_get)
                .post(file_ops::session_post)
                .layer(DefaultBodyLimit::max(file_ops::MAX_BODY)),
        )
        .route(
            "/api/workspaces/{id}/fs/{op}",
            get(file_ops::workspace_get)
                .post(file_ops::workspace_post)
                .layer(DefaultBodyLimit::max(file_ops::MAX_BODY)),
        )
        .route(
            "/api/workspaces/{id}",
            axum::routing::delete(delete_workspace),
        )
        .route(
            "/api/settings/sleep",
            get(get_sleep_settings).put(put_sleep_settings),
        )
        .route("/api/ws/events", get(ws_events))
        .route("/api/policy/roles", get(list_role_policies))
        .route(
            "/api/policy/roles/{role}",
            get(get_role_policy).put(upsert_role_policy),
        )
        // CLI, model and effort per project role, and for an agent's next start (M6 S11a).
        .route("/api/projects/{project}/roles", get(crate::hive_roles::list))
        .route(
            "/api/projects/{project}/roles/{role}",
            get(crate::hive_roles::get).put(crate::hive_roles::put),
        )
        .route(
            "/api/sessions/{id}/next-start",
            put(crate::hive_roles::put_next_start),
        )
        // Start Hive, the Queen's tree and the Round section (M6 S11b).
        .route("/api/hive/start", post(crate::hive_round::start))
        .route("/api/hive/{project}/tree", get(crate::hive_round::tree))
        .route("/api/hive/{project}/round", get(crate::hive_round::round))
        .route(
            "/api/hive/{project}/slices/{slice}/founder-notes",
            get(crate::founder_notes::list),
        )
        .route("/api/policy/check", post(check_role_gate))
        .route("/api/policy/switches", get(list_switches))
        .route("/api/policy/switches/{kind}/{name}", put(set_switch))
        .route("/api/loops", get(list_loops).post(create_loop))
        .route("/api/loops/preview", post(crate::loops::preview_loop))
        .route("/api/loops/{id}", get(get_loop).delete(delete_loop))
        .route("/api/loops/{id}/pause", post(pause_loop))
        .route("/api/loops/{id}/resume", post(resume_loop))
        .route("/api/loops/{id}/run", post(crate::loops::run_loop_now))
        .route("/api/loops/{id}/cancel", post(crate::loops::cancel_loop))
        .route("/api/loops/{id}", put(crate::loops::update_loop_api))
        // The old rule routes are gone (M6-R94).
        .route("/api/director/rules", any(crate::director::gone))
        .route("/api/director/rules/{*rest}", any(crate::director::gone))
        .route(
            "/api/director",
            get(crate::director::config::get).put(crate::director::config::put),
        )
        .route("/api/director/mode", post(crate::director::config::post_mode))
        .route(
            "/api/director/offer/dismiss",
            post(crate::director::config::dismiss_offer),
        )
        .route(
            "/api/director/learnings",
            get(crate::director::learnings::list).post(crate::director::learnings::create),
        )
        .route(
            "/api/director/learnings/{id}",
            get(crate::director::learnings::get)
                .put(crate::director::learnings::update)
                .delete(crate::director::learnings::delete),
        )
        .route("/api/director/promote", post(crate::director::instructions::promote))
        .route("/api/director/instructions", post(crate::director::instructions::confirm))
        .route(
            "/api/director/instructions/history",
            get(crate::director::instructions::history),
        )
        .route(
            "/api/director/instructions/rollback/{v}",
            post(crate::director::instructions::rollback),
        )
        .route("/api/director/proposals", get(crate::director::proposals::list))
        .route(
            "/api/director/proposals/{id}/{action}",
            post(crate::director::proposals::decide),
        )
        .route("/api/sessions/{id}/typing", post(crate::director::answers::post_typing))
        .route("/api/director/pending", get(get_director_pending))
        .route("/api/director/tick", any(crate::director::gone))
        .route("/api/dashboard", get(get_dashboard))
        .route("/api/providers", get(crate::providers::list_providers))
        .route("/api/providers/refresh", post(crate::providers::refresh_providers))
        .route("/api/providers/usage", get(crate::providers::usage::get_usage))
        .route(
            "/api/providers/usage/refresh",
            post(crate::providers::usage::refresh_usage),
        )
        .route(
            "/api/providers/{cli}/usage-policy",
            get(crate::providers::usage_policy::get_policy)
                .put(crate::providers::usage_policy::put_policy),
        )
        .merge(crate::providers::install::routes(Arc::new(
            crate::providers::install::Installer::system(),
        )))
        .merge(
            crate::updates::routes(crate::updates::release_url())
                .layer(axum::Extension(svc.terminals.clone())),
        )
        .route("/api/previews", get(list_previews))
        .route(
            "/api/projects/{project}/slices/{slice}/preview/{action}",
            post(slice_preview_action),
        )
        .route(
            "/api/projects/{project}/slices/{slice}/signoff",
            post(slice_signoff),
        )
        .route(
            "/api/projects/{project}/slices/{slice}/bug",
            post(slice_bug_round),
        )
        .route("/api/snippets", get(list_snippets).post(create_snippet))
        .route(
            "/api/snippets/{id}",
            axum::routing::delete(delete_snippet).put(crate::snippet_routes::update),
        )
        .route("/api/snippets/by-slash/{slash}", get(crate::snippet_routes::by_slash))
        .route("/api/snippets/export", get(crate::snippet_routes::export))
        .route("/api/snippets/import", post(crate::snippet_routes::import))
        .route("/api/snippets/{id}/run", post(crate::snippets::run::run))
        .route("/api/sessions/{id}/commands/{run}/stop", post(crate::snippets::run::stop))
        .route("/api/mcp/servers", get(crate::mcp::list).post(crate::mcp::create))
        .route(
            "/api/mcp/servers/{id}",
            get(crate::mcp::get).put(crate::mcp::update).delete(crate::mcp::delete),
        )
        .route("/api/mcp/servers/{id}/secrets", put(crate::mcp::put_secrets))
        .route("/api/mcp/servers/{id}/tools/{tool}", put(crate::mcp::put_tool))
        .route("/api/mcp/servers/{id}/test", post(crate::mcp::client::test))
        .route("/api/mcp/servers/{id}/tools", get(crate::mcp::client::tools))
        .route("/api/mcp/servers/{id}/logs", get(crate::mcp::logs::logs))
        .route("/api/mcp/export", get(crate::mcp::json::export))
        .route("/api/mcp/import", post(crate::mcp::json::import))
        .route("/api/config/global", get(crate::coordinator::get_global))
        .route("/api/config/sync", get(crate::coordinator::sync::get_sync))
        .route("/api/auth/device/approve", post(auth_device_approve))
        .merge(crate::auth_devices::routes())
        // Before the auth layer, so it runs after auth.
        .route_layer(middleware::from_fn_with_state(svc.clone(), crate::coordinator::refuse_global_writes))
        .route_layer(middleware::from_fn_with_state(
            svc.clone(),
            crate::director::runner::hide_session,
        ))
        .route_layer(middleware::from_fn_with_state(
            svc.clone(),
            require_passkey_auth,
        ));

    let api = Router::new()
        .route("/api/auth/me", get(auth_me))
        .route("/api/auth/register/start", post(auth_register_start))
        .route("/api/auth/register/finish", post(auth_register_finish))
        .route("/api/auth/login/start", post(auth_login_start))
        .route("/api/auth/login/finish", post(auth_login_finish))
        .route("/api/auth/device/start", post(auth_device_start))
        .route("/api/auth/device/poll", post(auth_device_poll))
        .route("/api/auth/logout", post(auth_logout))
        .merge(protected)
        .route_layer(middleware::from_fn_with_state(
            svc.clone(),
            require_cf_access,
        ));

    Router::new()
        .route("/", get(crate::web::index))
        .route("/assets/{file}", get(crate::web::asset))
        .route("/healthz", get(healthz))
        .merge(api)
        .layer(middleware::from_fn(require_client_api))
        // Around every route, so a sync key is refused on every other path (M6-R130).
        .layer(middleware::from_fn(crate::coordinator::sync_token::refuse_elsewhere))
        .layer(middleware::from_fn(crate::role_api::refuse_token))
        // Outermost: other websites and host names reach nothing (M6-R159).
        .layer(middleware::from_fn_with_state(
            svc.clone(),
            crate::origin_guard::refuse_foreign,
        ))
        .with_state(svc)
}

pub(crate) fn extract_request_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(tok) = auth.strip_prefix("Bearer ")
        && !tok.trim().is_empty()
    {
        return Some(tok.trim().to_string());
    }
    if let Some(cookie) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        return extract_cookie_token(cookie);
    }
    None
}

/// Expiry of the verified Cloudflare Access JWT on this request.
#[derive(Clone, Copy)]
pub(crate) struct CfAccessExp(pub(crate) i64);

async fn require_cf_access(
    State(svc): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    if !svc.auth.require_auth
        || (svc.auth.cf_access_aud.is_none() && svc.auth.cf_access_team.is_none())
    {
        return next.run(req).await;
    }
    let jwt = req
        .headers()
        .get("cf-access-jwt-assertion")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if jwt.is_empty() {
        return unauthorized("missing Cloudflare Access assertion");
    }
    // On a blocking thread: the check can read the team's keys over HTTP.
    let (jwt, auth) = (jwt.to_string(), svc.auth.clone());
    let checked = tokio::task::spawn_blocking(move || verify_cf_access_jwt_exp(&jwt, &auth)).await;
    let exp = match checked.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(exp) => exp,
        Err(e) => return unauthorized(format!("Cloudflare Access rejected: {e}")),
    };
    req.extensions_mut().insert(CfAccessExp(exp));
    next.run(req).await
}

async fn require_passkey_auth(
    State(svc): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(checked) = crate::coordinator::sync_token::check(&svc.store, req.headers()).await {
        return match checked {
            Ok(()) => next.run(req).await,
            Err(refused) => refused,
        };
    }
    if !svc.auth.require_auth {
        return next.run(req).await;
    }
    let Some(token) = extract_request_token(req.headers()) else {
        return unauthorized("passkey session required");
    };
    crate::auth_devices::pass(svc, token, req, next).await
}

/// Returns once the sign-in that opened a socket has ended; never where hived asks for none.
pub(crate) fn sign_in_ended(
    svc: &AppState,
    headers: &HeaderMap,
    cf_exp: Option<CfAccessExp>,
) -> impl Future<Output = ()> + Send + use<> {
    let token = extract_request_token(headers).filter(|_| svc.auth.require_auth);
    let cf_exp = cf_exp.filter(|_| svc.auth.require_auth).map(|e| e.0);
    let store = svc.store.clone();
    async move {
        let passkey_ended = async move {
            match token {
                Some(token) => store.auth_session_ended(token).await,
                None => std::future::pending().await,
            }
        };
        let access_ended = async move {
            let Some(exp) = cf_exp else {
                return std::future::pending().await;
            };
            loop {
                let left = exp - crate::store::unix_now();
                if left <= 0 {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_secs(left.min(60) as u64)).await;
            }
        };
        tokio::select! {
            () = passkey_ended => {}
            () = access_ended => {}
        }
    }
}

async fn auth_me(State(svc): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let creds = svc
        .store
        .list_passkeys()
        .map_err(SupervisorError::from)?;
    let authenticated = if !svc.auth.require_auth {
        true
    } else if let Some(tok) = extract_request_token(&headers) {
        svc.store
            .verify_auth_session(&tok)
            .map_err(SupervisorError::from)?
            .is_some()
    } else {
        false
    };
    Ok(Json(json!({
        "authenticated": authenticated,
        "auth_required": svc.auth.require_auth,
        "rp_id": svc.auth.rp_id,
        "origin": svc.auth.origin,
        "passkey_count": creds.len(),
    })))
}

pub(crate) fn unauthorized(message: impl Into<String>) -> Response {
    let body = Json(json!({ "error": message.into() }));
    (StatusCode::UNAUTHORIZED, body).into_response()
}

fn signed_in(svc: &AppState, headers: &HeaderMap) -> Result<bool, SupervisorError> {
    let Some(token) = extract_request_token(headers) else {
        return Ok(false);
    };
    Ok(svc.store.verify_auth_session(&token)?.is_some())
}

/// Registration is open only while the machine has no passkey.
fn may_register(svc: &AppState, headers: &HeaderMap) -> Result<bool, SupervisorError> {
    Ok(svc.store.list_passkeys()?.is_empty() || signed_in(svc, headers)?)
}

const SIGN_IN_TO_REGISTER: &str = "sign in to add another passkey";

async fn auth_register_start(
    State(svc): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !may_register(&svc, &headers)? {
        return Ok(unauthorized(SIGN_IN_TO_REGISTER));
    }
    let challenge = svc
        .store
        .issue_challenge("register")
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({
        "challenge": challenge,
        "rp": { "id": svc.auth.rp_id, "name": "Hive" },
        "user": { "id": "founder", "name": "founder", "displayName": "Founder" },
        "pubKeyCredParams": [
            { "type": "public-key", "alg": -7 },
            { "type": "public-key", "alg": -257 }
        ],
        "authenticatorSelection": {
            "residentKey": "required",
            "userVerification": "required"
        },
        "timeout": 60000
    }))
    .into_response())
}

async fn auth_register_finish(
    State(svc): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<FinishRegisterRequest>,
) -> Result<Response, ApiError> {
    let is_signed_in = signed_in(&svc, &headers)?;
    if !is_signed_in && !svc.store.list_passkeys().map_err(SupervisorError::from)?.is_empty() {
        return Ok(unauthorized(SIGN_IN_TO_REGISTER));
    }
    let res = if is_signed_in {
        svc.store.add_passkey(&req, &svc.auth)
    } else {
        svc.store.finish_passkey_register(&req, &svc.auth)
    };
    let (cred, token) = match res {
        Ok(pair) => pair,
        Err(RegisterError::AuthRequired) => return Ok(unauthorized(SIGN_IN_TO_REGISTER)),
        Err(RegisterError::Invalid(e)) => return Err(SupervisorError::BadRequest(e).into()),
    };
    let cookie = build_session_cookie(&token, svc.auth.secure_cookie(), svc.auth.session_ttl_secs);
    let mut resp = (
        StatusCode::CREATED,
        Json(json!({ "ok": true, "token": token, "credential": cred })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn auth_login_start(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let challenge = svc
        .store
        .issue_challenge("login")
        .map_err(SupervisorError::from)?;
    let creds = svc
        .store
        .list_passkeys()
        .map_err(SupervisorError::from)?;
    let allow: Vec<Value> = creds
        .into_iter()
        .map(|c| json!({ "type": "public-key", "id": c.credential_id }))
        .collect();
    Ok(Json(json!({
        "challenge": challenge,
        "rpId": svc.auth.rp_id,
        "allowCredentials": allow,
        "userVerification": "required",
        "timeout": 60000
    })))
}

async fn auth_login_finish(
    State(svc): State<AppState>,
    Json(req): Json<FinishLoginRequest>,
) -> Result<Response, ApiError> {
    let token = match svc.store.finish_passkey_login(&req, &svc.auth) {
        Ok(token) => token,
        Err(e) => return Ok(unauthorized(format!("passkey sign-in refused: {e}"))),
    };
    let cookie = build_session_cookie(&token, svc.auth.secure_cookie(), svc.auth.session_ttl_secs);
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true, "token": token }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn auth_logout(
    State(svc): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(tok) = extract_request_token(&headers) {
        svc.store.revoke_auth_session(&tok).map_err(SupervisorError::from)?;
    }
    let cookie = build_session_cookie("", svc.auth.secure_cookie(), 0);
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    Ok(resp)
}

#[derive(Deserialize)]
struct DeviceCodeReq {
    code: String,
}

async fn auth_device_start(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let (code, expires_in) = svc
        .store
        .start_device_code()
        .map_err(SupervisorError::from)?;
    let base = svc
        .auth
        .origin
        .as_deref()
        .unwrap_or("http://127.0.0.1:7879")
        .trim_end_matches('/');
    Ok(Json(json!({
        "code": code,
        "verify_url": format!("{base}/?approve={code}"),
        "expires_in": expires_in,
    })))
}

async fn auth_device_approve(
    State(svc): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DeviceCodeReq>,
) -> Result<Json<Value>, ApiError> {
    let cred_id = if let Some(tok) = extract_request_token(&headers) {
        svc.store
            .verify_auth_session(&tok)
            .map_err(SupervisorError::from)?
            .ok_or_else(|| SupervisorError::BadRequest("valid passkey session required".into()))?
    } else {
        svc.store
            .list_passkeys()
            .map_err(SupervisorError::from)?
            .into_iter()
            .next()
            .map(|c| c.credential_id)
            .ok_or_else(|| SupervisorError::BadRequest("no passkey registered".into()))?
    };
    svc.store
        .approve_device_code(&req.code, &cred_id, svc.auth.session_ttl_secs)
        .map_err(SupervisorError::BadRequest)?;
    Ok(Json(json!({ "ok": true })))
}

async fn auth_device_poll(
    State(svc): State<AppState>,
    Json(req): Json<DeviceCodeReq>,
) -> Result<Response, ApiError> {
    match svc
        .store
        .poll_device_code(&req.code)
        .map_err(SupervisorError::BadRequest)?
    {
        None => Ok((StatusCode::OK, Json(json!({ "status": "pending" }))).into_response()),
        Some(token) => {
            let cookie =
                build_session_cookie(&token, svc.auth.secure_cookie(), svc.auth.session_ttl_secs);
            let mut resp = (
                StatusCode::OK,
                Json(json!({ "status": "approved", "token": token })),
            )
                .into_response();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(header::SET_COOKIE, val);
            }
            Ok(resp)
        }
    }
}

pub async fn serve(listener: TcpListener, svc: AppState) -> std::io::Result<()> {
    if let Err(e) = crate::snippets::run::recover(&svc) {
        eprintln!("hived: cannot end the interrupted commands: {e}");
    }
    axum::serve(listener, router(svc)).await
}

pub(crate) struct ApiError(SupervisorError);

impl From<SupervisorError> for ApiError {
    fn from(e: SupervisorError) -> Self {
        ApiError(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = match &self.0 {
            SupervisorError::NotFound(_) => StatusCode::NOT_FOUND,
            SupervisorError::BadRequest(_) => StatusCode::BAD_REQUEST,
            SupervisorError::Conflict(_) => StatusCode::CONFLICT,
            SupervisorError::Runtime(_) | SupervisorError::Store(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        (code, Json(json!({ "error": self.0.to_string() }))).into_response()
    }
}

async fn healthz() -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "hived",
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": API_VERSION,
        "min_client_api": MIN_CLIENT_API,
    }))
}

async fn status(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let sessions = svc.list_sessions()?;
    let running = sessions
        .iter()
        .filter(|s| s.status == SessionStatus::Running)
        .count();
    let stopped = sessions
        .iter()
        .filter(|s| s.status == SessionStatus::Stopped)
        .count();
    let gave_up = sessions
        .iter()
        .filter(|s| s.status == SessionStatus::GaveUp)
        .count();
    Ok(Json(json!({
        "service": "hived",
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": API_VERSION,
        "min_client_api": MIN_CLIENT_API,
        "host": hive_core::hostname(),
        "runtime": svc.runtime.runtime_name(),
        "uptime_secs": (unix_now() - svc.started_at).max(0),
        "counts": {
            "total": sessions.len(),
            "running": running,
            "stopped": stopped,
            "gave_up": gave_up,
        },
        "sessions": sessions,
    })))
}

async fn list_sessions(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let sessions = svc.list_sessions()?;
    Ok(Json(json!({ "sessions": sessions })))
}

async fn create_session(
    State(svc): State<AppState>,
    Json(req): Json<StartSessionRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let session = svc.blocking(|s| s.start_session(req)).await?;
    Ok((StatusCode::CREATED, Json(json!({ "session": session }))))
}

async fn get_session(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (session, events) = svc.get_session(&id)?;
    Ok(Json(json!({ "session": session, "events": events })))
}

#[derive(Deserialize, Default)]
struct StopRequest {
    reason: Option<String>,
}

async fn stop_session(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<StopRequest>>,
) -> Result<Json<Value>, ApiError> {
    let reason = body
        .and_then(|b| b.0.reason)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "stopped via API".into());
    svc.store
        .end_session_commands(&id, "stopped")
        .map_err(SupervisorError::from)?;
    let session = svc.blocking(move |s| s.stop_session(&id, &reason)).await?;
    Ok(Json(json!({ "session": session })))
}

async fn restart_session(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let session = svc.blocking(move |s| s.manual_restart(&id)).await?;
    Ok(Json(json!({ "session": session })))
}

async fn list_role_policies(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let roles = svc
        .store
        .list_role_policies()
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({ "roles": roles })))
}

async fn get_role_policy(
    State(svc): State<AppState>,
    Path(role): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let policy = svc
        .store
        .get_role_policy(&role)
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({ "policy": policy })))
}

async fn upsert_role_policy(
    State(svc): State<AppState>,
    Path(role): Path<String>,
    Json(req): Json<UpsertRolePolicy>,
) -> Result<Json<Value>, ApiError> {
    let policy = svc
        .store
        .upsert_role_policy(&role, &req)
        .map_err(SupervisorError::BadRequest)?;
    Ok(Json(json!({ "policy": policy })))
}

#[derive(Deserialize)]
struct GateCheckReq {
    role: String,
    action: GateAction,
}

async fn check_role_gate(
    State(svc): State<AppState>,
    Json(req): Json<GateCheckReq>,
) -> Result<Json<Value>, ApiError> {
    let res = svc
        .store
        .check_role_gate(&req.role, req.action)
        .map_err(SupervisorError::from)?;
    Ok(Json(json!(res)))
}

#[derive(Deserialize, Default)]
struct MachineQuery {
    machine: Option<String>,
}

async fn list_switches(
    State(svc): State<AppState>,
    Query(q): Query<MachineQuery>,
) -> Result<Json<Value>, ApiError> {
    let switches = svc
        .store
        .list_machine_switches(q.machine.as_deref())
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({ "switches": switches })))
}

#[derive(Deserialize)]
struct SetSwitchReq {
    enabled: bool,
    machine: Option<String>,
}

async fn set_switch(
    State(svc): State<AppState>,
    Path((kind, name)): Path<(String, String)>,
    Json(req): Json<SetSwitchReq>,
) -> Result<Json<Value>, ApiError> {
    let sw_kind = SwitchKind::parse(&kind)
        .ok_or_else(|| SupervisorError::BadRequest("kind must be 'skill'".into()))?;
    // A row here would change the registry at the next start (M6-R71).
    if sw_kind == SwitchKind::Mcp {
        return Err(SupervisorError::BadRequest(
            "MCP machines are set per server now: use /api/mcp/servers".into(),
        )
        .into());
    }
    let machine = req
        .machine
        .filter(|s| !s.is_empty())
        .unwrap_or_else(hive_core::hostname);
    let sw = svc
        .store
        .set_machine_switch(&machine, sw_kind, &name, req.enabled)
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({ "switch": sw })))
}

async fn list_loops(
    State(svc): State<AppState>,
    Query(q): Query<MachineQuery>,
) -> Result<Json<Value>, ApiError> {
    let loops = svc
        .store
        .list_loops(q.machine.as_deref())
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({ "loops": loops })))
}

async fn create_loop(
    State(svc): State<AppState>,
    Json(req): Json<LoopSpec>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let item = svc
        .store
        .create_loop_spec(&req)
        .map_err(SupervisorError::BadRequest)?;
    Ok((StatusCode::CREATED, Json(json!({ "loop": item }))))
}

async fn get_loop(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let item = svc
        .store
        .get_loop(&id)
        .map_err(SupervisorError::from)?
        .ok_or_else(|| SupervisorError::NotFound(id.clone()))?;
    let runs = svc
        .store
        .loop_runs(&id, 50)
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({ "loop": item, "runs": runs })))
}

async fn pause_loop(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let item = svc
        .store
        .set_loop_enabled(&id, false)
        .map_err(SupervisorError::from)?
        .ok_or(SupervisorError::NotFound(id))?;
    Ok(Json(json!({ "loop": item })))
}

async fn resume_loop(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let item = svc
        .store
        .set_loop_enabled(&id, true)
        .map_err(SupervisorError::from)?
        .ok_or(SupervisorError::NotFound(id))?;
    Ok(Json(json!({ "loop": item })))
}

async fn delete_loop(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let deleted = svc
        .store
        .delete_loop(&id)
        .map_err(SupervisorError::from)?;
    if !deleted {
        return Err(SupervisorError::NotFound(id).into());
    }
    svc.loops.cancel(&id);
    Ok(StatusCode::NO_CONTENT)
}

async fn get_director_pending(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let pending = director_pending(&svc).map_err(SupervisorError::Store)?;
    Ok(Json(json!({ "pending": pending })))
}

async fn get_dashboard(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let projects = projects_with_previews(&svc).await?;
    let sessions = svc.list_sessions()?;
    let roles = svc
        .store
        .list_role_policies()
        .map_err(SupervisorError::from)?;
    let loops = svc
        .store
        .list_loops(None)
        .map_err(SupervisorError::from)?;
    let pending = director_pending(&svc).map_err(SupervisorError::Store)?;
    let workspaces = svc
        .store
        .list_workspaces()
        .map_err(SupervisorError::from)?;
    let sleep_settings = svc
        .store
        .get_sleep_settings()
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({
        "host": hive_core::hostname(),
        "workspaces": workspaces,
        "projects": projects,
        "sessions": sessions,
        "turn_activity": crate::tui::turn_activity(&svc)?,
        "roles": roles,
        "loops": loops,
        "director_pending": pending,
        "sleep_settings": sleep_settings,
    })))
}

async fn sleep_session(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if svc
        .store
        .get_sleep_settings()
        .map_err(SupervisorError::from)?
        .mode
        != crate::chat::SleepMode::Disabled
    {
        svc.store
            .end_session_commands(&id, "sleeping")
            .map_err(SupervisorError::from)?;
    }
    let session = svc.blocking(move |s| s.sleep_session(&id, "manual sleep")).await?;
    Ok(Json(json!({ "session": session })))
}

async fn wake_session(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let session = svc.blocking(move |s| s.wake_session(&id)).await?;
    Ok(Json(json!({ "session": session })))
}

async fn archive_session(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    svc.store
        .end_session_commands(&id, "archived")
        .map_err(SupervisorError::from)?;
    let session = svc.blocking(move |s| s.archive_session(&id)).await?;
    Ok(Json(json!({ "session": session })))
}

async fn get_session_messages(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (session, _) = svc.get_session(&id)?;
    // Read before the messages: a turn that ends in between then shows both
    // its snapshot and its reply, and the app drops the snapshot for the reply.
    let streaming = svc.events.in_flight(&id);
    // Before the messages for the same reason: the app hides a run whose message it has.
    let running = svc.store.running_commands(Some(&id)).map_err(SupervisorError::from)?;
    let messages = svc
        .store
        .list_chat_messages(&id)
        .map_err(SupervisorError::from)?;
    let queue = svc
        .store
        .list_queued_prompts(&id)
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({
        "session": session,
        "messages": messages,
        "queue": queue,
        "paused": crate::chat::pause_json(
            svc.store.paused_prompt(&id).map_err(SupervisorError::from)?
        ),
        "streaming": streaming,
        "running": running,
        "boot": svc.events.boot_id(),
    })))
}

async fn post_session_prompt(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SendPromptRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let sid = id.clone();
    let (queued, started_now) = svc.blocking(move |s| s.submit_gui_prompt(&sid, &req)).await?;
    crate::founder_notes::record(&svc.store, &id, queued.id);
    crate::chat::publish_queue(&svc.store, &svc.events, &id);
    if started_now {
        let bg = svc.clone();
        let sid = id.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = bg.drain_session_queue(&sid) {
                eprintln!("hived: chat queue error for {sid}: {e}");
            }
        });
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "queued": !started_now, "item": queued })),
    ))
}

async fn cancel_queued_prompt(
    State(svc): State<AppState>,
    Path((id, qid)): Path<(String, i64)>,
) -> Result<StatusCode, ApiError> {
    let ok = svc
        .store
        .cancel_queued_prompt(&id, qid)
        .map_err(SupervisorError::from)?;
    if !ok {
        return Err(SupervisorError::NotFound(format!("queued prompt {qid}")).into());
    }
    crate::chat::publish_queue(&svc.store, &svc.events, &id);
    Ok(StatusCode::NO_CONTENT)
}

async fn list_workspaces(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let workspaces = svc
        .store
        .list_workspaces()
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({ "workspaces": workspaces })))
}

async fn create_workspace(
    State(svc): State<AppState>,
    Json(req): Json<CreateWorkspaceRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let folder = svc
        .store
        .create_workspace(&req)
        .map_err(SupervisorError::BadRequest)?;
    Ok((StatusCode::CREATED, Json(json!({ "workspace": folder }))))
}

async fn delete_workspace(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let deleted = svc
        .store
        .delete_workspace(&id)
        .map_err(SupervisorError::from)?;
    if !deleted {
        return Err(SupervisorError::NotFound(id).into());
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn get_sleep_settings(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let settings = svc
        .store
        .get_sleep_settings()
        .map_err(SupervisorError::from)?;
    Ok(Json(json!({ "sleep": settings })))
}

async fn put_sleep_settings(
    State(svc): State<AppState>,
    Json(req): Json<SleepSettings>,
) -> Result<Json<Value>, ApiError> {
    let settings = svc
        .store
        .set_sleep_settings(&req)
        .map_err(SupervisorError::BadRequest)?;
    Ok(Json(json!({ "sleep": settings })))
}

#[derive(Deserialize)]
struct EventsQuery {
    since: Option<u64>,
    boot: Option<String>,
}

async fn ws_events(
    ws: WebSocketUpgrade,
    State(svc): State<AppState>,
    headers: HeaderMap,
    cf_exp: Option<axum::Extension<CfAccessExp>>,
    Query(q): Query<EventsQuery>,
) -> Response {
    let ended = sign_in_ended(&svc, &headers, cf_exp.map(|axum::Extension(e)| e));
    ws.on_upgrade(move |socket| async move {
        tokio::select! {
            () = ended => {}
            () = handle_ws_events(socket, svc, q) => {}
        }
    })
}

/// Sends `hello` (boot id and current seq), then either `resync` or the missed
/// events, then live events. A subscriber that falls behind the live buffer is
/// closed; it reconnects with `since` and is replayed from the buffer.
async fn handle_ws_events(mut socket: WebSocket, svc: AppState, q: EventsQuery) {
    use crate::events::Start;
    use tokio::sync::broadcast::error::RecvError;

    async fn send(socket: &mut WebSocket, text: String) -> bool {
        socket.send(Message::Text(text.into())).await.is_ok()
    }

    let (seq, start, mut rx) = svc.events.subscribe(q.since, q.boot.as_deref());
    let hello = json!({"type": "hello", "boot": svc.events.boot_id(), "seq": seq});
    if !send(&mut socket, hello.to_string()).await {
        return;
    }
    let backlog = match start {
        Start::Resync => vec![json!({"type": "resync"}).to_string()],
        Start::Replay(events) => events,
    };
    for e in backlog {
        if !crate::director::runner::hides_event(&svc.store, &e) && !send(&mut socket, e).await {
            return;
        }
    }
    // Pings keep idle proxies (Cloudflare drops ~100 s of silence) from cutting the socket.
    let mut ping = tokio::time::interval(std::time::Duration::from_secs(30));
    ping.tick().await;
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok((s, text)) if s > seq && !crate::director::runner::hides_event(&svc.store, &text) => {
                    if !send(&mut socket, text).await {
                        return;
                    }
                }
                Ok(_) => {}
                Err(RecvError::Lagged(_)) | Err(RecvError::Closed) => return,
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_))) => {
                    // The close reply is queued; reading on flushes it and ends the stream.
                    while let Some(Ok(_)) = socket.recv().await {}
                    return;
                }
                Some(Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
            _ = ping.tick() => {
                // Also as an event: a browser does not show its page the pings of the socket.
                let event = json!({"type": "ping"}).to_string();
                if socket.send(Message::Ping(Default::default())).await.is_err() || !send(&mut socket, event).await {
                    return;
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct GitDiffQuery {
    path: String,
}

async fn get_git_diff(
    State(svc): State<AppState>,
    Query(q): Query<GitDiffQuery>,
) -> Result<Json<Value>, ApiError> {
    let expanded = hive_core::expand_user(&q.path);
    let store = svc.store.clone();
    let payload = tokio::task::spawn_blocking(move || inspect_git_diff(&store, &expanded))
        .await
        .map_err(|e| SupervisorError::Runtime(e.to_string()))?
        .map_err(SupervisorError::BadRequest)?;
    Ok(Json(json!(payload)))
}

#[derive(Deserialize)]
struct FolderQuery {
    #[serde(default)]
    path: String,
}

async fn get_session_files(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<FolderQuery>,
) -> Result<Json<Value>, ApiError> {
    let session = svc.store.get_session(&id).map_err(SupervisorError::from)?
        .ok_or(SupervisorError::NotFound(id))?;
    let root = hive_core::expand_user(&session.worktree);
    list_folder(root, query.path).await
}

async fn get_workspace_files(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<FolderQuery>,
) -> Result<Json<Value>, ApiError> {
    let path = svc.store.workspace_path(&id).map_err(SupervisorError::from)?
        .ok_or(SupervisorError::NotFound(id))?;
    list_folder(path, query.path).await
}

/// The folders of this machine by absolute path, for Add Folder. Names only (M6-R189).
async fn browse_folders(Query(query): Query<BrowseQuery>) -> Result<Json<BrowsedFolder>, ApiError> {
    let folder = tokio::task::spawn_blocking(move || crate::workspaces::browse(&query))
        .await
        .map_err(|e| SupervisorError::Runtime(e.to_string()))?
        .map_err(SupervisorError::BadRequest)?;
    Ok(Json(folder))
}

async fn list_folder(root: std::path::PathBuf, path: String) -> Result<Json<Value>, ApiError> {
    let entries = tokio::task::spawn_blocking(move || {
        crate::workspaces::directory_entries(&root, &path)
    }).await.map_err(|e| SupervisorError::Runtime(e.to_string()))?
        .map_err(SupervisorError::BadRequest)?;
    Ok(Json(json!({ "entries": entries })))
}

async fn get_session_diff(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (session, _) = svc.get_session(&id)?;
    let store = svc.store.clone();
    let worktree = std::path::PathBuf::from(session.worktree);
    let payload = tokio::task::spawn_blocking(move || inspect_git_diff(&store, &worktree))
        .await
        .map_err(|e| SupervisorError::Runtime(e.to_string()))?
        .map_err(SupervisorError::BadRequest)?;
    Ok(Json(json!(payload)))
}

async fn list_previews(State(svc): State<AppState>) -> Result<Json<Value>, ApiError> {
    let previews: Vec<Value> = projects_with_previews(&svc)
        .await?
        .into_iter()
        .flat_map(|p| p.slices)
        .filter(|s| s.preview_url.is_some())
        .map(|s| {
            json!({
                "project": s.project,
                "slice": s.slice,
                "status": s.status,
                "url": s.preview_url,
                "slot": s.preview_slot,
            })
        })
        .collect();
    Ok(Json(json!({ "previews": previews })))
}

async fn projects_with_previews(svc: &AppState) -> Result<Vec<ProjectOverview>, SupervisorError> {
    let svc = svc.clone();
    let scan = tokio::task::spawn_blocking(move || {
        let mut projects = scan_projects();
        add_box_previews(&svc, projects.iter_mut().flat_map(|p| &mut p.slices));
        projects
    });
    scan.await.map_err(|e| SupervisorError::Runtime(e.to_string()))
}

/// What `hive` said, for the founder to read: an error is its own words.
fn said(res: Result<String, String>) -> Response {
    match res {
        Ok(out) => Json(json!({ "ok": true, "output": out })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response(),
    }
}

async fn slice_preview_action(
    State(svc): State<AppState>,
    Path((project, slice, action)): Path<(String, String, String)>,
) -> Response {
    if action != "start" && action != "stop" {
        return said(Err("action must be 'start' or 'stop'".into()));
    }
    said(founder_command(svc, &project, &slice, "preview", &[&action], &[]).await)
}

async fn slice_signoff(State(svc): State<AppState>, Path((project, slice)): Path<(String, String)>) -> Response {
    said(founder_command(svc, &project, &slice, "signoff", &[], &[]).await)
}

async fn slice_bug_round(
    State(svc): State<AppState>,
    Path((project, slice)): Path<(String, String)>,
    Json(req): Json<BugRoundRequest>,
) -> Response {
    let text = req.description.trim();
    if text.is_empty() || text.contains('\0') || text.chars().count() > BUG_MAX {
        return said(Err(format!("The bug is not saved: it needs a text of {BUG_MAX} characters or fewer.")));
    }
    said(founder_command(svc, &project, &slice, "bug", &[], &[text]).await)
}

async fn list_snippets(
    State(svc): State<AppState>,
    Query(q): Query<SnippetFilter>,
) -> Result<Json<Value>, SnippetError> {
    let snippets = svc.store.list_snippets(&q)?;
    Ok(Json(json!({ "snippets": snippets })))
}

async fn create_snippet(
    State(svc): State<AppState>,
    Json(req): Json<CreateSnippetRequest>,
) -> Result<(StatusCode, Json<Value>), SnippetError> {
    let snippet = svc.store.create_snippet(&req)?;
    crate::snippet_routes::changed(&svc);
    Ok((StatusCode::CREATED, Json(json!({ "snippet": snippet }))))
}

async fn delete_snippet(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, SnippetError> {
    if !svc.store.delete_snippet(&id)? {
        return Err(SnippetError::NotFound(id));
    }
    crate::snippet_routes::changed(&svc);
    Ok(StatusCode::NO_CONTENT)
}
