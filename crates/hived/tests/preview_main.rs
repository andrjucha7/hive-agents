//! A preview started or stopped from the web app uses the project's main checkout. The files
//! in the slice's worktree are the worker's: they never choose what runs on the host.

mod common;

use common::{serve, supervisor};
use hived::supervisor::Supervisor;
use hived::workspaces::CreateWorkspaceRequest;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// HIVE_HOME of this test run, with this repository's `hive` first in PATH.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("hived-preview-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin").canonicalize().unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // SAFETY: every test starts here, before it runs anything else.
    unsafe {
        std::env::set_var("HIVE_HOME", &dir);
        std::env::set_var("PATH", path);
        std::env::remove_var("HIVE_MAIN");
    }
    dir
});

fn git(dir: &Path, args: &[&str]) {
    let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let out = Command::new("git").current_dir(dir).args(who).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
}

struct Demo {
    name: String,
    main: PathBuf,
    /// The slice's worktree, where hive puts it.
    tree: PathBuf,
    sup: Arc<Supervisor>,
}

fn demo(name: &str) -> Demo {
    let main = HOME.join("repos").join(name);
    std::fs::create_dir_all(&main).unwrap();
    let d = Demo {
        name: name.into(),
        tree: HOME.join("worktrees").join(name).join("s1"),
        main,
        sup: supervisor(None),
    };
    git(&d.main, &["init", "-q", "-b", "main"]);
    d.config(&d.main, "main");
    git(&d.main, &["add", "."]);
    git(&d.main, &["commit", "-q", "-m", "one"]);
    git(&d.main, &["worktree", "add", "-q", "-b", "s1", d.tree.to_str().unwrap()]);
    d.state(&d.tree, None);
    d
}

impl Demo {
    /// The file that a preview command of `who` writes.
    fn ran(&self, action: &str, who: &str) -> PathBuf {
        HOME.join(format!("{}-{action}-{who}", self.name))
    }

    /// A `.hive.toml` in `dir` whose preview commands leave a file with the name of `who`.
    fn config(&self, dir: &Path, who: &str) {
        let (start, stop) = (self.ran("start", who), self.ran("stop", who));
        let text = format!(
            "[project]\nname = \"{}\"\n[preview]\nstart = \"pwd > '{}'\"\nstop = \"pwd > '{}'\"\n\
             [[preview.slots]]\nname = \"p1\"\nurl = \"https://p1.example.com\"\nport = 21000\n",
            self.name, start.display(), stop.display(),
        );
        std::fs::write(dir.join(".hive.toml"), text).unwrap();
    }

    fn state(&self, tree: &Path, main: Option<&Path>) {
        let dir = HOME.join("state").join(&self.name).join("slices/s1");
        std::fs::create_dir_all(&dir).unwrap();
        let state = json!({"slice": "s1", "status": "pr-open", "worktree": tree, "main": main});
        std::fs::write(dir.join("state.json"), state.to_string()).unwrap();
    }

    fn add_folder(&self) {
        let path = self.main.display().to_string();
        let req = CreateWorkspaceRequest { name: self.name.clone(), path, create_dir: false };
        self.sup.store.create_workspace(&req).unwrap();
    }

    /// Clicks the button: the web app's request.
    async fn click(&self, action: &str) -> (u16, Value) {
        let addr = serve(self.sup.clone()).await;
        let path = format!("/api/projects/{}/slices/s1/preview/{action}", self.name);
        let head = "Host: localhost\r\nConnection: close\r\nContent-Length: 0";
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(format!("POST {path} HTTP/1.1\r\n{head}\r\n\r\n").as_bytes()).await.unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).await.unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        let code = head.split(' ').nth(1).unwrap().parse().unwrap();
        (code, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    /// Start and stop run the main checkout's commands, in the slice's worktree.
    async fn main_commands_run(&self) {
        for action in ["start", "stop"] {
            let (code, body) = self.click(action).await;
            assert!(!self.ran(action, "worker").exists(), "{action}: the worker's command ran");
            assert_eq!((code, &body["ok"]), (200, &json!(true)), "{action}: {body}");
            let cwd = std::fs::read_to_string(self.ran(action, "main")).unwrap();
            assert_eq!(Path::new(cwd.trim()), self.tree, "{action}");
        }
    }

    /// The action stops before any command, with `why` in the message.
    async fn refused(&self, why: &str) {
        let (code, body) = self.click("start").await;
        for who in ["main", "worker"] {
            assert!(!self.ran("start", who).exists(), "the command of {who} ran");
        }
        let text = body.to_string();
        assert!(code == 400 && text.contains(why), "{code} {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn start_and_stop_work_from_the_web_app() {
    let d = demo("plain");
    d.add_folder();
    d.main_commands_run().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_settings_in_the_worktree_choose_no_command() {
    let d = demo("toml");
    d.add_folder();
    d.config(&d.tree, "worker");
    d.main_commands_run().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_git_file_chooses_no_command() {
    let d = demo("gitfile");
    d.add_folder();
    let evil = d.tree.join("evil");
    git(&d.tree, &["init", "-q", "evil"]);
    d.config(&evil, "worker");
    std::fs::remove_file(d.tree.join(".hive.toml")).unwrap();
    std::fs::write(d.tree.join(".git"), format!("gitdir: {}\n", evil.join(".git").display())).unwrap();
    d.main_commands_run().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_without_its_folder_in_hive_says_what_to_do() {
    let d = demo("nofolder");
    d.config(&d.tree, "worker");
    d.refused("add the project's main folder in Hive").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worktree_that_the_main_checkout_does_not_list_is_refused() {
    let d = demo("unlisted");
    d.add_folder();
    let other = HOME.join("worktrees/unlisted/other");
    std::fs::create_dir_all(&other).unwrap();
    d.config(&other, "worker");
    d.state(&other, Some(&d.main));
    d.refused("does not list").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_folder_in_hive_the_main_checkout_in_hives_state_counts() {
    let d = demo("recorded");
    d.config(&d.tree, "worker");
    d.state(&d.tree, Some(&d.main));
    d.main_commands_run().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_in_hive_wins_over_the_recorded_main_checkout() {
    let d = demo("wins");
    d.add_folder();
    let other = HOME.join("repos/wins-other");
    git(&HOME, &["clone", "-q", d.main.to_str().unwrap(), other.to_str().unwrap()]);
    d.config(&other, "worker");
    // It lists the worktree too.
    let entry = other.join(".git/worktrees/s1");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("gitdir"), format!("{}\n", d.tree.join(".git").display())).unwrap();
    d.state(&d.tree, Some(&other));
    d.main_commands_run().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_main_checkout_must_be_the_projects_and_list_the_worktree() {
    let d = demo("badmain");
    d.config(&d.tree, "worker");
    d.state(&d.tree, Some(&d.tree));
    d.refused("add the project's main folder in Hive").await;
    d.state(&d.tree, Some(&demo("another").main));
    d.refused("add the project's main folder in Hive").await;
    let other = HOME.join("worktrees/badmain/other");
    std::fs::create_dir_all(&other).unwrap();
    d.state(&other, Some(&d.main));
    d.refused("does not list").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_checkouts_that_both_list_the_worktree_are_refused() {
    let d = demo("ambiguous");
    let other = HOME.join("repos/ambiguous-other");
    git(&HOME, &["clone", "-q", d.main.to_str().unwrap(), other.to_str().unwrap()]);
    d.config(&other, "worker");
    // A second added checkout also claims the slice's worktree (e.g. a spoofed gitdir).
    let entry = other.join(".git/worktrees/s1");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("gitdir"), format!("{}\n", d.tree.join(".git").display())).unwrap();
    let req = CreateWorkspaceRequest {
        name: "ambiguous-other".into(),
        path: other.display().to_string(),
        create_dir: false,
    };
    d.sup.store.create_workspace(&req).unwrap();
    d.add_folder();
    d.refused("more than one").await;
}

#[tokio::test(flavor = "current_thread")]
async fn preview_action_does_not_block_other_requests() {
    let d = demo("nonblock");
    d.add_folder();
    let started = HOME.join("nonblock-started");
    let release = HOME.join("nonblock-release");
    let start_cmd = format!(
        "touch '{}' && i=0; while [ ! -f '{}' ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done",
        started.display(),
        release.display(),
    );
    let text = format!(
        "[project]\nname = \"nonblock\"\n[preview]\nstart = \"{start_cmd}\"\nstop = \"true\"\n\
         timeout = 3\n[[preview.slots]]\nname = \"p1\"\nurl = \"https://p1.example.com\"\nport = 21000\n",
    );
    std::fs::write(d.main.join(".hive.toml"), text).unwrap();

    let addr = serve(d.sup.clone()).await;
    let post = tokio::spawn(async move {
        let req = "POST /api/projects/nonblock/slices/s1/preview/start HTTP/1.1\r\n\
                   Host: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        let code: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
        (code, serde_json::from_str::<Value>(body).unwrap_or(Value::Null))
    });

    for _ in 0..200 {
        if started.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(started.exists(), "preview start did not begin");

    let mut health = tokio::net::TcpStream::connect(addr).await.unwrap();
    health
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut resp = String::new();
    health.read_to_string(&mut resp).await.unwrap();
    assert!(resp.starts_with("HTTP/1.1 200"), "unexpected /healthz response: {resp}");
    assert!(!post.is_finished(), "preview action finished before release (likely blocked runtime)");

    std::fs::write(&release, "").unwrap();
    let (code, body) = post.await.unwrap();
    assert_eq!((code, &body["ok"]), (200, &json!(true)), "{body}");
}
