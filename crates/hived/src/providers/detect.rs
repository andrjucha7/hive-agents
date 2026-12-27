//! Read-only detection of the provider CLIs on the daemon host: install state,
//! version, login, models and effort levels. Nothing is installed or changed.

use crate::policy::ALLOWED_CLIS;
use crate::store::unix_now;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The checks of one CLI together get this long; one still running then is
/// killed and reports `unknown`.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    LoggedIn,
    LoggedOut,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub state: LoginState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// Why the state is `unknown`, when the CLI said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelsSource {
    Cli,
    Builtin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub label: String,
    /// False when the model has no effort setting: the app shows no effort picker.
    pub takes_effort: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderEntry {
    pub cli: String,
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub login: Login,
    pub models: Vec<Model>,
    pub models_source: ModelsSource,
    pub efforts: Vec<String>,
    pub checked_at: i64,
}

/// Models offered when a CLI cannot list its own. For claude: the current and the
/// previous version of each family (platform.claude.com/docs/en/models/overview).
pub fn builtin_models(cli: &str) -> Vec<Model> {
    let ids: &[(&str, &str)] = match cli {
        "claude" => &[
            ("claude-fable-5-2", "Fable 5.2"),
            ("claude-fable-5-1", "Fable 5.1"),
            ("claude-opus-5-6", "Opus 5.6"),
            ("claude-opus-5-5", "Opus 5.5"),
            ("claude-sonnet-5-6", "Sonnet 5.6"),
            ("claude-sonnet-5-5", "Sonnet 5.5"),
            ("claude-haiku-5-5", "Haiku 5.5"),
            ("claude-haiku-4-5-20251001", "Haiku 4.5"),
        ],
        "codex" => &[
            ("gpt-6.1-sol", "GPT-6.1-Sol"),
            ("gpt-6-astra", "GPT-6-Astra"),
        ],
        "pi" => &[("anthropic/claude-opus-5-5", "anthropic/claude-opus-5-5")],
        "agy" => &[("gemini-4-neon-high", "Gemini Neon (High)")],
        _ => &[],
    };
    ids.iter()
        .map(|(id, label)| Model {
            id: id.to_string(),
            label: label.to_string(),
            takes_effort: true,
        })
        .collect()
}

/// Effort levels each CLI's `--help` lists (fixtures/providers/*/help_*.txt).
pub fn builtin_efforts(cli: &str) -> Vec<String> {
    let levels: &[&str] = match cli {
        "claude" => &["low", "medium", "high", "xhigh", "max"],
        "codex" => &["low", "medium", "high", "xhigh"],
        "pi" => &["off", "minimal", "low", "medium", "high", "xhigh", "max"],
        "agy" => &["none", "low", "medium", "high", "xhigh", "max"],
        _ => &[],
    };
    levels.iter().map(|s| s.to_string()).collect()
}

/// One entry per CLI in `ALLOWED_CLIS`, searching `bin_path` (a PATH-style list).
pub fn detect(bin_path: &str) -> Vec<ProviderEntry> {
    detect_with(bin_path, CHECK_TIMEOUT)
}

/// `detect` with a custom per-CLI timeout. The CLIs are checked in parallel threads.
pub fn detect_with(bin_path: &str, timeout: Duration) -> Vec<ProviderEntry> {
    let handles: Vec<_> = ALLOWED_CLIS
        .iter()
        .map(|cli| {
            let bin_path = bin_path.to_string();
            std::thread::spawn(move || detect_one(cli, &bin_path, timeout))
        })
        .collect();
    handles
        .into_iter()
        .zip(ALLOWED_CLIS)
        .map(|(h, cli)| h.join().unwrap_or_else(|_| blank(cli)))
        .collect()
}

/// The tool that reads the usage. It is no CLI for chats, so it is not in `ALLOWED_CLIS`.
pub const USAGE_READER: &str = "quota-axi";

/// The install state and version of the usage reader; it has no login and no models.
pub fn detect_usage_reader(bin_path: &str) -> ProviderEntry {
    detect_one(USAGE_READER, bin_path, CHECK_TIMEOUT)
}

fn blank(cli: &str) -> ProviderEntry {
    ProviderEntry {
        cli: cli.to_string(),
        installed: false,
        path: None,
        version: None,
        login: unknown(),
        models: builtin_models(cli),
        models_source: ModelsSource::Builtin,
        efforts: builtin_efforts(cli),
        checked_at: unix_now(),
    }
}

pub(super) fn locate(cli: &str, bin_path: &str) -> Option<PathBuf> {
    std::env::split_paths(bin_path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| hive_core::which(dir.join(cli).to_str()?))
}

const BUS: &str = "DBUS_SESSION_BUS_ADDRESS";

/// What agy needs added to hived's environment. Without a session bus address, as
/// under systemd, the agy snap does not read its token file and says "not signed in".
pub fn agy_env() -> Option<(&'static str, String)> {
    agy_bus_env(std::env::var(BUS).ok().as_deref())
}

/// `agy_env` for a `current` address. The socket need not exist: agy only needs a value.
pub fn agy_bus_env(current: Option<&str>) -> Option<(&'static str, String)> {
    use std::os::unix::fs::MetadataExt;
    if current.is_some_and(|c| !c.is_empty()) {
        return None;
    }
    let uid = std::fs::metadata("/proc/self").map_or(0, |m| m.uid());
    Some((BUS, format!("unix:path=/run/user/{uid}/bus")))
}

pub(super) struct Out {
    pub(super) ok: bool,
    pub(super) stdout: String,
    /// stdout and stderr together.
    all: String,
}

/// Runs `path args`; None when it cannot start or was killed at `deadline`.
/// Under coreutils `timeout` the whole process group is killed, so a wrapper's
/// child (the codex launcher starts a native binary) cannot hold the output open.
pub(super) fn run(path: &Path, args: &[&str], deadline: Instant) -> Option<Out> {
    let timeout = deadline.checked_duration_since(Instant::now())?;
    let secs = timeout.as_secs_f64().to_string();
    let wrapper = hive_core::which("timeout");
    let (program, argv, limit) = match &wrapper {
        Some(t) => {
            let argv = ["-k", "1", &secs, path.to_str()?]
                .into_iter()
                .chain(args.iter().copied());
            (
                t.as_path(),
                argv.collect(),
                timeout + Duration::from_secs(2),
            )
        }
        None => (path, args.to_vec(), timeout),
    };
    // quota-axi calls agy for its usage.
    let runs_agy = path
        .file_name()
        .is_some_and(|n| n == "agy" || n == "quota-axi");
    let bus = runs_agy.then(agy_env).flatten();
    let env = bus.as_ref().map(|(k, v)| [(*k, v.as_str())]);
    let env = env.as_ref().map(|e| e.as_slice());
    let o = crate::child_start::run_with_timeout(program.to_str()?, &argv, None, env, Some(limit))
        .ok()?;
    // `timeout` exits 124 after TERM, 137 after the KILL that follows.
    if o.timed_out || (wrapper.is_some() && matches!(o.status_code, 124 | 137)) {
        return None;
    }
    let all = format!("{}\n{}", o.stdout, o.stderr);
    Some(Out {
        ok: o.status_code == 0,
        stdout: o.stdout,
        all,
    })
}

fn detect_one(cli: &str, bin_path: &str, timeout: Duration) -> ProviderEntry {
    let mut e = blank(cli);
    let Some(path) = locate(cli, bin_path) else {
        return e;
    };
    let deadline = Instant::now() + timeout;
    e.installed = true;
    e.path = Some(path.display().to_string());
    // A CLI whose --version hangs or fails to start is broken: skip its other checks.
    let Some(v) = run(&path, &["--version"], deadline) else {
        return e;
    };
    e.version = v
        .stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(scrub);
    let listed = match cli {
        "codex" => {
            run(&path, &["debug", "models"], deadline).map(|o| parse_codex_models(&o.stdout))
        }
        "pi" => {
            run(&path, &["--list-models"], deadline).map(|o| (parse_pi_models(&o.stdout), vec![]))
        }
        "agy" => run(&path, &["models"], deadline).map(|o| (parse_agy_models(&o.stdout), vec![])),
        _ => None,
    };
    e.login = match cli {
        "claude" => run(&path, &["auth", "status", "--json"], deadline)
            .map_or(unknown(), |o| parse_claude_login(&o.stdout)),
        "codex" => run(&path, &["login", "status"], deadline)
            .map_or(unknown(), |o| parse_codex_login(&o.all)),
        "agy" => run(&path, &["login", "--status"], deadline)
            .map_or(unknown(), |o| parse_agy_login(&o.all)),
        "pi" => match &listed {
            Some((models, _)) => pi_login(&path, models, deadline),
            None => unknown(),
        },
        _ => unknown(),
    };
    if let Some((models, efforts)) = listed {
        let models: Vec<Model> = models
            .into_iter()
            .filter(|m| !has_secret(&m.id) && !has_secret(&m.label))
            .collect();
        if !models.is_empty() {
            if cli == "agy" {
                cache_agy_models(&models);
            }
            e.models = models;
            e.models_source = ModelsSource::Cli;
        }
        if !efforts.is_empty() {
            e.efforts = efforts;
        }
    }
    if let Some(label) = e.login.account_label.take() {
        e.login.account_label = Some(scrub(&label)).filter(|l| !l.is_empty());
    }
    e
}

fn unknown() -> Login {
    Login {
        state: LoginState::Unknown,
        account_label: None,
        reason: None,
    }
}

fn logged_in(label: Option<&str>) -> Login {
    let label = label
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string);
    Login {
        state: LoginState::LoggedIn,
        account_label: label,
        reason: None,
    }
}

const LOGGED_OUT: Login = Login {
    state: LoginState::LoggedOut,
    account_label: None,
    reason: None,
};

/// `claude auth status --json`: `loggedIn`, labelled by email or auth method.
pub fn parse_claude_login(stdout: &str) -> Login {
    let Ok(v) = serde_json::from_str::<Value>(stdout) else {
        return unknown();
    };
    match v["loggedIn"].as_bool() {
        Some(true) => logged_in(v["email"].as_str().or(v["authMethod"].as_str())),
        Some(false) => LOGGED_OUT,
        None => unknown(),
    }
}

/// `codex login status` (on stderr): "Logged in using ChatGPT" or "Not logged in".
pub fn parse_codex_login(all: &str) -> Login {
    for line in all.lines().map(str::trim) {
        if line.starts_with("Not logged in") {
            return LOGGED_OUT;
        }
        if let Some(rest) = line.strip_prefix("Logged in") {
            return logged_in(Some(rest.trim().trim_start_matches("using").trim()));
        }
    }
    unknown()
}

/// `agy login --status`: "Signed in as <account> (<method>)." or "Error: not signed in; …",
/// after any log lines. Anything else is `unknown`, with the first error line as the reason.
pub fn parse_agy_login(all: &str) -> Login {
    let lines = || all.lines().map(str::trim).filter(|l| !l.is_empty());
    if let Some(rest) = lines().find_map(|l| l.strip_prefix("Signed in as ")) {
        return logged_in(rest.split(" (").next());
    }
    let signed_out = |l: &str| {
        let said = l.strip_prefix("Error:").unwrap_or(l).trim_start();
        said.to_lowercase().starts_with("not signed in")
    };
    if lines().any(signed_out) {
        return LOGGED_OUT;
    }
    let reason = lines()
        .find_map(|l| l.strip_prefix("Error:"))
        .or_else(|| lines().find(|l| !is_log_line(l)))
        .or_else(|| lines().next())
        .map(scrub);
    Login {
        reason: reason
            .map(|r| r.chars().take(MAX_REASON).collect::<String>())
            .filter(|r| !r.is_empty()),
        ..unknown()
    }
}

const MAX_REASON: usize = 160;

/// A glog line: "W1222 11:25:10.851982 …".
fn is_log_line(l: &str) -> bool {
    let b = l.as_bytes();
    b.len() > 5 && b"IWEF".contains(&b[0]) && b[1..5].iter().all(u8::is_ascii_digit)
}

/// pi has no single login: it is logged in when `pi auth check` says a provider
/// of its listed models is ready. No listed models means no provider has credentials.
fn pi_login(path: &Path, models: &[Model], deadline: Instant) -> Login {
    let mut providers: Vec<&str> = models
        .iter()
        .filter_map(|m| m.id.split_once('/'))
        .map(|p| p.0)
        .collect();
    providers.dedup();
    if providers.is_empty() {
        return LOGGED_OUT;
    }
    let mut ready = vec![];
    let mut answered = false;
    for p in providers {
        let Some(o) = run(
            path,
            &["auth", "check", "--provider", p, "--json"],
            deadline,
        ) else {
            break;
        };
        let status = serde_json::from_str::<Value>(o.stdout.trim()).ok();
        match status.as_ref().and_then(|v| v["status"].as_str()) {
            Some("ready") => ready.push(p),
            Some(_) => answered = true,
            None => {}
        }
    }
    match (ready.is_empty(), answered) {
        (false, _) => logged_in(Some(&ready.join(", "))),
        (true, true) => LOGGED_OUT,
        (true, false) => unknown(),
    }
}

/// `codex debug models`: listed models and the union of their reasoning levels.
pub fn parse_codex_models(stdout: &str) -> (Vec<Model>, Vec<String>) {
    let Ok(v) = serde_json::from_str::<Value>(stdout) else {
        return (vec![], vec![]);
    };
    let (mut models, mut efforts) = (vec![], Vec::<String>::new());
    for m in v["models"].as_array().into_iter().flatten() {
        if m["visibility"].as_str() != Some("list") {
            continue;
        }
        let Some(id) = m["slug"].as_str() else {
            continue;
        };
        let label = m["display_name"].as_str().unwrap_or(id);
        models.push(Model {
            id: id.into(),
            label: label.into(),
            takes_effort: true,
        });
        for l in m["supported_reasoning_levels"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(e) = l["effort"]
                .as_str()
                .filter(|e| !efforts.iter().any(|x| x == e))
            {
                efforts.push(e.into());
            }
        }
    }
    (models, efforts)
}

/// `pi --list-models`: a table whose header starts with "provider model".
pub fn parse_pi_models(stdout: &str) -> Vec<Model> {
    let mut lines = stdout
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("provider "));
    if lines.next().is_none() {
        return vec![];
    }
    lines
        .filter_map(|l| {
            let mut cols = l.split_whitespace();
            let id = format!("{}/{}", cols.next()?, cols.next()?);
            Some(Model {
                label: id.clone(),
                id,
                takes_effort: true,
            })
        })
        .collect()
}

/// `agy models`: "<id>\t<label>" lines. agy lists each effort as an id of its own, so
/// a model whose id names none takes none.
pub fn parse_agy_models(stdout: &str) -> Vec<Model> {
    let mut models: Vec<Model> = stdout
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(id, label)| Model {
            id: id.trim().into(),
            label: label.trim().into(),
            takes_effort: true,
        })
        .filter(|m| !m.id.is_empty())
        .collect();
    let takes: Vec<bool> = models
        .iter()
        .map(|m| split_effort(&m.id, &models).is_some())
        .collect();
    for (m, takes) in models.iter_mut().zip(takes) {
        m.takes_effort = takes;
    }
    models
}

/// The base id and the effort of a listed id such as `x-low`, labelled "X (Low)". An id that
/// only looks like it, starts with `-`, or that `models` does not have, is never cut.
pub fn split_effort<'a>(id: &'a str, models: &[Model]) -> Option<(&'a str, &'a str)> {
    let (base, effort) = id
        .rsplit_once('-')
        .filter(|(b, _)| !b.is_empty() && !b.starts_with('-'))?;
    let label = models.iter().find(|m| m.id == id)?.label.to_lowercase();
    let known = builtin_efforts("agy").iter().any(|e| e == effort);
    (known && label.ends_with(&format!("({effort})"))).then_some((base, effort))
}

type ModelCache = Mutex<Option<(Instant, Vec<Model>)>>;

static AGY_MODELS: ModelCache = Mutex::new(None);

fn cache_agy_models(models: &[Model]) {
    if !models.is_empty() {
        let mut last = AGY_MODELS.lock().unwrap_or_else(|e| e.into_inner());
        *last = Some((Instant::now(), models.to_vec()));
    }
}

fn agy_models_with(cache: &ModelCache, fetch: impl FnOnce() -> Option<Out>) -> Vec<Model> {
    let cached = {
        let last = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, models)) = &*last
            && at.elapsed() < Duration::from_secs(if models.is_empty() { 60 } else { 600 })
        {
            return models.clone();
        }
        last.as_ref().map(|(_, m)| m.clone())
    };
    let mut models: Vec<Model> = fetch()
        .filter(|o| o.ok)
        .map_or(vec![], |o| parse_agy_models(&o.stdout))
        .into_iter()
        .filter(|m| !has_secret(&m.id) && !has_secret(&m.label))
        .collect();
    let mut last = cache.lock().unwrap_or_else(|e| e.into_inner());
    if models.is_empty() {
        models = last
            .as_ref()
            .filter(|(_, m)| !m.is_empty())
            .map(|(_, m)| m.clone())
            .or(cached)
            .unwrap_or_default();
    }
    *last = Some((Instant::now(), models.clone()));
    models
}

/// The models `agy models` lists, kept for 10 minutes; after a failed check for one.
/// Never holds its lock while running `agy models`.
pub fn agy_models() -> Vec<Model> {
    agy_models_with(&AGY_MODELS, || {
        let path = locate("agy", &std::env::var("PATH").unwrap_or_default())?;
        run(&path, &["models"], Instant::now() + CHECK_TIMEOUT)
    })
}

type Pair = (Option<String>, Option<String>);

/// The model and effort agy gets for the pair `sent`, when the session has `stored`: agy
/// refuses an effort other than the one in the id. A picked effort wins, one that was only
/// filled in (the stored one, or the UI's "medium") gives way to the id (M6-R182).
pub fn agy_pair(sent: Pair, stored: (Option<&str>, Option<&str>)) -> Pair {
    let (Some(model), Some(effort)) = &sent else {
        return sent;
    };
    if model.is_empty() || effort.is_empty() {
        return sent;
    }
    agy_pair_with(sent, stored, &agy_models())
}

/// `agy_pair` against an already fetched `models` list.
pub fn agy_pair_with(sent: Pair, stored: (Option<&str>, Option<&str>), models: &[Model]) -> Pair {
    let (Some(model), Some(effort)) = &sent else {
        return sent;
    };
    if model.is_empty() || effort.is_empty() {
        return sent;
    }
    let Some((base, own)) = split_effort(model, models) else {
        // agy lists each effort as an id of its own: a listed id without one takes none.
        let takes_none = models.iter().any(|m| m.id == *model);
        return (sent.0, sent.1.filter(|_| !takes_none));
    };
    if effort == own {
        return sent;
    }
    let stored_effort = stored.1.filter(|e| !e.is_empty());
    let filled_in = effort == stored_effort.unwrap_or("medium");
    let before = stored.0.and_then(|m| split_effort(m, models));
    // The same family again: a pair that was picked before (including on the base id).
    let same_base = stored.0 == Some(base) && stored_effort == Some(effort.as_str());
    let again = same_base
        || before.is_some_and(|(b, e)| b == base && (e == effort || effort != "medium"));
    if filled_in && !again {
        let own = own.to_string();
        return (sent.0, Some(own));
    }
    let id = format!("{base}-{effort}");
    let listed = models.iter().any(|m| m.id == id);
    (Some(if listed { id } else { base.to_string() }), sent.1)
}

const SECRET_PREFIXES: &[&str] = &[
    "sk-",
    "sk_",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "xox",
    "ya29.",
    "eyJ",
    "AIza",
    "glpat-",
];

fn is_secret(word: &str) -> bool {
    let w = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    w.len() >= 16 && SECRET_PREFIXES.iter().any(|p| w.starts_with(p))
}

fn has_secret(s: &str) -> bool {
    s.split(|c: char| c.is_whitespace() || c == '=' || c == ':' || c == '"')
        .any(is_secret)
}

/// Drops every token-looking word from CLI text.
pub fn scrub(s: &str) -> String {
    s.split_whitespace()
        .filter(|w| !has_secret(w))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_models_cache_does_not_hold_lock_during_fetch_and_filters_bad_output() {
        let cache = ModelCache::new(None);
        // While fetch runs, the cache lock must remain free.
        let models = agy_models_with(&cache, || {
            assert!(cache.try_lock().is_ok(), "cache mutex held during fetch");
            Some(Out {
                ok: true,
                stdout: "x-low\tX (Low)\nsk-1234567890abcdef\tLeak (Low)\n".into(),
                all: String::new(),
            })
        });
        assert_eq!(
            models,
            vec![Model {
                id: "x-low".into(),
                label: "X (Low)".into(),
                takes_effort: true,
            }]
        );

        // Non-zero exit output is ignored and does not overwrite or populate models.
        let fresh = ModelCache::new(None);
        let failed = agy_models_with(&fresh, || {
            Some(Out {
                ok: false,
                stdout: "err-low\tError (Low)\n".into(),
                all: String::new(),
            })
        });
        assert!(failed.is_empty());
    }
}
