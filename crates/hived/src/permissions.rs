//! Permission rules per scope (M6-R10, M6-R11) and narrow, revocable
//! "always allow" grants. Global rules are stored per daemon (M6-R18).

pub mod approvals;

use crate::server::AppState;
use crate::store::{Session, Store, StoreResult, unix_now};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// The categories and their built-in defaults, used where no scope sets one.
pub const DEFAULTS: [(&str, &str); 5] = [
    ("read", "allow"),
    ("edit", "allow"),
    ("shell", "ask"),
    ("web", "ask"),
    ("mcp", "ask"),
];
pub const VALUES: [&str; 3] = ["allow", "ask", "deny"];
/// Scopes from the least to the most specific.
pub const SCOPES: [&str; 4] = ["global", "machine", "project", "session"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Effective {
    pub value: String,
    pub source_scope: String,
}

/// A narrow, revocable "always allow" for one tool and input pattern (M6-R19:
/// never a bare `*`). M6-R20: a deny rule always wins over a grant; a grant
/// only skips an `ask`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Grant {
    pub id: String,
    pub scope: String,
    pub scope_id: String,
    pub tool: String,
    pub pattern: String,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateGrant {
    pub scope: String,
    #[serde(default)]
    pub scope_id: String,
    pub tool: String,
    pub pattern: String,
}

/// Bad input (400) or a store failure (500).
#[derive(Debug)]
pub enum PermError {
    BadRequest(String),
    Store(rusqlite::Error),
}

impl From<rusqlite::Error> for PermError {
    fn from(e: rusqlite::Error) -> Self {
        PermError::Store(e)
    }
}

impl IntoResponse for PermError {
    fn into_response(self) -> Response {
        match self {
            PermError::BadRequest(msg) => error(StatusCode::BAD_REQUEST, msg),
            PermError::Store(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    }
}

fn bad(msg: String) -> PermError {
    PermError::BadRequest(msg)
}

/// Global has no id; every other scope needs one.
fn check_scope(scope: &str, scope_id: &str) -> Result<(), PermError> {
    if !SCOPES.contains(&scope) {
        return Err(bad(format!("unknown scope: {scope}")));
    }
    if (scope == "global") != scope_id.is_empty() {
        return Err(bad(format!(
            "scope_id must be empty exactly for global, got {scope_id:?}"
        )));
    }
    Ok(())
}

/// The scope ids that apply to `session` on `host`, least specific first.
fn scope_ids<'a>(session: &'a Session, host: &'a str) -> [(&'static str, &'a str); 4] {
    [
        ("global", ""),
        ("machine", host),
        ("project", &session.project),
        ("session", &session.id),
    ]
}

/// Characters that chain, substitute or redirect after an approved prefix.
const CHAINING: [char; 9] = [';', '&', '|', '\n', '\r', '`', '$', '>', '<'];

/// A pattern ending in `*` matches by prefix, unless the rest could run or
/// redirect something else; any other pattern matches exactly. A final `\*` is
/// a star in the text itself (M6-R50).
fn pattern_matches(pattern: &str, input: &str) -> bool {
    if let Some(head) = pattern.strip_suffix("\\*") {
        return input.strip_suffix('*') == Some(head);
    }
    match pattern.strip_suffix('*') {
        Some(prefix) => input
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.contains(CHAINING)),
        None => input == pattern,
    }
}

/// The pattern that matches `input` and nothing else (M6-R50).
fn exact_pattern(input: &str) -> String {
    match input.strip_suffix('*') {
        Some(head) => format!("{head}\\*"),
        None => input.into(),
    }
}

impl Store {
    fn ensure_permission_tables(&self) -> StoreResult<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS permission_rules (
                   scope TEXT NOT NULL,
                   scope_id TEXT NOT NULL,
                   category TEXT NOT NULL,
                   value TEXT NOT NULL,
                   updated_at INTEGER NOT NULL,
                   PRIMARY KEY (scope, scope_id, category)
                 );
                 CREATE TABLE IF NOT EXISTS permission_grants (
                   id TEXT PRIMARY KEY,
                   scope TEXT NOT NULL,
                   scope_id TEXT NOT NULL,
                   tool TEXT NOT NULL,
                   pattern TEXT NOT NULL,
                   created_at INTEGER NOT NULL,
                   revoked_at INTEGER
                 );",
            )
        })
    }

    /// Sets a rule, or clears it when `value` is None.
    pub fn set_permission(
        &self,
        scope: &str,
        scope_id: &str,
        category: &str,
        value: Option<&str>,
    ) -> Result<(), PermError> {
        check_scope(scope, scope_id)?;
        if !DEFAULTS.iter().any(|(c, _)| *c == category) {
            return Err(bad(format!("unknown category: {category}")));
        }
        if let Some(v) = value.filter(|v| !VALUES.contains(v)) {
            return Err(bad(format!("unknown value: {v}")));
        }
        self.ensure_permission_tables()?;
        self.with_conn(|conn| match value {
            Some(v) => conn.execute(
                "INSERT INTO permission_rules (scope, scope_id, category, value, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (scope, scope_id, category)
                 DO UPDATE SET value = ?4, updated_at = ?5",
                params![scope, scope_id, category, v, unix_now()],
            ),
            None => conn.execute(
                "DELETE FROM permission_rules WHERE scope = ?1 AND scope_id = ?2 AND category = ?3",
                params![scope, scope_id, category],
            ),
        })
        .map(|_| ())
        .map_err(PermError::from)
    }

    /// The rules one scope sets, by category.
    pub fn list_permissions(
        &self,
        scope: &str,
        scope_id: &str,
    ) -> Result<BTreeMap<String, String>, PermError> {
        check_scope(scope, scope_id)?;
        self.ensure_permission_tables()?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT category, value FROM permission_rules WHERE scope = ?1 AND scope_id = ?2",
            )?;
            let rows = stmt.query_map(params![scope, scope_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        })
        .map_err(PermError::from)
    }

    /// The effective value of every category for `session` on `host`: the most
    /// specific scope that sets it wins, else the built-in default (M6-R10).
    pub fn resolve_permissions(
        &self,
        session: &Session,
        host: &str,
    ) -> Result<BTreeMap<String, Effective>, PermError> {
        let mut out: BTreeMap<String, Effective> = DEFAULTS
            .iter()
            .map(|(c, v)| {
                let e = Effective {
                    value: v.to_string(),
                    source_scope: "default".into(),
                };
                (c.to_string(), e)
            })
            .collect();
        for (scope, id) in scope_ids(session, host) {
            if id.is_empty() && scope != "global" {
                continue;
            }
            for (category, value) in self.list_permissions(scope, id)? {
                out.insert(
                    category,
                    Effective {
                        value,
                        source_scope: scope.into(),
                    },
                );
            }
        }
        Ok(out)
    }

    pub fn create_grant(&self, req: &CreateGrant) -> Result<Grant, PermError> {
        check_scope(&req.scope, &req.scope_id)?;
        if req.tool.trim().is_empty() || req.pattern.is_empty() {
            return Err(bad("tool and pattern are required".into()));
        }
        if req.pattern.trim() == "*" {
            return Err(bad(
                "a bare '*' grant is too wide; name a prefix (M6-R19)".into()
            ));
        }
        self.ensure_permission_tables()?;
        let g = Grant {
            id: uuid::Uuid::new_v4().to_string(),
            scope: req.scope.clone(),
            scope_id: req.scope_id.clone(),
            tool: req.tool.trim().to_string(),
            pattern: req.pattern.clone(),
            created_at: unix_now(),
            revoked_at: None,
        };
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO permission_grants (id, scope, scope_id, tool, pattern, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![g.id, g.scope, g.scope_id, g.tool, g.pattern, g.created_at],
            )
        })?;
        Ok(g)
    }

    /// Every grant, revoked ones included, oldest first.
    pub fn list_grants(&self) -> StoreResult<Vec<Grant>> {
        self.ensure_permission_tables()?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, scope, scope_id, tool, pattern, created_at, revoked_at
                 FROM permission_grants ORDER BY created_at, rowid",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(Grant {
                    id: r.get(0)?,
                    scope: r.get(1)?,
                    scope_id: r.get(2)?,
                    tool: r.get(3)?,
                    pattern: r.get(4)?,
                    created_at: r.get(5)?,
                    revoked_at: r.get(6)?,
                })
            })?;
            rows.collect()
        })
    }

    /// Revokes a grant and keeps its row. None if there is no such grant.
    pub fn revoke_grant(&self, id: &str) -> StoreResult<Option<Grant>> {
        self.ensure_permission_tables()?;
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE permission_grants SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                params![id, unix_now()],
            )
        })?;
        Ok(self.list_grants()?.into_iter().find(|g| g.id == id))
    }

    /// An active grant that covers `tool` with `input_summary` for `session`.
    /// It never overrides a deny rule (M6-R20): the caller checks rules first.
    pub fn matching_grant(
        &self,
        session: &Session,
        host: &str,
        tool: &str,
        input_summary: &str,
    ) -> StoreResult<Option<Grant>> {
        let scopes = scope_ids(session, host);
        Ok(self.list_grants()?.into_iter().find(|g| {
            g.revoked_at.is_none()
                && g.tool == tool
                && scopes
                    .iter()
                    .any(|(s, id)| g.scope == *s && g.scope_id == *id)
                && pattern_matches(&g.pattern, input_summary)
        }))
    }
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

fn changed(svc: &AppState, scope: &str, scope_id: &str) {
    svc.events
        .publish(json!({"type": "permissions_changed", "scope": scope, "scope_id": scope_id}));
}

#[derive(Deserialize)]
pub struct ScopeQuery {
    scope: String,
    #[serde(default)]
    scope_id: String,
}

pub async fn get_rules(State(svc): State<AppState>, Query(q): Query<ScopeQuery>) -> Response {
    match svc.store.list_permissions(&q.scope, &q.scope_id) {
        Ok(rules) => {
            Json(json!({"scope": q.scope, "scope_id": q.scope_id, "rules": rules})).into_response()
        }
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
pub struct PutRule {
    scope: String,
    #[serde(default)]
    scope_id: String,
    category: String,
    /// Outer None: the key is missing; inner None: null, which clears.
    #[serde(default, deserialize_with = "present")]
    value: Option<Option<String>>,
}

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(d).map(Some)
}

/// A body that is not the expected JSON is a bad request (400), never 422.
fn body<T>(req: Result<Json<T>, JsonRejection>) -> Result<T, Response> {
    req.map(|Json(t)| t)
        .map_err(|e| error(StatusCode::BAD_REQUEST, e.body_text()))
}

/// Sets a rule; a null value clears it.
pub async fn put_rule(
    State(svc): State<AppState>,
    req: Result<Json<PutRule>, JsonRejection>,
) -> Response {
    let PutRule {
        scope,
        scope_id,
        category,
        value,
    } = match body(req) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let Some(value) = value else {
        return error(StatusCode::BAD_REQUEST, "value is required (null clears)");
    };
    match svc
        .store
        .set_permission(&scope, &scope_id, &category, value.as_deref())
    {
        Ok(()) => {
            changed(&svc, &scope, &scope_id);
            Json(
                json!({"scope": scope, "scope_id": scope_id, "category": category, "value": value}),
            )
            .into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// The effective map of a session, with the scope each value comes from.
pub async fn session_permissions(State(svc): State<AppState>, Path(sid): Path<String>) -> Response {
    let session = match svc.store.get_session(&sid) {
        Ok(Some(s)) => s,
        Ok(None) => return error(StatusCode::NOT_FOUND, format!("session not found: {sid}")),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match svc
        .store
        .resolve_permissions(&session, &hive_core::hostname())
    {
        Ok(map) => Json(json!({"session_id": sid, "permissions": map})).into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn list_grants(State(svc): State<AppState>) -> Response {
    match svc.store.list_grants() {
        Ok(grants) => Json(json!({ "grants": grants })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn create_grant(
    State(svc): State<AppState>,
    req: Result<Json<CreateGrant>, JsonRejection>,
) -> Response {
    let req = match body(req) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match svc.store.create_grant(&req) {
        Ok(g) => {
            changed(&svc, &g.scope, &g.scope_id);
            (StatusCode::CREATED, Json(json!({ "grant": g }))).into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// Revokes a grant; the row stays for the record.
pub async fn revoke_grant(State(svc): State<AppState>, Path(id): Path<String>) -> Response {
    match svc.store.revoke_grant(&id) {
        Ok(Some(g)) => {
            changed(&svc, &g.scope, &g.scope_id);
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, format!("grant not found: {id}")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
