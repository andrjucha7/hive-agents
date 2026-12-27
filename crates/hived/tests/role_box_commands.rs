//! How commands reach a role container, against a stand-in `incus` on PATH.

mod common;

use hived::chat::{ChatDriver, CliChatDriver};
use hived::incus::FakeRuntime;
use hived::role_box::Settings;
use hived::store::{Session, SessionRole, SessionStatus, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::terminal::{TerminalQuery, resolve_terminal_command};
use hived::workspaces::CreateWorkspaceRequest;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

fn git(dir: &Path, args: &[&str]) {
    let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let out = Command::new("git").current_dir(dir).args(who).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
}

#[test]
fn commands_run_in_the_host_path_and_no_role_gets_a_github_token() {
    let root = std::env::temp_dir().join(format!("hived-cmd-{}", uuid::Uuid::new_v4()));
    let (bin, main) = (root.join("bin"), root.join("demo"));
    let tree = root.join("home/worktrees/demo/s1");
    for d in [&bin, &main, tree.parent().unwrap()] {
        std::fs::create_dir_all(d).unwrap();
    }
    git(&main, &["init", "-q"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "start"]);
    git(&main, &["worktree", "add", "-q", "-b", "s1", tree.to_str().unwrap()]);
    let (argv, input) = (root.join("argv"), root.join("input"));
    let script = format!(
        "#!/bin/sh\necho \"$@\" >> {}\ncase \"$*\" in *'cat >'*) cat >> {};; esac\n",
        argv.display(),
        input.display()
    );
    std::fs::write(bin.join("incus"), script).unwrap();
    std::fs::set_permissions(bin.join("incus"), PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // SAFETY: this test binary runs a single test, so no other thread reads the environment.
    unsafe { std::env::set_var("PATH", path) };

    let token = root.join("gh");
    // The setting of an older version: it has no effect.
    std::fs::write(&token, "ghp_first1").unwrap();
    std::fs::set_permissions(&token, PermissionsExt::from_mode(0o600)).unwrap();
    let vars = |k: &str| match k {
        "HIVED_INCUS_NETWORK" => Some("br-roles".to_string()),
        "HIVED_INCUS_PROJECT" => Some("custom-proj".to_string()),
        "HIVED_ROLE_GH_TOKEN_FILE" => Some(token.display().to_string()),
        _ => None,
    };
    let settings = Arc::new(Settings::from_vars(vars, &root.join("home"), "127.0.0.1:7879".parse().unwrap()).unwrap());
    let store = Arc::new(Store::open(&root.join("hived.db")).unwrap());
    let ws = CreateWorkspaceRequest {
        name: "demo".into(),
        path: main.display().to_string(),
        create_dir: false,
    };
    store.create_workspace(&ws).unwrap();
    let rt = Arc::new(FakeRuntime::default());
    let sup = Supervisor::new(store.clone(), rt, RestartPolicy::default());
    let sup = Arc::new(sup.with_role_box(settings.clone()));
    let driver = CliChatDriver::new("custom-proj").with_policy(store.clone()).with_role_box(settings);
    let start = |role| {
        let req = StartSessionRequest {
            project: "demo".into(),
            slice: None,
            role,
            worktree: tree.display().to_string(),
            command: vec![],
            env: Default::default(),
            cli: Some("pi".into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        sup.start_session(req).unwrap()
    };
    let turn = |s: &Session| {
        let _ = std::fs::remove_file(&argv);
        let _ = std::fs::remove_file(&input);
        let out = driver.run_turn(s, "hi", "pi", &Default::default(), &mut |_| {});
        assert_eq!(out.exit_code, 0, "{}", out.assistant_text);
        let read = |p| std::fs::read_to_string(p).unwrap_or_default();
        (read(&argv), read(&input))
    };
    let shell = |s: &Session| {
        let query = TerminalQuery {
            target: Some("container".into()),
            session_id: Some(s.id.clone()),
            ..Default::default()
        };
        resolve_terminal_command(&sup, &query).unwrap().1.join(" ")
    };
    let cwd = format!("--cwd {} ", tree.canonicalize().unwrap().display());

    let worker = start(SessionRole::Worker);
    let worker_id = worker.id.clone();
    let (args, stdin) = turn(&worker);
    assert!(args.contains(&cwd), "{args}");
    assert!(stdin.is_empty() && !args.contains("hive-vars"), "{args}");
    let args = shell(&worker);
    assert!(args.starts_with("--project custom-proj exec -t "), "{args}");
    assert!(args.contains(&cwd) && args.ends_with("-- bash -l"), "{args}");

    let guard = start(SessionRole::Guard);
    let queen = start(SessionRole::Queen);
    for s in [&guard, &queen] {
        let (args, stdin) = turn(s);
        assert!(args.contains(&cwd) && args.contains("--env GH_TOKEN= "), "{args}");
        assert!(stdin.is_empty() && !args.contains("hive-vars") && !args.contains("ghp_"), "{args}");
        assert!(shell(s).ends_with("-- bash -l"));
    }

    // A session from before role boxes: /work.
    let old = Session {
        id: "old".into(),
        status: SessionStatus::Running,
        ..guard
    };
    store.insert_session(&old).unwrap();
    let (args, stdin) = turn(&old);
    assert!(args.contains("--cwd /work ") && stdin.is_empty(), "{args}");
    assert!(shell(&old).contains("--cwd /work -- bash -l"));

    // The list of terminals names the folder that the container's shell starts in.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let addr = rt.block_on(common::serve(sup.clone()));
    for (sid, folder) in [(&worker_id, tree.canonicalize().unwrap()), (&old.id, "/work".into())] {
        let body = serde_json::json!({"target": "container", "session_id": sid}).to_string();
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        let head = "POST /api/terminals HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
                    Content-Type: application/json";
        write!(c, "{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        let want = format!("\"cwd\":\"{}\"", folder.display());
        assert!(out.contains(&want), "{want} not in {out}");
    }

    let _ = std::fs::remove_dir_all(&root);
}
