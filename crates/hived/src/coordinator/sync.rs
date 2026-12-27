//! The member side of the global config (M6 S12e): polls the coordinator's
//! bundle and keeps a copy in this daemon's own tables, so everything that
//! reads them works on, also while the coordinator is down.

use super::{Failure, SOURCES, ensure_lazy_tables, is_self, session_bound, snapshot, sync_token, text};
use crate::context::settings::ContextSettings;
use crate::director::config::DirectorConfig;
use crate::inbox::notify_prefs::NotifyPrefs;
use crate::loop_targets::Target;
use crate::loops::{LOOP_CLIS, NEVER, Trigger, next_run_at};
use crate::mcp::{self, ServerInput, registry, tag};
use crate::permissions;
use crate::policy::{ALLOWED_CLIS, RolePolicy};
use crate::server::AppState;
use crate::snippets::Snippet;
use crate::store::{Store, StoreResult, unix_now};
use crate::supervisor::Supervisor;
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

pub const POLL_INTERVAL: Duration = Duration::from_secs(60);
/// The longest wait between polls while the coordinator does not answer.
const MAX_DELAY: Duration = Duration::from_secs(15 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// The coordinator this daemon follows, and how it signs in there (M6-R104).
#[derive(Clone)]
pub struct Member {
    pub url: String,
    /// Sent as `Authorization: Bearer`.
    pub token: Option<String>,
    /// The Cloudflare Access service token: client id and secret.
    pub access: Option<(String, String)>,
}

/// https, or http to this machine: the token must not cross a network in the clear.
fn safe_url(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    if url.contains('#')
        || uri.query().is_some()
        || uri.authority().is_none_or(|a| a.as_str().contains('@'))
    {
        return false;
    }
    let host = uri.host().unwrap_or("").trim_matches(['[', ']']);
    let local = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    match uri.scheme_str() {
        Some("https") => !host.is_empty(),
        Some("http") => local,
        _ => false,
    }
}

impl Member {
    /// `HIVED_COORDINATOR=<url>` makes this daemon a member; unset or `self`
    /// does not.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        let var = |k| var(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let Some(url) = var("HIVED_COORDINATOR").filter(|v| !is_self(Some(v))) else {
            return Ok(None);
        };
        if !safe_url(&url) {
            return Err(format!("HIVED_COORDINATOR must be \"self\" or an https URL, not {url:?}"));
        }
        let access = match (var("CF_ACCESS_CLIENT_ID"), var("CF_ACCESS_CLIENT_SECRET")) {
            (Some(id), Some(secret)) => Some((id, secret)),
            (None, None) => None,
            _ => return Err("CF_ACCESS_CLIENT_ID and CF_ACCESS_CLIENT_SECRET must be set together".into()),
        };
        Ok(Some(Self {
            url: url.trim_end_matches('/').into(),
            token: var("HIVED_COORDINATOR_TOKEN"),
            access,
        }))
    }
}

/// Stored only on a member; it survives a restart.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    coordinator_url: String,
    version: Option<i64>,
    /// Unix seconds of the last poll that worked.
    synced_at: Option<i64>,
    /// Why the last poll failed.
    error: Option<String>,
}

fn load(c: &Connection) -> StoreResult<Option<Saved>> {
    let sql = "SELECT value FROM daemon_settings WHERE key = 'config_sync'";
    let raw: Option<String> = c.query_row(sql, [], |r| r.get(0)).optional()?;
    Ok(raw.map(|r| serde_json::from_str(&r).unwrap_or_default()))
}

fn save(c: &Connection, s: &Saved) -> StoreResult<()> {
    c.execute(
        "INSERT OR REPLACE INTO daemon_settings (key, value) VALUES ('config_sync', ?1)",
        [json!(s).to_string()],
    )?;
    Ok(())
}

/// The coordinator's URL on a member, else None.
pub(super) fn coordinator_url(store: &Store) -> StoreResult<Option<String>> {
    Ok(store.with_conn(load)?.map(|s| s.coordinator_url))
}

/// Records the role this daemon starts in. The cached rows stay.
pub fn configure(store: &Store, member: Option<&Member>) -> StoreResult<()> {
    store.with_conn(|c| {
        let Some(m) = member else {
            c.execute("DELETE FROM daemon_settings WHERE key = 'config_sync'", [])?;
            return Ok(());
        };
        let known = load(c)?.filter(|s| s.coordinator_url == m.url);
        let s = known.unwrap_or_else(|| Saved { coordinator_url: m.url.clone(), ..Saved::default() });
        save(c, &s)
    })
}

/// The bundle, typed: one that this daemon cannot read in full changes nothing.
#[derive(Deserialize)]
struct Bundle {
    version: i64,
    snippets: Vec<Snippet>,
    loops: Vec<LoopDef>,
    permission_rules: BTreeMap<String, String>,
    mcp_servers: Vec<McpDef>,
    role_policies: Vec<RolePolicy>,
    notify_prefs: NotifyPrefs,
    context_settings: ContextSettings,
    director: Director,
}

#[derive(Deserialize)]
struct LoopDef {
    id: String,
    name: String,
    machine: String,
    cli: String,
    prompt_or_cmd: String,
    trigger: Trigger,
    target: Option<Target>,
    timeout_secs: i64,
    max_retries: u32,
    daily_cap: u32,
    pause_after_failures: u32,
    enabled: bool,
    created_at: i64,
}

#[derive(Deserialize)]
struct McpDef {
    #[serde(flatten)]
    def: ServerInput,
    tools: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Director {
    config: DirectorConfig,
    learnings: Vec<Lesson>,
    /// Every saved version, newest first.
    instructions: Vec<InstructionsVersion>,
}

#[derive(Deserialize)]
struct InstructionsVersion {
    version: i64,
    text: String,
    learning_ids: Vec<String>,
    created_at: i64,
}

#[derive(Deserialize)]
struct Lesson {
    id: String,
    wording: String,
    meaning: String,
    auto: bool,
}

/// Checks every global entry before opening a transaction, so a bad bundle
/// changes nothing.
fn validate_bundle(b: &Bundle) -> Result<(), Failure> {
    let ok_cli = |c: &str| ALLOWED_CLIS.contains(&c);
    for s in &b.mcp_servers {
        mcp::validate(&s.def).map_err(text)?;
        for (tool, value) in &s.tools {
            mcp::check_rule(tool, value).map_err(text)?;
        }
    }
    for l in &b.loops {
        if session_bound(l.target.as_ref(), Some(&l.trigger)) {
            return Err("bundle carries a session-bound loop".into());
        }
        l.trigger.validate()?;
        let valid_cli = l.target.as_ref().is_some_and(Target::is_session)
            || LOOP_CLIS.contains(&l.cli.as_str());
        if l.name.trim().is_empty() || !valid_cli || l.timeout_secs < 1 {
            return Err(format!("invalid loop {:?}", l.name).into());
        }
    }
    for (cat, val) in &b.permission_rules {
        if !permissions::DEFAULTS.iter().any(|(c, _)| c == cat)
            || !permissions::VALUES.contains(&val.as_str())
        {
            return Err(format!("invalid permission rule {cat:?}={val:?}").into());
        }
    }
    if b.role_policies.iter().any(|p| p.updated_at != 0 && !ok_cli(&p.cli)) {
        return Err("invalid role policy cli".into());
    }
    b.notify_prefs.quiet_hours.validate()?;
    let d = &b.director.config;
    if !ok_cli(&d.cli)
        || d.fallback_cli.as_deref().is_some_and(|f| !ok_cli(f) || f == d.cli)
        || d.budget == 0
        || d.interval_min == 0
    {
        return Err("invalid director config".into());
    }
    // A version is never deleted, so the history counts down to 1 without a gap.
    let history = b.director.instructions.iter().rev();
    if (1..).zip(history).any(|(n, v)| v.version != n || v.text.trim().is_empty()) {
        return Err("invalid director instructions".into());
    }
    let (c, pct) = (&b.context_settings, 1..=100);
    if !pct.contains(&c.notify_pct) || !pct.contains(&c.compact_pct) || c.notify_pct >= c.compact_pct
    {
        return Err("invalid context settings".into());
    }
    Ok(())
}

/// Deletes the global rows of `table` whose id is not in `keep` and returns
/// the deleted ids.
fn prune<'a>(
    c: &Connection,
    table: &str,
    keep: impl Iterator<Item = &'a String>,
) -> StoreResult<Vec<String>> {
    let source = SOURCES.iter().find(|s| s.table == table);
    let global = source.map_or("0".into(), |s| s.rows.replace("@.", ""));
    c.prepare(&format!(
        "DELETE FROM {table} WHERE ({global}) AND id NOT IN (SELECT value FROM json_each(?1)) RETURNING id"
    ))?
    .query_map([json!(keep.collect::<Vec<_>>()).to_string()], |r| r.get(0))?
    .collect()
}

fn apply_snippets(c: &Connection, snippets: &[Snippet]) -> StoreResult<()> {
    // All of them first: a slash may have moved to another snippet.
    c.execute("DELETE FROM snippets", [])?;
    for s in snippets {
        c.execute(
            "INSERT INTO snippets (id, name, tags_json, content, created_at, updated_at, kind,
               folder, favorite, slash, shortcut, steps_json, variables_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                s.id, s.name, json!(s.tags).to_string(), s.content, s.created_at, s.updated_at,
                tag(&s.kind), s.folder, s.favorite, s.slash, s.shortcut,
                json!(s.steps).to_string(), json!(s.variables).to_string()
            ],
        )?;
    }
    Ok(())
}

/// Replaces the definitions and keeps the run state: history, counts, and a
/// pause after failures here. A new trigger starts the schedule fresh.
fn apply_loops(c: &Connection, loops: &[LoopDef]) -> StoreResult<Vec<String>> {
    let removed = prune(c, "loops", loops.iter().map(|l| &l.id))?;
    let now = unix_now();
    for l in loops {
        let sql = "SELECT target_json, trigger_json FROM loops WHERE id = ?1";
        let row: Option<(Option<String>, String)> = c
            .query_row(sql, [&l.id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (old_target, old) = row.map_or((None, None), |(t, tr)| {
            (
                t.and_then(|s| serde_json::from_str::<Target>(&s).ok()),
                serde_json::from_str::<Trigger>(&tr).ok(),
            )
        });
        if session_bound(old_target.as_ref(), old.as_ref()) {
            continue;
        }
        let secs = match l.trigger {
            Trigger::Interval { secs } | Trigger::Times { secs, .. } => secs,
            _ => 0,
        };
        // In the update, a column on the right is its value before the sync.
        c.execute(
            "INSERT INTO loops (id, name, machine, cli, prompt_or_cmd, interval_secs, trigger_json,
               target_json, timeout_secs, max_retries, daily_cap, pause_after_failures, enabled,
               status, next_run_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
               iif(?13, 'idle', 'paused'), 0, ?14, ?15)
             ON CONFLICT (id) DO UPDATE SET name = ?2, machine = ?3, cli = ?4, prompt_or_cmd = ?5,
               interval_secs = ?6, trigger_json = ?7, target_json = ?8, timeout_secs = ?9,
               max_retries = ?10, daily_cap = ?11, pause_after_failures = ?12, updated_at = ?15,
               target_session_id = iif(target_json IS ?8, target_session_id, NULL),
               enabled = ?13 AND paused_reason IS NULL,
               status = CASE WHEN NOT ?13 OR paused_reason IS NOT NULL THEN 'paused'
                             WHEN status = 'paused' THEN 'idle' ELSE status END,
               consecutive_failures = iif(?13, consecutive_failures, 0),
               paused_reason = iif(?13, paused_reason, NULL)",
            params![
                l.id, l.name, l.machine, l.cli, l.prompt_or_cmd, secs,
                json!(l.trigger).to_string(), l.target.as_ref().map(|t| json!(t).to_string()),
                l.timeout_secs, l.max_retries, l.daily_cap, l.pause_after_failures,
                l.enabled, l.created_at, now
            ],
        )?;
        if old.as_ref() != Some(&l.trigger) {
            c.execute(
                "UPDATE loops SET next_run_at = ?1, retry_attempt = 0,
                   trigger_from_run = (SELECT COALESCE(MAX(id), 0) FROM loop_runs)
                 WHERE id = ?2",
                params![next_run_at(&l.trigger, now, 0).unwrap_or(NEVER), l.id],
            )?;
        }
    }
    Ok(removed)
}

/// A server keeps its local row by name, so its stored values, tool list and
/// logs stay. `registry::write` drops values that no longer belong (M6-R77).
fn apply_mcp(c: &Connection, servers: &[McpDef]) -> StoreResult<()> {
    let mut have: HashMap<_, _> = registry::all(c)?
        .into_iter()
        .map(|s| (s.def.name.clone(), s))
        .collect();
    for s in servers {
        let old = have.remove(&s.def.name);
        if old
            .as_ref()
            .is_some_and(|o| o.def == s.def && o.tools == s.tools)
        {
            continue;
        }
        let id = old.map_or_else(|| uuid::Uuid::new_v4().to_string(), |o| o.id);
        registry::write(c, &id, &s.def)?;
        c.execute("DELETE FROM mcp_tool_rules WHERE server_id = ?1", [&id])?;
        for (tool, value) in &s.tools {
            c.execute(
                "INSERT INTO mcp_tool_rules (server_id, tool, value) VALUES (?1, ?2, ?3)",
                [&id, tool, value],
            )?;
        }
    }
    for gone in have.values() {
        c.execute("DELETE FROM mcp_servers WHERE id = ?1", [&gone.id])?;
    }
    Ok(())
}

fn apply_settings(c: &Connection, b: &Bundle) -> StoreResult<()> {
    let now = unix_now();
    c.execute("DELETE FROM permission_rules WHERE scope = 'global'", [])?;
    for (category, value) in &b.permission_rules {
        c.execute(
            "INSERT INTO permission_rules (scope, scope_id, category, value, updated_at)
             VALUES ('global', '', ?1, ?2, ?3)",
            params![category, value, now],
        )?;
    }
    c.execute("DELETE FROM role_policies", [])?;
    // updated_at == 0: never saved, so the built-in default holds here too.
    for p in b.role_policies.iter().filter(|p| p.updated_at != 0) {
        let g = &p.gates;
        c.execute(
            "INSERT INTO role_policies (role, cli, model, effort, allow_write, allow_send,
               allow_spend, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![p.role, p.cli, p.model, p.effort, g.allow_write, g.allow_send, g.allow_spend, p.updated_at],
        )?;
    }
    c.execute(
        "INSERT OR REPLACE INTO notify_prefs (id, json) VALUES (1, ?1)",
        [json!(b.notify_prefs).to_string()],
    )?;
    c.execute(
        "INSERT OR REPLACE INTO daemon_settings (key, value) VALUES ('context', ?1)",
        [json!(b.context_settings).to_string()],
    )?;
    c.execute(
        "UPDATE director_state SET config_json = ?1 WHERE id = 1",
        [json!(b.director.config).to_string()],
    )?;
    let lessons = &b.director.learnings;
    prune(c, "learnings", lessons.iter().map(|l| &l.id))?;
    for l in lessons {
        c.execute(
            "INSERT INTO learnings (id, source, wording, meaning, scope, auto, created_at, updated_at)
             VALUES (?1, 'manual', ?2, ?3, 'global', ?4, ?5, ?5)
             ON CONFLICT (id) DO UPDATE SET wording = ?2, meaning = ?3, auto = ?4
             WHERE learnings.scope = 'global'",
            params![l.id, l.wording, l.meaning, l.auto, now],
        )?;
    }
    c.execute("DELETE FROM director_instructions", [])?;
    for v in &b.director.instructions {
        c.execute(
            "INSERT INTO director_instructions (version, text, learning_ids, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![v.version, v.text, json!(v.learning_ids).to_string(), v.created_at],
        )?;
    }
    Ok(())
}

/// Asks for the bundle; None when the coordinator still has version `known`.
fn fetch(m: &Member, known: Option<i64>) -> Result<Option<Bundle>, Failure> {
    // No redirects: ureq would send the Access headers on to the new host.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();
    let mut req = agent.get(format!("{}/api/config/global", m.url));
    if let Some(t) = &m.token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
    if let Some((id, secret)) = &m.access {
        req = req
            .header("CF-Access-Client-Id", id)
            .header("CF-Access-Client-Secret", secret);
    }
    if let Some(v) = known {
        req = req.header("If-None-Match", format!("\"{v}\""));
    }
    let mut resp = req.call()?;
    match resp.status().as_u16() {
        200 => {}
        304 if known.is_some() => return Ok(None),
        401 if m.token.as_deref().is_some_and(|t| t.starts_with(sync_token::PREFIX)) => {
            let body = resp.body_mut().with_config().limit(4096).read_to_string().ok();
            let refused = body
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .is_some_and(|v| v["error"] == sync_token::REFUSED_ERROR);
            if refused {
                return Err("the coordinator refused the sync key".into());
            }
            return Err("the coordinator answered 401".into());
        }
        code => return Err(format!("the coordinator answered {code}").into()),
    }
    let body = resp.body_mut().read_to_string()?;
    let b: Bundle = serde_json::from_str(&body)
        .map_err(|e| format!("the coordinator's answer is not a bundle: {e}"))?;
    Ok(Some(b).filter(|b| Some(b.version) != known))
}

fn sync(sup: &Supervisor, m: &Member, known: Option<i64>) -> Result<i64, Failure> {
    let store = &sup.store;
    let bundle = fetch(m, known)?;
    let version = bundle.as_ref().map(|b| b.version).or(known);
    let done = |c: &Connection| {
        let mut s = load(c)?.unwrap_or_default();
        (s.version, s.synced_at, s.error) = (version, Some(unix_now()), None);
        save(c, &s)
    };
    let Some(b) = bundle else {
        store.with_conn(done)?;
        return Ok(version.unwrap_or_default());
    };
    validate_bundle(&b)?;
    ensure_lazy_tables(store)?;
    let before = snapshot(store, 0)?;
    let removed_loops = store.with_conn(|c| {
        let tx = c.unchecked_transaction()?;
        apply_snippets(&tx, &b.snippets)?;
        let removed = apply_loops(&tx, &b.loops)?;
        apply_mcp(&tx, &b.mcp_servers)?;
        apply_settings(&tx, &b)?;
        done(&tx)?;
        tx.commit()?;
        Ok(removed)
    })?;
    for id in removed_loops {
        sup.loops.cancel(&id);
    }
    let after = snapshot(store, 0)?;
    for (part, event) in [
        ("snippets", json!({ "type": "snippets_changed" })),
        ("mcp_servers", json!({ "type": "mcp_changed" })),
        (
            "permission_rules",
            json!({ "type": "permissions_changed", "scope": "global", "scope_id": "" }),
        ),
        ("director", json!({ "type": "director_changed" })),
    ] {
        if before[part] != after[part] {
            sup.events.publish(event);
        }
    }
    Ok(b.version)
}

/// Polls once and returns the version now held. `known` skips an unchanged
/// bundle; None applies it in full. A failure keeps the cached rows. Blocks on
/// the network: call it off the async runtime.
pub fn poll(sup: &Supervisor, m: &Member, known: Option<i64>) -> Result<i64, String> {
    sync(sup, m, known).map_err(|e| {
        let error = e.to_string();
        let saved = sup.store.with_conn(|c| {
            let mut s = load(c)?.unwrap_or_default();
            s.error = Some(error.clone());
            save(c, &s)
        });
        if let Err(e) = saved {
            eprintln!("hived: config sync: {e}");
        }
        error
    })
}

/// The wait before the next poll after `failures` failed ones in a row.
pub fn next_delay(interval: Duration, failures: u32) -> Duration {
    interval
        .saturating_mul(1 << failures.min(16))
        .min(MAX_DELAY.max(interval))
}

/// Starts this daemon as a member of `member`, or as none.
pub fn spawn(sup: Arc<Supervisor>, member: Option<Member>, interval: Duration) -> StoreResult<()> {
    configure(&sup.store, member.as_ref())?;
    let Some(m) = member else { return Ok(()) };
    tokio::spawn(async move {
        // None at start: a full sync also undoes what a migration changed here.
        let (mut known, mut failures) = (None, 0);
        loop {
            let (s, to) = (sup.clone(), m.clone());
            let done = tokio::task::spawn_blocking(move || poll(&s, &to, known)).await;
            match done.map_err(|e| e.to_string()).and_then(|r| r) {
                Ok(v) => (known, failures) = (Some(v), 0),
                Err(e) => {
                    if failures == 0 {
                        eprintln!("hived: config sync with {}: {e}", m.url);
                    }
                    failures += 1;
                }
            }
            tokio::time::sleep(next_delay(interval, failures)).await;
        }
    });
    Ok(())
}

fn view(saved: Option<Saved>) -> Value {
    let env = std::env::var("HIVED_COORDINATOR").ok();
    let role = match &saved {
        Some(_) => "member",
        None if is_self(env.as_deref()) => "coordinator",
        None => "standalone",
    };
    let stale = saved
        .as_ref()
        .is_some_and(|s| s.error.is_some() || s.synced_at.is_none());
    let s = saved.unwrap_or_default();
    json!({
        "role": role,
        "coordinator_url": Some(s.coordinator_url).filter(|u| !u.is_empty()),
        "version": s.version, "synced_at": s.synced_at,
        "stale": stale, "error": s.error,
    })
}

/// `GET /api/config/sync`: this daemon's role and how fresh its copy is.
pub async fn get_sync(State(svc): State<AppState>) -> Response {
    match svc.store.with_conn(load) {
        Ok(saved) => Json(view(saved)).into_response(),
        Err(e) => {
            let body = Json(json!({ "error": e.to_string() }));
            (StatusCode::INTERNAL_SERVER_ERROR, body).into_response()
        }
    }
}
