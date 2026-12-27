//! codex, pi and agy read MCP servers from their own config file only. Hive keeps its
//! servers there as entries marked "managed by hive" (M6-R29) and leaves every other
//! byte alone. `tests/fixtures/mcp_cfg/README.md` has the formats.

use super::adapters::{McpLaunch, TurnCtx, filled};
use super::{Server, Transport};
use crate::events::EventHub;
use crate::store::{SessionRole, Store};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::ops::Range;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast::error::RecvError;

const MARK: &str = "managed by hive";
/// The marker field of a JSON entry; pi and agy keep fields they do not know.
const FIELD: &str = "_hive";

/// The config file of each CLI.
#[derive(Debug, Clone)]
pub struct CliFiles {
    codex: PathBuf,
    pi: PathBuf,
    agy: PathBuf,
    agy_settings: PathBuf,
}

impl CliFiles {
    /// The default places under a home directory.
    pub fn under(home: &Path) -> Self {
        // The agy snap has a home of its own.
        let snap = home.join("snap/antigravity-cli");
        let agy = if snap.is_dir() {
            snap.join("common")
        } else {
            home.into()
        };
        Self {
            codex: home.join(".codex/config.toml"),
            pi: home.join(".pi/agent/mcp.json"),
            agy: agy.join(".gemini/config/mcp_config.json"),
            agy_settings: agy.join(".gemini/antigravity-cli/settings.json"),
        }
    }

    /// The places the CLIs use when this process starts them.
    pub fn from_env() -> Option<Self> {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
        let mut files = Self::under(Path::new(&var("HOME")?));
        if let Some(d) = var("CODEX_HOME") {
            files.codex = Path::new(&d).join("config.toml");
        }
        if let Some(d) = var("PI_CODING_AGENT_DIR") {
            files.pi = Path::new(&d).join("mcp.json");
        }
        Some(files)
    }

    fn of(&self, cli: &str) -> Option<&Path> {
        match cli {
            "codex" => Some(&self.codex),
            "pi" => Some(&self.pi),
            "agy" => Some(&self.agy),
            _ => None,
        }
    }
}

/// Only the daemon sets this: a test or a tool that runs a turn never writes to the
/// user's real config.
static FILES: Mutex<Option<CliFiles>> = Mutex::new(None);

pub fn set_files(files: Option<CliFiles>) {
    *FILES.lock().unwrap_or_else(|e| e.into_inner()) = files;
}

/// Turns on the managed entries and rewrites them on every `mcp_changed`.
pub fn spawn(store: Arc<Store>, events: Arc<EventHub>, files: CliFiles) {
    set_files(Some(files));
    let (_, _, mut rx) = events.subscribe(None, None);
    drop(events);
    std::thread::spawn(move || {
        loop {
            match rx.blocking_recv() {
                Ok((_, text)) if !text.contains("\"mcp_changed\"") => {}
                Ok(_) | Err(RecvError::Lagged(_)) => sync_all(&store),
                Err(RecvError::Closed) => return,
            }
        }
    });
}

fn sync_all(store: &Store) {
    let machine = hive_core::hostname();
    for cli in ["codex", "pi", "agy"] {
        let ctx = TurnCtx {
            cli,
            session: "",
            machine: &machine,
            role: SessionRole::Chat,
            mode: "",
        };
        if let Err(e) = super::adapters::prepare_turn(store, &ctx) {
            eprintln!("hived: MCP config: {e}");
        }
    }
}

/// Brings the CLI's file up to date and returns the flags and env of one turn. `None`
/// when this is no chat turn of such a CLI, or the daemon has not set the files.
pub(super) fn prepare(
    store: &Store,
    ctx: &TurnCtx,
    servers: &[Server],
) -> Result<Option<McpLaunch>, String> {
    // Held while writing, so a turn and the listener never mix their versions.
    let files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let Some((files, path)) = files.as_ref().and_then(|f| Some((f, f.of(ctx.cli)?))) else {
        return Ok(None);
    };
    if ctx.role != SessionRole::Chat {
        return Ok(None);
    }
    let fail = |e: String| format!("{}: {e}", path.display());
    let old = match std::fs::read_to_string(path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(fail(e.to_string())),
    };
    let text = old.as_deref().unwrap_or_default();
    let toml = ctx.cli == "codex";
    // Without servers and without entries of Hive there is nothing to do or to check.
    if servers.is_empty() && !text.contains(MARK) {
        return Ok(Some(McpLaunch::default()));
    }
    let (rest, names) = if toml {
        toml_rest(text)
    } else {
        json_rest(text)
    }
    .map_err(fail)?;
    // pi counts names that differ only in - and _ as one.
    let norm = |n: &str| match ctx.cli {
        "pi" => n.replace('-', "_"),
        _ => n.to_string(),
    };
    let mut taken: HashSet<String> = names.iter().map(|n| norm(n)).collect();

    let mut out = McpLaunch::default();
    let mut entries = Vec::new();
    let mut written = Vec::new();
    for s in servers {
        let values = store
            .mcp_secret_values(&s.id)
            .map_err(|e| format!("{e:?}"))?;
        let name = &s.def.name;
        let entry = if taken.contains(&norm(name)) {
            None
        } else {
            entry(ctx.cli, s, &values, &mut out.env)
        };
        match entry {
            Some(e) => {
                taken.insert(norm(name));
                entries.push((name.as_str(), e));
                written.push(s);
            }
            None => out.unsupported.push(format!("mcp__{name}")),
        }
    }
    let new = if !toml {
        json_with(rest, &entries).map_err(fail)?
    } else if let Ok(text) = toml_with(&rest, &entries) {
        text
    } else {
        // For example `mcp_servers = {}` in the user's part allows no table after it.
        let all = servers.iter().map(|s| format!("mcp__{}", s.def.name));
        out.unsupported = all.collect();
        out.env.clear();
        written.clear();
        rest
    };
    if old.as_ref() != Some(&new) {
        replace(path, &new).map_err(|e| fail(e.to_string()))?;
    }
    let off = denied(store, ctx)?;
    if off {
        out.env.clear();
    }
    rules(ctx, &written, files, off, &mut out)?;
    out.unsupported.sort();
    if !written.is_empty() {
        out.enforced.push("mcp".into());
    }
    Ok(Some(out))
}

/// Disables every registered MCP server via CLI flags without reading secrets or touching files.
pub(super) fn deny_all(store: &Store, ctx: &TurnCtx) -> Result<Option<McpLaunch>, String> {
    if !matches!(ctx.cli, "codex" | "pi" | "agy") {
        return Ok(None);
    }
    let servers = store.list_mcp_servers().map_err(|e| format!("{e:?}"))?;
    let refs: Vec<&Server> = servers.iter().collect();
    let mut out = McpLaunch::default();
    if ctx.cli == "pi" && refs.is_empty() {
        out.args.push("--no-mcp".into());
    }
    let files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let dummy = CliFiles::under(Path::new("/nonexistent"));
    rules(ctx, &refs, files.as_ref().unwrap_or(&dummy), true, &mut out)?;
    out.enforced.push("mcp".into());
    Ok(Some(out))
}

/// Whether the session denies the whole `mcp` category. The file serves every session,
/// so the deny goes in the flags of the turn (M6-R63).
fn denied(store: &Store, ctx: &TurnCtx) -> Result<bool, String> {
    let session = store.get_session(ctx.session);
    let Some(session) = session.map_err(|e| format!("{e:?}"))? else {
        return Ok(false);
    };
    let all = store.resolve_permissions(&session, ctx.machine);
    let all = all.map_err(|e| format!("permission rules unreadable: {e:?}"))?;
    Ok(all.get("mcp").is_some_and(|e| e.value == "deny"))
}

/// Whether an env key would change the CLI's own process, not only its MCP server.
fn steers_the_cli(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    let names = ["PATH", "HOME", "SHELL", "USER", "TMPDIR", "OPENAI_BASE_URL"];
    let starts = ["LD_", "XDG_", "NODE_", "CODEX_"];
    names.contains(&key.as_str())
        || starts.iter().any(|p| key.starts_with(p))
        || key.ends_with("_PROXY")
}

/// One server in the CLI's format, as a JSON object. What the CLI can read from its
/// process env goes to `env`. `None` when the CLI cannot run this server.
fn entry(
    cli: &str,
    s: &Server,
    values: &BTreeMap<String, String>,
    env: &mut BTreeMap<String, String>,
) -> Option<Map<String, Value>> {
    let def = &s.def;
    let mut e = Map::new();
    if cli != "codex" {
        e.insert(FIELD.into(), json!(MARK));
    }
    // A variable of this server only.
    let id = s.id.replace('-', "");
    let mut own_var = |i: usize, v: &String| {
        let var = format!("HIVE_MCP_{id}_{i}");
        env.insert(var.clone(), v.clone());
        var
    };
    match def.transport {
        // None of the three speaks SSE.
        Transport::Sse => return None,
        Transport::Stdio => {
            let values = filled(def, &def.env_keys, values);
            e.insert("command".into(), json!(def.command));
            e.insert("args".into(), json!(def.args));
            if cli == "pi" {
                let refs = values.iter().enumerate();
                let refs = refs.map(|(i, (k, v))| (k.clone(), format!("${{{}}}", own_var(i, v))));
                e.insert("env".into(), json!(refs.collect::<BTreeMap<_, _>>()));
            } else {
                // codex passes a variable on by its name and agy passes its whole env on, so
                // a name can have one value only.
                let clash = |(k, v): (&String, &String)| {
                    k.contains(['=', '\0'])
                        || steers_the_cli(k)
                        || env.get(k).is_some_and(|x| x != v)
                };
                if values.iter().any(clash) {
                    return None;
                }
                if cli == "codex" {
                    e.insert("env_vars".into(), json!(values.keys().collect::<Vec<_>>()));
                }
                env.extend(values);
            }
        }
        Transport::Http => {
            let values = filled(def, &def.header_keys, values);
            e.insert("url".into(), json!(def.url));
            let refs = values.iter().enumerate();
            match cli {
                "codex" => {
                    let refs = refs.map(|(i, (k, v))| (k.clone(), own_var(i, v)));
                    let refs = refs.collect::<BTreeMap<_, _>>();
                    e.insert("env_http_headers".into(), json!(refs));
                }
                "pi" => {
                    let refs =
                        refs.map(|(i, (k, v))| (k.clone(), format!("${{{}}}", own_var(i, v))));
                    e.insert("headers".into(), json!(refs.collect::<BTreeMap<_, _>>()));
                }
                // agy expands nothing in its file.
                _ => {
                    e.insert("headers".into(), json!(values));
                }
            }
        }
    }
    let denied = tools(s, "deny");
    match cli {
        "codex" => e.insert("disabled_tools".into(), json!(denied)),
        // pi keeps only its last --exclude-tools, which cli_perms may need (M6-R62).
        "pi" => {
            let hidden = denied.iter().map(|t| (*t, "hidden"));
            e.insert(
                "toolExposure".into(),
                json!(hidden.collect::<BTreeMap<_, _>>()),
            )
        }
        _ => e.insert("disabledTools".into(), json!(denied)),
    };
    let empty = |v: &Value| *v == json!([]) || *v == json!({});
    e.retain(|_, v| !empty(v));
    Some(e)
}

fn tools<'a>(s: &'a Server, rule: &str) -> Vec<&'a str> {
    let of = s.tools.iter().filter(|(_, v)| *v == rule);
    of.map(|(t, _)| t.as_str()).collect()
}

/// The flags for allow and ask rules, and agy's denies; with `off`, the flags that keep
/// each server out. No CLI here can put an ask in front of the user, so each ask is listed.
fn rules(
    ctx: &TurnCtx,
    servers: &[&Server],
    files: &CliFiles,
    off: bool,
    out: &mut McpLaunch,
) -> Result<(), String> {
    let (mut deny, mut allow) = (Vec::new(), Vec::new());
    if off && ctx.cli == "pi" && !servers.is_empty() {
        out.args.push("--no-mcp".into());
    }
    for s in servers {
        let name = &s.def.name;
        if off {
            if ctx.cli == "codex" {
                let set = format!("mcp_servers.{name}.enabled=false");
                out.args.extend(["-c".into(), set]);
            }
            continue;
        }
        let asks = tools(s, "ask");
        // Plan stays read-only (M6-R56); agy Ask falls back to Plan (M6-R198).
        let allows = match (ctx.cli, ctx.mode) {
            (_, "plan") | ("agy", "ask") => vec![],
            _ => tools(s, "allow"),
        };
        if ctx.cli == "codex" {
            let allows = allows.iter().map(|t| (t, "approve"));
            // `codex exec` cancels a call that needs a prompt.
            for (t, v) in allows.chain(asks.iter().map(|t| (t, "prompt"))) {
                let set = format!("mcp_servers.{name}.tools.{t}.approval_mode=\"{v}\"");
                out.args.extend(["-c".into(), set]);
            }
        } else if ctx.cli == "agy" {
            let id = |t: &&str| format!("mcp({name}/{t})");
            deny.extend(tools(s, "deny").iter().map(id));
            allow.extend(allows.iter().map(id));
        }
        let asks = asks.iter().map(|t| format!("mcp__{name}__{t}"));
        out.unsupported.extend(asks);
    }
    let mut lists = Map::new();
    for (key, ours) in [("deny", deny), ("allow", allow)] {
        if !ours.is_empty() {
            // The flag replaces the user's own list, so theirs goes first in ours.
            let mut all = agy_permissions(&files.agy_settings, key)?;
            all.extend(ours.into_iter().map(Value::String));
            lists.insert(key.into(), Value::Array(all));
        }
    }
    if !lists.is_empty() {
        let settings = json!({ "permissions": lists });
        out.args.push(format!("--settings={settings}"));
    }
    Ok(())
}

/// The user's own agy deny rules; none before the daemon has set the files.
pub(crate) fn saved_agy_denies() -> Result<Vec<Value>, String> {
    let files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let files = files.as_ref();
    let saved = files.map_or(Ok(vec![]), |f| agy_permissions(&f.agy_settings, "deny"));
    saved.map_err(|e| {
        format!("Hive cannot read your deny rules in agy's settings. Fix the file. {e}")
    })
}

fn agy_permissions(path: &Path, key: &str) -> Result<Vec<Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        r => r.map_err(|e| format!("{}: {e}", path.display()))?,
    };
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let bad = |what: &str| format!("{}: {what}", path.display());
    let root = v.as_object().ok_or_else(|| bad("expected a JSON object"))?;
    let Some(perms) = root.get("permissions").filter(|p| !p.is_null()) else {
        return Ok(vec![]);
    };
    let perms = perms
        .as_object()
        .ok_or_else(|| bad("permissions must be an object"))?;
    let Some(list) = perms.get(key).filter(|l| !l.is_null()) else {
        return Ok(vec![]);
    };
    list.as_array()
        .cloned()
        .ok_or_else(|| bad(&format!("permissions.{key} must be a list")))
}

// --- codex: TOML ------------------------------------------------------------------

type Entries<'a> = [(&'a str, Map<String, Value>)];

/// The text without Hive's tables, and the server names that are left. codex may put its
/// own tables between or behind Hive's, so each header has the mark and nothing marks an end.
fn toml_rest(text: &str) -> Result<(String, HashSet<String>), String> {
    // Spaces around the parts of a header mean nothing in TOML.
    let head = |line: &str| line.split_whitespace().collect::<String>();
    let table = |line: &str| -> Option<String> {
        let head = head(line);
        let name = head.strip_prefix("[mcp_servers.")?;
        Some(name[..name.find(['.', ']'])?].to_string())
    };
    let mark = head(&format!("] # {MARK}"));
    let marked = |l: &&str| head(l).ends_with(&mark);
    let ours: HashSet<String> = text.lines().filter(marked).filter_map(table).collect();
    let mut rest = String::new();
    let mut skip = false;
    for line in text.split_inclusive('\n') {
        let start = line.trim_start();
        if start.starts_with('[') {
            // With Hive's server go the subtables that codex added to it.
            skip = table(line).is_some_and(|n| ours.contains(&n));
        }
        // Blank lines and comments are never Hive's.
        if !skip || start.is_empty() || start.starts_with('#') {
            rest.push_str(line);
        }
    }
    let doc: toml::Table = rest.parse().map_err(|e| format!("{e}"))?;
    let servers = doc.get("mcp_servers").and_then(|v| v.as_table());
    let names = servers.map(|t| t.keys().cloned().collect());
    Ok((rest, names.unwrap_or_default()))
}

fn toml_with(rest: &str, entries: &Entries) -> Result<String, String> {
    let mut text = rest.to_string();
    if !entries.is_empty() && !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for (name, e) in entries {
        text.push_str(&format!("[mcp_servers.{name}] # {MARK}\n"));
        for (k, v) in e {
            // A JSON string, or an array of them, is TOML too.
            let v = match v.as_object() {
                Some(o) => {
                    let pairs = o.iter().map(|(k, v)| format!("{} = {v}", json!(k)));
                    format!("{{{}}}", pairs.collect::<Vec<_>>().join(", "))
                }
                None => v.to_string(),
            };
            text.push_str(&format!("{k} = {v}\n"));
        }
    }
    text.parse::<toml::Table>().map_err(|e| format!("{e}"))?;
    Ok(text)
}

// --- pi and agy: JSON -------------------------------------------------------------

/// The members of the JSON object at `at`: each name with the place of its value.
fn members(text: &str, at: &Range<usize>) -> Result<Vec<(String, Range<usize>)>, String> {
    let map: HashMap<String, &RawValue> =
        serde_json::from_str(&text[at.clone()]).map_err(|e| e.to_string())?;
    let place = |v: &RawValue| {
        let start = v.get().as_ptr() as usize - text.as_ptr() as usize;
        start..start + v.get().len()
    };
    let mut all: Vec<_> = map.into_iter().map(|(k, v)| (k, place(v))).collect();
    all.sort_by_key(|(_, r)| r.start);
    Ok(all)
}

/// The place of the `mcpServers` object, if the file has one.
fn servers_at(text: &str) -> Result<Option<Range<usize>>, String> {
    let root = members(text, &(0..text.len()))?;
    let found = root.into_iter().find(|(k, _)| k == "mcpServers");
    Ok(found.map(|(_, r)| r))
}

/// The text without Hive's entries, and the server names that are left.
fn json_rest(text: &str) -> Result<(String, HashSet<String>), String> {
    let mut text = match text.trim() {
        "" => "{\n  \"mcpServers\": {\n  }\n}\n".to_string(),
        _ => text.to_string(),
    };
    loop {
        let Some(at) = servers_at(&text)? else {
            return Ok((text, HashSet::new()));
        };
        let all = members(&text, &at)?;
        let ours = |r: &Range<usize>| {
            let v: Option<Value> = serde_json::from_str(&text[r.clone()]).ok();
            v.is_some_and(|v| v[FIELD] == MARK)
        };
        let Some(i) = all.iter().position(|(_, r)| ours(r)) else {
            return Ok((text, all.into_iter().map(|(k, _)| k).collect()));
        };
        // One comma goes with the entry: the one before it, or for the first the one after.
        let mut cut = at.start + 1..all[i].1.end;
        if i > 0 {
            cut.start = all[i - 1].1.end;
        } else if all.len() > 1 {
            cut.end += text[cut.end..].find(',').map_or(0, |c| c + 1);
        }
        text.replace_range(cut, "");
    }
}

fn json_with(mut text: String, entries: &Entries) -> Result<String, String> {
    if entries.is_empty() {
        return Ok(text);
    }
    let comma = |any: bool| if any { "," } else { "" };
    if servers_at(&text)?.is_none() {
        let any = !members(&text, &(0..text.len()))?.is_empty();
        let open = text.find('{').ok_or("no JSON object")? + 1;
        text.insert_str(open, &format!("\n  \"mcpServers\": {{}}{}", comma(any)));
    }
    let at = servers_at(&text)?.ok_or("no mcpServers")?;
    let any = !members(&text, &at)?.is_empty();
    let lines = entries
        .iter()
        .map(|(name, e)| format!("\n    \"{name}\": {}", json!(e)));
    let block = lines.collect::<Vec<_>>().join(",") + comma(any);
    text.insert_str(at.start + 1, &block);
    Ok(text)
}

// --- The file ---------------------------------------------------------------------

/// Replaces the file in one step and keeps its mode; a new file is private. A symlink
/// stays, its target is replaced.
fn replace(path: &Path, body: &str) -> std::io::Result<()> {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = path.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".hive-mcp-{}.tmp", uuid::Uuid::new_v4()));
    let mut open = std::fs::OpenOptions::new();
    let mut f = open.write(true).create_new(true).mode(0o600).open(&tmp)?;
    let written = (|| {
        f.write_all(body.as_bytes())?;
        if let Ok(old) = std::fs::metadata(&path) {
            f.set_permissions(old.permissions())?;
        }
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}
