//! The global config bundle (M6 S12d): what the coordinator shares with the
//! other machines (M6-R103). It never holds a conversation, a session or a
//! per-machine rule, and never a stored MCP value (M6-R31). A member refuses
//! writes to what the bundle carries (M6-R105); `sync` keeps its copy.

pub mod sync;
pub mod sync_token;

use crate::context::settings as context_settings;
use crate::director::{config as director_config, instructions, learnings, proposals};
use crate::inbox::notify_prefs;
use crate::loop_targets::Target;
use crate::loops::{GlobalLoop, LoopSpec, Trigger};
use crate::server::AppState;
use crate::snippets::SnippetFilter;
use crate::store::{Store, StoreResult};
use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::{MatchedPath, RawPathParams, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{RequestExt, RequestPartsExt};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Whether `HIVED_COORDINATOR` marks this daemon as the coordinator; unset
/// means standalone.
pub fn is_self(var: Option<&str>) -> bool {
    var.map(str::trim) == Some("self")
}

/// The part of a table that is global config.
struct Source {
    table: &'static str,
    /// The columns the bundle carries. Run state is left out, so a loop run
    /// does not move the version.
    columns: &'static [&'static str],
    /// The rows the bundle carries, with `@` for the row; "1" for every row.
    rows: &'static str,
}

const SOURCES: &[Source] = &[
    Source {
        table: "snippets",
        columns: &[
            "name",
            "tags_json",
            "content",
            "kind",
            "folder",
            "favorite",
            "slash",
            "shortcut",
            "steps_json",
            "variables_json",
        ],
        rows: "1",
    },
    Source {
        table: "loops",
        columns: &[
            "name",
            "machine",
            "cli",
            "prompt_or_cmd",
            "trigger_json",
            "timeout_secs",
            "max_retries",
            "daily_cap",
            "pause_after_failures",
            "enabled",
            "target_json",
        ],
        rows: "COALESCE(json_extract(@.target_json, '$.kind'), '') != 'existing' \
               AND NOT (json_extract(@.trigger_json, '$.kind') = 'event' \
               AND json_extract(@.trigger_json, '$.session_id') IS NOT NULL)",
    },
    Source {
        table: "permission_rules",
        columns: &["scope", "scope_id", "category", "value"],
        rows: "@.scope = 'global'",
    },
    Source {
        table: "mcp_servers",
        columns: &[
            "name",
            "transport",
            "command",
            "args_json",
            "url",
            "env_keys_json",
            "header_keys_json",
            "auth",
            "enabled",
            "availability_json",
        ],
        rows: "1",
    },
    Source {
        table: "mcp_tool_rules",
        columns: &["server_id", "tool", "value"],
        rows: "1",
    },
    Source {
        table: "role_policies",
        columns: &[
            "role",
            "cli",
            "model",
            "effort",
            "allow_write",
            "allow_send",
            "allow_spend",
        ],
        rows: "1",
    },
    Source {
        table: "notify_prefs",
        columns: &["json"],
        rows: "1",
    },
    Source {
        table: "daemon_settings",
        columns: &["key", "value"],
        rows: "@.key = 'context'",
    },
    Source {
        table: "director_state",
        columns: &["config_json"],
        rows: "1",
    },
    Source {
        table: "learnings",
        columns: &["wording", "meaning", "auto", "scope"],
        rows: "@.scope = 'global'",
    },
    Source {
        table: "director_instructions",
        columns: &["version", "text", "learning_ids", "created_at"],
        rows: "1",
    },
];

impl Source {
    /// The name and SQL of the insert, update and delete triggers.
    fn triggers(&self) -> [(String, String); 3] {
        let (new, old) = (self.rows.replace('@', "NEW"), self.rows.replace('@', "OLD"));
        let differs: Vec<_> = self
            .columns
            .iter()
            .map(|c| format!("OLD.{c} IS NOT NEW.{c}"))
            .collect();
        let mut edit = format!("(({new}) OR ({old})) AND ({})", differs.join(" OR "));
        if self.table == "director_state" {
            // `director::config::init` seeds `'{}'`; the first local write
            // (`add_reviewed_turns` / `dismiss_offer`) rewrites it to the
            // serialized defaults without changing any global setting.
            let default_cfg = json!(director_config::DirectorConfig::default())
                .to_string()
                .replace('\'', "''");
            edit = format!(
                "({edit}) AND NOT (OLD.config_json = '{{}}' AND NEW.config_json = '{default_cfg}')"
            );
        }
        [("INSERT", new), ("UPDATE", edit), ("DELETE", old)].map(|(op, when)| {
            let t = self.table;
            let name = format!("global_config_{t}_{}", op.to_lowercase());
            let sql = format!(
                "CREATE TRIGGER {name} AFTER {op} ON {t} WHEN {when} \
                 BEGIN UPDATE global_config_version SET version = version + 1; END"
            );
            (name, sql)
        })
    }
}

fn has_table(c: &Connection, table: &str) -> StoreResult<bool> {
    c.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
        .exists([table])
}

fn expected_triggers(c: &Connection) -> StoreResult<Vec<(String, String)>> {
    let mut out = Vec::new();
    for source in SOURCES {
        if has_table(c, source.table)? {
            out.extend(source.triggers());
        }
    }
    Ok(out)
}

fn installed_triggers(c: &Connection) -> StoreResult<HashMap<String, String>> {
    let mut have = HashMap::new();
    let mut stmt = c.prepare(
        "SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'global_config_%'",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })? {
        let (name, sql) = row?;
        if let Some(sql) = sql {
            have.insert(name, sql);
        }
    }
    Ok(have)
}

fn read_version_opt(c: &Connection) -> StoreResult<Option<i64>> {
    c.query_row(
        "SELECT version FROM global_config_version WHERE id = 1",
        [],
        |r| r.get(0),
    )
    .optional()
}

fn read_version(c: &Connection) -> StoreResult<i64> {
    c.query_row(
        "SELECT version FROM global_config_version WHERE id = 1",
        [],
        |r| r.get(0),
    )
}

/// Pure-read fast path: returns the version without opening a write transaction
/// when the version table and all expected triggers are already installed.
fn read_ready_version(c: &Connection) -> StoreResult<Option<i64>> {
    if !has_table(c, "global_config_version")? {
        return Ok(None);
    }
    let have = installed_triggers(c)?;
    let want = expected_triggers(c)?;
    if want.iter().all(|(name, sql)| have.get(name) == Some(sql)) {
        return read_version_opt(c);
    }
    Ok(None)
}

/// Installs the missing or outdated triggers and returns the version. A write
/// before its trigger existed went unseen, so a new trigger moves the version.
fn version(c: &Connection) -> StoreResult<i64> {
    if let Some(v) = read_ready_version(c)? {
        return Ok(v);
    }
    let tx = c.unchecked_transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS global_config_version (
           id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
         INSERT OR IGNORE INTO global_config_version (id, version) VALUES (1, 1);",
    )?;
    let have = installed_triggers(&tx)?;
    let mut added = false;
    for (name, sql) in expected_triggers(&tx)? {
        if have.get(&name) != Some(&sql) {
            tx.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}; {sql};"))?;
            added = true;
        }
    }
    if added {
        tx.execute("UPDATE global_config_version SET version = version + 1", [])?;
    }
    let v = read_version(&tx)?;
    tx.commit()?;
    Ok(v)
}

/// The Director's global lessons, without the conversation a lesson came from.
fn global_learnings(c: &Connection) -> StoreResult<Vec<Value>> {
    if !has_table(c, "learnings")? {
        return Ok(Vec::new());
    }
    c.prepare(
        "SELECT id, wording, meaning, auto FROM learnings
         WHERE scope = 'global' ORDER BY created_at, id",
    )?
    .query_map([], |r| {
        Ok(json!({
            "id": r.get::<_, String>(0)?, "wording": r.get::<_, String>(1)?,
            "meaning": r.get::<_, String>(2)?, "auto": r.get::<_, bool>(3)?,
        }))
    })?
    .collect()
}

/// A loop tied to one session stays with that conversation (M6-R121).
fn session_bound(target: Option<&Target>, trigger: Option<&Trigger>) -> bool {
    matches!(target, Some(Target::Existing { .. }))
        || matches!(
            trigger,
            Some(Trigger::Event {
                session_id: Some(_),
                ..
            })
        )
}

fn is_global(l: &GlobalLoop) -> bool {
    !session_bound(l.target.as_ref(), Some(&l.trigger))
}

/// A loop's definition, without its run state.
fn loop_def(l: &GlobalLoop) -> Value {
    json!({
        "id": l.id, "name": l.name, "machine": l.machine, "cli": l.cli,
        "prompt_or_cmd": l.prompt_or_cmd, "trigger": l.trigger, "target": l.target,
        "timeout_secs": l.timeout_secs, "max_retries": l.max_retries,
        "daily_cap": l.daily_cap, "pause_after_failures": l.pause_after_failures,
        "enabled": l.enabled, "created_at": l.created_at,
    })
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

fn text(e: impl std::fmt::Debug) -> Failure {
    format!("{e:?}").into()
}

fn ensure_lazy_tables(store: &Store) -> Result<(), Failure> {
    let missing = store.with_conn(|c| {
        Ok((
            !has_table(c, "permission_rules")?,
            !has_table(c, "mcp_servers")?,
            !has_table(c, "notify_prefs")?,
        ))
    })?;
    if missing.0 {
        store.list_permissions("global", "").map_err(text)?;
    }
    if missing.1 {
        store.list_mcp_servers().map_err(text)?;
    }
    if missing.2 {
        notify_prefs::load(store)?;
    }
    Ok(())
}

fn snapshot(store: &Store, version: i64) -> Result<Value, Failure> {
    let mut servers = json!(store.list_mcp_servers().map_err(text)?);
    for s in servers.as_array_mut().into_iter().flatten() {
        // Which values are stored is each machine's own state.
        s.as_object_mut().map(|s| s.remove("secrets"));
    }
    let loops = store.list_loops(None)?;
    let loops: Vec<_> = loops
        .iter()
        .filter(|l| is_global(l))
        .map(loop_def)
        .collect();
    let director_cfg = director_config::load(store)?.config;
    let learnings = store.with_conn(global_learnings)?;
    let mut versions = instructions::list_versions(store)?;
    // Every daemon has the built-in version 0 itself.
    versions.retain(|v| v.version != 0);
    Ok(json!({
        "version": version,
        "snippets": store.list_snippets(&SnippetFilter::default())?,
        "loops": loops,
        "permission_rules": store.list_permissions("global", "").map_err(text)?,
        "mcp_servers": servers,
        "role_policies": store.list_role_policies()?,
        "notify_prefs": notify_prefs::load(store)?,
        "context_settings": context_settings::load(store)?,
        "director": {
            "config": director_cfg, "learnings": learnings, "instructions": versions,
        },
    }))
}

/// The bundle. Unsaved settings return their defaults, matching their APIs.
pub fn bundle(store: &Store) -> Result<Value, Failure> {
    // Tables created lazily on first use must exist before their triggers do.
    ensure_lazy_tables(store)?;

    // Retry if a concurrent global write lands mid-read so the returned bundle
    // is a consistent cross-table snapshot; reading version first guarantees
    // the fallback is never older than its version.
    let mut last = None;
    for _ in 0..4 {
        let v1 = store.with_conn(version)?;
        let b = snapshot(store, v1)?;
        let v2 = store.with_conn(read_version)?;
        if v1 == v2 {
            return Ok(b);
        }
        last = Some(b);
    }
    Ok(last.unwrap())
}

/// The version alone, for a member that already has the bundle.
fn current_version(store: &Store) -> Result<i64, Failure> {
    ensure_lazy_tables(store)?;
    Ok(store.with_conn(version)?)
}

/// `GET /api/config/global`. `coordinator` says whether this daemon is the one
/// the other machines follow. `If-None-Match` with the version answers 304.
pub async fn get_global(State(svc): State<AppState>, headers: HeaderMap) -> Response {
    let store = svc.store.clone();
    let known: Option<i64> = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim_matches('"').parse().ok());
    let res = tokio::task::spawn_blocking(move || {
        if known.is_some() && known == Some(current_version(&store)?) {
            return Ok(None);
        }
        bundle(&store).map(Some)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r: Result<_, Failure>| r.map_err(|e| e.to_string()));
    match res {
        Ok(None) => StatusCode::NOT_MODIFIED.into_response(),
        Ok(Some(mut b)) => {
            b["coordinator"] = is_self(std::env::var("HIVED_COORDINATOR").ok().as_deref()).into();
            let etag = format!("\"{}\"", b["version"]);
            ([(header::ETAG, etag)], Json(b)).into_response()
        }
        Err(msg) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": msg })),
        )
            .into_response(),
    }
}

/// Which writes to a route change global config.
#[derive(Clone, Copy)]
enum Global {
    All,
    /// Not a loop tied to one session.
    Loop,
    /// As `Loop`; a loop that paused itself on this machine resumes here.
    Resume,
    /// Only the scope `global`.
    Rule,
    Learning,
    /// A lesson made from a proposal, when it is global.
    Proposal,
}

/// The routes that write what the bundle carries.
const GLOBAL_WRITES: &[(&str, &str, Global)] = &[
    ("POST", "/api/snippets", Global::All),
    ("PUT", "/api/snippets/{id}", Global::All),
    ("DELETE", "/api/snippets/{id}", Global::All),
    ("POST", "/api/snippets/import", Global::All),
    ("POST", "/api/loops", Global::Loop),
    ("PUT", "/api/loops/{id}", Global::Loop),
    ("DELETE", "/api/loops/{id}", Global::Loop),
    ("POST", "/api/loops/{id}/pause", Global::Loop),
    ("POST", "/api/loops/{id}/resume", Global::Resume),
    ("PUT", "/api/permissions", Global::Rule),
    ("POST", "/api/mcp/servers", Global::All),
    ("PUT", "/api/mcp/servers/{id}", Global::All),
    ("DELETE", "/api/mcp/servers/{id}", Global::All),
    ("PUT", "/api/mcp/servers/{id}/tools/{tool}", Global::All),
    ("POST", "/api/mcp/import", Global::All),
    ("PUT", "/api/policy/roles/{role}", Global::All),
    ("PUT", "/api/settings/notifications", Global::All),
    ("PUT", "/api/settings/context", Global::All),
    ("PUT", "/api/director", Global::All),
    ("POST", "/api/director/mode", Global::All),
    ("POST", "/api/director/learnings", Global::Learning),
    ("PUT", "/api/director/learnings/{id}", Global::Learning),
    ("DELETE", "/api/director/learnings/{id}", Global::Learning),
    ("POST", "/api/director/proposals/{id}/{action}", Global::Proposal),
    ("POST", "/api/director/instructions", Global::All),
    ("POST", "/api/director/instructions/rollback/{v}", Global::All),
];

impl Global {
    /// Whether this write reads or leaves a global row. A bad body or an
    /// unknown id is not one: the handler answers it.
    fn hit(self, store: &Store, id: Option<&str>, action: Option<&str>, body: &[u8]) -> bool {
        let scope_is_global = || {
            serde_json::from_slice::<Value>(body).is_ok_and(|b| b["scope"] == "global")
        };
        match self {
            Global::All => true,
            Global::Rule => scope_is_global(),
            Global::Learning => match id.map(|id| learnings::get_learning(store, id)) {
                Some(Ok(l)) if l.scope == "global" => true,
                Some(Err(learnings::LearningError::Store(_))) => true,
                _ => scope_is_global(),
            },
            Global::Proposal if !matches!(action, Some("approve" | "correct")) => false,
            Global::Proposal => match proposals::list_open(store) {
                Ok(open) => open.iter().find(|p| Some(p.id.as_str()) == id).is_some_and(|p| {
                    let body: Value = serde_json::from_slice(body).unwrap_or_default();
                    body["scope"].as_str().unwrap_or(&p.scope) == "global"
                }),
                Err(_) => true,
            },
            Global::Loop | Global::Resume => {
                let row = match id.map(|id| store.get_loop(id)) {
                    Some(Ok(None)) => return false,
                    Some(Err(_)) => return true,
                    Some(Ok(Some(l))) => Some(l),
                    None => None,
                };
                if row.as_ref().is_some_and(is_global) {
                    let paused_here = row.is_some_and(|l| l.paused_reason.is_some());
                    return !(matches!(self, Global::Resume) && paused_here);
                }
                // The loop as the body leaves it.
                let Ok(spec) = serde_json::from_slice::<LoopSpec>(body) else {
                    return false;
                };
                let interval = spec.interval_secs.map(|secs| Trigger::Interval { secs });
                let (target, trigger) = row.map(|l| (l.target, l.trigger)).unzip();
                !session_bound(
                    spec.target.or(target.flatten()).as_ref(),
                    spec.trigger.or(interval).or(trigger).as_ref(),
                )
            }
        }
    }
}

/// Middleware: on a member, a write to global config answers 409 with the
/// coordinator to send it to (M6-R105).
pub async fn refuse_global_writes(
    State(svc): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.extract_parts::<MatchedPath>().await;
    let rule = path.ok().and_then(|p| {
        let mut rules = GLOBAL_WRITES.iter();
        rules.find(|(m, route, _)| *m == req.method().as_str() && *route == p.as_str())
    });
    let Some((_, _, global)) = rule else {
        return next.run(req).await;
    };
    let url = match sync::coordinator_url(&svc.store) {
        Ok(Some(url)) => url,
        Ok(None) => return next.run(req).await,
        Err(e) => {
            let body = Json(json!({ "error": e.to_string() }));
            return (StatusCode::INTERNAL_SERVER_ERROR, body).into_response();
        }
    };
    let (mut parts, body) = req.into_parts();
    let Ok(body) = to_bytes(body, 2 * 1024 * 1024).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let params = parts.extract::<RawPathParams>().await.ok();
    let mut params = params.iter().flat_map(|p| p.iter()).map(|p| p.1);
    let (id, action) = (params.next(), params.next());
    if global.hit(&svc.store, id, action, &body) {
        let error = format!("global settings are edited on the coordinator, {url}");
        let body = Json(json!({ "error": error, "coordinator_url": url }));
        return (StatusCode::CONFLICT, body).into_response();
    }
    next.run(Request::from_parts(parts, Body::from(body))).await
}
