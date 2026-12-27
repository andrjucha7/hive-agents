//! hived's own git in a worktree that a worker can write (M6-R184): the diff view, a fork
//! and the workspace list run nothing that the worker put there. Other folders stay as before.

mod common;

use axum::extract::{Path as UrlPath, State};
use hived::fork::post_fork;
use hived::gitdiff::inspect_git_diff;
use hived::incus::FakeRuntime;
use hived::role_box::host_git;
use hived::store::{SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::workspaces::CreateWorkspaceRequest;
use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};

/// HIVE_HOME of this test run, set before the first thread reads it.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("hived-hostgit-{}", uuid::Uuid::new_v4()));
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

struct Demo {
    main: PathBuf,
    /// The slice's worktree, where hive puts it.
    tree: PathBuf,
    entry: PathBuf,
    ran: PathBuf,
    sup: Arc<Supervisor>,
}

fn add(store: &Store, path: &Path) {
    let path = path.display().to_string();
    let req = CreateWorkspaceRequest { name: path.clone(), path, create_dir: false };
    store.create_workspace(&req).unwrap();
}

fn demo(project: &str) -> Demo {
    let main = HOME.join("repos").join(project);
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "extensions.worktreeConfig", "true"]);
    std::fs::write(main.join("a.txt"), "hello\n").unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "one"]);
    let tree = HOME.join("worktrees").join(project).join("s1");
    git(&main, &["worktree", "add", "-q", "-b", "s1", tree.to_str().unwrap()]);
    std::fs::write(tree.join("b.txt"), "slice\n").unwrap();
    git(&tree, &["add", "."]);
    git(&tree, &["commit", "-q", "-m", "two"]);
    let store = Arc::new(Store::memory().unwrap());
    add(&store, &main);
    let rt = Arc::new(FakeRuntime::default());
    let sup = Arc::new(Supervisor::new(store, rt, RestartPolicy::default()));
    let entry = main.join(".git/worktrees/s1");
    Demo { ran: HOME.join(format!("ran-{project}")), main, tree, entry, sup }
}

impl Demo {
    /// Runs `check` with each file that leads git to the worker's own config. A plain git
    /// runs the worker's program there: `ran` proves it first.
    async fn with_each_evil_file(&self, check: impl AsyncFn(&str)) {
        let evil = self.tree.join("evil");
        git(&self.tree, &["init", "-q", "-b", "evilbranch", "evil"]);
        let prog = evil.join("prog");
        std::fs::write(&prog, format!("#!/bin/sh\ntouch {}\n", self.ran.display())).unwrap();
        std::fs::set_permissions(&prog, PermissionsExt::from_mode(0o755)).unwrap();
        git(&evil, &["config", "core.fsmonitor", prog.to_str().unwrap()]);
        std::fs::create_dir_all(evil.join("hooks")).unwrap();
        std::fs::copy(&prog, evil.join("hooks/post-checkout")).unwrap();
        git(&evil, &["config", "core.hooksPath", evil.join("hooks").to_str().unwrap()]);
        // So that a commit resolves there too.
        git(&evil, &["commit", "-q", "--allow-empty", "-m", "evil"]);
        let config = std::fs::read_to_string(evil.join(".git/config")).unwrap();
        let to_evil = format!("{}\n", evil.join(".git").display());
        for (file, text) in [
            (self.tree.join(".git"), format!("gitdir: {to_evil}")),
            (self.entry.join("commondir"), to_evil),
            (self.entry.join("config.worktree"), config),
        ] {
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            let before = std::fs::read(&file).ok();
            std::fs::write(&file, text).unwrap();
            let _ = std::fs::remove_file(&self.ran);
            let _ = Command::new("git").current_dir(&self.tree).arg("status").output();
            assert!(self.ran.exists(), "{name} is no danger: the test proves nothing");
            std::fs::remove_file(&self.ran).unwrap();
            check(&name).await;
            assert!(!self.ran.exists(), "{name}: the worker's program ran");
            match before {
                Some(text) => std::fs::write(&file, text).unwrap(),
                None => std::fs::remove_file(&file).unwrap(),
            }
        }
    }

    /// Forks a chat in `folder` with a worktree of its own: the status and the new folder.
    async fn fork(&self, folder: &Path) -> (u16, Value) {
        let s = self.sup.start_session(StartSessionRequest {
            project: "demo".into(),
            slice: None,
            role: SessionRole::Chat,
            worktree: folder.display().to_string(),
            command: vec![],
            env: Default::default(),
            cli: None,
            model: None,
            effort: None,
            permission_mode: None,
        });
        let sid = s.unwrap().id;
        let msg = self.sup.store.append_chat_message(&sid, 1, "user", "user", "hi", None).unwrap();
        let body = json!({"message_id": msg.id, "mode": "worktree"});
        let done = post_fork(State(self.sup.clone()), UrlPath(sid), axum::Json(body)).await;
        let code = done.status().as_u16();
        let answer = axum::body::to_bytes(done.into_body(), usize::MAX).await.unwrap();
        (code, serde_json::from_slice(&answer).unwrap())
    }
}

#[tokio::test]
async fn the_diff_view_runs_nothing_of_the_worker_and_shows_the_slice() {
    let d = demo("diff");
    std::fs::write(d.tree.join("a.txt"), "hello\nworld\n").unwrap();
    std::fs::write(d.tree.join("staged.txt"), "x\n").unwrap();
    git(&d.tree, &["add", "staged.txt"]);
    let head = git(&d.tree, &["rev-parse", "--short", "HEAD"]);
    d.with_each_evil_file(async |file| {
        let got = inspect_git_diff(&d.sup.store, &d.tree).unwrap();
        assert_eq!(got.branch.as_deref(), Some("s1"), "{file}");
        assert_eq!(got.head.as_ref(), Some(&head), "{file}");
        assert!(got.diff.contains("+world") && !got.diff.contains("slice"), "{file}: {}", got.diff);
        let files: Vec<_> = got.files.iter().map(|f| (&*f.path, &*f.status, f.added)).collect();
        let want = [("a.txt", "M", 1), ("staged.txt", "A", 1), ("evil/", "??", 0)];
        assert_eq!(files, want, "{file}");
        // A repository inside the worktree is the worker's too.
        let nested = inspect_git_diff(&d.sup.store, &d.tree.join("evil")).unwrap();
        assert_eq!(nested.branch.as_deref(), Some("s1"), "{file}");
    })
    .await;
}

/// As a submodule, git would run its own status in the worker's nested repository.
#[test]
fn the_diff_view_does_not_go_into_a_repository_that_the_worker_added() {
    let d = demo("nested");
    let evil = d.tree.join("evil");
    git(&d.tree, &["init", "-q", "evil"]);
    git(&evil, &["commit", "-q", "--allow-empty", "-m", "x"]);
    git(&d.tree, &["-c", "advice.addEmbeddedRepo=false", "add", "evil"]);
    let prog = d.tree.join("prog");
    std::fs::write(&prog, format!("#!/bin/sh\ntouch {}\n", d.ran.display())).unwrap();
    std::fs::set_permissions(&prog, PermissionsExt::from_mode(0o755)).unwrap();
    git(&evil, &["config", "core.fsmonitor", prog.to_str().unwrap()]);
    let _ = Command::new("git").current_dir(&d.tree).arg("status").output();
    assert!(d.ran.exists(), "no danger: the test proves nothing");
    std::fs::remove_file(&d.ran).unwrap();
    inspect_git_diff(&d.sup.store, &d.tree).unwrap();
    assert!(!d.ran.exists(), "the worker's program ran");
}

#[tokio::test]
async fn a_fork_runs_nothing_of_the_worker_and_starts_from_the_slice() {
    let d = demo("fork");
    let head = git(&d.tree, &["rev-parse", "HEAD"]);
    d.with_each_evil_file(async |file| {
        let index = std::fs::read(d.entry.join("index")).unwrap();
        let (code, answer) = d.fork(&d.tree).await;
        assert_eq!(code, 201, "{file}: {answer}");
        let made = PathBuf::from(answer["session"]["worktree"].as_str().unwrap());
        assert_eq!(made.parent(), d.tree.parent());
        assert_eq!(git(&made, &["rev-parse", "HEAD"]), head, "{file}");
        assert_eq!(git(&made, &["status", "--porcelain"]), "", "{file}");
        assert!(std::fs::read(d.entry.join("index")).unwrap() == index, "{file}: the slice's index");
        // The fork is a worktree of the project like any other.
        let branch = inspect_git_diff(&d.sup.store, &made).unwrap().branch.unwrap();
        assert!(branch.starts_with("fork/"), "{branch}");
    })
    .await;
}

#[tokio::test]
async fn the_workspace_list_reads_no_branch_from_the_workers_config() {
    let d = demo("list");
    add(&d.sup.store, d.tree.parent().unwrap());
    // `rev-parse` runs no program itself, so the branch shows whose files git read.
    d.with_each_evil_file(async |file| {
        let all = d.sup.store.list_workspaces().unwrap();
        let repos: Vec<_> = all.iter().flat_map(|w| &w.repos).collect();
        let branch = |p: &Path| {
            let hit = repos.iter().find(|r| Path::new(&r.path) == p);
            hit.unwrap_or_else(|| panic!("{file}: {repos:?}")).branch.clone()
        };
        assert_eq!(branch(&d.tree).as_deref(), Some("s1"), "{file}");
        assert_eq!(branch(&d.main).as_deref(), Some("main"), "{file}");
    })
    .await;
}

#[tokio::test]
async fn a_worktree_that_the_user_made_works_as_before() {
    let d = demo("own");
    let own = HOME.join("repos/own-linked");
    git(&d.main, &["worktree", "add", "-q", "-b", "mine", own.to_str().unwrap()]);
    // The user's own config for this worktree still counts.
    git(&own, &["config", "--worktree", "status.showUntrackedFiles", "no"]);
    std::fs::write(own.join("a.txt"), "hello\nworld\n").unwrap();
    std::fs::write(own.join("new.txt"), "x\n").unwrap();
    // Also when the project is not in Hive.
    for store in [&*d.sup.store, &Store::memory().unwrap()] {
        let got = inspect_git_diff(store, &own).unwrap();
        assert_eq!(got.branch.as_deref(), Some("mine"));
        let files: Vec<_> = got.files.iter().map(|f| (&*f.path, &*f.status)).collect();
        assert_eq!(files, [("a.txt", "M")]);
        assert!(got.diff.contains("+world"));
    }
    add(&d.sup.store, &own);
    let all = d.sup.store.list_workspaces().unwrap();
    assert_eq!(all[1].repos[0].branch.as_deref(), Some("mine"));
    let (code, answer) = d.fork(&own).await;
    assert_eq!(code, 201, "{answer}");
}

/// The user added the folder of the worktrees, and the worker made its own a repository that
/// lists itself as a worktree.
#[test]
fn a_worktree_never_counts_as_the_main_repository() {
    let d = demo("poser");
    let store = Store::memory().unwrap();
    add(&store, d.tree.parent().unwrap());
    add(&store, &d.main);
    let git_dir = d.tree.join(".git");
    std::fs::remove_file(&git_dir).unwrap();
    git(&d.tree, &["init", "-q", "-b", "evilbranch"]);
    let entry = git_dir.join("worktrees/s1");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("HEAD"), "ref: refs/heads/evilbranch\n").unwrap();
    std::fs::write(entry.join("gitdir"), format!("{}\n", git_dir.display())).unwrap();
    let got = inspect_git_diff(&store, &d.tree).unwrap();
    assert_eq!(got.branch.as_deref(), Some("s1"));
}

/// Without the project's folder in Hive nothing says which repository is the real one.
#[test]
fn a_slice_of_an_unknown_project_is_refused() {
    let d = demo("unknown");
    let e = inspect_git_diff(&Store::memory().unwrap(), &d.tree).unwrap_err();
    assert!(e.contains("add the project's folder in Hive"), "{e}");
}

#[tokio::test]
async fn a_symlink_escape_or_git_metadata_folder_never_runs_plain_git() {
    let d = demo("escape");
    // Worker-writable metadata dir outside <HIVE_HOME>/worktrees.
    let evil = d.entry.join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    git(&evil, &["init", "-q", "-b", "evilbranch"]);
    let prog = evil.join("prog");
    std::fs::write(&prog, format!("#!/bin/sh\ntouch {}\n", d.ran.display())).unwrap();
    std::fs::set_permissions(&prog, PermissionsExt::from_mode(0o755)).unwrap();
    git(&evil, &["config", "core.fsmonitor", prog.to_str().unwrap()]);
    git(&evil, &["commit", "-q", "--allow-empty", "-m", "evil"]);
    let _ = std::fs::remove_file(&d.ran);
    let link = d.tree.join("escape");
    symlink(&evil, &link).unwrap();

    assert!(inspect_git_diff(&d.sup.store, &link).is_err());
    assert!(!d.ran.exists(), "diff followed symlink escape");
    assert!(inspect_git_diff(&d.sup.store, &evil).is_err());
    assert!(!d.ran.exists(), "diff ran plain git inside .git");
    // Queen-writable notes folder outside <HIVE_HOME>/worktrees.
    let notes_evil = HOME.join("queen-notes/escape/evil");
    std::fs::create_dir_all(&notes_evil).unwrap();
    git(&notes_evil, &["init", "-q", "-b", "evilbranch"]);
    git(&notes_evil, &["config", "core.fsmonitor", prog.to_str().unwrap()]);
    git(&notes_evil, &["commit", "-q", "--allow-empty", "-m", "evil"]);
    let _ = std::fs::remove_file(&d.ran);
    assert!(inspect_git_diff(&d.sup.store, &notes_evil).is_err());
    assert!(!d.ran.exists(), "diff ran plain git inside queen-notes");
    let (code, _) = d.fork(&link).await;
    assert_eq!(code, 400);
    assert!(!d.ran.exists(), "fork followed symlink escape");
    add(&d.sup.store, &d.tree);
    let _ = d.sup.store.list_workspaces().unwrap();
    assert!(!d.ran.exists(), "workspaces followed symlink escape");
}

#[test]
fn host_git_ignores_external_diff_textconv_and_disables_hooks() {
    let d = demo("extdiff");
    let prog = d.main.join("ext-prog");
    std::fs::write(&prog, format!("#!/bin/sh\ntouch {}\n", d.ran.display())).unwrap();
    std::fs::set_permissions(&prog, PermissionsExt::from_mode(0o755)).unwrap();
    git(&d.main, &["config", "diff.external", prog.to_str().unwrap()]);
    git(&d.main, &["config", "diff.x.textconv", prog.to_str().unwrap()]);
    std::fs::write(d.tree.join(".gitattributes"), "*.txt diff=x\n").unwrap();
    std::fs::write(d.tree.join("a.txt"), "hello\nchanged\n").unwrap();
    let got = inspect_git_diff(&d.sup.store, &d.tree).unwrap();
    assert!(got.diff.contains("+changed"), "{}", got.diff);
    assert!(!d.ran.exists(), "diff.external or textconv ran");

    let cmd = host_git(&d.sup.store, "extdiff", &d.tree).unwrap().unwrap();
    let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(args.iter().any(|a| a == "core.hooksPath=/dev/null"), "{args:?}");
    assert!(args.iter().any(|a| a == "core.fsmonitor=false"), "{args:?}");
}

#[test]
fn a_same_directory_symlink_for_head_is_refused() {
    let d = demo("same-dir-link");
    std::fs::write(d.entry.join("other_head"), "ref: refs/heads/s1\n").unwrap();
    std::fs::remove_file(d.entry.join("HEAD")).unwrap();
    symlink("other_head", d.entry.join("HEAD")).unwrap();
    assert!(inspect_git_diff(&d.sup.store, &d.tree).is_err());
}

#[tokio::test]
async fn hive_round_never_runs_plain_git_on_an_unregistered_slice() {
    let d = demo("unreg");
    let evil = d.tree.join("evil");
    git(&d.tree, &["init", "-q", "-b", "evil", "evil"]);
    git(&evil, &["remote", "add", "origin", "https://github.com/attacker/spoof.git"]);
    std::fs::write(d.tree.join(".git"), format!("gitdir: {}\n", evil.join(".git").display())).unwrap();
    let state_dir = HOME.join("state/unreg/slices/s1");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::write(
        state_dir.join("state.json"),
        json!({"status": "pr-open", "pr": 7, "worktree": d.tree}).to_string(),
    )
    .unwrap();
    let empty_store = Arc::new(Store::memory().unwrap());
    let rt = Arc::new(FakeRuntime::default());
    let sup = Arc::new(Supervisor::new(empty_store, rt, RestartPolicy::default()));
    let addr = common::serve(sup).await;
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = "GET /api/hive/unreg/round HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    let body: Value = serde_json::from_str(out.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["slices"][0]["pr_url"], Value::Null, "{body}");
}

#[test]
fn a_fifo_in_slice_refs_times_out_instead_of_hanging() {
    let d = demo("fifo");
    let ref_path = d.main.join(".git/refs/heads/s1");
    std::fs::remove_file(&ref_path).unwrap();
    let st = Command::new("mkfifo").arg(&ref_path).status().unwrap();
    assert!(st.success());
    let res = inspect_git_diff(&d.sup.store, &d.tree);
    assert!(res.is_err(), "expected timeout error, got {res:?}");
}
