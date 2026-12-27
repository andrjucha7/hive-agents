use crate::config::{slice_worktree, Project, AGENTS_SKILLS, CLAUDE_SKILLS};
use crate::{
    expand_user, fnmatch, git, notify_queen, now, parse_opts, run_shell, run_with_timeout,
    self_exe_path, shlex_quote, shlex_split, slug, which, HiveError, Result,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const EMPTY_COMMIT: &str = r#"git commit --allow-empty-message -m """#;

const GIT_HOOK_NAMES: &[&str] = &[
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "post-rewrite",
    "post-index-change",
    "reference-transaction",
    "push-to-checkout",
    "pre-auto-gc",
    "sendemail-validate",
];

const PRE_PUSH: &str = "[ \"$HIVE_PUSH\" = 1 ] || { echo \"hive: workers and guards do not push; commit, then \\`hive done\\` tests the branch and hive pushes it\" >&2; exit 1; }\n";

pub fn ai_credit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let ai = r"\[?_?\*?(claude|codex|gemini|pi|cursor|copilot|chatgpt|gpt[-\w.]*|an?\s+ai|ai|llm|hive)\b";
        let pat = format!(
            r"(?i)🤖|(?:^|[^a-z])(generated|edited|updated|written|authored|created|drafted|signed|posted|reviewed|made)\s+(with|by|using|via)\s+{ai}|\bco-authored-by:\s*{ai}|\bai[- ](generated|written|assisted)\b|noreply@anthropic\.com"
        );
        Regex::new(&pat).unwrap()
    })
}

pub fn has_ai_credit(text: &str) -> bool {
    ai_credit_re().is_match(text)
}

pub fn refuse_ai_signature(files: &[&str]) -> Result<()> {
    for f in files {
        let content = fs::read(f)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if has_ai_credit(&content) {
            return Err(HiveError::new(format!(
                "remove the AI signature (\"Generated with \u{2026}\", \"Co-Authored-By: <AI>\", 🤖) from {f}, then run `hive done` again"
            )));
        }
    }
    Ok(())
}

pub fn commit_msg_problem(text: &str) -> Option<String> {
    static SCISSORS: OnceLock<Regex> = OnceLock::new();
    static TRAILER: OnceLock<Regex> = OnceLock::new();
    let scissors = SCISSORS.get_or_init(|| Regex::new(r"(?m)^# -+ >8 -+$").unwrap());
    let trailer = TRAILER.get_or_init(|| {
        Regex::new(r"(?im)^\s*(co-authored-by|generated\s+(with|by))\b").unwrap()
    });

    let cut = scissors.split(text).next().unwrap_or(text);
    let body: String = cut
        .lines()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    let body = body.trim();
    if has_ai_credit(body) || trailer.is_match(body) {
        return Some(format!(
            "remove the AI signature (Co-Authored-By, Generated with \u{2026}); commit messages stay empty: {EMPTY_COMMIT}"
        ));
    }
    if !body.is_empty() {
        return Some(format!("commit messages stay empty: {EMPTY_COMMIT}"));
    }
    None
}

pub fn hook_commit_msg(path: &str) -> Result<()> {
    let text = if path.is_empty() {
        String::new()
    } else {
        fs::read(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    };
    if let Some(why) = commit_msg_problem(&text) {
        return Err(HiveError::new(why));
    }
    Ok(())
}

pub fn install_git_hooks(pr: &Project, sid: &str, wt: &Path) -> Result<()> {
    let d = pr.slice_dir(sid)?.join("git-hooks");
    fs::create_dir_all(&d)
        .map_err(|e| HiveError::new(format!("cannot create git-hooks dir: {e}")))?;
    if git(&["config", "extensions.worktreeConfig"], Some(wt), false)? == "true" {
        let _ = git(
            &["config", "--worktree", "--unset", "core.hooksPath"],
            Some(wt),
            false,
        );
    }
    let orig_raw = git(&["config", "core.hooksPath"], Some(wt), false)?;
    let orig = if !orig_raw.is_empty() {
        let exp = expand_user(&orig_raw);
        if exp.is_absolute() {
            exp
        } else {
            wt.join(exp)
        }
    } else {
        let common = git(
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            Some(wt),
            true,
        )?;
        PathBuf::from(common).join("hooks")
    };
    let me = shlex_quote(&self_exe_path().to_string_lossy());
    let commit_msg_check = format!("{me} hook commit-msg \"$1\" || exit 1\n");
    for &name in GIT_HOOK_NAMES {
        let check = match name {
            "commit-msg" => commit_msg_check.as_str(),
            "pre-push" => PRE_PUSH,
            _ => "",
        };
        let h = shlex_quote(&orig.join(name).to_string_lossy());
        let f = d.join(name);
        let script = format!("#!/bin/sh\n{check}[ -x {h} ] && exec {h} \"$@\"\nexit 0\n");
        fs::write(&f, script)
            .map_err(|e| HiveError::new(format!("cannot write hook {}: {e}", f.display())))?;
        let _ = fs::set_permissions(&f, fs::Permissions::from_mode(0o755));
    }
    git(&["config", "extensions.worktreeConfig", "true"], Some(wt), true)?;
    git(
        &[
            "config",
            "--worktree",
            "core.hooksPath",
            &d.to_string_lossy(),
        ],
        Some(wt),
        true,
    )?;
    Ok(())
}

pub fn fingerprint(wt: &Path) -> Result<String> {
    let mut h = Sha256::new();
    let head = git(&["rev-parse", "HEAD"], Some(wt), true)?;
    h.update(head.as_bytes());
    let diff = run_with_timeout("git", &["diff", "HEAD"], Some(wt), None, None)
        .map(|r| r.stdout)
        .unwrap_or_default();
    h.update(diff.as_bytes());
    let untracked = git(
        &["ls-files", "--others", "--exclude-standard"],
        Some(wt),
        false,
    )?;
    h.update(untracked.as_bytes());
    Ok(format!("{:x}", h.finalize()))
}

pub fn run_tests(
    pr: &Project,
    sid: &str,
    st: &Map<String, Value>,
    wt: &Path,
) -> Result<(i32, String, u64)> {
    let t0 = Instant::now();
    let test_cmd = pr.cfg["commands"]["test"].as_str().unwrap_or("");
    let timeout_secs = pr.cfg["commands"]["test_timeout"].as_u64().unwrap_or(3600);
    let mut extra_env: Vec<(String, String)> = Vec::new();
    let port_env = pr.cfg["ports"]["env"].as_str().unwrap_or("");
    if !port_env.is_empty()
        && let Some(p) = st.get("port").and_then(|v| v.as_u64())
        && p > 0
    {
        extra_env.push((port_env.to_string(), p.to_string()));
    }
    let env_refs: Vec<(&str, &str)> = extra_env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    let (code, out) = match run_shell(
        test_cmd,
        Some(wt),
        if env_refs.is_empty() {
            None
        } else {
            Some(&env_refs)
        },
        Some(Duration::from_secs(timeout_secs)),
    ) {
        Ok(res) if res.timed_out => (124, format!("{}{}\n(timed out)", res.stdout, res.stderr)),
        Ok(res) => (res.status_code, format!("{}{}", res.stdout, res.stderr)),
        Err(e) => (127, format!("failed to run test command: {e}")),
    };
    let log_path = pr.slice_dir(sid)?.join("test.log");
    let _ = fs::write(&log_path, &out);
    Ok((code, out, t0.elapsed().as_secs()))
}

const GENERIC_NEVER: &[(&str, &str)] = &[
    (r"\bgh(-axi)?\s+pr\s+merge\b", "merging is the founder's job"),
    (
        r"\bgh(-axi)?\s+repo\s+(edit|delete|rename|archive|create|transfer)\b",
        "no repository settings changes",
    ),
    (
        r"\bgh(-axi)?\s+(secret|variable|ruleset|workflow\s+(enable|disable))\b",
        "no GitHub settings changes",
    ),
    (r"\bgh(-axi)?\s+release\b", "releases are the founder's job"),
    (
        r"\bgit\s+stash\s*($|[;&|])",
        "no bare git stash; use git stash push -m <message> or a commit",
    ),
    (
        r"\b(pkill|killall)\b",
        "no pkill/killall; stop your own process by PID or use the project's stop command",
    ),
    (r"--no-sandbox\b", "never run Chrome with --no-sandbox"),
    (
        r"\bgit\s+add\s+(-A|--all|\.(\s|$)|-u\b)",
        "stage explicit paths only",
    ),
    (
        r"\bgit\s+commit\s+[^\n]*(-a\b|--all\b|-am\b)",
        "stage explicit paths only",
    ),
    (r"\bprettier\b", "no prettier"),
    (
        r"\bgit\s+(reset\s+--hard\s+origin/main|checkout\s+main\b|switch\s+main\b)",
        "stay on your own branch",
    ),
    (
        r"\bgit\s+merge(\s|$)",
        "rebase onto origin/main instead of merging; merging to main is the founder's job",
    ),
    (
        r"\bHIVE_PUSH\s*=",
        "only hive pushes: commit, then `hive done` tests and pushes the branch",
    ),
    (
        r"--no-verify\b|\bgit\s+(-C\s+\S+\s+)?commit\b[^\n;&|]*\s-n\b",
        "the git hooks stay on (no --no-verify)",
    ),
    (
        r"(?i)\bcore\.hookspath\b|\bGIT_CONFIG_(COUNT|KEY_|VALUE_|PARAMETERS)",
        "the git hooks stay as hive installed them",
    ),
];

fn check_gh_api(seg: &str) -> Option<&'static str> {
    static GH_API: OnceLock<Regex> = OnceLock::new();
    static METHOD: OnceLock<Regex> = OnceLock::new();
    static FIELDS: OnceLock<Regex> = OnceLock::new();
    let gh_api = GH_API.get_or_init(|| Regex::new(r"\bgh\s+api\b").unwrap());
    let method_re = METHOD.get_or_init(|| Regex::new(r"(?:-X|--method)\s*=?\s*([A-Za-z]+)").unwrap());
    let fields_re = FIELDS.get_or_init(|| Regex::new(r"\s(-f|-F|--field|--raw-field|--input)\b").unwrap());

    if !gh_api.is_match(seg) {
        return None;
    }
    if let Some(caps) = method_re.captures(seg) {
        if caps[1].to_uppercase() != "GET" {
            return Some("gh api writes are not allowed (no settings or merge changes through the API)");
        }
        return None;
    }
    if fields_re.is_match(seg) {
        return Some("gh api with fields is a write; not allowed");
    }
    None
}

fn check_ai_credit(cmd: &str, cwd: &str) -> Option<String> {
    static GH_TEXT: OnceLock<Regex> = OnceLock::new();
    static BODY_FILE: OnceLock<Regex> = OnceLock::new();
    let gh_text = GH_TEXT.get_or_init(|| {
        Regex::new(r"\bgh(-axi)?\s+(pr|issue)\s+(create|edit|comment|review)\b|\bgit\s+(-C\s+\S+\s+)?commit\b").unwrap()
    });
    let body_file = BODY_FILE.get_or_init(|| {
        Regex::new(r#"(?:--body-file|--file|-F)[\s=]+("[^"]+"|'[^']+'|\S+)"#).unwrap()
    });

    if !gh_text.is_match(cmd) {
        return None;
    }
    let mut texts = vec![cmd.to_string()];
    for caps in body_file.captures_iter(cmd) {
        let raw = caps[1].trim_matches(|c| c == '"' || c == '\'');
        let exp = expand_user(raw);
        let p = if exp.is_absolute() {
            exp
        } else {
            Path::new(cwd).join(exp)
        };
        if let Ok(bytes) = fs::read(&p) {
            texts.push(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    if texts.iter().any(|t| has_ai_credit(t)) {
        return Some(
            "remove the AI signature (\"Generated with \u{2026}\", \"Edited by \u{2026}\", \"Co-Authored-By: <AI>\", 🤖) \
             from the commit message or the PR or issue text, then run the command again"
                .into(),
        );
    }
    None
}

fn check_commit_msg(seg: &str) -> Option<String> {
    static COMMIT_RE: OnceLock<Regex> = OnceLock::new();
    let re = COMMIT_RE.get_or_init(|| Regex::new(r"\bgit\s+(?:-C\s+\S+\s+)?commit\b(.*)").unwrap());
    let caps = re.captures(seg)?;
    let Some(toks) = shlex_split(&caps[1]) else {
        return Some(format!("commit with an empty message: {EMPTY_COMMIT}"));
    };
    let has_no_edit = toks.iter().any(|t| t == "--no-edit");
    let has_amend = toks.iter().any(|t| t == "--amend");
    let has_msg_flag = toks
        .iter()
        .any(|t| matches!(t.as_str(), "-m" | "-F" | "--file" | "-c" | "-C"));
    if has_no_edit && has_amend && !has_msg_flag {
        return None;
    }
    let mut msgs: Vec<String> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i].as_str();
        if (t == "-m" || t == "--message") && i + 1 < toks.len() {
            msgs.push(toks[i + 1].clone());
            i += 2;
            continue;
        }
        if let Some(rest) = t.strip_prefix("--message=") {
            msgs.push(rest.to_string());
        } else if let Some(rest) = t.strip_prefix("-m")
            && !rest.is_empty()
        {
            msgs.push(rest.to_string());
        } else if matches!(
            t,
            "-F" | "--file"
                | "-c"
                | "-C"
                | "--reuse-message"
                | "--reedit-message"
                | "--fixup"
                | "--squash"
        ) || t.starts_with("--file=")
            || t.starts_with("--reuse-message=")
            || t.starts_with("--reedit-message=")
            || t.starts_with("--fixup=")
            || t.starts_with("--squash=")
        {
            return Some(format!("commit messages stay empty: {EMPTY_COMMIT}"));
        }
        i += 1;
    }
    if toks.iter().any(|t| t == "--allow-empty-message")
        && !msgs.is_empty()
        && msgs.iter().all(|x| x.trim().is_empty())
    {
        return None;
    }
    Some(format!("commit messages stay empty: {EMPTY_COMMIT}"))
}

fn check_push(seg: &str, own: Option<&str>) -> Option<String> {
    static PUSH_RE: OnceLock<Regex> = OnceLock::new();
    let re = PUSH_RE.get_or_init(|| Regex::new(r"\bgit\s+(?:-C\s+\S+\s+)?push\b(.*)").unwrap());
    let caps = re.captures(seg)?;
    let own = match own {
        Some(o) if !o.is_empty() => o,
        _ => return Some("only workers and the guard push, and only their own branch".into()),
    };
    let rest = caps[1].trim();
    let toks = if rest.is_empty() {
        Vec::new()
    } else {
        match shlex_split(rest) {
            Some(v) => v,
            None => {
                return Some(
                    "could not read this git push command; write it on one line without odd quoting"
                        .into(),
                )
            }
        }
    };
    let mut pos = Vec::new();
    for t in &toks {
        if t.starts_with('-') {
            if matches!(
                t.as_str(),
                "-f" | "--force" | "--mirror" | "--all" | "--tags" | "--delete" | "-d" | "--prune"
            ) || t.starts_with("--force=")
            {
                return Some(format!(
                    "git push {t} is not allowed (use --force-with-lease on your own branch after a rebase)"
                ));
            }
        } else {
            pos.push(t.as_str());
        }
    }
    let refspecs = if pos.len() > 1 { &pos[1..] } else { &[] };
    if refspecs.is_empty() {
        let cur = git(&["rev-parse", "--abbrev-ref", "HEAD"], None, false).unwrap_or_default();
        return if cur == own {
            None
        } else {
            Some(format!("you are on {cur}; push only {own}"))
        };
    }
    for &r in refspecs {
        if r.starts_with('+') || r.starts_with(':') {
            return Some("deleting or force-updating remote refs is not allowed".into());
        }
        let dst = match r.split_once(':') {
            Some((_, d)) if !d.is_empty() => d.to_string(),
            Some((s, _)) => s.to_string(),
            None => r.to_string(),
        };
        let dst = if dst == "HEAD" {
            git(&["rev-parse", "--abbrev-ref", "HEAD"], None, false).unwrap_or_default()
        } else {
            dst
        };
        let dst = dst.strip_prefix("refs/heads/").unwrap_or(&dst);
        if dst != own {
            return Some(format!("push only your own branch {own} (not {dst})"));
        }
    }
    None
}

fn split_segments(cmd: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"&&|\|\||;|\n|\|").unwrap());
    re.split(cmd)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

fn normalize_path(p: &Path) -> PathBuf {
    if let Ok(c) = fs::canonicalize(p) {
        return c;
    }
    let mut comps = Vec::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                comps.pop();
            }
            other => comps.push(other),
        }
    }
    comps.iter().collect()
}

fn secret_read(path: &str, cwd: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let Ok(pr) = Project::find() else {
        return false;
    };
    let Some(pats) = pr.cfg.get("secret_paths").and_then(|v| v.as_array()) else {
        return false;
    };
    let exp = expand_user(path);
    let full = normalize_path(&if exp.is_absolute() {
        exp
    } else {
        Path::new(cwd).join(exp)
    });
    let cwd_norm = normalize_path(Path::new(cwd));
    let rel = full
        .strip_prefix(&cwd_norm)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| full.to_string_lossy().into_owned());
    let full_str = full.to_string_lossy().into_owned();

    for pat_v in pats {
        let Some(pat) = pat_v.as_str() else {
            continue;
        };
        let p = if let Some(rest) = pat.strip_prefix("//") {
            format!("/{rest}")
        } else {
            pat.strip_prefix("./").unwrap_or(pat).trim_start_matches('/').to_string()
        };
        let star_p = format!("**/{p}");
        for c in [&rel, &full_str] {
            let name = Path::new(c)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if fnmatch(c, &p) || fnmatch(c, &star_p) || fnmatch(&name, &p) {
                return true;
            }
        }
    }
    false
}

fn skill_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for raw in [AGENTS_SKILLS, CLAUDE_SKILLS] {
        let p = expand_user(raw);
        roots.push(p.clone());
        if let Ok(r) = fs::canonicalize(&p)
            && !roots.contains(&r)
        {
            roots.push(r);
        }
    }
    roots
}

fn skill_write_blocked(path: &str, cwd: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let mut p = expand_user(path);
    if !p.is_absolute() {
        p = Path::new(cwd).join(p);
    }
    let mut candidates = vec![p.clone()];
    if let Ok(c) = fs::canonicalize(&p) {
        candidates.push(c);
    } else {
        candidates.push(normalize_path(&p));
    }
    for root in skill_roots() {
        for c in &candidates {
            if c == &root || c.starts_with(&root) {
                return true;
            }
        }
    }
    false
}

fn check_skill_write(cmd: &str) -> Option<&'static str> {
    static SKILLS_PATH: OnceLock<Regex> = OnceLock::new();
    static WRITE_CMD: OnceLock<Regex> = OnceLock::new();
    static INTERP: OnceLock<Regex> = OnceLock::new();
    static INTERP_OP: OnceLock<Regex> = OnceLock::new();

    let skills_path = SKILLS_PATH.get_or_init(|| Regex::new(r"(\.agents/skills|\.claude/skills)").unwrap());
    if !skills_path.is_match(cmd) {
        return None;
    }
    let write_cmd = WRITE_CMD.get_or_init(|| {
        Regex::new(r"(?:>>?|\b(?:rm|mv|cp|tee|touch|chmod|chown|ln|mkdir|rmdir|truncate|dd|sed\s+-i|perl\s+-i|install)\b)").unwrap()
    });
    if write_cmd.is_match(cmd) {
        return Some("skills folders (~/.agents/skills, ~/.claude/skills) are read-only for workers and guards");
    }
    let interp = INTERP.get_or_init(|| Regex::new(r"\b(python3?|node|ruby)\b").unwrap());
    let interp_op = INTERP_OP.get_or_init(|| Regex::new(r"(write|open\(|unlink|rmdir|rename)").unwrap());
    if interp.is_match(cmd) && interp_op.is_match(cmd) {
        return Some("skills folders (~/.agents/skills, ~/.claude/skills) are read-only for workers and guards");
    }
    None
}

pub fn hook_pretool() -> Result<i32> {
    let mut raw = String::new();
    io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| HiveError::new(format!("cannot read stdin: {e}")))?;
    let data: Value = serde_json::from_str(&raw)
        .map_err(|e| HiveError::new(format!("invalid JSON on stdin: {e}")))?;

    let tool = data.get("tool_name").and_then(|v| v.as_str()).unwrap_or("");
    let cwd = data
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| ".".into())
        });
    let tool_input = data.get("tool_input").and_then(|v| v.as_object());

    if tool == "Read" {
        let path = tool_input
            .and_then(|m| m.get("file_path"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if secret_read(path, &cwd) {
            eprintln!("hive blocked this read: {path} is in secret_paths");
            return Ok(2);
        }
        return Ok(0);
    }

    if tool == "Write" || tool == "Edit" {
        if matches!(
            env::var("HIVE_ROLE").ok().as_deref(),
            Some("worker" | "guard")
        ) {
            let path = tool_input
                .and_then(|m| m.get("file_path"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if skill_write_blocked(path, &cwd) {
                eprintln!(
                    "hive blocked this write: skills folders (~/.agents/skills, ~/.claude/skills) are read-only for workers and guards"
                );
                return Ok(2);
            }
        }
        return Ok(0);
    }

    if tool != "Bash" {
        return Ok(0);
    }

    let cmd = tool_input
        .and_then(|m| m.get("command"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let (project_never, own): (Vec<(String, String)>, Option<String>) = match Project::find() {
        Ok(pr) => {
            let pn = pr
                .cfg
                .get("never")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|n| {
                            let pat = n.get("pattern")?.as_str()?.to_string();
                            let reason = n
                                .get("reason")
                                .and_then(|v| v.as_str())
                                .unwrap_or("project rule")
                                .to_string();
                            Some((pat, reason))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let own = env::var("HIVE_SLICE")
                .ok()
                .filter(|s| !s.is_empty())
                .and_then(|sid| pr.load(&sid))
                .and_then(|st| st.get("branch").and_then(|v| v.as_str()).map(|s| s.to_string()));
            (pn, own)
        }
        Err(_) => (Vec::new(), None),
    };

    let mut problems: Vec<String> = Vec::new();
    for &(pat, why) in GENERIC_NEVER {
        if let Ok(re) = Regex::new(pat)
            && re.is_match(cmd)
        {
            problems.push(why.to_string());
        }
    }
    for (pat, why) in &project_never {
        if !why.is_empty()
            && let Ok(re) = Regex::new(pat)
            && re.is_match(cmd)
        {
            problems.push(why.clone());
        }
    }
    if let Some(credit) = check_ai_credit(cmd, &cwd) {
        problems.push(credit);
    }

    if matches!(
        env::var("HIVE_ROLE").ok().as_deref(),
        Some("worker" | "guard")
    ) {
        static R1: OnceLock<Regex> = OnceLock::new();
        static R2: OnceLock<Regex> = OnceLock::new();
        static R3: OnceLock<Regex> = OnceLock::new();
        static R4: OnceLock<Regex> = OnceLock::new();
        if R1
            .get_or_init(|| Regex::new(r"\bhive\s+(merge|revert)\b").unwrap())
            .is_match(cmd)
        {
            problems.push("only the queen merges or reverts a slice".into());
        }
        if R2
            .get_or_init(|| Regex::new(r"\bhive\s+set\b|--oversize\b").unwrap())
            .is_match(cmd)
        {
            problems.push("only the queen changes a slice's state or plans it as oversize".into());
        }
        if R3
            .get_or_init(|| {
                Regex::new(
                    r"\bHIVE_(ROLE|SLICE|MAIN)\s*=|(-u|--unset)[\s=]+HIVE_|\bunset\s+[^;&|]*\bHIVE_",
                )
                .unwrap()
            })
            .is_match(cmd)
        {
            problems.push(
                "hive's session variables (HIVE_ROLE, HIVE_SLICE, HIVE_MAIN) stay as hive set them"
                    .into(),
            );
        }
        if R4
            .get_or_init(|| {
                Regex::new(r"\bhive\s+(stop\b|board\s+clear\b)|\bhive\b[^;&|\n]*\s--stop\b").unwrap()
            })
            .is_match(cmd)
        {
            problems.push("only the founder or the queen stops the queen".into());
        }
        if let Some(sw) = check_skill_write(cmd) {
            problems.push(sw.into());
        }
    }

    for seg in split_segments(cmd) {
        if let Some(c) = check_gh_api(&seg) {
            problems.push(c.into());
        }
        if let Some(c) = check_push(&seg, own.as_deref()) {
            problems.push(c);
        }
        if let Some(c) = check_commit_msg(&seg) {
            problems.push(c);
        }
    }

    if !problems.is_empty() {
        let mut seen = HashSet::new();
        let dedup: Vec<String> = problems
            .into_iter()
            .filter(|p| seen.insert(p.clone()))
            .collect();
        eprintln!("hive blocked this command: {}", dedup.join("; "));
        return Ok(2);
    }
    Ok(0)
}

pub fn hook_stop() -> Result<i32> {
    let mut raw = String::new();
    io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| HiveError::new(format!("cannot read stdin: {e}")))?;
    let data: Value = serde_json::from_str(&raw).unwrap_or(Value::Object(Map::new()));

    let role = env::var("HIVE_ROLE").unwrap_or_default();
    let sid = env::var("HIVE_SLICE").unwrap_or_default();
    if !matches!(role.as_str(), "worker" | "guard") || sid.is_empty() {
        return Ok(0);
    }
    let pr = Project::find()?;
    let mut st = pr.load(&sid).unwrap_or_default();
    let sd = pr.slice_dir(&sid)?;
    if sd.join("question.md").exists() {
        return Ok(0);
    }
    if st.get("status").and_then(|v| v.as_str()) == Some("red") {
        return Ok(0);
    }
    let wt_str = st
        .get("worktree")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| data.get("cwd").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
        .unwrap_or(".");
    let wt = PathBuf::from(wt_str);
    let base_branch = st
        .get("base")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&pr.base);
    let base = format!("origin/{base_branch}");
    let committed = run_with_timeout(
        "git",
        &["diff", "--quiet", &format!("{base}...HEAD")],
        Some(&wt),
        None,
        None,
    )
    .map(|r| r.status_code != 0)
    .unwrap_or(false);
    let dirty = !git(&["status", "--porcelain"], Some(&wt), false)?.is_empty();
    if !committed && !dirty {
        return Ok(0);
    }
    let test = pr.cfg["commands"]["test"].as_str().unwrap_or("");
    if test.is_empty() {
        return Ok(0);
    }
    let fp = fingerprint(&wt)?;
    if st.get("green_fp").and_then(|v| v.as_str()) == Some(fp.as_str()) {
        return Ok(0);
    }
    let log = sd.join("test.log");
    let (code, output, took) = run_tests(&pr, &sid, &st, &wt)?;
    st = pr.load(&sid).unwrap_or_default();
    if code == 0 {
        st.insert("green_fp".into(), Value::String(fp));
        st.insert("red_stops".into(), Value::Number(0.into()));
        st.insert(
            "last_test".into(),
            Value::String(format!("pass {} ({took}s)", now())),
        );
        pr.save(&sid, &mut st)?;
        return Ok(0);
    }
    let red_stops = st.get("red_stops").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
    st.insert("red_stops".into(), Value::Number(red_stops.into()));
    st.insert(
        "last_test".into(),
        Value::String(format!("FAIL {} ({took}s, exit {code})", now())),
    );
    pr.save(&sid, &mut st)?;
    let limit = pr.cfg["gate"]["max_red_stops"].as_i64().unwrap_or(5);
    if red_stops >= limit {
        st.insert("status".into(), Value::String("red".into()));
        pr.save(&sid, &mut st)?;
        notify_queen(
            &pr,
            &format!(
                "[hive] {sid}: tests still red after {limit} tries; the {role} stopped. Log: {}",
                log.display()
            ),
        );
        return Ok(0);
    }
    let lines: Vec<&str> = output.trim().lines().collect();
    let tail = lines[lines.len().saturating_sub(60)..].join("\n");
    eprintln!(
        "hive: `{test}` is red (exit {code}); you cannot finish yet. Fix it, or `hive ask` if blocked. Full log: {}\n\n{tail}",
        log.display()
    );
    Ok(2)
}

pub fn cmd_check_commits(args: &[String]) -> Result<i32> {
    let o = parse_opts(args, &[("base", true)])?;
    if !o.positionals.is_empty() {
        return Err(HiveError::new("usage: hive check-commits [--base REF]"));
    }
    let base = o.value("base").unwrap_or("origin/main");
    let range = format!("{base}..HEAD");
    let res = run_with_timeout("git", &["rev-list", &range], None, None, None)
        .map_err(|e| HiveError::new(format!("check-commits: git failed: {e}")))?;
    if res.status_code != 0 {
        let err = if !res.stderr.trim().is_empty() {
            res.stderr.trim()
        } else {
            res.stdout.trim()
        };
        return Err(HiveError::new(format!(
            "check-commits: cannot list {range}: {err}"
        )));
    }
    let shas: Vec<&str> = res
        .stdout
        .lines()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let mut bad = Vec::new();
    for sha in &shas {
        let msg = run_with_timeout("git", &["log", "-1", "--format=%B", sha], None, None, None)
            .map_err(|e| HiveError::new(format!("git log failed: {e}")))?
            .stdout;
        if let Some(why) = commit_msg_problem(&msg) {
            let short: String = sha.chars().take(8).collect();
            bad.push(format!("{short}: {why}"));
        }
    }
    if !bad.is_empty() {
        for line in &bad {
            eprintln!("{line}");
        }
        return Ok(1);
    }
    println!("check-commits: {} commits clean", shas.len());
    Ok(0)
}

fn parse_agy_json(raw: &str) -> std::result::Result<Map<String, Value>, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("agy produced empty output".into());
    }
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(text) {
        return Ok(obj);
    }
    for line in text.lines().rev() {
        let l = line.trim();
        if l.starts_with('{')
            && l.ends_with('}')
            && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(l)
        {
            return Ok(obj);
        }
    }
    Err("agy output is not valid JSON".into())
}

pub fn cmd_crosscheck(args: &[String]) -> Result<()> {
    let o = parse_opts(
        args,
        &[
            ("model", true),
            ("effort", true),
            ("timeout", true),
            ("json", false),
        ],
    )?;
    if o.positionals.len() != 1 {
        return Err(HiveError::new(
            "usage: hive crosscheck <slice> [--model M] [--effort E] [--timeout S] [--json]",
        ));
    }
    if which("agy").is_none() {
        return Err(HiveError::new(
            "agy is not on PATH; install Antigravity CLI to run cross-checks",
        ));
    }
    let pr = Project::find()?;
    let sid = slug(&o.positionals[0]);
    let Some(mut st) = pr.load(&sid) else {
        return Err(HiveError::new(format!("unknown slice {sid}")));
    };
    let wt = slice_worktree(&st);
    if !wt.exists() {
        return Err(HiveError::new(format!(
            "{sid} has no worktree at {}",
            wt.display()
        )));
    }
    let base_branch = st
        .get("base")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&pr.base);
    let base = format!("origin/{base_branch}");
    let files = git(
        &["diff", "--name-only", &format!("{base}...HEAD")],
        Some(&wt),
        false,
    )?;
    let sd = pr.slice_dir(&sid)?;
    let brief_path = sd.join("brief.md");
    let brief_text: String = if brief_path.is_file() {
        fs::read_to_string(&brief_path)
            .unwrap_or_default()
            .chars()
            .take(4000)
            .collect()
    } else {
        String::new()
    };
    let cfg = pr
        .cfg
        .get("agents")
        .and_then(|a| a.get("crosscheck"))
        .and_then(|v| v.as_object());
    let model = o
        .value("model")
        .map(|s| s.to_string())
        .or_else(|| {
            cfg.and_then(|c| c.get("model"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    let effort = o
        .value("effort")
        .map(|s| s.to_string())
        .or_else(|| {
            cfg.and_then(|c| c.get("effort"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    let timeout_val = o
        .value("timeout")
        .map(|s| s.parse::<i64>())
        .unwrap_or_else(|| {
            Ok(cfg
                .and_then(|c| c.get("timeout"))
                .and_then(|v| v.as_i64())
                .unwrap_or(300))
        });
    let timeout = match timeout_val {
        Ok(t) if t > 0 => t as u64,
        _ => return Err(HiveError::new("--timeout must be a positive integer (seconds)")),
    };

    let files_disp = if files.is_empty() { "(none)" } else { &files };
    let brief_sec = if brief_text.is_empty() {
        String::new()
    } else {
        format!("Brief:\n{brief_text}\n\n")
    };
    let prompt = format!(
        "Read-only cross-check of slice {sid} in this git worktree (do not edit files).\n\
         Base: {base}. Changed files:\n{files_disp}\n\n\
         {brief_sec}\
         Inspect `git diff {base}...HEAD` and report concrete bugs, security issues, or spec gaps \
         ranked H/M/L with file paths and line numbers. If there are none, say so clearly."
    );

    let timeout_arg = format!("{timeout}s");
    let print_arg = format!("--print={prompt}");
    let mut argv = vec![
        "--mode",
        "plan",
        "--sandbox",
        "--output-format",
        "json",
        "--print-timeout",
        &timeout_arg,
    ];
    if !model.is_empty() {
        argv.push("--model");
        argv.push(&model);
    }
    if !effort.is_empty() {
        argv.push("--effort");
        argv.push(&effort);
    }
    argv.push(&print_arg);

    let res = run_with_timeout(
        "agy",
        &argv,
        Some(&wt),
        None,
        Some(Duration::from_secs(timeout + 30)),
    )
    .map_err(|e| HiveError::new(format!("agy crosscheck failed: {e}")))?;
    if res.timed_out {
        return Err(HiveError::new(format!(
            "agy crosscheck timed out after {timeout}s"
        )));
    }
    let data = match parse_agy_json(&res.stdout) {
        Ok(d) => d,
        Err(e) => {
            let src = if !res.stderr.trim().is_empty() {
                res.stderr.trim()
            } else {
                res.stdout.trim()
            };
            let lines: Vec<&str> = src.lines().collect();
            let tail = lines[lines.len().saturating_sub(3)..].join(" | ");
            return Err(HiveError::new(format!("agy crosscheck failed ({e}): {tail}")));
        }
    };
    let status = data
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let response = data
        .get("response")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if status != "SUCCESS" || response.is_empty() {
        let st_disp = if status.is_empty() {
            "missing"
        } else {
            &status
        };
        let detail = if !response.is_empty() {
            response.chars().take(300).collect::<String>()
        } else {
            res.stderr.trim().to_string()
        };
        return Err(HiveError::new(format!(
            "agy crosscheck failed (status={st_disp}): {detail}"
        )));
    }
    let report_path = sd.join("crosscheck.md");
    fs::write(&report_path, format!("{response}\n"))
        .map_err(|e| HiveError::new(format!("cannot write crosscheck.md: {e}")))?;
    let conv_id = data
        .get("conversation_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let dur = data.get("duration_seconds").cloned().unwrap_or(Value::Null);
    st.insert(
        "crosscheck".into(),
        json!({
            "status": status,
            "at": now(),
            "model": model,
            "conversation_id": conv_id,
            "duration_seconds": dur,
            "report": report_path.to_string_lossy(),
        }),
    );
    pr.save(&sid, &mut st)?;
    if o.flag("json") {
        let payload = json!({
            "slice": sid,
            "status": status,
            "report_path": report_path.to_string_lossy(),
            "conversation_id": conv_id,
            "duration_seconds": dur,
            "response": response,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    } else {
        println!("{response}");
    }
    Ok(())
}
