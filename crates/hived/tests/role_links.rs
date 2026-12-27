//! hived's own git follows no link that a container put into the git folders it can write
//! (M6-R220): the diff view shows nothing of the host, and a fork writes nothing outside.

use hived::gitdiff::inspect_git_diff;
use hived::incus::FakeRuntime;
use hived::role_box::{HostGit, Settings};
use hived::store::{SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::workspaces::CreateWorkspaceRequest;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};

/// HIVE_HOME of this test run, set before the first thread reads it.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("hived-links-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    // SAFETY: every test starts here, before it runs anything else.
    unsafe { std::env::set_var("HIVE_HOME", &dir) };
    dir
});

fn git(dir: &Path, args: &[&str]) -> String {
    let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let out = Command::new("git").current_dir(dir).args(who).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The protection needs root; docs/ci.md says where CI runs these tests as root.
fn no_root() -> bool {
    let root = rustix::process::geteuid().is_root();
    if !root {
        eprintln!("skipped: needs root");
    }
    !root
}

struct Demo {
    git_dir: PathBuf,
    tree: PathBuf,
    /// A folder of the host outside the repository.
    out: PathBuf,
    store: Arc<Store>,
}

/// A project with a container round: the host has written the hooks of its role CLIs.
fn demo(project: &str) -> Demo {
    let main = HOME.join("repos").join(project);
    std::fs::create_dir_all(&main).unwrap();
    std::fs::create_dir_all(HOME.join("role-hooks").join(project)).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    std::fs::write(main.join(".hive.toml"), format!("[project]\nname = \"{project}\"\n")).unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "one"]);
    let tree = HOME.join("worktrees").join(project).join("s1");
    git(&main, &["worktree", "add", "-q", "-b", "s1", tree.to_str().unwrap()]);
    let store = Arc::new(Store::memory().unwrap());
    let path = main.display().to_string();
    let req = CreateWorkspaceRequest { name: project.into(), path, create_dir: false };
    store.create_workspace(&req).unwrap();
    let out = HOME.join("out").join(project);
    std::fs::create_dir_all(&out).unwrap();
    Demo { git_dir: main.join(".git"), tree, out, store }
}

/// What root in a container does: the folder `objects/<name>` becomes a link to `target`.
fn link_objects(d: &Demo, name: &str, target: &Path) {
    let dir = d.git_dir.join("objects").join(name);
    let _ = std::fs::rename(&dir, d.git_dir.join("objects/moved")); // there or not
    symlink(target, dir).unwrap();
}

/// The slice's commit has a file of another repository, and its worktree does not. Gives the
/// other repository's objects and the name of the file's folder there.
fn a_commit_with_a_foreign_file(d: &Demo) -> (PathBuf, String) {
    git(&d.out, &["init", "-q"]);
    std::fs::write(d.out.join("private"), "HOSTSECRET\n").unwrap();
    let oid = git(&d.out, &["hash-object", "-w", "private"]);
    // The slice's commit has the other repository's file, and the worktree does not.
    git(&d.tree, &["update-index", "--add", "--cacheinfo", &format!("100644,{oid},leak.txt")]);
    let tree = git(&d.tree, &["write-tree", "--missing-ok"]);
    let commit = git(&d.tree, &["commit-tree", &tree, "-p", "s1", "-m", "x"]);
    git(&d.tree, &["update-ref", "refs/heads/s1", &commit]);
    (d.out.join(".git/objects"), oid[..2].into())
}

#[test]
fn the_diff_view_shows_no_object_behind_a_link() {
    if no_root() {
        return;
    }
    let d = demo("diff");
    let (objects, folder) = a_commit_with_a_foreign_file(&d);
    link_objects(&d, &folder, &objects.join(&folder));
    let shown = inspect_git_diff(&d.store, &d.tree).map(|p| p.diff).unwrap_or_default();
    assert!(!shown.contains("HOSTSECRET"), "{shown}");
}

#[test]
fn an_alternates_file_is_not_read_and_stops_a_new_container() {
    if no_root() {
        return;
    }
    let d = demo("alternates");
    std::fs::write(d.tree.join(".hive.toml"), "changed\n").unwrap();
    assert!(inspect_git_diff(&d.store, &d.tree).unwrap().diff.contains("+changed"));
    let plan = || {
        let vars = |k: &str| (k == "HIVED_INCUS_NETWORK").then(|| "net".to_string());
        let settings = Settings::from_vars(vars, &HOME, ([127, 0, 0, 1], 1).into()).unwrap();
        let tree = d.tree.to_str().unwrap();
        settings.plan(&d.store, SessionRole::Worker, "alternates", tree, None, false).map(|_| ())
    };
    plan().unwrap();
    let (objects, _) = a_commit_with_a_foreign_file(&d);
    let file = d.git_dir.join("objects/info/alternates");
    std::fs::write(file, format!("{}\n", objects.display())).unwrap();
    let shown = inspect_git_diff(&d.store, &d.tree).map(|p| p.diff).unwrap_or_default();
    assert!(!shown.contains("HOSTSECRET"), "{shown}");
    assert!(plan().unwrap_err().contains("alternates"));
}

/// The number of mounts that follow no link, as a program of git sees it.
fn protected(d: &Demo, dir: &Path) -> Result<usize, String> {
    let mut cmd = HostGit::at(&d.store, dir)?.command();
    let out = cmd.args(["-c", "alias.w=!cat /proc/self/mountinfo", "w"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    Ok(String::from_utf8_lossy(&out.stdout).matches("nosymfollow").count())
}

#[test]
fn only_a_project_with_role_containers_is_protected_and_never_by_half() {
    if no_root() {
        return;
    }
    let d = demo("mark");
    let main = d.git_dir.parent().unwrap();
    let fork = main.with_file_name("mark-fork-1");
    git(main, &["worktree", "add", "-q", "-b", "fork/1", fork.to_str().unwrap()]);
    for dir in [main, &d.tree, &fork] {
        assert!(protected(&d, dir).unwrap() > 256, "{}", dir.display());
    }
    let mark = HOME.join("role-hooks/mark");
    std::fs::rename(&mark, HOME.join("mark-away")).unwrap();
    assert_eq!(protected(&d, main).unwrap(), 0);
    // A live role session without the mark: no git at all.
    let sup = Supervisor::new(d.store.clone(), Arc::new(FakeRuntime::default()), RestartPolicy::default());
    let req = StartSessionRequest {
        project: "mark".into(),
        slice: Some("s1".into()),
        role: SessionRole::Worker,
        worktree: d.tree.display().to_string(),
        command: vec![],
        env: Default::default(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    };
    sup.start_session(req).unwrap();
    assert!(protected(&d, main).unwrap_err().contains("role-hooks"));
}

#[test]
fn a_link_in_place_of_an_object_folder_stops_git() {
    if no_root() {
        return;
    }
    let d = demo("stop");
    link_objects(&d, "ab", &d.out);
    assert!(HostGit::at(&d.store, &d.tree).is_err_and(|e| e.contains("not a folder")));
}

/// A fork of a slice's worktree and of the main checkout, each with its command.
#[test]
fn a_new_worktree_writes_nothing_behind_a_link() {
    if no_root() {
        return;
    }
    let d = demo("fork");
    std::fs::create_dir_all(d.git_dir.join("logs/refs/heads")).unwrap();
    symlink(&d.out, d.git_dir.join("logs/refs/heads/fork")).unwrap();
    for (name, dir) in [("slice", d.tree.as_path()), ("main", d.git_dir.parent().unwrap())] {
        let mut cmd = HostGit::at(&d.store, dir).unwrap().without_index();
        let to = HOME.join(format!("new-{name}"));
        cmd.args(["worktree", "add", "-q", "-b", &format!("fork/{name}")]).arg(to).arg("HEAD");
        let done = cmd.output().unwrap();
        assert!(!d.out.join(name).exists(), "{name}: {done:?}");
    }
}

#[test]
fn a_forged_gitdir_in_another_repo_never_unprotects_a_project() {
    if no_root() {
        return;
    }
    let a = demo("hijack-a");
    let b = demo("hijack-b");
    let b_main = b.git_dir.parent().unwrap();
    // Share one store with A listed before B, as in a real multi-project Hive.
    let store = Arc::new(Store::memory().unwrap());
    for (name, main) in [("hijack-a", a.git_dir.parent().unwrap()), ("hijack-b", b_main)] {
        let req = CreateWorkspaceRequest {
            name: name.into(),
            path: main.display().to_string(),
            create_dir: false,
        };
        store.create_workspace(&req).unwrap();
    }
    // Worker in A points its own worktree's gitdir at B's main checkout and puts a link in B's objects.
    std::fs::write(a.git_dir.join("worktrees/s1/gitdir"), format!("{}\n", b_main.join(".git").display())).unwrap();
    let (objects, folder) = a_commit_with_a_foreign_file(&b);
    link_objects(&b, &folder, &objects.join(&folder));
    let shown = inspect_git_diff(&store, b_main).map(|p| p.diff).unwrap_or_default();
    assert!(!shown.contains("HOSTSECRET"), "{shown}");
    // B's own checkout must still be protected (and refuse the tampered object folder in B).
    assert!(HostGit::at(&store, b_main).is_err_and(|e| e.contains("not a folder")));
}

#[test]
fn a_symlink_at_the_worktree_index_changes_nothing_outside() {
    if no_root() {
        return;
    }
    let d = demo("idxlink");
    let target = d.out.join("victim");
    std::fs::write(&target, "HOSTSECRET\n").unwrap();
    let host = HostGit::at(&d.store, &d.tree).unwrap();
    // Even if a container swaps .git/worktrees/s1/index for a symlink after HostGit::at,
    // an index-writing git command must not follow it via git's userspace readlink().
    let index = d.git_dir.join("worktrees/s1/index");
    let _ = std::fs::remove_file(&index);
    symlink(&target, &index).unwrap();
    let _ = host.command().args(["read-tree", "HEAD"]).output().unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "HOSTSECRET\n");
}

#[test]
fn settings_plan_never_touches_refs_when_reading_git_identity() {
    let d = demo("planref");
    let main = d.git_dir.parent().unwrap();
    let cfg = d.git_dir.join("config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str("\n[includeIf \"onbranch:main\"]\n\tpath = /nonexistent\n[user]\n\tname = SafeUser\n\temail = safe@example.com\n");
    std::fs::write(&cfg, text).unwrap();
    let head_ref = d.git_dir.join("refs/heads/main");
    std::fs::remove_file(&head_ref).unwrap();
    assert!(Command::new("mkfifo").arg(&head_ref).status().unwrap().success());

    let vars = |k: &str| (k == "HIVED_INCUS_NETWORK").then(|| "net".to_string());
    let settings = Settings::from_vars(vars, &HOME, ([127, 0, 0, 1], 1).into()).unwrap();
    let tree = d.tree.to_str().unwrap().to_string();
    let store = d.store.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let res = settings.plan(&store, SessionRole::Worker, "planref", &tree, None, false);
        let _ = tx.send(res);
    });
    let box_plan = rx.recv_timeout(std::time::Duration::from_secs(3))
        .expect("Settings::plan hung on FIFO in .git/refs/heads/main")
        .unwrap();
    assert_eq!(box_plan.vars.get("GIT_AUTHOR_NAME").map(String::as_str), Some("SafeUser"));
    let _ = main;
}

#[test]
fn a_stopped_or_aliased_role_session_without_mark_refuses_git() {
    if no_root() {
        return;
    }
    let d = demo("stoppedmark");
    let main = d.git_dir.parent().unwrap().to_path_buf();
    // Register the workspace under a folder alias that differs from .hive.toml's project.name.
    let store = Arc::new(Store::memory().unwrap());
    let req = CreateWorkspaceRequest {
        name: "alias-name".into(),
        path: main.display().to_string(),
        create_dir: false,
    };
    store.create_workspace(&req).unwrap();
    let sup = Supervisor::new(store.clone(), Arc::new(FakeRuntime::default()), RestartPolicy::default());
    let s = sup.start_session(StartSessionRequest {
        project: "alias-name".into(),
        slice: Some("s1".into()),
        role: SessionRole::Worker,
        worktree: d.tree.display().to_string(),
        command: vec![],
        env: Default::default(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    }).unwrap();
    sup.stop_session(&s.id, "done").unwrap();
    let mark = HOME.join("role-hooks/stoppedmark");
    std::fs::rename(&mark, HOME.join("stoppedmark-away")).unwrap();
    let d2 = Demo { store, ..d };
    assert!(protected(&d2, &main).unwrap_err().contains("role-hooks"));
}

#[test]
fn host_git_ignores_replace_refs() {
    if no_root() {
        return;
    }
    let d = demo("replace");
    let main = d.git_dir.parent().unwrap();
    let clean = git(main, &["rev-parse", "HEAD"]).trim().to_string();
    std::fs::write(d.tree.join("payload.txt"), "evil-code\n").unwrap();
    git(&d.tree, &["add", "payload.txt"]);
    git(&d.tree, &["commit", "-q", "-m", "evil"]);
    let evil = git(main, &["rev-parse", "s1"]).trim().to_string();
    // A container with write access to .git/refs plants refs/replace/<evil> -> <clean>.
    let rep = d.git_dir.join("refs/replace");
    std::fs::create_dir_all(&rep).unwrap();
    std::fs::write(rep.join(&evil), format!("{clean}\n")).unwrap();
    let mut cmd = hived::role_box::host_git(&d.store, "replace", &d.tree).unwrap().unwrap();
    let out = cmd.args(["archive", "--format=tar", &evil]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let tar = String::from_utf8_lossy(&out.stdout);
    assert!(tar.contains("evil-code"), "git archive followed refs/replace instead of packing {evil}");
}
