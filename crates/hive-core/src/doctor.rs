use crate::config::{
    agent_for, defaults, load_global_config, role_agents, skill_dirs, Project, AGENTS,
    AGENTS_SKILLS, CLAUDE_SKILLS,
};
use crate::{expand_user, git, hive_root, run_with_timeout, shlex_split, which, Result};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

fn probe(
    argv: &[&str],
    timeout_secs: u64,
    last: bool,
    cwd: Option<&Path>,
    extra_env: Option<&[(&str, &str)]>,
) -> (bool, String) {
    let Some((prog, args)) = argv.split_first() else {
        return (false, "no output".into());
    };
    match run_with_timeout(
        prog,
        args,
        cwd,
        extra_env,
        Some(Duration::from_secs(timeout_secs)),
    ) {
        Ok(res) if res.timed_out => (false, "TimeoutExpired".into()),
        Ok(res) => {
            let raw = if !res.stdout.is_empty() {
                &res.stdout
            } else {
                &res.stderr
            };
            let lines: Vec<&str> = raw.trim().lines().collect();
            let line = if lines.is_empty() {
                "no output".to_string()
            } else if last {
                lines[lines.len() - 1].to_string()
            } else {
                lines[0].to_string()
            };
            (res.status_code == 0, line)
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

pub fn doctor_version() -> (&'static str, String) {
    let root = hive_root();
    let label = git(
        &["describe", "--tags", "--always", "--dirty", "--long"],
        Some(&root),
        false,
    )
    .unwrap_or_default();
    if label.is_empty() {
        return (
            "warn",
            format!("version: {} is not a git checkout", root.display()),
        );
    }
    let (fetched, _) = probe(
        &["git", "fetch", "--quiet", "origin", "main"],
        20,
        false,
        Some(&root),
        Some(&[("GIT_TERMINAL_PROMPT", "0")]),
    );
    if !fetched {
        return (
            "warn",
            format!("version {label}: could not reach origin, drift not checked"),
        );
    }
    let behind = git(
        &["rev-list", "--count", "HEAD..origin/main"],
        Some(&root),
        false,
    )
    .unwrap_or_default();
    let behind = if behind.is_empty() { "0" } else { &behind };
    if behind != "0" {
        return (
            "warn",
            format!(
                "version {label}: {behind} commits behind origin/main (git -C {} pull)",
                root.display()
            ),
        );
    }
    ("ok", format!("version {label}: up to date with origin/main"))
}

pub fn doctor_project() -> (Option<Project>, Option<(&'static str, String)>) {
    match Project::find() {
        Ok(pr) => (Some(pr), None),
        Err(e) => {
            let why = if e.message.is_empty() {
                "not found"
            } else {
                &e.message
            };
            if why.starts_with("cannot read ") {
                (None, Some(("fail", format!("project: {why}"))))
            } else {
                (
                    None,
                    Some((
                        "warn",
                        format!("project: {why}; checking hive's default roles"),
                    )),
                )
            }
        }
    }
}

pub fn doctor_clis(
    pr: Option<&Project>,
    agents: &[(String, Map<String, Value>)],
) -> Vec<(&'static str, String)> {
    let mut checks = Vec::new();
    let mut by_cli: Vec<(String, Vec<String>)> = Vec::new();
    for (role, agent) in agents {
        let cmd = agent
            .get("cmd")
            .and_then(|v| v.as_str())
            .unwrap_or("claude")
            .to_string();
        if let Some((_, roles)) = by_cli.iter_mut().find(|(c, _)| c == &cmd) {
            roles.push(role.clone());
        } else {
            by_cli.push((cmd, vec![role.clone()]));
        }
    }
    for (cli, roles) in &by_cli {
        let Some(path) = which(cli) else {
            checks.push((
                "fail",
                format!(
                    "cli {cli} ({}): not found on PATH (shell aliases don't count)",
                    roles.join(", ")
                ),
            ));
            continue;
        };
        let path_str = path.to_string_lossy().into_owned();
        let (ok, ver) = probe(&[&path_str, "--version"], 20, false, None, None);
        checks.push((
            if ok { "ok" } else { "warn" },
            format!("cli {cli} ({}): {path_str} {ver}", roles.join(", ")),
        ));
    }
    for (role, agent) in agents {
        let cmd = agent
            .get("cmd")
            .and_then(|v| v.as_str())
            .unwrap_or("claude");
        if (cmd == "pi" || cmd == "codex")
            && let Some(project) = pr
            && which(cmd).is_some()
            && let Ok((_, Some(not_ready))) = agent_for(project, role)
        {
            let then = if role == "guard" {
                "waits for you"
            } else {
                "falls back to claude"
            };
            checks.push(("warn", format!("{role}: {not_ready}; the {role} {then}")));
        }
    }
    if let Some(agy_path) = which("agy") {
        let path_str = agy_path.to_string_lossy().into_owned();
        let (ok, ver) = probe(&[&path_str, "--version"], 20, false, None, None);
        checks.push((
            if ok { "ok" } else { "warn" },
            format!("cli agy (crosscheck): {path_str} {ver}"),
        ));
    }
    checks
}

fn collect_md_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            collect_md_files(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("md") {
            out.push(p);
        }
    }
}

pub fn lint_skills(root: &Path) -> Vec<String> {
    if !root.is_dir() {
        return Vec::new();
    }
    static NAME_RE: OnceLock<Regex> = OnceLock::new();
    static DESC_RE: OnceLock<Regex> = OnceLock::new();
    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    static SCHEME_RE: OnceLock<Regex> = OnceLock::new();
    let name_re = NAME_RE.get_or_init(|| Regex::new(r"(?m)^name:\s*\S").unwrap());
    let desc_re = DESC_RE.get_or_init(|| Regex::new(r"(?m)^description:\s*\S").unwrap());
    let link_re = LINK_RE.get_or_init(|| Regex::new(r"\[[^\]]+\]\(([^)]+)\)").unwrap());
    let scheme_re = SCHEME_RE.get_or_init(|| Regex::new(r"^[a-z]+:").unwrap());

    let mut problems = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return problems;
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();

    for skill_dir in dirs {
        let dir_name = skill_dir
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let sm = skill_dir.join("SKILL.md");
        if !sm.is_file() {
            problems.push(format!("{dir_name}: missing SKILL.md"));
            continue;
        }
        let text = fs::read(&sm)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if !text.starts_with("---\n") || !text[4..].contains("\n---") {
            problems.push(format!("{dir_name}: missing YAML front matter"));
        } else if let Some(end) = text[4..].find("\n---") {
            let fm = &text[4..4 + end];
            if !name_re.is_match(fm) {
                problems.push(format!("{dir_name}: front matter missing name"));
            }
            if !desc_re.is_match(fm) {
                problems.push(format!("{dir_name}: front matter missing description"));
            }
        }
        let mut md_files = Vec::new();
        collect_md_files(&skill_dir, &mut md_files);
        for md in md_files {
            let body = fs::read(&md)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            for caps in link_re.captures_iter(&body) {
                let raw_target = caps[1].trim();
                let target = raw_target
                    .split('#')
                    .next()
                    .unwrap_or("")
                    .split('?')
                    .next()
                    .unwrap_or("");
                if target.is_empty() || scheme_re.is_match(target) || target.starts_with('/') {
                    continue;
                }
                let resolved = md.parent().unwrap_or(&skill_dir).join(target);
                if !resolved.exists() {
                    let rel = md.strip_prefix(root).unwrap_or(&md);
                    problems.push(format!("{}: broken link '{target}'", rel.display()));
                }
            }
        }
    }
    problems
}

pub fn doctor_skill_links() -> Vec<(&'static str, String)> {
    let mut checks = Vec::new();
    let me = unsafe { libc::getuid() };
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();

    for raw in [AGENTS_SKILLS, CLAUDE_SKILLS] {
        let d = expand_user(raw);
        if !d.exists() {
            continue;
        }
        let real = fs::canonicalize(&d).unwrap_or_else(|_| d.clone());
        if !seen_dirs.insert(real) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for entry in paths {
            let name = entry
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Ok(lmeta) = fs::symlink_metadata(&entry) else {
                continue;
            };
            if lmeta.file_type().is_symlink() && !entry.exists() {
                let target = fs::read_link(&entry)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                checks.push((
                    "fail",
                    format!("skill link {name}: broken symlink -> {target}"),
                ));
                continue;
            }
            if lmeta.uid() != me {
                checks.push((
                    "fail",
                    format!("skill {name}: owned by uid {}, expected {me}", lmeta.uid()),
                ));
            }
        }
    }

    let bundled_skills = hive_root().join("skills");
    if bundled_skills.is_dir() {
        let mut bundled: Vec<PathBuf> = fs::read_dir(&bundled_skills)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        bundled.sort();
        let agents_dir = expand_user(AGENTS_SKILLS);
        let mut stale = Vec::new();
        for src in &bundled {
            let name = src.file_name().unwrap_or_default();
            let dst = agents_dir.join(name);
            let same = dst.exists()
                && fs::canonicalize(&dst).ok() == fs::canonicalize(src).ok()
                && fs::canonicalize(src).is_ok();
            if !same {
                stale.push(name.to_string_lossy().into_owned());
            }
        }
        if stale.is_empty() {
            checks.push((
                "ok",
                format!(
                    "bundled skills: all {} linked to {}",
                    bundled.len(),
                    bundled_skills.display()
                ),
            ));
        } else {
            checks.push((
                "warn",
                format!(
                    "bundled skills: {}/{} missing or not linked to {}; run install.sh",
                    stale.len(),
                    bundled.len(),
                    bundled_skills.display()
                ),
            ));
        }
        let probs = lint_skills(&bundled_skills);
        if !probs.is_empty() {
            let shown: Vec<&str> = probs.iter().take(5).map(|s| s.as_str()).collect();
            checks.push(("fail", format!("skill lint: {}", shown.join("; "))));
        } else {
            checks.push((
                "ok",
                format!("skill lint: {} bundled skills clean", bundled.len()),
            ));
        }
    }
    checks
}

pub fn doctor_mcp_configs(agents: &[(String, Map<String, Value>)]) -> Vec<(&'static str, String)> {
    let mut checks = Vec::new();
    for (role, agent) in agents {
        let Some(mcp) = agent.get("mcp_config") else {
            continue;
        };
        let mcps: Vec<&str> = match mcp {
            Value::String(s) if !s.is_empty() => vec![s.as_str()],
            Value::Array(arr) => arr.iter().filter_map(|v| v.as_str()).collect(),
            _ => continue,
        };
        for raw in mcps {
            let p = expand_user(raw);
            checks.push((
                if p.is_file() { "ok" } else { "fail" },
                format!("mcp_config ({role}): {}", p.display()),
            ));
        }
    }
    checks
}

fn is_readable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(c.as_ptr(), libc::R_OK) == 0 }
}

pub fn doctor_skills(agents: &[(String, Map<String, Value>)]) -> Vec<(&'static str, String)> {
    let mut checks = Vec::new();
    for (role, agent) in agents {
        let dirs = skill_dirs(agent);
        let cmd = agent
            .get("cmd")
            .and_then(|v| v.as_str())
            .unwrap_or("claude");
        if let Some(needs) = agent.get("needs_skills").and_then(|v| v.as_array()) {
            for name_val in needs {
                let Some(name) = name_val.as_str() else {
                    continue;
                };
                let found = dirs
                    .iter()
                    .map(|d| d.join(name).join("SKILL.md"))
                    .find(|f| f.is_file() && is_readable(f));
                match found {
                    Some(f) => checks.push((
                        "ok",
                        format!("skill {name} ({role}, {cmd}): {}", f.display()),
                    )),
                    None => {
                        let dirs_str: Vec<String> =
                            dirs.iter().map(|d| d.display().to_string()).collect();
                        checks.push((
                            "fail",
                            format!(
                                "skill {name} ({role}, {cmd}): no readable SKILL.md in {}",
                                dirs_str.join(", ")
                            ),
                        ));
                    }
                }
            }
        }
    }
    checks.extend(doctor_skill_links());
    checks.extend(doctor_mcp_configs(agents));
    checks
}

pub fn test_program(cmd: &str, cwd: &Path) -> Option<String> {
    static ENV_RE: OnceLock<Regex> = OnceLock::new();
    static WORD_RE: OnceLock<Regex> = OnceLock::new();
    let env_re = ENV_RE.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=").unwrap());
    let word_re = WORD_RE.get_or_init(|| Regex::new(r"^[\w./+-]+$").unwrap());

    let words: Vec<String> = shlex_split(cmd)?
        .into_iter()
        .filter(|w| !env_re.is_match(w))
        .collect();
    let first = words.first()?;
    if !word_re.is_match(first) {
        return None;
    }
    let (ok, _) = probe(
        &["bash", "-c", r#"command -v -- "$1""#, "_", first],
        10,
        false,
        Some(cwd),
        None,
    );
    if ok {
        None
    } else {
        Some(first.clone())
    }
}

pub fn doctor_checks() -> Vec<(&'static str, String)> {
    let mut checks = vec![doctor_version()];
    let (pr, why) = doctor_project();
    if let Some(ref w) = why {
        checks.push((w.0, w.1.clone()));
    }
    let cfg = if let Some(ref p) = pr {
        p.cfg.clone()
    } else {
        match load_global_config() {
            Ok((c, _)) => c,
            Err(e) => {
                let gwhy = if e.message.is_empty() {
                    "invalid config"
                } else {
                    &e.message
                };
                let already_reported = why
                    .as_ref()
                    .is_some_and(|(st, msg)| *st == "fail" && msg.contains(gwhy));
                if !already_reported {
                    checks.push(("fail", format!("config: {gwhy}")));
                }
                defaults()
            }
        }
    };

    let all_agents = role_agents(&cfg);
    let mut valid_agents = Vec::new();
    for (role, agent) in all_agents {
        let cmd = agent
            .get("cmd")
            .and_then(|v| v.as_str())
            .unwrap_or("claude");
        if !AGENTS.contains(&cmd) {
            checks.push((
                "fail",
                format!(
                    "agents.{role}.cmd is '{cmd}'; use one of: {}",
                    AGENTS.join(", ")
                ),
            ));
        } else {
            valid_agents.push((role, agent));
        }
    }

    checks.extend(doctor_clis(pr.as_ref(), &valid_agents));
    checks.extend(doctor_skills(&valid_agents));

    let (gh_ok, gh_why) = probe(&["gh", "auth", "status"], 30, true, None, None);
    if gh_ok {
        checks.push(("ok", "gh auth: signed in".into()));
    } else {
        checks.push((
            "fail",
            format!("gh auth: not signed in ({gh_why}); run gh auth login"),
        ));
    }

    if let Some(ref p) = pr {
        let test = p.cfg["commands"]["test"].as_str().unwrap_or("");
        if test.is_empty() {
            checks.push((
                "fail",
                "test command: [commands] test is empty in .hive.toml".into(),
            ));
        } else if let Some(missing) = test_program(test, &p.main) {
            checks.push((
                "fail",
                format!("test command: {test} ({missing} not found)"),
            ));
        } else {
            checks.push(("ok", format!("test command: {test}")));
        }
    }

    checks
}

pub fn cmd_doctor(_args: &[String]) -> Result<i32> {
    let checks = doctor_checks();
    let tty = unsafe { libc::isatty(libc::STDOUT_FILENO) != 0 };
    for (status, text) in &checks {
        let color = match *status {
            "ok" => "32",
            "warn" => "33",
            _ => "31",
        };
        if tty {
            println!("\x1b[{color}m{status:<4}\x1b[0m {text}");
        } else {
            println!("{status:<4} {text}");
        }
    }
    let failed = checks.iter().any(|(s, _)| *s == "fail");
    Ok(if failed { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_shlex_split() {
        assert_eq!(
            shlex_split("FOO=1 make test 'a b'").unwrap(),
            vec!["FOO=1", "make", "test", "a b"]
        );
        assert!(shlex_split("unclosed 'quote").is_none());
    }
}
