use crate::role_box::HostGit;
use crate::store::{unix_now, Store};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BinaryHeap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Serialize)]
pub struct DirectoryEntry {
    pub name: String,
    directory: bool,
}

pub fn directory_entries(root: &Path, relative: &str) -> Result<Vec<DirectoryEntry>, String> {
    use std::path::Component;
    if root.as_os_str().is_empty() {
        return Err("Workspace is missing".into());
    }
    let base = root.canonicalize().map_err(|e| e.to_string())?;
    let mut path = base.clone();
    for component in Path::new(relative).components() {
        let Component::Normal(name) = component else {
            return Err("Expected a workspace-relative folder".into());
        };
        path.push(name);
        if path.is_symlink() {
            return Err("Links are not expandable".into());
        }
    }
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    if !path.starts_with(&base) {
        return Err("Outside workspace".into());
    }
    let mut entries = Vec::new();
    for item in fs::read_dir(path).map_err(|e| e.to_string())? {
        let item = item.map_err(|e| e.to_string())?;
        let Ok(name) = item.file_name().into_string() else { continue };
        entries.push(DirectoryEntry {
            name,
            directory: item.file_type().is_ok_and(|t| t.is_dir()),
        });
    }
    entries.sort_by(|a, b| b.directory.cmp(&a.directory).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

/// The most entries that one folder of the browser shows.
pub const MAX_BROWSE: usize = 500;
/// Hard cap on entries scanned in one `browse` call so huge folders stay bounded.
const MAX_BROWSE_SCAN: usize = 20_000;

#[derive(Serialize)]
pub struct BrowseEntry {
    pub name: String,
    pub path: String,
    directory: bool,
    repo: bool,
    /// A symlink: it shows, but it does not open.
    link: bool,
}

#[derive(Serialize)]
pub struct BrowsedFolder {
    /// None: the start places.
    path: Option<PathBuf>,
    parent: Option<PathBuf>,
    entries: Vec<BrowseEntry>,
    truncated: bool,
}

/// What the folder browser asks for (M6-R189).
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct BrowseQuery {
    path: String,
    files: bool,
    hidden: bool,
}

fn browse_entry(name: String, path: &Path, directory: bool, link: bool) -> BrowseEntry {
    let repo = directory && !link && path.join(".git").exists();
    BrowseEntry { name, path: path.to_string_lossy().into_owned(), directory, repo, link }
}

/// The names in any folder of this machine, without following a symlink. No path: the start places.
pub fn browse(query: &BrowseQuery) -> Result<BrowsedFolder, String> {
    let home = hive_core::home_dir();
    let home = home.canonicalize().unwrap_or(home);
    let raw = query.path.trim();
    if raw.is_empty() {
        let entries = start_places(&home, Path::new("/home"));
        return Ok(BrowsedFolder { path: None, parent: None, entries, truncated: false });
    }
    let path: PathBuf = match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(raw),
    }
    .components()
    .collect();
    if !path.is_absolute() {
        return Err("folder path must be absolute (or start with ~/)".into());
    }
    if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err("folder path cannot contain ..".into());
    }
    let shown = path.display();
    if let Some(link) = path.ancestors().find(|p| p.is_symlink()) {
        return Err(format!("{} is a link: open the folder it points to", link.display()));
    }
    let refused = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => format!("folder {shown} does not exist"),
        std::io::ErrorKind::NotADirectory => format!("{shown} is not a folder"),
        std::io::ErrorKind::PermissionDenied => format!("hived may not read {shown}"),
        _ => format!("cannot read {shown}: {e}"),
    };
    let mut found: BinaryHeap<(bool, String, bool)> = BinaryHeap::with_capacity(MAX_BROWSE + 1);
    let mut truncated = false;
    for (scanned, item) in fs::read_dir(&path).map_err(refused)?.enumerate() {
        if scanned >= MAX_BROWSE_SCAN {
            truncated = true;
            break;
        }
        let item = item.map_err(refused)?;
        let Ok(name) = item.file_name().into_string() else { continue };
        if !query.hidden && name.starts_with('.') {
            continue;
        }
        let kind = item.file_type();
        let link = kind.as_ref().is_ok_and(|t| t.is_symlink());
        let directory = if link { item.path().is_dir() } else { kind.is_ok_and(|t| t.is_dir()) };
        if directory || query.files {
            found.push((!directory, name, link));
            if found.len() > MAX_BROWSE {
                found.pop();
                truncated = true;
            }
        }
    }
    let entries = found
        .into_sorted_vec()
        .into_iter()
        .map(|(file, name, link)| {
            let child = path.join(&name);
            browse_entry(name, &child, !file, link)
        })
        .collect();
    let parent = path.parent().map(Path::to_path_buf);
    Ok(BrowsedFolder { path: Some(path), parent, entries, truncated })
}

/// The home of the user, the folders in `homes`, and `projects` and `code` in each of them.
pub fn start_places(home: &Path, homes: &Path) -> Vec<BrowseEntry> {
    let real = |p: &Path| p.symlink_metadata().is_ok_and(|m| m.is_dir());
    let homes = homes.canonicalize().unwrap_or_else(|_| homes.to_path_buf());
    let mut roots: Vec<PathBuf> = fs::read_dir(&homes)
        .map(|items| items.filter_map(|i| i.ok().map(|i| i.path())).collect())
        .unwrap_or_default();
    roots.retain(|p| real(p) && p != home);
    roots.sort();
    if real(home) {
        roots.insert(0, home.to_path_buf());
    }
    roots
        .iter()
        .flat_map(|root| [root.clone(), root.join("projects"), root.join("code")])
        .filter(|p| real(p))
        .map(|p| browse_entry(p.to_string_lossy().into_owned(), &p, true, false))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoEntry {
    pub name: String,
    pub path: String,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFolder {
    pub id: String,
    pub name: String,
    pub path: String,
    pub created_at: i64,
    #[serde(default)]
    pub repos: Vec<RepoEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateWorkspaceRequest {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub create_dir: bool,
}

fn git_branch(store: &Store, dir: &Path) -> Option<String> {
    let git = HostGit::at(store, dir).ok()?;
    let mut cmd = git.command();
    cmd.args(["rev-parse", "--abbrev-ref", "HEAD"]);
    let out = hive_core::run_command_with_timeout(cmd, Some(std::time::Duration::from_secs(5))).ok()?;
    if out.timed_out || out.status_code != 0 {
        return None;
    }
    let s = out.stdout.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub fn discover_repos(store: &Store, folder_path: &Path) -> Vec<RepoEntry> {
    if !folder_path.is_dir() {
        return Vec::new();
    }
    let mut repos = Vec::new();
    // If the folder itself is a git repo, include it directly.
    if folder_path.join(".git").exists() {
        let name = folder_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| folder_path.display().to_string());
        repos.push(RepoEntry {
            name,
            path: folder_path.to_string_lossy().into_owned(),
            branch: git_branch(store, folder_path),
        });
    }
    let Ok(entries) = fs::read_dir(folder_path) else {
        return repos;
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
        .collect();
    children.sort();
    for child in children {
        let Some(name) = child.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if child.join(".git").exists() {
            repos.push(RepoEntry {
                name: name.to_string(),
                path: child.to_string_lossy().into_owned(),
                branch: git_branch(store, &child),
            });
        }
    }
    repos
}

impl Store {
    pub fn init_workspace_tables(&self) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS workspace_folders (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL,
                   path TEXT NOT NULL UNIQUE,
                   created_at INTEGER NOT NULL
                 );",
            )
        })
    }

    pub fn create_workspace(&self, req: &CreateWorkspaceRequest) -> Result<WorkspaceFolder, String> {
        let name = req.name.trim();
        let raw_path = req.path.trim();
        if name.is_empty() {
            return Err("folder name is required".into());
        }
        if raw_path.is_empty() {
            return Err("folder path is required".into());
        }
        // Without `.` parts and a slash at the end; symlinks stay as written (M6-R170).
        let expanded: PathBuf = hive_core::expand_user(raw_path).components().collect();
        if !expanded.is_absolute() {
            return Err("folder path must be absolute (or start with ~/)".into());
        }
        if expanded
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("folder path cannot contain ..".into());
        }
        if req.create_dir {
            fs::create_dir_all(&expanded)
                .map_err(|e| format!("cannot create {}: {e}", expanded.display()))?;
        } else if !expanded.is_dir() {
            return Err(format!(
                "folder {} does not exist (pass create_dir=true to create it)",
                expanded.display()
            ));
        }

        let id = Uuid::new_v4().to_string();
        let now = unix_now();
        let path_str = expanded.to_string_lossy().into_owned();
        let added = self
            .with_conn(|conn| {
                // Compared as paths: an older hived stored the slash.
                let known = conn
                    .prepare("SELECT path FROM workspace_folders")?
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                if known.iter().any(|k| Path::new(k) == expanded) {
                    return Ok(false);
                }
                conn.execute(
                    "INSERT INTO workspace_folders (id, name, path, created_at) VALUES (?1, ?2, ?3, ?4)",
                    params![id, name, path_str, now],
                )?;
                Ok(true)
            })
            .map_err(|e| e.to_string())?;
        if !added {
            return Err("this folder is already added".into());
        }

        Ok(WorkspaceFolder {
            id,
            name: name.to_string(),
            path: path_str,
            created_at: now,
            repos: discover_repos(self, &expanded),
        })
    }

    pub fn list_workspaces(&self) -> rusqlite::Result<Vec<WorkspaceFolder>> {
        let rows = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, path, created_at FROM workspace_folders ORDER BY created_at ASC",
            )?;
            let iter = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            iter.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        Ok(rows
            .into_iter()
            .map(|(id, name, path, created_at)| {
                let repos = discover_repos(self, Path::new(&path));
                WorkspaceFolder {
                    id,
                    name,
                    path,
                    created_at,
                    repos,
                }
            })
            .collect())
    }

    pub fn workspace_path(&self, id: &str) -> rusqlite::Result<Option<PathBuf>> {
        self.with_conn(|conn| {
            conn.query_row("SELECT path FROM workspace_folders WHERE id = ?1", [id], |r| {
                r.get::<_, String>(0).map(PathBuf::from)
            }).optional()
        })
    }

    pub fn get_workspace(&self, id: &str) -> rusqlite::Result<Option<WorkspaceFolder>> {
        let row = self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, name, path, created_at FROM workspace_folders WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()
        })?;
        Ok(row.map(|(id, name, path, created_at)| {
            let repos = discover_repos(self, Path::new(&path));
            WorkspaceFolder {
                id,
                name,
                path,
                created_at,
                repos,
            }
        }))
    }

    pub fn delete_workspace(&self, id: &str) -> rusqlite::Result<bool> {
        let n = self.with_conn(|conn| {
            conn.execute("DELETE FROM workspace_folders WHERE id = ?1", params![id])
        })?;
        Ok(n > 0)
    }
}
