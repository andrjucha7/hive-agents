//! What the container of a Queen, worker or guard gets (M6-R181, M6-R183): its folders at
//! their host path, the sign-in of one CLI, a network, limits and caches. No GitHub token: the
//! host pushes and opens PRs (M6-R192). docs/role-containers.md has the reasons.

use crate::policy::ALLOWED_CLIS;
use crate::role_api::SessionToken;
use crate::store::{Session, SessionRole, Store, StoreResult};
use rusqlite::{Connection, OptionalExtension, params};
use rustix::mount::{MountFlags, MountPropagationFlags};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where every role container has its worktree, next to the host path.
const WORK: &str = "/work";
const CACHE: &str = "/var/cache/hive";
/// In the container's memory: the token with which its `hive` calls hived.
const SESSION_FILE: &str = "/run/hive-session";
/// Where `hive` in the container finds hived's role socket.
const ROLE_PORT: u16 = 7870;
const SIGN_IN: &str = "docs/role-containers.md says how to sign in";
const HAND_TIMEOUT: Duration = Duration::from_secs(10);
/// The files in `<HIVE_HOME>/role-hooks/<project>` that make each CLI ask `hive hook pretool`,
/// and where it reads them: read-only, host-owned, and outside any container-writable folder.
const HOOKS: [(&str, &str); 4] = [
    ("claude.json", "/etc/claude-code/managed-settings.json"),
    ("codex.toml", "/etc/codex/requirements.toml"),
    ("pi.ts", "/root/.pi/agent/extensions/hive-guard.ts"),
    ("agy.json", "/root/.gemini/config/hooks.json"),
];
/// Address ranges that no container may reach.
const CLOSED: [&str; 5] =
    ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "169.254.0.0/16"];

/// hived's settings for role containers, read once at its start.
#[derive(Debug, Clone)]
pub struct Settings {
    pub hive_home: PathBuf,
    pub incus_project: String,
    pub network: Option<String>,
    pub cpus: u32,
    pub memory: String,
    pub processes: u32,
    pub signin_dir: Option<PathBuf>,
    pub cache_dir: PathBuf,
    /// Where hived listens: a loopback address.
    pub listen: SocketAddr,
}

/// What to say about a setting of an older version that is still there.
pub fn unused_setting(var: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    var("HIVED_ROLE_GH_TOKEN_FILE").map(|_| {
        "HIVED_ROLE_GH_TOKEN_FILE has no effect any more: no container gets a GitHub token, \
         the host pushes and opens PRs. Remove the setting and the file"
    })
}

impl Settings {
    pub fn from_vars(
        var: impl Fn(&str) -> Option<String>,
        hive_home: &Path,
        listen: SocketAddr,
    ) -> Result<Self, String> {
        let var = |k: &str| var(k).filter(|v| !v.trim().is_empty());
        if let Some(note) = unused_setting(var) {
            eprintln!("hived: {note}");
        }
        let count = |k: &str, default: u32| match var(k) {
            None => Ok(default),
            Some(v) => (v.parse().ok().filter(|n| *n > 0))
                .ok_or_else(|| format!("{k} must be a whole number above 0, not {v:?}")),
        };
        let folder = |k: &str| match var(k).map(PathBuf::from) {
            Some(p) if !p.is_absolute() => Err(format!("{k} must be an absolute path")),
            p => Ok(p),
        };
        let memory = var("HIVED_ROLE_MEMORY").unwrap_or_else(|| "4GiB".into());
        let size = memory.strip_suffix("GiB").or(memory.strip_suffix("MiB"));
        if !size.is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n > 0)) {
            return Err(format!("HIVED_ROLE_MEMORY must be like 4GiB or 512MiB, not {memory:?}"));
        }
        Ok(Self {
            incus_project: var("HIVED_INCUS_PROJECT").unwrap_or_else(|| "default".into()),
            network: var("HIVED_INCUS_NETWORK"),
            cpus: count("HIVED_ROLE_CPUS", 2)?,
            memory,
            processes: count("HIVED_ROLE_PROCESSES", 2000)?,
            signin_dir: folder("HIVED_ROLE_SIGNIN_DIR")?,
            cache_dir: folder("HIVED_ROLE_CACHE_DIR")?.unwrap_or(hive_home.join("role-cache")),
            hive_home: hive_home.into(),
            listen,
        })
    }

    /// Where hived serves [`crate::role_api`].
    pub fn role_socket(&self) -> PathBuf {
        resolve(&self.hive_home).join("run/role.sock")
    }

    /// Not the port of the normal API, which a container can also have.
    fn role_port(&self) -> u16 {
        ROLE_PORT + u16::from(self.listen.port() == ROLE_PORT)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub source: PathBuf,
    pub path: PathBuf,
    pub read_only: bool,
}

/// One container, ready to be made.
#[derive(Debug, Clone)]
pub struct RoleBox {
    pub mounts: Vec<Mount>,
    pub vars: BTreeMap<String, String>,
    /// Where commands run: the worktree's path on the host.
    pub cwd: String,
    /// Where the host has `hive`: the git hooks of a slice call it by this path.
    pub hive: Option<PathBuf>,
    pub network: String,
    pub cpus: u32,
    pub memory: String,
    pub processes: u32,
    /// Where hived listens, if the container may reach it.
    pub port: Option<SocketAddr>,
    /// The port in the container that leads to the role socket on the host.
    pub role: (u16, PathBuf),
    /// Set at each start.
    pub token: Option<SessionToken>,
    /// What the container does not have, for the session's events.
    pub notes: Vec<String>,
}

/// A repository of a project: its main checkout and the name hive has for the project.
struct Repo {
    main: PathBuf,
    name: String,
}

fn real_dir(p: &Path) -> bool {
    p.symlink_metadata().is_ok_and(|m| m.is_dir())
}

/// Opens a regular file without following links or blocking on a pipe.
fn open_regular(p: &Path) -> Option<(std::fs::File, std::fs::Metadata)> {
    let lmeta = p.symlink_metadata().ok()?;
    if !lmeta.is_file() {
        return None;
    }
    let dir = cap_std::fs::Dir::open_ambient_dir(p.parent()?, cap_std::ambient_authority()).ok()?;
    let mut opts = cap_std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    cap_std::fs::OpenOptionsExt::custom_flags(&mut opts, 0x800);
    let file = dir.open_with(p.file_name()?, &opts).ok()?.into_std();
    let fmeta = file.metadata().ok()?;
    let same = (fmeta.dev(), fmeta.ino()) == (lmeta.dev(), lmeta.ino());
    (fmeta.is_file() && same).then_some((file, fmeta))
}

/// A small regular file; a pipe or a link that a worker put there is not read.
fn small_file(p: &Path) -> Option<String> {
    let (file, meta) = open_regular(p)?;
    if meta.len() >= 64 * 1024 {
        return None;
    }
    let mut out = String::new();
    file.take(64 * 1024).read_to_string(&mut out).ok()?;
    Some(out)
}

/// Normalizes `.` and `..` without following symlinks.
fn lexical_norm(p: &Path) -> PathBuf {
    p.components().fold(PathBuf::new(), |mut out, c| {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
        out
    })
}

/// Config flags that stop host `git` from running worker-controlled hooks, monitors or drivers.
fn harden_git(cmd: &mut Command) {
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    // A relative path in config would name a file of the worker.
    cmd.args([
        "-c", "safe.directory=*",
        "-c", "core.hooksPath=/dev/null",
        "-c", "core.fsmonitor=false",
        "-c", "diff.external=",
        "-c", "submodule.recurse=false",
        "-c", "core.attributesFile=/dev/null",
        "-c", "core.pager=cat",
    ]);
}

/// `p` without links and `..`, also when its last parts do not exist yet.
fn resolve(p: &Path) -> PathBuf {
    if let Ok(real) = p.canonicalize() {
        return real;
    }
    p.components().fold(PathBuf::new(), |mut out, c| {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out = out.canonicalize().unwrap_or(out);
                out.pop();
            }
            other => {
                out.push(other);
                out = out.canonicalize().unwrap_or(out);
            }
        }
        out
    })
}

/// The name hive gives the project: from `.hive.toml`, else from the folder.
fn hive_name(main: &Path) -> String {
    let toml = small_file(&main.join(".hive.toml")).and_then(|t| t.parse::<toml::Table>().ok());
    let set = toml.as_ref().and_then(|t| t.get("project")?.get("name")?.as_str());
    let folder = main.file_name().unwrap_or_default().to_string_lossy();
    hive_core::slug(set.filter(|n| !n.is_empty()).unwrap_or(&folder))
}

/// Where hive puts the worktrees of slices: `<project>/<slice>` below it.
fn hive_worktrees() -> PathBuf {
    resolve(&hive_core::hive_home().join("worktrees"))
}

/// Every repository in Hive: only folders that the user added, and repositories directly in
/// them. A request or a file in a worktree cannot add one, and a worktree that hive made is
/// never one: a worker can put a repository there. With the folder's name if the
/// repository is the folder itself.
fn all_repos(store: &Store) -> StoreResult<Vec<(Repo, Option<String>)>> {
    let folders = store.with_conn(|c| {
        let mut q = c.prepare("SELECT name, path FROM workspace_folders")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<StoreResult<Vec<_>>>()
    })?;
    let trees = hive_worktrees();
    let git = |p: PathBuf| {
        let real = p.canonicalize().ok()?;
        (real_dir(&real.join(".git")) && !real.starts_with(&trees)).then_some(real)
    };
    let mut out = Vec::new();
    for (folder, path) in folders {
        let root = PathBuf::from(&path);
        let mut add = |main: PathBuf, folder| out.push((Repo { name: hive_name(&main), main }, folder));
        match git(root.clone()) {
            Some(main) => add(main, Some(folder)),
            None => std::fs::read_dir(&root)
                .into_iter().flatten().flatten()
                .map(|e| e.path()).filter(|p| real_dir(p))
                .filter_map(git)
                .for_each(|main| add(main, None)),
        }
    }
    Ok(out)
}

/// The repositories of `project`.
fn repos(store: &Store, project: &str) -> StoreResult<Vec<Repo>> {
    let project = hive_core::slug(project);
    let mut out: Vec<Repo> = Vec::new();
    for (repo, folder) in all_repos(store)? {
        let hit = repo.name == project || folder.is_some_and(|f| hive_core::slug(&f) == project);
        if !repo.name.is_empty() && hit && !out.iter().any(|r| r.main == repo.main) {
            out.push(repo);
        }
    }
    Ok(out)
}

/// The main checkout of the slice worktree `tree`: `hive` and the project's commands on the host
/// take their settings from there, never from the worktree or its `.git` file (a worker can
/// write both). Folders added in Hive come first; without one, `recorded` counts: the path in
/// hive's own state of the slice. The checkout must list the worktree.
pub fn main_checkout(
    store: &Store,
    project: &str,
    tree: &Path,
    recorded: Option<&str>,
) -> Result<PathBuf, String> {
    // By hive's name only: with another name `hive` would use another project's state.
    let name = hive_core::slug(project);
    let mut found = repos(store, project).map_err(|e| e.to_string())?;
    found.retain(|r| r.name == name);
    if found.is_empty() {
        let main = recorded.map(Path::new).filter(|p| p.is_absolute());
        let main = main.and_then(|p| p.canonicalize().ok()).filter(|p| {
            real_dir(&p.join(".git")) && !p.starts_with(hive_worktrees()) && hive_name(p) == name
        });
        found.extend(main.map(|main| Repo { main, name }));
    }
    if found.is_empty() {
        return Err(format!(
            "cannot find the main checkout of {project}: add the project's main folder in Hive"
        ));
    }
    let tree = resolve(tree);
    // A Queen works in the main checkout itself.
    let mut matches = found.into_iter().filter(|r| r.main == tree || r.entry_of(&tree).is_some());
    let Some(first) = matches.next() else {
        let tree = tree.display();
        return Err(format!(
            "the main checkout of {project} does not list the worktree {tree}: \
             add the project's main folder in Hive, or start the slice again"
        ));
    };
    if matches.next().is_some() {
        let tree = tree.display();
        return Err(format!(
            "more than one main checkout of {project} lists the worktree {tree}"
        ));
    }
    Ok(first.main)
}

/// `git` for the host on a worktree of `project`, for reading. `Ok(None)`: the project's
/// folder is not in Hive. A worker can write the `.git` file of its worktree, and `commondir`,
/// `gitdir` and `config.worktree` in its own git folder (M6-R184). Each of them can make git
/// run a program, so this git uses only the main repository's config and takes from the
/// worker's side the files and the index. `HEAD` is that of the main checkout: name the
/// commit. With `status` and `diff` also pass `--ignore-submodules=all`.
pub fn host_git(store: &Store, project: &str, tree: &Path) -> Result<Option<Command>, String> {
    let repos = repos(store, project).map_err(|e| e.to_string())?;
    if repos.is_empty() {
        return Ok(None);
    }
    let tree = resolve(tree);
    let own = repos.iter().find_map(|r| {
        let git = r.main.join(".git");
        if tree == r.main { Some((r, git.clone(), git)) } else { Some((r, git, r.entry_of(&tree)?)) }
    });
    let (repo, git, own) = own.ok_or_else(|| {
        format!("{} is not a worktree that {project}'s repository lists", tree.display())
    })?;
    let index = index_of(&own)?;
    let links = NoLinks::for_repo(store, repo, Some(project))?;
    let mut cmd = crate::child_start::command("git");
    if let Some(links) = &links {
        links.apply(&mut cmd, &tree);
    }
    cmd.current_dir(&tree).env("GIT_DIR", git).env("GIT_WORK_TREE", tree);
    cmd.env("GIT_INDEX_FILE", index).env("GIT_OPTIONAL_LOCKS", "0");
    harden_git(&mut cmd);
    Ok(Some(cmd))
}

/// git in a project with role containers (M6-R222): a mount namespace of its own, in which no link
/// is followed in the folders that containers write. `.git/objects` is a new read-only folder there
/// with the real object folders in it, so git finds no `info/alternates` of a container.
/// `bin/hive` does the same in `no_links`.
#[derive(Clone)]
struct NoLinks {
    objects: CString,
    /// `objects`, `refs`, `logs` and `worktrees` in `.git`, and the slices' worktrees.
    parts: Vec<CString>,
    /// Each object folder: its name, and its path in the new `objects`.
    dirs: Vec<(CString, CString)>,
    info: CString,
}

/// No constant of rustix for what `statvfs` says about `MS_NOSYMFOLLOW`.
const ST_NOSYMFOLLOW: u64 = 0x2000;

impl NoLinks {
    /// `None`: `repo` has no role containers, and git runs as always.
    fn for_repo(store: &Store, repo: &Repo, folder: Option<&str>) -> Result<Option<Self>, String> {
        let home = resolve(&hive_core::hive_home());
        if home.join("role-hooks").join(&repo.name).is_dir() {
            return Self::new(&repo.main.join(".git"), &home.join("worktrees").join(&repo.name)).map(Some);
        }
        if !store.has_role_session(&repo.name, folder).map_err(|e| e.to_string())? {
            return Ok(None);
        }
        Err(format!("{} has a role session but no folder in role-hooks: start the session again", repo.name))
    }

    /// Which repository in Hive owns `dir`, preferring exact main checkouts over container-writable
    /// worktree entries so one project cannot hijack another's protection via a forged `gitdir`.
    fn owner<'a>(repos: &'a [(Repo, Option<String>)], dir: &Path) -> Result<Option<(&'a Repo, Option<&'a str>)>, String> {
        if let Some((r, f)) = repos.iter().filter(|(r, _)| dir.starts_with(&r.main))
            .max_by_key(|(r, _)| r.main.as_os_str().len())
        {
            return Ok(Some((r, f.as_deref())));
        }
        let mut hits: Vec<(&Repo, Option<&str>)> = Vec::new();
        for (r, f) in repos {
            if dir.ancestors().any(|d| r.entries_of(d).next().is_some()) && !hits.iter().any(|(h, _)| h.main == r.main) {
                hits.push((r, f.as_deref()));
            }
        }
        match hits.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(*one)),
            _ => Err(format!("more than one repository lists {}", dir.display())),
        }
    }

    fn new(git: &Path, trees: &Path) -> Result<Self, String> {
        if !rustix::process::geteuid().is_root() {
            return Err("a project with role containers needs hived to run as root".into());
        }
        let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string());
        let objects = git.join("objects");
        let mut parts = vec![c(&objects)?];
        for dir in [&git.join("refs"), &git.join("logs"), &git.join("worktrees"), trees] {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            parts.push(c(dir)?);
        }
        let mut dirs = Vec::new();
        for name in (0..256).map(|n| format!("{n:02x}")).chain(["pack".into()]) {
            let dir = objects.join(&name);
            let _ = std::fs::create_dir(&dir); // there already, or the check says why not
            if !real_dir(&dir) {
                return Err(format!("{} is not a folder: a container changed it", dir.display()));
            }
            dirs.push((c(Path::new(&name))?, c(&dir)?));
        }
        Ok(Self { info: c(&objects.join("info"))?, objects: c(&objects)?, parts, dirs })
    }

    /// `cwd`: where `cmd` runs, as an absolute path. If a step fails, git does not start.
    fn apply(&self, cmd: &mut Command, cwd: &Path) {
        // git follows the link of the commit graph's lock itself.
        cmd.args(["-c", "gc.auto=0", "-c", "maintenance.auto=false", "-c", "fetch.writeCommitGraph=false"]);
        let this = self.clone();
        let cwd = CString::new(cwd.as_os_str().as_bytes()).unwrap_or_default(); // empty: chdir fails
        // SAFETY: `enter` makes only system calls, with paths from before the fork.
        unsafe { cmd.pre_exec(move || Ok(this.enter(&cwd)?)) };
    }

    fn enter(&self, cwd: &CStr) -> rustix::io::Result<()> {
        use rustix::mount::{mount, mount_bind, mount_change, mount_remount};
        // SAFETY: a namespace for mounts, no file descriptors.
        unsafe { rustix::thread::unshare_unsafe(rustix::thread::UnshareFlags::NEWNS)? };
        mount_change(c"/", MountPropagationFlags::PRIVATE | MountPropagationFlags::REC)?;
        let no_links = MountFlags::BIND | MountFlags::NOSYMFOLLOW;
        for part in &self.parts {
            mount_bind(part.as_c_str(), part.as_c_str())?;
            // Read-only, nosuid, nodev and noexec stay: the same bits as in `mount`.
            let keep = rustix::fs::statvfs(part.as_c_str())?.f_flag.bits() as u32 & 0xf;
            mount_remount(part.as_c_str(), no_links | MountFlags::from_bits_retain(keep), c"")?;
            // An older kernel ignores the flag.
            if rustix::fs::statvfs(part.as_c_str())?.f_flag.bits() as u64 & ST_NOSYMFOLLOW == 0 {
                return Err(rustix::io::Errno::NOSYS);
            }
        }
        // The real folder, also when the new one lies over it.
        rustix::process::chdir(self.objects.as_c_str())?;
        mount(c"none", self.objects.as_c_str(), c"tmpfs", MountFlags::empty(), None)?;
        rustix::fs::mkdir(self.info.as_c_str(), 0o755.into())?;
        for (name, dir) in &self.dirs {
            rustix::fs::mkdir(dir.as_c_str(), 0o755.into())?;
            mount_bind(name.as_c_str(), dir.as_c_str())?;
        }
        mount_remount(self.objects.as_c_str(), no_links | MountFlags::RDONLY, c"")?;
        // By its path: the folder from before lies outside the new mounts.
        rustix::process::chdir(cwd)
    }
}

/// `git` for the host in a folder of a session or workspace. A worktree that hive made can
/// hold a worker's files (see [`host_git`]): there git gets a git folder made by hived, with
/// only the slice's `HEAD`, on top of the main repository. Elsewhere it is plain git.
pub struct HostGit {
    dir: PathBuf,
    slice: Option<SliceGit>,
    links: Option<NoLinks>,
}

struct SliceGit {
    tree: PathBuf,
    index: PathBuf,
    /// hived's own git folder; removed at the end.
    own: PathBuf,
}

impl Drop for SliceGit {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.own);
    }
}

impl HostGit {
    pub fn at(store: &Store, dir: &Path) -> Result<Self, String> {
        let real = resolve(dir);
        let trees = hive_worktrees();
        let raw_trees = lexical_norm(&hive_core::hive_home().join("worktrees"));
        let norm = lexical_norm(dir);
        let logical = norm.strip_prefix(&trees).or_else(|_| norm.strip_prefix(&raw_trees)).ok();
        let logical_parts: Vec<_> = logical.into_iter().flatten().take(2).collect();
        if let [project, slice] = logical_parts[..] {
            let expected = trees.join(project).join(slice);
            if !real.starts_with(&expected) {
                return Err(format!("{} leaves its slice worktree", dir.display()));
            }
        }
        // `<project>/<slice>`: also for a folder or a repository inside the worktree.
        let parts: Vec<_> = real.strip_prefix(&trees).into_iter().flatten().take(2).collect();
        let all = all_repos(store).map_err(|e| e.to_string())?;
        let [project, slice] = parts[..] else {
            let cache = resolve(&hive_core::hive_home().join("role-cache"));
            let notes = resolve(&hive_core::hive_home().join("queen-notes"));
            if real.starts_with(&cache)
                || real.starts_with(&notes)
                || all.iter().any(|(r, _)| real.starts_with(r.main.join(".git")))
            {
                return Err(format!("{} is a worker-writable internal folder", dir.display()));
            }
            let links = NoLinks::owner(&all, &real)?
                .map(|(r, f)| NoLinks::for_repo(store, r, f)).transpose()?.flatten();
            return Ok(Self { dir: if links.is_some() { real } else { dir.into() }, slice: None, links });
        };
        let tree = trees.join(project).join(slice);
        let mut matches: Vec<_> = Vec::new();
        for (r, f) in all {
            if let Some(e) = r.entry_of(&tree) && !matches.iter().any(|(_, s, _): &(_, Repo, _)| s.main == r.main) {
                matches.push((e, r, f));
            }
        }
        if matches.len() > 1 {
            return Err(format!("more than one repository lists the worktree {}", tree.display()));
        }
        let (entry, repo, folder) = matches.pop().ok_or_else(|| {
            let tree = tree.display();
            format!("no repository in Hive has the worktree {tree}: add the project's folder in Hive")
        })?;
        if !tree.starts_with(trees.join(&repo.name)) {
            return Err(format!("{} does not lie in {}'s worktrees folder", tree.display(), repo.name));
        }
        let links = NoLinks::for_repo(store, &repo, folder.as_deref())?;
        let head = small_file(&entry.join("HEAD")).unwrap_or_default();
        let commit = |h: &str| h.len() >= 40 && h.chars().all(|c| c.is_ascii_hexdigit());
        let head = head.trim_end();
        if head.contains('\n') || !(head.starts_with("ref: refs/heads/") || commit(head)) {
            return Err(format!("{} names no branch or commit", entry.join("HEAD").display()));
        }
        let own = std::env::temp_dir().join(format!("hived-git-{}", uuid::Uuid::new_v4()));
        let made = std::fs::DirBuilder::new().mode(0o700).create(&own);
        let slice = SliceGit { tree, index: own.join("index"), own };
        let main = repo.main.join(".git");
        made.and_then(|()| std::fs::write(slice.own.join("HEAD"), format!("{head}\n")))
            .and_then(|()| std::fs::write(slice.own.join("commondir"), main.as_os_str().as_bytes()))
            .map_err(|e| format!("cannot use {}: {e}", slice.own.display()))?;
        copy_index(&entry, &slice.index)?;
        Ok(Self { dir: real, slice: Some(slice), links })
    }

    pub fn command(&self) -> Command {
        let mut cmd = crate::child_start::command("git");
        cmd.current_dir(&self.dir);
        if let Some(links) = &self.links {
            links.apply(&mut cmd, &self.dir);
        }
        if let Some(s) = &self.slice {
            cmd.env("GIT_DIR", &s.own).env("GIT_WORK_TREE", &s.tree);
            cmd.env("GIT_INDEX_FILE", &s.index).env("GIT_OPTIONAL_LOCKS", "0");
            harden_git(&mut cmd);
        }
        cmd
    }

    /// For `git worktree add`: the new worktree has an index of its own.
    pub fn without_index(&self) -> Command {
        let mut cmd = self.command();
        cmd.env_remove("GIT_INDEX_FILE");
        cmd
    }

    /// For `status` and `diff`: git would run in a repository that the worker added.
    pub fn no_submodules(&self) -> &'static [&'static str] {
        if self.slice.is_some() { &["--ignore-submodules=all"] } else { &[] }
    }
}

/// The index in a worktree's git folder: not through a link, and no pipe.
fn index_of(own: &Path) -> Result<PathBuf, String> {
    let index = own.join("index");
    if index.symlink_metadata().is_ok_and(|m| !m.is_file()) {
        return Err(format!("{} is not a regular file", index.display()));
    }
    Ok(index)
}

/// Copies a worktree's index into hived's own temp folder without following links or blocking
/// on a pipe, so git's userspace `readlink()` on `GIT_INDEX_FILE` never escapes the mount.
fn copy_index(entry: &Path, dst: &Path) -> Result<(), String> {
    let src = entry.join("index");
    if src.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(());
    }
    let (mut file, meta) = open_regular(&src).ok_or_else(|| format!("{} is not a regular file", src.display()))?;
    let mut out = std::fs::File::create(dst).map_err(|e| format!("cannot use {}: {e}", dst.display()))?;
    std::io::copy(&mut file, &mut out).map_err(|e| format!("cannot copy {}: {e}", src.display()))?;
    let _ = meta.modified().map(|t| out.set_modified(t));
    Ok(())
}

impl Repo {
    /// The worktree's own folder in the main repo. Only the main repo's list counts: a worker
    /// can change the `.git` file in its worktree, but it cannot add an entry here. It can
    /// change its own entry, so two entries for one folder are refused.
    fn entry_of(&self, tree: &Path) -> Option<PathBuf> {
        let mut found = self.entries_of(tree);
        found.next().filter(|_| found.next().is_none())
    }

    fn entries_of(&self, tree: &Path) -> impl Iterator<Item = PathBuf> {
        let entries = std::fs::read_dir(self.main.join(".git/worktrees")).into_iter().flatten();
        entries.flatten().map(|e| e.path()).filter(move |e| {
            let Some(file) = small_file(&e.join("gitdir")) else { return false };
            let file = file.trim_end();
            // Newer git can write it relative to the entry.
            let dot_git = e.join(file);
            !file.is_empty() && real_dir(e) && dot_git.parent().is_some_and(|p| resolve(p) == tree)
        })
    }
}

impl Settings {
    /// What a container for this role and worktree gets, or why it cannot start.
    /// `port_open`: hived asks every caller for a sign-in.
    pub fn plan(
        &self,
        store: &Store,
        role: SessionRole,
        project: &str,
        worktree: &str,
        cli: Option<&str>,
        port_open: bool,
    ) -> Result<RoleBox, String> {
        let network = self.network.clone().ok_or(
            "HIVED_INCUS_NETWORK is not set: a role session needs a network \
             (docs/role-containers.md)",
        )?;
        let asked = Path::new(worktree);
        let tree = (asked.canonicalize().ok())
            .filter(|p| asked.is_absolute() && p.is_dir())
            .ok_or_else(|| format!("the worktree {worktree:?} is not a folder on this machine"))?;
        let home = resolve(&self.hive_home);
        let mut found = None;
        for repo in repos(store, project).map_err(|e| e.to_string())? {
            if tree == repo.main {
                if role != SessionRole::Queen {
                    let role = role.as_str();
                    return Err(format!("a {role} needs a worktree, not the main checkout"));
                }
                found = Some((repo, None));
                break;
            }
            // Only where hive puts the project's worktrees.
            if tree.parent() == Some(&home.join("worktrees").join(&repo.name))
                && let Some(entry) = repo.entry_of(&tree)
            {
                found = Some((repo, Some(entry)));
                break;
            }
        }
        let (repo, entry) = found.ok_or_else(|| {
            format!("{worktree:?} is not a worktree of {project:?}; is its folder added to Hive?")
        })?;
        // git on the host does not read that file in a container round (M6-R222).
        let alternates = repo.main.join(".git/objects/info/alternates");
        if alternates.symlink_metadata().is_ok() {
            return Err(format!(
                "{} is there: a repository that takes objects from another one cannot have role containers. \
                 Run `git repack -a -d` there and remove the file. If you did not make it, a container did",
                alternates.display()
            ));
        }
        // A repo that holds one of these would bring it into the container.
        let own = [Some(&self.hive_home), Some(&self.cache_dir)];
        let own = own.into_iter().chain([self.signin_dir.as_ref()]);
        let fixed = [hive_core::home_dir(), "/etc/hive".into()];
        for p in own.flatten().chain(&fixed) {
            if resolve(p).starts_with(&repo.main) {
                let (main, p) = (repo.main.display(), p.display());
                return Err(format!("the repository {main} holds {p}: it cannot be mounted"));
            }
        }

        let mut mounts = Vec::new();
        let mut mount = |source: PathBuf, path: PathBuf, read_only| {
            mounts.push(Mount { source, path, read_only });
        };
        let make = |p: &Path| {
            let err = |e: String| format!("cannot use the folder {}: {e}", p.display());
            if resolve(p) != p {
                return Err(err("it is a link".into()));
            }
            std::fs::create_dir_all(p).map_err(|e| err(e.to_string()))?;
            (real_dir(p) && resolve(p) == p).then_some(()).ok_or_else(|| err("it is a link".into()))
        };
        let git = repo.main.join(".git");
        let in_main = entry.is_none();
        match entry {
            // Read-only below, writable parts on top: root in the container can remove a
            // mount, and then finds the read-only one. The other way round it could write.
            Some(entry) => {
                mount(git.clone(), git.clone(), true);
                for part in [git.join("objects"), git.join("refs"), git.join("logs"), entry] {
                    make(&part)?;
                    mount(part.clone(), part, false);
                }
                mount(tree.clone(), tree.clone(), false);
                mount(tree.clone(), WORK.into(), false);
            }
            // The Queen in the main checkout: the host runs git there, so she writes nothing in it.
            // No writable part on top and no read-only one: root can remove a mount.
            None => {
                mount(tree.clone(), tree.clone(), true);
                mount(tree.clone(), WORK.into(), true);
            }
        }
        // For her briefs. The host reads nothing there: `hive` sends the contents.
        let own_notes = home.join("queen-notes").join(&repo.name);
        if role == SessionRole::Queen {
            make(&own_notes)?;
            mount(own_notes.clone(), own_notes.clone(), false);
        }
        let state = home.join("state").join(&repo.name);
        make(&state)?;
        let config = state.join("config.json");
        let hooks = home.join("role-hooks").join(&repo.name);
        // Only the host writes it: `hive` there checks each change.
        mount(state.clone(), state.clone(), true);
        // A cargo config in a cache can run commands, and the guard runs the worker's code.
        let cache = resolve(&self.cache_dir).join(&repo.name).join(role.as_str());
        make(&cache)?;
        mount(cache, CACHE.into(), false);

        let mut vars: BTreeMap<String, String> = BTreeMap::new();
        let mut set = |k: &str, v: &str| vars.insert(k.into(), v.into());
        set("HIVE_HOME", &home.to_string_lossy());
        set("HIVE_MAIN", &repo.main.to_string_lossy());
        set("HIVE_RUNNER", &format!("http://127.0.0.1:{}", self.role_port()));
        set("HIVE_SESSION_FILE", SESSION_FILE);
        set("HIVE_CONFIG", &config.to_string_lossy());
        set("CARGO_HOME", &format!("{CACHE}/cargo"));
        set("npm_config_cache", &format!("{CACHE}/npm"));
        // Read only `.git/config` and global/system config outside the repo so `includeIf "onbranch:"`
        // never touches container-writable `.git/refs`.
        let repo_cfg = git.join("config");
        let read_cfg = |file: Option<&Path>, key: &str| -> Option<String> {
            let mut cmd = crate::child_start::command("git");
            cmd.current_dir("/").env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").arg("config");
            if let Some(f) = file { cmd.arg("--file").arg(f); }
            cmd.args(["--includes", key]);
            let out = hive_core::run_command_with_timeout(cmd, Some(Duration::from_secs(5))).ok()?;
            (!out.timed_out && out.status_code == 0).then(|| out.stdout.trim().to_string()).filter(|v| !v.is_empty())
        };
        for (key, name) in [("user.name", "NAME"), ("user.email", "EMAIL")] {
            if let Some(v) = read_cfg(Some(&repo_cfg), key).or_else(|| read_cfg(None, key)) {
                set(&format!("GIT_AUTHOR_{name}"), &v);
                set(&format!("GIT_COMMITTER_{name}"), &v);
            }
        }
        // A cleanup in the container cannot write packed-refs, so it would only fail.
        set("GIT_CONFIG_COUNT", "1");
        set("GIT_CONFIG_KEY_0", "gc.auto");
        set("GIT_CONFIG_VALUE_0", "0");
        if role == SessionRole::Queen {
            // `git status` and `git diff` would try to write the index.
            set("GIT_OPTIONAL_LOCKS", "0");
            set("HIVE_NOTES", &own_notes.to_string_lossy());
        }
        let mut notes = Vec::new();

        if let Some(cli) = cli.filter(|c| ALLOWED_CLIS.contains(c)) {
            let (path, var) = match cli {
                "claude" => ("/root/.claude", Some("CLAUDE_CONFIG_DIR")),
                "codex" => ("/root/.codex", Some("CODEX_HOME")),
                "pi" => ("/root/.pi/agent", Some("PI_CODING_AGENT_DIR")),
                _ => ("/root/.gemini", None),
            };
            if let Some(var) = var {
                set(var, path);
            }
            let dir = self.signin_dir.as_deref().map(resolve);
            match dir.map(|d| d.join(&repo.name).join(role.as_str()).join(cli)) {
                // The same path without links: no link leads to another role's folder.
                Some(dir) if real_dir(&dir) && resolve(&dir) == dir => {
                    mount(dir, path.into(), false);
                }
                Some(dir) => {
                    let dir = dir.display();
                    notes.push(format!("{cli} is not signed in: no folder {dir} ({SIGN_IN})"));
                }
                None => notes.push(format!(
                    "{cli} is not signed in: HIVED_ROLE_SIGNIN_DIR is not set ({SIGN_IN})"
                )),
            }
        }
        // After the sign-ins: two of them are in such a folder. All, because a prompt can name another CLI.
        for (file, path) in HOOKS {
            mount(hooks.join(file), path.into(), true);
        }
        let around = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
        for m in mounts.iter().filter(|m| !m.read_only) {
            let (src, p) = (resolve(&m.source), m.source.display());
            if around(&src, &state) || around(&m.path, &state) {
                return Err(format!("writable mount {p} overlaps the state folder {}", state.display()));
            }
            let main = &repo.main;
            if in_main && (around(&src, main) || around(&m.path, main) || m.path.starts_with(WORK)) {
                return Err(format!("writable mount {p} overlaps the main checkout {}", main.display()));
            }
        }
        if !port_open {
            notes.push("no way to hived's normal API: it needs a required sign-in and a passkey".into());
        }
        Ok(RoleBox {
            mounts,
            vars,
            cwd: tree.to_string_lossy().into_owned(),
            hive: hive_core::which("hive").and_then(|p| p.canonicalize().ok()),
            network,
            cpus: self.cpus,
            memory: self.memory.clone(),
            processes: self.processes,
            port: port_open.then_some(self.listen),
            role: (self.role_port(), self.role_socket()),
            token: None,
            notes,
        })
    }

    /// The folder for a command of the session.
    pub fn cwd(store: &Store, s: &Session) -> Result<String, String> {
        Ok(store.role_cwd(&s.id).map_err(|e| e.to_string())?.unwrap_or_else(|| WORK.into()))
    }
}

impl RoleBox {
    /// The `incus` calls that make and start the container.
    pub fn incus_steps(&self, image: &str, name: &str) -> Vec<Vec<String>> {
        let mut init: Vec<String> = ["init", image, name].map(String::from).to_vec();
        let mut config = |kv: String| init.extend(["--config".to_string(), kv]);
        config(format!("limits.cpu={}", self.cpus));
        config(format!("limits.memory={}", self.memory));
        config("limits.memory.swap=false".into());
        config(format!("limits.processes={}", self.processes));
        config("security.privileged=false".into());
        config("security.nesting=false".into());
        // Its session token is only in its memory: after a reboot hived makes it new.
        config("boot.autostart=false".into());
        for (k, v) in &self.vars {
            config(format!("environment.{k}={v}"));
        }
        let device = |device: &str, args: Vec<String>| {
            let start = ["config", "device", "add", name, device].map(String::from);
            [start.to_vec(), args].concat()
        };
        let net = format!("network={}", self.network);
        let nic = [
            "nic", &net, "name=eth0", "security.port_isolation=true",
            "security.mac_filtering=true", "security.ipv4_filtering=true",
        ];
        let mut steps = vec![init, device("eth0", nic.map(String::from).to_vec())];
        for (i, m) in self.mounts.iter().enumerate() {
            let mut args = vec![
                "disk".to_string(),
                format!("source={}", m.source.display()),
                format!("path={}", m.path.display()),
                "shift=true".into(),
            ];
            if m.read_only {
                args.push("readonly=true".into());
            }
            steps.push(device(&format!("m{i}"), args));
        }
        if let Some(hived) = self.port {
            let listen = format!("listen=tcp:127.0.0.1:{}", hived.port());
            let args = ["proxy", &listen, &format!("connect=tcp:{hived}"), "bind=instance"];
            steps.push(device("hived", args.map(String::from).to_vec()));
        }
        let (port, socket) = &self.role;
        let (listen, connect) =
            (format!("listen=tcp:127.0.0.1:{port}"), format!("connect=unix:{}", socket.display()));
        let args = ["proxy", &listen, &connect, "bind=instance"];
        steps.push(device("hive", args.map(String::from).to_vec()));
        steps.push(vec!["start".into(), name.into()]);
        steps
    }

    /// Puts the session token into the container.
    pub(crate) fn hand_session_token(&self, incus_project: &str, container: &str) -> Result<(), String> {
        let Some(token) = &self.token else {
            return Ok(());
        };
        hand(incus_project, container, SESSION_FILE, token.expose(), "session token")
    }
}

/// Writes `line` to `file` in the container's memory, through stdin: it is in no argv and no
/// log. The error only says `what` it is.
fn hand(incus_project: &str, container: &str, file: &str, line: &str, what: &str) -> Result<(), String> {
    let mut cmd = crate::child_start::command("incus");
    if !incus_project.is_empty() && incus_project != "default" {
        cmd.args(["--project", incus_project]);
    }
    let write = format!("umask 077 && cat > {file}.$$ && mv -f {file}.$$ {file}");
    cmd.args(["exec", container, "--", "sh", "-c", &write]);
    let bad = || format!("cannot hand the {what} to the container {container}");
    // Not `run_command_with_timeout`: that gives every command an empty stdin.
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|_| bad())?;
    // It fits the pipe, so this does not wait for a reader. Then the input ends.
    let sent = child.stdin.take().is_some_and(|mut i| writeln!(i, "{line}").is_ok());
    let end = Instant::now() + HAND_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() && sent => return Ok(()),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
            _ => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(bad())
}

/// Whether the network keeps its containers away from this machine (whose addresses are
/// `host`) and from private networks. The error says what is missing.
pub fn check_network(net: &Value, acls: &[Value], host: &[Ipv4Addr]) -> Result<(), String> {
    let name = net["name"].as_str().unwrap_or_default();
    let bad = |why: String| Err(format!("network {name}: {why} (docs/role-containers.md)"));
    let config = |k: &str| net["config"][k].as_str().unwrap_or_default();
    if net["type"] != "bridge" || net["managed"] != true {
        return bad("it is not a bridge that Incus manages".into());
    }
    if config("ipv6.address") != "none" {
        return bad("set ipv6.address to none".into());
    }
    if !matches!(config("security.acls.default.egress.action"), "" | "reject" | "drop") {
        return bad("security.acls.default.egress.action must be reject or drop".into());
    }
    if acls.is_empty() {
        return bad("security.acls names no network ACL".into());
    }
    let egress: Vec<_> = acls.iter().flat_map(|a| a["egress"].as_array().into_iter().flatten()).collect();
    let allow = |r: &&&Value| {
        r["state"] != "disabled" && matches!(r["action"].as_str(), Some("allow" | "allow-stateless"))
    };
    if egress.iter().filter(allow).any(|r| {
        let dest = r["destination"].as_str().unwrap_or_default().trim();
        dest.is_empty() || !dest.split(',').all(|d| cidr(d).is_some())
    }) {
        return bad("every allow egress rule must name IPv4 destinations only".into());
    }
    let rules: Vec<_> = egress.into_iter().filter(|r| r["state"] == "enabled").collect();
    // Incus applies drop and reject before allow.
    let any = |k: &&str| ["protocol", "source", "source_port", "destination_port"].contains(k);
    let whole = |r: &&&Value| {
        let mut set = r.as_object().into_iter().flatten().filter(|(_, v)| *v != "");
        !set.any(|(k, _)| any(&k.as_str()))
    };
    let closed: Vec<_> = (rules.iter().filter(whole))
        .filter(|r| r["action"] == "drop" || r["action"] == "reject")
        .flat_map(|r| r["destination"].as_str().unwrap_or_default().split(','))
        .filter_map(cidr)
        .collect();
    let covers = |want: &str| {
        cidr(want).is_some_and(|(ip, bits)| {
            closed.iter().any(|(net, n)| *n <= bits && ip & mask(*n) == net & mask(*n))
        })
    };
    let host = host.iter().map(|ip| ip.to_string());
    for want in CLOSED.iter().map(|c| c.to_string()).chain(host) {
        if !covers(&want) {
            return bad(format!("no ACL rule rejects all egress to {want}"));
        }
    }
    if !rules.iter().any(|r| r["action"] == "allow") {
        return bad("no ACL rule allows egress to the internet".into());
    }
    Ok(())
}

/// The name of a network or ACL for a query path of Incus.
pub fn api_name(name: &str) -> Result<&str, String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || !name.chars().all(plain) {
        return Err(format!("{name:?} is not a name of an Incus network or ACL"));
    }
    Ok(name)
}

fn mask(bits: u32) -> u32 {
    u32::MAX.checked_shl(32 - bits).unwrap_or(0)
}

fn cidr(text: &str) -> Option<(u32, u32)> {
    let (ip, bits) = text.trim().split_once('/').unwrap_or((text.trim(), "32"));
    let bits = bits.parse().ok().filter(|b| *b <= 32)?;
    Some((ip.parse::<Ipv4Addr>().ok()?.into(), bits))
}

fn ensure(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS role_boxes (
           session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
           cwd TEXT NOT NULL);",
    )
}

impl Store {
    /// Whether a Queen, worker or guard of the project has (or had) a session.
    fn has_role_session(&self, name: &str, folder: Option<&str>) -> StoreResult<bool> {
        let alias = folder.map(hive_core::slug);
        let sql = "SELECT DISTINCT project FROM sessions WHERE role IN ('queen', 'worker', 'guard')";
        self.with_conn(|c| {
            let mut q = c.prepare_cached(sql)?;
            let projects = q.query_map([], |r| r.get::<_, String>(0))?.collect::<StoreResult<Vec<_>>>()?;
            Ok(projects.iter().map(|p| hive_core::slug(p)).any(|s| s == name || alias.as_deref() == Some(s.as_str())))
        })
    }

    /// The folder in which the session's commands run in its container; `None` for a
    /// container from before role boxes, which has only `/work`.
    pub fn role_cwd(&self, session: &str) -> StoreResult<Option<String>> {
        self.with_conn(|c| {
            ensure(c)?;
            let sql = "SELECT cwd FROM role_boxes WHERE session_id = ?1";
            c.query_row(sql, [session], |r| r.get(0)).optional()
        })
    }

    pub(crate) fn set_role_cwd(&self, session: &str, cwd: &str) -> StoreResult<()> {
        let sql = "INSERT INTO role_boxes (session_id, cwd) VALUES (?1, ?2)
                   ON CONFLICT(session_id) DO UPDATE SET cwd = excluded.cwd";
        self.with_conn(|c| {
            ensure(c)?;
            c.execute(sql, params![session, cwd]).map(|_| ())
        })
    }
}
