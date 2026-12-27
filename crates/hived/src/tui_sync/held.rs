//! Which CLI session a codex or agy process made itself (M6-R168): both hold a file open
//! that has the session's id in its name, for as long as they run. A child that the CLI
//! starts, or another run in the same folder, holds its own.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const MAX_DEPTH: usize = 8;

/// A codex or agy that started without a session id.
pub(super) struct Fresh {
    /// The first process in the terminal and its `/proc/<pid>/stat` start time.
    pub proc: Option<(u32, String)>,
    /// The CLI's sessions from before the start.
    pub before: HashSet<String>,
}

fn base(home: &Path, cli: &str) -> PathBuf {
    home.join(match cli {
        "codex" => ".codex",
        _ => ".gemini/antigravity-cli",
    })
}

/// The id in the name of a codex rollout file.
fn rollout_id(name: &str) -> Option<String> {
    let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    uuid::Uuid::parse_str(id).ok().map(|_| id.to_string())
}

/// The ids of all sessions that the CLI has files of.
pub(super) fn all(home: &Path, cli: &str) -> HashSet<String> {
    let root = super::root_of(home, cli);
    let dirs = match cli {
        "codex" => super::days(&root),
        _ => vec![root],
    };
    let names = dirs
        .iter()
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        .filter_map(|e| e.file_name().into_string().ok());
    match cli {
        "codex" => names.filter_map(|n| rollout_id(&n)).collect(),
        _ => names.collect(),
    }
}

/// The open files of `pid` beneath `base`.
fn open_files(pid: u32, base: &Path) -> Vec<PathBuf> {
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd"));
    fds.into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter_map(|p| p.strip_prefix(base).ok().map(Path::to_path_buf))
        .collect()
}

fn child_map() -> HashMap<u32, Vec<u32>> {
    let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
    let all = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    for e in all {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(ppid) = stat
            .rsplit(')')
            .next()
            .and_then(|rest| rest.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        map.entry(ppid).or_default().push(pid);
    }
    map
}

/// Walks down from `root` until a level has open files, capping depth and breaking cycles.
fn walk_until_files<F, C>(root: u32, mut open: F, children_of: C) -> Vec<PathBuf>
where
    F: FnMut(u32) -> Vec<PathBuf>,
    C: FnOnce() -> HashMap<u32, Vec<u32>>,
{
    let mut visited = HashSet::from([root]);
    let mut level = vec![root];
    let mut children_of = Some(children_of);
    let mut map: Option<HashMap<u32, Vec<u32>>> = None;
    for _ in 0..=MAX_DEPTH {
        let files: Vec<PathBuf> = level.iter().flat_map(|&p| open(p)).collect();
        if !files.is_empty() {
            return files;
        }
        let by_parent = map.get_or_insert_with(|| children_of.take().unwrap()());
        let mut next = Vec::new();
        for p in level {
            for &c in by_parent.get(&p).into_iter().flatten() {
                if visited.insert(c) {
                    next.push(c);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    Vec::new()
}

/// Like `ids`, only if `pid` (> 1) is still the same process instance (`start`).
pub(super) fn ids_if_same(pid: u32, start: &str, home: &Path, cli: &str) -> HashSet<String> {
    if pid <= 1 || super::super::started(pid).as_deref() != Some(start) {
        return HashSet::new();
    }
    ids(pid, home, cli)
}

/// The sessions that the CLI under `pid` holds. The CLI is the first process down from `pid`
/// with any file of the CLI's folder open (a launcher has none); what runs below it is not it.
pub(super) fn ids(pid: u32, home: &Path, cli: &str) -> HashSet<String> {
    let Ok(base) = base(home, cli).canonicalize() else {
        return HashSet::new();
    };
    walk_until_files(pid, |p| open_files(p, &base), child_map)
        .iter()
        .filter_map(|f| id_of(cli, f))
        .collect()
}

/// Like `ids`, each with the process that holds its file, on a process list that is read already.
pub(super) fn held_by(
    pid: u32,
    home: &Path,
    cli: &str,
    children: &HashMap<u32, Vec<u32>>,
) -> Vec<(u32, String)> {
    let Ok(base) = base(home, cli).canonicalize() else {
        return Vec::new();
    };
    let mut held = Vec::new();
    walk_until_files(
        pid,
        |p| {
            let files = open_files(p, &base);
            held.extend(files.iter().filter_map(|f| Some((p, id_of(cli, f)?))));
            files
        },
        || children.clone(),
    );
    held.sort();
    held.dedup();
    held
}

fn id_of(cli: &str, file: &Path) -> Option<String> {
    let name = file.file_name()?.to_str()?;
    match cli {
        "codex" if file.starts_with("sessions") => rollout_id(name),
        "agy" if file.starts_with("presence") => name.strip_suffix(".lock").map(str::to_string),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_until_files_breaks_cycles_caps_depth_and_skips_scan_when_root_has_files() {
        let cyclic = HashMap::from([(10, vec![10, 11]), (11, vec![10])]);
        assert!(walk_until_files(10, |_| Vec::new(), || cyclic).is_empty());

        let deep: HashMap<u32, Vec<u32>> = (1..=(MAX_DEPTH as u32 + 5)).map(|p| (p, vec![p + 1])).collect();
        let target = MAX_DEPTH as u32 + 3;
        assert!(walk_until_files(1, |p| if p == target { vec![PathBuf::from("hit")] } else { Vec::new() }, || deep).is_empty());

        let files = walk_until_files(1, |_| vec![PathBuf::from("presence/x.lock")], || panic!("must not scan /proc"));
        assert_eq!(files, vec![PathBuf::from("presence/x.lock")]);
    }
}
