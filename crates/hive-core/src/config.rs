use crate::{
    expand_user, git, hive_home, hive_root, now, port_free, run_with_timeout, self_exe_path,
    shlex_quote, slug, HiveError, Result,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

pub const AGENTS: &[&str] = &["claude", "pi", "codex"];
pub const AGENTS_SKILLS: &str = "~/.agents/skills";
pub const CLAUDE_SKILLS: &str = "~/.claude/skills";
pub const GLOBAL_PROJECT_DENY: &[&str] = &["name", "repo"];
pub const FINISHED: &[&str] = &["merged", "closed", "cleaned"];

pub fn defaults() -> Value {
    json!({
        "project": {"base": "main", "branch_prefix": "hive/", "cap": 10, "guard_cap": 10},
        "commands": {"setup": "", "test": "", "test_timeout": 3600, "stack_down": "", "check_status": ""},
        "ports": {"env": "", "min": 20000, "max": 29900, "step": 100, "reserved": [], "probe_offsets": [0]},
        "quota": {"min_remaining": 15},
        "gate": {"max_red_stops": 5},
        "review": {"high_risk": [], "ui_paths": [], "report_extra": "", "screens_branch": "hive-screens"},
        "preview": {"start": "", "stop": "", "timeout": 900, "idle_hours": 48, "env": {}, "slots": []},
        "lanes": {},
        "never": [],
        "agents": {},
        "effort": {},
        "ci": {"main_branch": "", "nightly": []},
        "size": {"soft": 400, "hard": 800, "exclude": [], "defaults": true}
    })
}

pub fn default_guard() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("cmd".into(), Value::String("pi".into()));
    m.insert(
        "model".into(),
        Value::String("google-ai-ultra/gemini-4-neon".into()),
    );
    m.insert("effort".into(), Value::String("high".into()));
    m
}

pub fn merge_values(base: &Value, extra: &Value) -> Value {
    match (base, extra) {
        (Value::Object(b), Value::Object(e)) => {
            let mut out = b.clone();
            for (k, v) in e {
                if let Some(existing) = out.get(k)
                    && existing.is_object()
                    && v.is_object()
                {
                    let merged = merge_values(existing, v);
                    out.insert(k.clone(), merged);
                    continue;
                }
                out.insert(k.clone(), v.clone());
            }
            Value::Object(out)
        }
        (_, e) => e.clone(),
    }
}

fn toml_to_json(v: toml::Value) -> Value {
    match v {
        toml::Value::String(s) => Value::String(s),
        toml::Value::Integer(i) => Value::Number(i.into()),
        toml::Value::Float(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        toml::Value::Boolean(b) => Value::Bool(b),
        toml::Value::Datetime(dt) => Value::String(dt.to_string()),
        toml::Value::Array(arr) => Value::Array(arr.into_iter().map(toml_to_json).collect()),
        toml::Value::Table(tbl) => {
            let mut m = Map::new();
            for (k, val) in tbl {
                m.insert(k, toml_to_json(val));
            }
            Value::Object(m)
        }
    }
}

pub fn load_toml(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path)
        .map_err(|e| HiveError::new(format!("cannot read {}: {e}", path.display())))?;
    let parsed: toml::Value = toml::from_str(&text)
        .map_err(|e| HiveError::new(format!("cannot read {}: {e}", path.display())))?;
    Ok(toml_to_json(parsed))
}

pub fn load_global_config() -> Result<(Value, Option<String>)> {
    let gfile = hive_home().join("config.toml");
    if !gfile.exists() {
        return Ok((defaults(), None));
    }
    let mut raw = load_toml(&gfile)?;
    if let Some(proj) = raw.get_mut("project").and_then(|v| v.as_object_mut()) {
        for key in GLOBAL_PROJECT_DENY {
            proj.remove(*key);
        }
    }
    Ok((
        merge_values(&defaults(), &raw),
        Some(gfile.to_string_lossy().into_owned()),
    ))
}

pub struct Project {
    pub main: PathBuf,
    pub cfg: Value,
    pub cfg_files: Vec<String>,
    pub name: String,
    pub base: String,
    pub prefix: String,
    pub state_dir: PathBuf,
    pub wt_root: PathBuf,
}

impl Project {
    pub fn new(main: PathBuf) -> Result<Self> {
        let cfg_file = main.join(".hive.toml");
        if !cfg_file.exists() {
            return Err(HiveError::new(format!(
                "no .hive.toml in {} (run `hive init` there first)",
                main.display()
            )));
        }
        let (mut cfg, gfile) = load_global_config()?;
        let mut cfg_files = Vec::new();
        if let Some(gf) = gfile {
            cfg_files.push(gf);
        }
        cfg = merge_values(&cfg, &load_toml(&cfg_file)?);
        cfg_files.push(cfg_file.to_string_lossy().into_owned());

        let fallback_name = main
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let proj_name = cfg["project"]["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&fallback_name);
        let name = slug(proj_name);

        let local = hive_home().join("projects").join(format!("{name}.toml"));
        if local.exists() {
            cfg = merge_values(&cfg, &load_toml(&local)?);
            cfg_files.push(local.to_string_lossy().into_owned());
        }

        let base = cfg["project"]["base"]
            .as_str()
            .unwrap_or("main")
            .to_string();
        let prefix = cfg["project"]["branch_prefix"]
            .as_str()
            .unwrap_or("hive/")
            .to_string();
        let state_dir = hive_home().join("state").join(&name);
        let wt_root = hive_home().join("worktrees").join(&name);
        fs::create_dir_all(state_dir.join("slices"))
            .map_err(|e| HiveError::new(format!("cannot create state dir: {e}")))?;

        Ok(Self {
            main,
            cfg,
            cfg_files,
            name,
            base,
            prefix,
            state_dir,
            wt_root,
        })
    }

    pub fn find() -> Result<Self> {
        if let Ok(env_main) = env::var("HIVE_MAIN")
            && !env_main.is_empty()
        {
            return Self::new(PathBuf::from(env_main));
        }
        let top = git(&["rev-parse", "--show-toplevel"], None, false)?;
        if top.is_empty() {
            return Err(HiveError::new("not inside a git repository"));
        }
        let top_p = PathBuf::from(&top);
        if top_p.join(".hive.toml").exists() {
            return Self::new(top_p);
        }
        let common = PathBuf::from(git(
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            None,
            true,
        )?);
        let parent = common
            .parent()
            .ok_or_else(|| HiveError::new("cannot determine repository root"))?;
        Self::new(parent.to_path_buf())
    }

    pub fn slice_dir(&self, sid: &str) -> Result<PathBuf> {
        let d = self.state_dir.join("slices").join(sid);
        fs::create_dir_all(&d)
            .map_err(|e| HiveError::new(format!("cannot create {}: {e}", d.display())))?;
        Ok(d)
    }

    pub fn load(&self, sid: &str) -> Option<Map<String, Value>> {
        let f = self.state_dir.join("slices").join(sid).join("state.json");
        let text = fs::read_to_string(&f).ok()?;
        serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.as_object().cloned())
    }

    pub fn save(&self, sid: &str, st: &mut Map<String, Value>) -> Result<()> {
        st.insert("updated_at".into(), Value::String(now()));
        let f = self.slice_dir(sid)?.join("state.json");
        let tmp = f.with_extension("tmp");
        let body = format!("{}\n", serde_json::to_string_pretty(&Value::Object(st.clone())).unwrap());
        fs::write(&tmp, body)
            .map_err(|e| HiveError::new(format!("cannot write {}: {e}", tmp.display())))?;
        fs::rename(&tmp, &f)
            .map_err(|e| HiveError::new(format!("cannot replace {}: {e}", f.display())))?;
        let status = st
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("None");
        self.log(&format!("{sid}: status={status}"));
        Ok(())
    }

    pub fn log(&self, line: &str) {
        let f = self.state_dir.join("events.log");
        if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&f) {
            let _ = writeln!(fh, "{} {line}", now());
        }
    }

    pub fn slices(&self) -> BTreeMap<String, Map<String, Value>> {
        let mut out = BTreeMap::new();
        let slices_dir = self.state_dir.join("slices");
        let Ok(entries) = fs::read_dir(&slices_dir) else {
            return out;
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        dirs.sort();
        for d in dirs {
            let st_file = d.join("state.json");
            if st_file.exists()
                && let Ok(text) = fs::read_to_string(&st_file)
                && let Ok(Value::Object(obj)) = serde_json::from_str(&text)
                && let Some(name) = d.file_name().and_then(|s| s.to_str())
            {
                out.insert(name.to_string(), obj);
            }
        }
        out
    }

    pub fn queen(&self) -> Option<String> {
        crate::status::queen_read(self)
            .get("terminal")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    }

    pub fn repo_slug(&self) -> Result<String> {
        if let Some(r) = self.cfg["project"]["repo"].as_str()
            && !r.is_empty()
        {
            return Ok(r.to_string());
        }
        let url = git(&["remote", "get-url", "origin"], Some(&self.main), true)?;
        static RE: OnceLock<Regex> = OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"github\.com[:/](.+?)(\.git)?$").unwrap());
        if let Some(caps) = re.captures(&url) {
            return Ok(caps[1].to_string());
        }
        Err(HiveError::new(format!(
            "cannot read the GitHub repo from origin ({url}); set project.repo"
        )))
    }
}

pub fn role_cfg(cfg_all: &Value, role: &str) -> Map<String, Value> {
    let cfg = cfg_all
        .get("agents")
        .and_then(|a| a.get(role))
        .and_then(|r| r.as_object())
        .cloned()
        .unwrap_or_default();

    let cmd = cfg.get("cmd").and_then(|v| v.as_str()).unwrap_or("pi");
    if role == "guard" && cmd == "pi" {
        let mut def = default_guard();
        let has_legacy_effort = cfg_all
            .get("effort")
            .and_then(|e| e.get(role))
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty());
        if has_legacy_effort {
            def.remove("effort");
        }
        for (k, v) in cfg {
            def.insert(k, v);
        }
        return def;
    }
    cfg
}

pub fn role_agents(cfg: &Value) -> Vec<(String, Map<String, Value>)> {
    let mut out = Vec::new();
    let mut queen = cfg
        .get("agents")
        .and_then(|a| a.get("queen"))
        .and_then(|r| r.as_object())
        .cloned()
        .unwrap_or_default();
    queen.insert("cmd".into(), Value::String("claude".into()));
    out.push(("queen".into(), queen));

    for role in ["worker", "guard"] {
        let mut rc = role_cfg(cfg, role);
        let cmd = rc
            .get("cmd")
            .and_then(|v| v.as_str())
            .unwrap_or("claude")
            .to_string();
        rc.insert("cmd".into(), Value::String(cmd));
        out.push((role.into(), rc));
    }
    out
}

pub fn skill_dirs(agent: &Map<String, Value>) -> Vec<PathBuf> {
    let cmd = agent
        .get("cmd")
        .and_then(|v| v.as_str())
        .unwrap_or("claude");
    if let Some(arr) = agent.get("skills").and_then(|v| v.as_array()) {
        return arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(expand_user)
            .collect();
    }
    let default_dir = if cmd == "codex" {
        AGENTS_SKILLS
    } else {
        CLAUDE_SKILLS
    };
    vec![expand_user(default_dir)]
}

pub fn codex_ready() -> (bool, String) {
    match run_with_timeout(
        "codex",
        &["login", "status"],
        None,
        None,
        Some(Duration::from_secs(30)),
    ) {
        Ok(res) if res.timed_out => (false, "TimeoutExpired".into()),
        Ok(res) if res.status_code == 0 => (true, String::new()),
        Ok(res) => {
            let text = if !res.stdout.trim().is_empty() {
                res.stdout.trim()
            } else {
                res.stderr.trim()
            };
            let why = text
                .lines()
                .last()
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("exit {}", res.status_code));
            (false, why)
        }
        Err(e) => {
            let kind = if e.kind() == std::io::ErrorKind::NotFound {
                "FileNotFoundError"
            } else {
                "OSError"
            };
            (false, kind.into())
        }
    }
}

pub fn agent_for(pr: &Project, role: &str) -> Result<(Map<String, Value>, Option<String>)> {
    let cfg = role_cfg(&pr.cfg, role);
    let cmd = cfg
        .get("cmd")
        .and_then(|v| v.as_str())
        .unwrap_or("claude")
        .to_string();
    if !AGENTS.contains(&cmd.as_str()) {
        return Err(HiveError::new(format!(
            "agents.{role}.cmd is '{cmd}'; use one of: {}",
            AGENTS.join(", ")
        )));
    }
    let mut fallback = Map::new();
    fallback.insert("cmd".into(), Value::String("claude".into()));

    if cmd == "pi" {
        let model = cfg.get("model").and_then(|v| v.as_str()).unwrap_or("");
        if model.is_empty() {
            return Ok((fallback, Some(format!("agents.{role}.model is not set"))));
        }
        let (ready, why) = match run_with_timeout(
            "pi",
            &["auth", "check", "--model", model],
            None,
            None,
            Some(Duration::from_secs(30)),
        ) {
            Ok(res) if res.timed_out => (false, "TimeoutExpired".to_string()),
            Ok(res) => {
                let text = if !res.stdout.trim().is_empty() {
                    res.stdout.trim()
                } else {
                    res.stderr.trim()
                };
                let line = text
                    .lines()
                    .last()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("exit {}", res.status_code));
                (res.status_code == 0, line)
            }
            Err(e) => {
                let kind = if e.kind() == std::io::ErrorKind::NotFound {
                    "FileNotFoundError"
                } else {
                    "OSError"
                };
                (false, kind.to_string())
            }
        };
        if !ready {
            return Ok((
                fallback,
                Some(format!("pi is not ready for {model} ({why})")),
            ));
        }
    }
    if cmd == "codex" {
        let (ready, why) = codex_ready();
        if !ready {
            return Ok((fallback, Some(format!("codex is not ready ({why})"))));
        }
    }
    let mut out = cfg;
    out.insert("cmd".into(), Value::String(cmd));
    Ok((out, None))
}

pub fn current_slice(pr: &Project) -> Result<(String, Map<String, Value>)> {
    let sid = env::var("HIVE_SLICE").unwrap_or_default();
    if sid.is_empty() {
        return Err(HiveError::new(
            "HIVE_SLICE is not set; this command runs inside a hive worker or guard",
        ));
    }
    let st = pr.load(&sid).unwrap_or_default();
    Ok((sid, st))
}

pub fn slice_worktree(st: &Map<String, Value>) -> PathBuf {
    let raw = st
        .get("worktree")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("/nonexistent");
    PathBuf::from(raw)
}

pub fn allocate_port(pr: &Project, sid: &str) -> Result<Option<u16>> {
    let pc = &pr.cfg["ports"];
    let env_name = pc["env"].as_str().unwrap_or("");
    if env_name.is_empty() {
        return Ok(None);
    }
    if let Some(st) = pr.load(sid)
        && let Some(p) = st.get("port").and_then(|v| v.as_u64())
        && p > 0
    {
        return Ok(Some(p as u16));
    }
    let mut taken: HashSet<i64> = HashSet::new();
    for s in pr.slices().values() {
        let st = s.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if !FINISHED.contains(&st)
            && let Some(p) = s.get("port").and_then(|v| v.as_i64())
        {
            taken.insert(p);
        }
    }
    if let Some(arr) = pc["reserved"].as_array() {
        for v in arr {
            if let Some(p) = v.as_i64() {
                taken.insert(p);
            }
        }
    }
    if let Some(slots) = pr.cfg["preview"]["slots"].as_array() {
        for s in slots {
            if let Some(p) = s.get("port").and_then(|v| v.as_i64()) {
                taken.insert(p);
            }
        }
    }
    let pmin = pc["min"].as_i64().unwrap_or(20000);
    let pmax = pc["max"].as_i64().unwrap_or(29900);
    let step = pc["step"].as_i64().unwrap_or(100).max(1);
    let span = ((pmax - pmin) / step + 1).max(1) as u128;

    let digest = Sha1::digest(sid.as_bytes());
    let mut rem: u128 = 0;
    for &b in digest.as_slice() {
        rem = (rem * 256 + b as u128) % span;
    }

    let offsets: Vec<i64> = pc["probe_offsets"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_i64()).collect())
        .unwrap_or_else(|| vec![0]);

    for i in 0..span {
        let port = pmin + (((rem + i) % span) as i64) * step;
        if taken.contains(&port) {
            continue;
        }
        if offsets
            .iter()
            .all(|&off| u16::try_from(port + off).is_ok_and(port_free))
        {
            return Ok(Some(port as u16));
        }
    }
    Err(HiveError::new("no free port base left"))
}

const PI_NOTE: &str = "## Running in Pi\n\nYou run in Pi, not Claude Code. Skills run as `/skill:<name>` (for example `/skill:rev`): read the skill's SKILL.md and follow it. Where these instructions say `/rev`, use the rev skill. hive's command rules and test gate apply here too: a blocked command or a red test run comes back to you as a message; read it and act on it.";

const CODEX_NOTE: &str = "## Running in Codex\n\nYou run in Codex, not Claude Code. Workflow skills live in `~/.agents/skills/<name>/SKILL.md` (for example `~/.agents/skills/tdd/SKILL.md` and `~/.agents/skills/rev/SKILL.md`): read and follow them directly. Hive's gates (tests, diff size, empty commit messages, no AI signatures) run when you finish with `hive done`.";

pub fn prompt_file(pr: &Project, role: &str) -> Result<PathBuf> {
    let prompts_dir = hive_root().join("prompts");
    let out_dir = pr.state_dir.join("prompts");
    fs::create_dir_all(&out_dir)
        .map_err(|e| HiveError::new(format!("cannot create prompts dir: {e}")))?;
    let role_txt = fs::read_to_string(prompts_dir.join(format!("{role}.md")))
        .map_err(|e| HiveError::new(format!("cannot read prompt {role}.md: {e}")))?;
    let writing_txt = fs::read_to_string(prompts_dir.join("writing.md"))
        .map_err(|e| HiveError::new(format!("cannot read prompt writing.md: {e}")))?;
    let out = out_dir.join(format!("{role}.md"));
    fs::write(&out, format!("{}\n\n{writing_txt}", role_txt.trim_end()))
        .map_err(|e| HiveError::new(format!("cannot write {}: {e}", out.display())))?;
    Ok(out)
}

pub fn agent_argv(
    pr: &Project,
    role: &str,
    sid: &str,
    agent: &Map<String, Value>,
    first: &str,
) -> Result<Vec<String>> {
    let prompt = prompt_file(pr, role)?;
    let rc = role_cfg(&pr.cfg, role);
    let effort = rc
        .get("effort")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            pr.cfg
                .get("effort")
                .and_then(|e| e.get(role))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        });
    let cmd = agent.get("cmd").and_then(|v| v.as_str()).unwrap_or("claude");

    if cmd == "pi" {
        let cur = fs::read_to_string(&prompt).unwrap_or_default();
        let _ = fs::write(&prompt, format!("{}\n\n{PI_NOTE}", cur.trim_end()));
        let mut model = agent
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if let Some(eff) = effort {
            let tail = model.rsplit('/').next().unwrap_or(&model);
            if !tail.contains(':') {
                model.push(':');
                model.push_str(eff);
            }
        }
        let pi_ext = hive_root().join("pi").join("hive-guard.ts");
        let mut argv = vec![
            "pi".to_string(),
            "--append-system-prompt".into(),
            prompt.to_string_lossy().into_owned(),
            "--name".into(),
            format!("{role}-{sid}"),
            "--extension".into(),
            pi_ext.to_string_lossy().into_owned(),
            "--model".into(),
            model,
        ];
        for p in skill_dirs(agent) {
            if p.exists() {
                argv.push("--skill".into());
                argv.push(p.to_string_lossy().into_owned());
            }
        }
        argv.push(first.replace("with /rev", "with the rev skill (/skill:rev)"));
        return Ok(argv);
    }

    if cmd == "codex" {
        let cur = fs::read_to_string(&prompt).unwrap_or_default();
        let _ = fs::write(&prompt, format!("{}\n\n{CODEX_NOTE}", cur.trim_end()));
        let mut argv = vec![
            "codex".to_string(),
            "-a".into(),
            "never".into(),
            "-s".into(),
            "workspace-write".into(),
        ];
        if let Some(m) = agent
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            argv.push("-m".into());
            argv.push(m.to_string());
        }
        if let Some(eff) = effort {
            argv.push("-c".into());
            argv.push(format!("model_reasoning_effort=\"{eff}\""));
        }
        argv.push(format!(
            "Read and follow your role instructions in {}.\n\n{first}",
            prompt.display()
        ));
        return Ok(argv);
    }

    let mut argv = vec![
        "claude".to_string(),
        "--permission-mode".into(),
        "auto".into(),
        "--append-system-prompt-file".into(),
        prompt.to_string_lossy().into_owned(),
        "-n".into(),
        format!("{role}-{sid}"),
    ];
    let model = agent
        .get("model")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| pr.cfg["project"]["model"].as_str().filter(|s| !s.is_empty()));
    if let Some(m) = model {
        argv.push("--model".into());
        argv.push(m.to_string());
    }
    if let Some(eff) = effort {
        argv.push("--effort".into());
        argv.push(eff.to_string());
    }
    if let Some(mcp) = agent.get("mcp_config") {
        let mcps: Vec<&str> = match mcp {
            Value::String(s) if !s.is_empty() => vec![s.as_str()],
            Value::Array(arr) => arr.iter().filter_map(|v| v.as_str()).collect(),
            _ => Vec::new(),
        };
        for m in mcps {
            argv.push("--mcp-config".into());
            argv.push(expand_user(m).to_string_lossy().into_owned());
        }
    }
    argv.push(first.to_string());
    Ok(argv)
}

pub fn hook_cmd(sub: &str) -> String {
    format!(
        "{} hook {sub}",
        shlex_quote(&self_exe_path().to_string_lossy())
    )
}

pub fn worker_settings(pr: &Project) -> Value {
    let tt = pr.cfg["commands"]["test_timeout"].as_i64().unwrap_or(3600);
    let mut deny: Vec<String> = pr
        .cfg
        .get("secret_paths")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|p| format!("Read({p})"))
                .collect()
        })
        .unwrap_or_default();
    deny.extend([
        format!("Edit({AGENTS_SKILLS}/**)"),
        format!("Write({AGENTS_SKILLS}/**)"),
        format!("Edit({CLAUDE_SKILLS}/**)"),
        format!("Write({CLAUDE_SKILLS}/**)"),
    ]);
    json!({
        "permissions": {"deny": deny},
        "attribution": {"commit": "", "pr": ""},
        "hooks": {
            "PreToolUse": [{"matcher": "Bash|Write|Edit", "hooks": [{"type": "command", "command": hook_cmd("pretool"), "timeout": 10}]}],
            "Stop": [{"hooks": [{"type": "command", "command": hook_cmd("stop"), "timeout": tt + 120}]}],
        },
    })
}

pub fn queen_settings(pr: &Project) -> Value {
    let deny: Vec<String> = pr
        .cfg
        .get("secret_paths")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|p| format!("Read({p})"))
                .collect()
        })
        .unwrap_or_default();
    json!({
        "permissions": {"deny": deny},
        "attribution": {"commit": "", "pr": ""},
        "hooks": {
            "PreToolUse": [{"matcher": "Bash|Write|Edit", "hooks": [{"type": "command", "command": hook_cmd("pretool"), "timeout": 10}]}],
        },
    })
}

pub fn cmd_config(_args: &[String]) -> Result<()> {
    let pr = Project::find()?;
    let payload = json!({
        "files": pr.cfg_files,
        "config": pr.cfg,
    });
    println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_merge_values_nested() {
        let base = json!({"a": {"x": 1, "y": 2}, "b": 3});
        let extra = json!({"a": {"y": 20, "z": 30}});
        let merged = merge_values(&base, &extra);
        assert_eq!(merged, json!({"a": {"x": 1, "y": 20, "z": 30}, "b": 3}));
    }

    #[test]
    fn test_role_cfg_guard_defaults_to_pi() {
        let cfg = defaults();
        let g = role_cfg(&cfg, "guard");
        assert_eq!(g["cmd"], "pi");
        assert_eq!(g["effort"], "high");
    }
}
