//! The MCP registry (M6 S6a). Hive is the source of truth; it is stored per
//! daemon until S12 (M6-R28). Only `client` connects to a server and only
//! `adapters` writes a CLI config. A secret value is write-only: no response ever carries one.

pub mod adapters;
pub mod adapters_cfg;
pub mod client;
pub mod containers;
pub mod json;
pub mod logs;
pub mod registry;

use crate::server::AppState;
use crate::store::SessionRole;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const CLIS: [&str; 4] = ["claude", "codex", "pi", "agy"];
pub const RULE_VALUES: [&str; 3] = ["allow", "ask", "deny"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    #[default]
    Stdio,
    Http,
    Sse,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    #[default]
    None,
    Bearer,
    Env,
    Oauth,
}

/// Where a server may be used. An empty list means "all".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Availability {
    pub machines: Vec<String>,
    pub clis: Vec<String>,
    pub roles: Vec<String>,
}

/// A server without id, secret states, tool rules or timestamps: the body of create and update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerInput {
    pub name: String,
    pub transport: Transport,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env_keys: Vec<String>,
    pub header_keys: Vec<String>,
    pub auth: Auth,
    pub enabled: bool,
    pub availability: Availability,
}

/// A new server is enabled, on every path (API body and import).
impl Default for ServerInput {
    fn default() -> Self {
        ServerInput {
            name: String::new(),
            transport: Transport::default(),
            command: None,
            args: Vec::new(),
            url: None,
            env_keys: Vec::new(),
            header_keys: Vec::new(),
            auth: Auth::default(),
            enabled: true,
            availability: Availability::default(),
        }
    }
}

fn yes() -> bool {
    true
}

fn fits(list: &[String], v: &str) -> bool {
    list.is_empty() || list.iter().any(|x| x == v)
}

impl ServerInput {
    /// Whether the server is on for this machine and role; a CLI has its own list.
    pub fn available(&self, machine: &str, role: SessionRole) -> bool {
        self.enabled
            && fits(&self.availability.machines, machine)
            && fits(&self.availability.roles, role.as_str())
    }

    /// The env and header keys: the only keys a secret may have.
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        let ServerInput {
            env_keys,
            header_keys,
            ..
        } = self;
        env_keys.iter().chain(header_keys)
    }
}

/// Whether a secret is stored for an env or header key. Never its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretState {
    pub key: String,
    pub set: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Server {
    pub id: String,
    #[serde(flatten)]
    pub def: ServerInput,
    pub secrets: Vec<SecretState>,
    /// Tool name to allow, ask or deny.
    pub tools: BTreeMap<String, String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum McpError {
    Invalid(String),
    Conflict(String),
    NotFound(String),
    Store(String),
}

impl From<rusqlite::Error> for McpError {
    fn from(e: rusqlite::Error) -> Self {
        McpError::Store(e.to_string())
    }
}

impl IntoResponse for McpError {
    fn into_response(self) -> Response {
        let (code, msg) = match self {
            McpError::Invalid(m) => (StatusCode::BAD_REQUEST, m),
            McpError::Conflict(m) => (StatusCode::CONFLICT, m),
            McpError::NotFound(m) => (StatusCode::NOT_FOUND, format!("not found: {m}")),
            McpError::Store(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
        };
        (code, Json(json!({ "error": msg }))).into_response()
    }
}

fn invalid<T>(msg: String) -> Result<T, McpError> {
    Err(McpError::Invalid(msg))
}

/// The name becomes part of `mcp__<name>__<tool>`, so it is `[a-z0-9_-]{1,40}`
/// without `__`, which would make that id ambiguous (M6-R40).
pub fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && !name.contains("__")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Checks a server on its own (not against the other servers).
pub fn validate(s: &ServerInput) -> Result<(), McpError> {
    if !valid_name(&s.name) {
        return invalid(format!(
            "name must match [a-z0-9_-]{{1,40}} without __: {:?}",
            s.name
        ));
    }
    match s.transport {
        Transport::Stdio if s.command.as_deref().is_none_or(|c| c.trim().is_empty()) => {
            return invalid("a stdio server needs a command".into());
        }
        Transport::Http | Transport::Sse => {
            let url = s.url.as_deref().unwrap_or("");
            let rest = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"));
            if rest.is_none_or(str::is_empty) {
                return invalid(format!(
                    "an http or sse server needs an http(s) URL: {url:?}"
                ));
            }
        }
        _ => {}
    }
    let Availability { clis, roles, .. } = &s.availability;
    if let Some(c) = clis.iter().find(|c| !CLIS.contains(&c.as_str())) {
        return invalid(format!("unknown CLI: {c}"));
    }
    if let Some(r) = roles.iter().find(|r| SessionRole::parse(r).is_none()) {
        return invalid(format!("unknown role: {r}"));
    }
    if let Some(k) = s.keys().find(|k| k.trim().is_empty()) {
        return invalid(format!("empty env or header key: {k:?}"));
    }
    Ok(())
}

/// A tool rule is a tool name `[A-Za-z0-9_-]+` with allow, ask or deny (M6-R40).
pub fn check_rule(tool: &str, value: &str) -> Result<(), McpError> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    if tool.is_empty() || !tool.bytes().all(plain) {
        return invalid(format!("tool name must match [A-Za-z0-9_-]+: {tool:?}"));
    }
    if !RULE_VALUES.contains(&value) {
        return invalid(format!("value must be allow, ask or deny: {value}"));
    }
    Ok(())
}

/// The lowercase tag serde gives an enum, for storage.
pub(crate) fn tag<T: Serialize>(t: &T) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

pub(crate) fn untag<T: DeserializeOwned + Default>(s: &str) -> T {
    serde_json::from_value(Value::String(s.into())).unwrap_or_default()
}

type Res<T> = Result<T, McpError>;

pub fn changed(svc: &AppState) {
    svc.events.publish(json!({ "type": "mcp_changed" }));
}

pub async fn list(State(svc): State<AppState>) -> Res<Json<Value>> {
    Ok(Json(json!({ "servers": svc.store.list_mcp_servers()? })))
}

pub async fn create(
    State(svc): State<AppState>,
    Json(req): Json<ServerInput>,
) -> Res<(StatusCode, Json<Value>)> {
    let server = svc.store.create_mcp_server(&req)?;
    changed(&svc);
    Ok((StatusCode::CREATED, Json(json!({ "server": server }))))
}

pub async fn get(State(svc): State<AppState>, Path(id): Path<String>) -> Res<Json<Value>> {
    let server = svc
        .store
        .get_mcp_server(&id)?
        .ok_or(McpError::NotFound(id))?;
    Ok(Json(json!({ "server": server })))
}

pub async fn update(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ServerInput>,
) -> Res<Json<Value>> {
    let server = svc.store.update_mcp_server(&id, &req)?;
    changed(&svc);
    Ok(Json(json!({ "server": server })))
}

pub async fn delete(State(svc): State<AppState>, Path(id): Path<String>) -> Res<StatusCode> {
    if !svc.store.delete_mcp_server(&id)? {
        return Err(McpError::NotFound(id));
    }
    changed(&svc);
    Ok(StatusCode::NO_CONTENT)
}

/// `{KEY: value}` stores a secret, `{KEY: null}` removes it.
pub async fn put_secrets(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<BTreeMap<String, Option<String>>>,
) -> Res<Json<Value>> {
    let pairs: Vec<_> = req.into_iter().collect();
    let server = svc.store.set_mcp_secrets(&id, &pairs)?;
    changed(&svc);
    Ok(Json(json!({ "server": server })))
}

#[derive(Deserialize)]
pub struct ToolRule {
    value: Option<String>,
}

/// Sets a tool to allow, ask or deny; `null` clears the rule.
pub async fn put_tool(
    State(svc): State<AppState>,
    Path((id, tool)): Path<(String, String)>,
    Json(req): Json<ToolRule>,
) -> Res<Json<Value>> {
    let server = svc
        .store
        .set_mcp_tool_rule(&id, &tool, req.value.as_deref())?;
    changed(&svc);
    Ok(Json(json!({ "server": server })))
}
