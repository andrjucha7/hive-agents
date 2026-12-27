//! The session token reaches a container through stdin only, against a stand-in `incus` on PATH.

use hived::incus::IncusCliRuntime;
use hived::role_box::Settings;
use hived::store::{SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::workspaces::CreateWorkspaceRequest;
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
fn the_token_is_in_no_argument_list_variable_event_or_error() {
    let root = std::env::temp_dir().join(format!("hived-token-{}", uuid::Uuid::new_v4()));
    let (bin, main) = (root.join("bin"), root.join("demo"));
    let tree = root.join("home/worktrees/demo/s1");
    for d in [&bin, &main, tree.parent().unwrap()] {
        std::fs::create_dir_all(d).unwrap();
    }
    git(&main, &["init", "-q"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "start"]);
    git(&main, &["worktree", "add", "-q", "-b", "s1", tree.to_str().unwrap()]);
    let r = root.display();
    let closed = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,100.64.0.0/10,169.254.0.0/16,0.0.0.0/1,128.0.0.0/1";
    let script = format!(
        r#"#!/bin/sh
echo "$@" >> {r}/argv
env >> {r}/env
case "$*" in
  *networks/*) echo '{{"name":"br","type":"bridge","managed":true,"config":{{"ipv6.address":"none","security.acls":"a"}}}}' ;;
  *network-acls/*) echo '{{"egress":[{{"action":"reject","state":"enabled","destination":"{closed}"}},{{"action":"allow","state":"enabled","destination":"0.0.0.0/0"}}]}}' ;;
  *umask*) cat > {r}/input; [ ! -e {r}/fail ] ;;
esac
"#
    );
    std::fs::write(bin.join("incus"), script).unwrap();
    std::fs::set_permissions(bin.join("incus"), PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // SAFETY: this test binary runs a single test, so no other thread reads the environment.
    unsafe { std::env::set_var("PATH", path) };

    let vars = |k: &str| (k == "HIVED_INCUS_NETWORK").then(|| "br".to_string());
    let settings = Settings::from_vars(vars, &root.join("home"), "127.0.0.1:7879".parse().unwrap()).unwrap();
    let store = Arc::new(Store::open(&root.join("hived.db")).unwrap());
    let path = main.display().to_string();
    let ws = CreateWorkspaceRequest { name: "demo".into(), path, create_dir: false };
    store.create_workspace(&ws).unwrap();
    let rt = Arc::new(IncusCliRuntime::new("image", "default"));
    let sup = Supervisor::new(store, rt, RestartPolicy::default()).with_role_box(Arc::new(settings));
    let start = || {
        sup.start_session(StartSessionRequest {
            project: "demo".into(),
            slice: Some("s1".into()),
            role: SessionRole::Worker,
            worktree: tree.display().to_string(),
            command: vec!["true".into()],
            env: Default::default(),
            cli: Some("claude".into()),
            model: None,
            effort: None,
            permission_mode: None,
        })
    };
    let read = |f: &str| std::fs::read(root.join(f)).unwrap_or_default();
    let token = || String::from_utf8(read("input")).unwrap().trim().to_string();
    let nowhere = |token: &str| {
        for f in ["argv", "env", "hived.db", "hived.db-wal"] {
            let hit = read(f).windows(token.len()).any(|w| w == token.as_bytes());
            assert!(!hit, "the token is in {f}");
        }
        for s in sup.list_sessions().unwrap() {
            assert!(!format!("{:?}", sup.get_session(&s.id).unwrap()).contains(token));
        }
    };

    start().unwrap();
    let first = token();
    // 32 bytes in base64url.
    assert_eq!(first.strip_prefix("hive_role_").map(str::len), Some(43), "{first}");
    nowhere(&first);
    let argv = String::from_utf8(read("argv")).unwrap();
    assert!(argv.contains("umask 077") && argv.contains("HIVE_SESSION_FILE=/run/hive-session"), "{argv}");
    assert!(argv.contains("connect=unix:") && !argv.contains("connect=tcp:"), "{argv}");

    std::fs::write(root.join("fail"), "").unwrap();
    let error = start().unwrap_err().to_string();
    let second = token();
    assert_ne!(first, second);
    assert!(error.contains("session token") && !error.contains(&second), "{error}");
    nowhere(&second);
    let _ = std::fs::remove_dir_all(&root);
}
