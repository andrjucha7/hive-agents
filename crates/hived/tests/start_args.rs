//! What `hived` does with its arguments and its port before it touches the database.

use hived::store::{SessionRole, SessionStatus, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("hived-start-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("hived.db")
    }

    /// Runs hived in this home. One that does not exit by itself is killed.
    fn run(&self, listen: &str, args: &[&str]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hived"))
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.0)
            .env("HIVE_HOME", &self.0)
            .env("HIVED_DB", self.db())
            .env("HIVED_LISTEN", listen)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > end {
                child.kill().unwrap();
                let _ = child.wait();
                panic!("hived {args:?} did not exit");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        child.wait_with_output().unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A taken port: a hived that starts by mistake ends there and runs nothing.
fn taken() -> (TcpListener, String) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    (l, addr)
}

#[test]
fn help_and_version_print_and_open_no_database() {
    let (_port, addr) = taken();
    for (arg, want) in [
        ("--help", "usage: hived"),
        ("-h", "usage: hived"),
        ("--version", env!("CARGO_PKG_VERSION")),
    ] {
        let home = Home::new();
        let out = home.run(&addr, &[arg]);
        assert_eq!(out.status.code(), Some(0), "{arg}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains(want), "{arg}: {text}");
        assert!(!home.db().exists(), "{arg} made a database");
    }
}

#[test]
fn an_unknown_argument_is_refused_and_opens_no_database() {
    let (_port, addr) = taken();
    for args in [
        &["--nope"][..],
        &["serve"],
        &[""],
        &["--help", "--nope"],
        &["-h", "extra"],
        &["--version", "--nope"],
    ] {
        let home = Home::new();
        let out = home.run(&addr, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(text.contains("unknown argument"), "{args:?}: {text}");
        assert!(!home.db().exists(), "{args:?} made a database");
    }
}

#[test]
fn a_taken_port_leaves_the_database_as_it_is() {
    let home = Home::new();
    let store = Arc::new(Store::open(&home.db()).unwrap());
    let runtime = Arc::new(hived::incus::FakeRuntime::default());
    let sup = Supervisor::new(store.clone(), runtime, RestartPolicy::default());
    let req = StartSessionRequest {
        project: "p".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: home.0.display().to_string(),
        command: Vec::new(),
        env: Default::default(),
        cli: Some("claude".into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    let id = sup.start_session(req).unwrap().id;
    store
        .update_status(&id, SessionStatus::Running, None)
        .unwrap();
    drop((sup, store));
    let before = std::fs::read(home.db()).unwrap();

    let (_port, addr) = taken();
    let out = home.run(&addr, &[]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(text.contains("failed to bind"), "{text}");
    assert!(
        std::fs::read(home.db()).unwrap() == before,
        "the database file changed"
    );
    let store = Store::open(&home.db()).unwrap();
    let s = store.get_session(&id).unwrap().unwrap();
    assert_eq!(s.status, SessionStatus::Running);
}
