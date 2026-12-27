use crate::role_box::HostGit;
use crate::store::Store;
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

const MAX_DIFF_BYTES: usize = 512 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffFileStat {
    pub path: String,
    pub status: String,
    pub added: i64,
    pub deleted: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitDiffPayload {
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub files: Vec<DiffFileStat>,
    pub diff: String,
    pub truncated: bool,
}

fn run_git(git: &HostGit, args: &[&str]) -> Result<Option<String>, String> {
    let mut cmd = git.command();
    cmd.args(args);
    let Ok(out) = hive_core::run_command_with_timeout(cmd, Some(GIT_TIMEOUT)) else {
        return Ok(None);
    };
    if out.timed_out {
        return Err("git command timed out".into());
    }
    if out.status_code != 0 {
        return Ok(None);
    }
    Ok(Some(out.stdout))
}

pub fn inspect_git_diff(store: &Store, dir: &Path) -> Result<GitDiffPayload, String> {
    if !dir.is_dir() {
        return Err(format!("directory not found: {}", dir.display()));
    }
    let git = &HostGit::at(store, dir)?;
    let branch = run_git(git, &["rev-parse", "--abbrev-ref", "HEAD"])?.map(|s| s.trim().to_string());
    let head = run_git(git, &["rev-parse", "--short", "HEAD"])?.map(|s| s.trim().to_string());

    let mut numstat_map: HashMap<String, (i64, i64)> = HashMap::new();
    let no_sub = git.no_submodules();
    if let Some(ns) = run_git(git, &[&["diff", "HEAD", "--numstat", "--no-ext-diff", "--no-textconv"], no_sub].concat())? {
        for line in ns.lines() {
            let mut parts = line.splitn(3, '\t');
            let a = parts.next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            let d = parts.next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            if let Some(p) = parts.next() {
                numstat_map.insert(p.to_string(), (a, d));
            }
        }
    }

    let mut files = Vec::new();
    if let Some(porcelain) = run_git(git, &[&["status", "--porcelain"], no_sub].concat())? {
        for line in porcelain.lines() {
            if line.len() < 4 {
                continue;
            }
            let code = line[..2].trim().to_string();
            let path = line[3..].trim().to_string();
            let (added, deleted) = numstat_map.get(&path).copied().unwrap_or((0, 0));
            files.push(DiffFileStat {
                path,
                status: if code.is_empty() { "M".into() } else { code },
                added,
                deleted,
            });
        }
    }

    let raw_diff = run_git(git, &[&["diff", "HEAD", "--no-ext-diff", "--no-textconv"], no_sub].concat())?
        .unwrap_or_default();
    let truncated = raw_diff.len() > MAX_DIFF_BYTES;
    let diff = if truncated {
        raw_diff.chars().take(MAX_DIFF_BYTES).collect()
    } else {
        raw_diff
    };

    Ok(GitDiffPayload {
        path: dir.to_string_lossy().into_owned(),
        branch,
        head,
        files,
        diff,
        truncated,
    })
}
