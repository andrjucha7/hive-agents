//! The standard `{"mcpServers": {...}}` file, both ways. Export never carries
//! login data: env and header values are `""`, oauth servers carry none
//! (M6-R31, M6-R33). Import never connects to anything.

use super::{
    Auth, Availability, McpError, ServerInput, Transport, changed, check_rule, tag, validate,
};
use crate::server::AppState;
use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

type Res<T> = Result<T, McpError>;

fn blank(keys: &[String]) -> Value {
    Value::Object(keys.iter().map(|k| (k.clone(), json!(""))).collect())
}

pub async fn export(State(svc): State<AppState>) -> Res<Json<Value>> {
    let mut out = Map::new();
    for s in svc.store.list_mcp_servers()? {
        let ServerInput {
            name,
            transport,
            command,
            args,
            url,
            env_keys,
            header_keys,
            auth,
            enabled,
            availability,
        } = s.def;
        let mut e = Map::new();
        match transport {
            Transport::Stdio => {
                e.insert("command".into(), json!(command));
                e.insert("args".into(), json!(args));
            }
            _ => {
                e.insert("type".into(), json!(tag(&transport)));
                e.insert("url".into(), json!(url));
            }
        }
        if auth != Auth::Oauth {
            if !env_keys.is_empty() {
                e.insert("env".into(), blank(&env_keys));
            }
            if !header_keys.is_empty() {
                e.insert("headers".into(), blank(&header_keys));
            }
        }
        let hive = json!({ "auth": auth, "enabled": enabled, "availability": availability, "tools": s.tools });
        e.insert("hive".into(), hive);
        out.insert(name, Value::Object(e));
    }
    Ok(Json(json!({ "mcpServers": out })))
}

/// The entries of a standard file, a claude-style file (with `projects`) or one server.
fn entries(body: &Value) -> Res<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    let mut add = |servers: Option<&Value>| {
        for (name, v) in servers.and_then(Value::as_object).into_iter().flatten() {
            out.entry(name.clone()).or_insert_with(|| v.clone());
        }
    };
    add(body.get("mcpServers"));
    for p in body
        .get("projects")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        add(p.1.get("mcpServers"));
    }
    if body.get("command").is_some() || body.get("url").is_some() {
        let name = body["name"]
            .as_str()
            .ok_or_else(|| McpError::Invalid("a single server needs a name".into()))?;
        out.insert(name.into(), body.clone());
    }
    if out.is_empty() {
        return Err(McpError::Invalid("no MCP servers found".into()));
    }
    Ok(out)
}

/// One entry of an imported file; `hive` holds the Hive fields of an export.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Entry {
    #[serde(rename = "type")]
    kind: Option<String>,
    command: Option<String>,
    args: Vec<String>,
    url: Option<String>,
    env: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    hive: Option<HiveFields>,
}

#[derive(Deserialize)]
struct HiveFields {
    auth: Option<Auth>,
    #[serde(default = "super::yes")]
    enabled: bool,
    #[serde(default)]
    availability: Availability,
    #[serde(default)]
    tools: BTreeMap<String, String>,
}

/// Creates or updates one server. Non-empty env and header values become Hive
/// secrets (M6-R31); empty ones leave what the update kept.
fn upsert(svc: &AppState, name: &str, v: Value) -> Res<bool> {
    let e: Entry = serde_json::from_value(v).map_err(|e| McpError::Invalid(e.to_string()))?;
    let transport = match e.kind.as_deref() {
        Some("http" | "streamable-http" | "streamableHttp") => Transport::Http,
        Some("sse") => Transport::Sse,
        Some("stdio") => Transport::Stdio,
        Some(t) => return Err(McpError::Invalid(format!("unknown type: {t}"))),
        None if e.url.is_some() => Transport::Http,
        None => Transport::Stdio,
    };
    let bearer = e
        .headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("authorization"));
    let auth = match () {
        _ if bearer => Auth::Bearer,
        _ if e.env.is_empty() => Auth::None,
        _ => Auth::Env,
    };
    let old = svc.store.find_mcp_server(name)?;
    let mut def = ServerInput {
        name: name.to_string(),
        transport,
        command: e.command,
        args: e.args,
        url: e.url,
        env_keys: e.env.keys().cloned().collect(),
        header_keys: e.headers.keys().cloned().collect(),
        auth,
        // A file without Hive fields keeps the Hive settings of a known server.
        ..old.as_ref().map(|o| o.def.clone()).unwrap_or_default()
    };
    // With a `hive` key, the file's tool rules replace the stored ones.
    let mut tools = None;
    if let Some(h) = e.hive {
        (def.enabled, def.availability) = (h.enabled, h.availability);
        tools = Some(h.tools);
        def.auth = h.auth.unwrap_or(def.auth);
    } else if auth == Auth::None && old.as_ref().is_some_and(|o| o.def.auth == Auth::Oauth) {
        // A plain file cannot show oauth: keep it.
        def.auth = Auth::Oauth;
    }
    // An oauth export carries no env or headers: keep the known keys and their values.
    let keyless = def.env_keys.is_empty() && def.header_keys.is_empty();
    if let Some(o) = old.as_ref().filter(|_| keyless && def.auth == Auth::Oauth) {
        (def.env_keys, def.header_keys) = (o.def.env_keys.clone(), o.def.header_keys.clone());
    }
    // Check every part before the first write, so a skipped entry stores nothing.
    validate(&def)?;
    for (tool, value) in tools.iter().flatten() {
        check_rule(tool, value)?;
    }
    let server = match &old {
        Some(o) => svc.store.update_mcp_server(&o.id, &def)?,
        None => svc.store.create_mcp_server(&def)?,
    };
    let given: BTreeMap<_, _> = (e.env.into_iter().chain(e.headers))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    let values: Vec<_> = server
        .def
        .keys()
        .filter_map(|k| given.get(k).map(|v| (k.clone(), Some(v.clone()))))
        .collect();
    svc.store.set_mcp_secrets(&server.id, &values)?;
    if let Some(tools) = tools {
        for gone in server.tools.keys().filter(|t| !tools.contains_key(*t)) {
            svc.store.set_mcp_tool_rule(&server.id, gone, None)?;
        }
        for (tool, value) in &tools {
            svc.store.set_mcp_tool_rule(&server.id, tool, Some(value))?;
        }
    }
    Ok(old.is_none())
}

/// Upserts each server by name and reports `{created, updated, skipped}`.
pub async fn import(State(svc): State<AppState>, Json(body): Json<Value>) -> Res<Json<Value>> {
    let (mut created, mut updated, mut skipped) = (vec![], vec![], vec![]);
    for (name, v) in entries(&body)? {
        match upsert(&svc, &name, v) {
            Ok(true) => created.push(name),
            Ok(false) => updated.push(name),
            Err(McpError::Invalid(reason) | McpError::Conflict(reason)) => {
                skipped.push(json!({ "name": name, "reason": reason }))
            }
            Err(e) => return Err(e),
        }
    }
    changed(&svc);
    Ok(Json(
        json!({ "created": created, "updated": updated, "skipped": skipped }),
    ))
}
