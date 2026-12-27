//! What one turn's CLI gets from the registry (M6 S6c). claude reads a config
//! file per turn, always in strict mode, so only Hive's servers load (M6-R29).

use super::{Auth, McpError, Server, ServerInput, Transport, containers, fits, tag};
use crate::store::{SessionRole, Store};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The turn that `prepare_turn` works for.
#[derive(Debug, Clone, Copy)]
pub struct TurnCtx<'a> {
    pub cli: &'a str,
    pub session: &'a str,
    pub machine: &'a str,
    pub role: SessionRole,
    /// The hive permission mode.
    pub mode: &'a str,
}

/// The extra launch flags of a turn, and whether its CLI applies the registry.
/// The config file exists until the last clone is dropped.
#[derive(Debug, Clone, Default)]
pub struct McpLaunch {
    pub args: Vec<String>,
    /// Stored values the CLI reads from its process env.
    pub env: BTreeMap<String, String>,
    pub enforced: Vec<String>,
    pub unsupported: Vec<String>,
    _file: Option<Arc<dyn Held>>,
}

/// A config file, on the host or in a container, that goes when it is dropped.
trait Held: std::fmt::Debug + Send + Sync {}
impl Held for ConfigFile {}
impl Held for containers::Pushed {}

/// Holds secrets: removed on drop, however the turn ends.
#[derive(Debug)]
struct ConfigFile(PathBuf);

impl Drop for ConfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl ConfigFile {
    fn write(path: PathBuf, body: &str) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            let mut b = std::fs::DirBuilder::new();
            b.recursive(true).mode(0o700).create(dir)?;
        }
        // A file left by a crash keeps its old mode, so it is never reused.
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut open = std::fs::OpenOptions::new();
        let mut f = open.write(true).create_new(true).mode(0o600).open(&path)?;
        let file = Self(path);
        f.write_all(body.as_bytes())?;
        Ok(file)
    }
}

impl Store {
    /// The rule for claude's tool id `mcp__<server>__<tool>`, if one is set. An id
    /// that fits two servers gets the strictest rule: allow < ask < deny.
    pub fn mcp_tool_rule(&self, id: &str) -> Result<Option<String>, McpError> {
        self.ensure_mcp_tables()?;
        Ok(self.with_conn(|c| {
            c.query_row(
                "SELECT MAX(r.value) FROM mcp_tool_rules r JOIN mcp_servers s ON s.id = r.server_id
                 WHERE 'mcp__' || s.name || '__' || r.tool = ?1",
                [id],
                |r| r.get(0),
            )
        })?)
    }
}

/// The flags and files for one turn. An error means the turn must not run: claude
/// without its strict config would load servers Hive does not know.
pub fn prepare_turn(store: &Store, ctx: &TurnCtx) -> Result<McpLaunch, String> {
    let mut servers = store.list_mcp_servers().map_err(|e| format!("{e:?}"))?;
    servers.retain(|s| {
        s.def.available(ctx.machine, ctx.role) && fits(&s.def.availability.clis, ctx.cli)
    });
    if let Some(launch) = super::adapters_cfg::prepare(store, ctx, &servers)? {
        return Ok(launch);
    }
    if ctx.cli != "claude" || (ctx.role != SessionRole::Chat && !containers::enabled()) {
        let unsupported = if servers.is_empty() {
            vec![]
        } else {
            vec!["mcp".into()]
        };
        return Ok(McpLaunch {
            unsupported,
            ..McpLaunch::default()
        });
    }
    claude(store, ctx, &servers)
}

/// Empty MCP config for the hidden Director session: no servers load and no secrets are read.
pub fn prepare_no_mcp(store: &Store, ctx: &TurnCtx) -> Result<McpLaunch, String> {
    if let Some(launch) = super::adapters_cfg::deny_all(store, ctx)? {
        return Ok(launch);
    }
    if ctx.cli == "claude" {
        return claude(store, ctx, &[]);
    }
    Ok(McpLaunch::default())
}

fn claude(store: &Store, ctx: &TurnCtx, servers: &[Server]) -> Result<McpLaunch, String> {
    let mut entries = Map::new();
    for s in servers {
        let secrets = store
            .mcp_secret_values(&s.id)
            .map_err(|e| format!("{e:?}"))?;
        entries.insert(s.def.name.clone(), claude_entry(&s.def, &secrets));
    }
    let safe = |c: char| {
        if c.is_ascii_alphanumeric() || c == '-' {
            c
        } else {
            '_'
        }
    };
    let id: String = ctx.session.chars().map(safe).collect();
    let name = format!("claude-{id}.json");
    let body = json!({ "mcpServers": entries }).to_string();
    // A role session's CLI runs in a container and cannot read a host file.
    let (path, file): (_, Arc<dyn Held>) = if ctx.role == SessionRole::Chat {
        let file = ConfigFile::write(config_dir(store).join(name), &body)
            .map_err(|e| format!("cannot write: {e}"))?;
        (file.0.display().to_string(), Arc::new(file))
    } else {
        let file = containers::push(store, ctx, &name, &body)?;
        (file.path.clone(), Arc::new(file))
    };

    let mut args = vec![
        "--mcp-config".to_string(),
        path,
        "--strict-mcp-config".to_string(),
    ];
    // The hub's own lookup keeps an ambiguous id on its strictest rule here too.
    let (mut deny, mut allow, mut ask) = (Vec::new(), Vec::new(), Vec::new());
    // Plan stays read-only, so no allow holds there (M6-R56). Each server asks as a
    // whole: claude would run a tool that its server calls read-only without asking.
    let plan = ctx.mode == "plan";
    for s in servers {
        if plan {
            ask.push(format!("mcp__{}__*", s.def.name));
        }
        for tool in s.tools.keys() {
            let id = format!("mcp__{}__{tool}", s.def.name);
            let rule = store.mcp_tool_rule(&id).map_err(|e| format!("{e:?}"))?;
            match rule.as_deref() {
                Some("deny") => deny.push(id),
                _ if plan => {}
                Some("allow") => allow.push(id),
                Some(_) => ask.push(id),
                None => {}
            }
        }
    }
    for (flag, ids) in [("--disallowedTools", deny), ("--allowedTools", allow)] {
        if !ids.is_empty() {
            args.push(format!("{flag}={}", ids.join(",")));
        }
    }
    // An allow in claude's own settings would skip the hub; an ask rule beats it.
    if !ask.is_empty() {
        let rules = json!({"permissions": {"ask": ask}});
        args.push(format!("--settings={rules}"));
    }
    Ok(McpLaunch {
        args,
        env: BTreeMap::new(),
        enforced: vec!["mcp".into()],
        unsupported: vec![],
        _file: Some(file),
    })
}

/// `mcp/` next to the database; an in-memory store uses the temp directory.
fn config_dir(store: &Store) -> PathBuf {
    let db = store.with_conn(|c| Ok(c.path().map(PathBuf::from)));
    match db.ok().flatten().as_deref().and_then(Path::parent) {
        Some(dir) => dir.join("mcp"),
        None => std::env::temp_dir().join(format!("hived-mcp-{}", std::process::id())),
    }
}

/// The stored value of each key, ready to send; a key without one is left out.
pub(super) fn filled(
    def: &ServerInput,
    keys: &[String],
    secrets: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let pairs = keys.iter().filter_map(|k| {
        let v = secrets.get(k)?;
        let bearer = def.auth == Auth::Bearer && k.eq_ignore_ascii_case("authorization");
        match bearer && !v.starts_with("Bearer ") {
            true => Some((k.clone(), format!("Bearer {v}"))),
            false => Some((k.clone(), v.clone())),
        }
    });
    pairs.collect()
}

/// One entry of claude's `mcpServers`.
fn claude_entry(def: &ServerInput, secrets: &BTreeMap<String, String>) -> Value {
    match def.transport {
        Transport::Stdio => json!({"type": "stdio", "command": def.command, "args": def.args,
            "env": filled(def, &def.env_keys, secrets)}),
        _ => json!({"type": tag(&def.transport), "url": def.url,
            "headers": filled(def, &def.header_keys, secrets)}),
    }
}
