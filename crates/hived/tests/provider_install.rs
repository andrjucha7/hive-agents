//! M6 S4b: install or update a provider CLI, only after a confirmation token.

use hived::events::Start;
use hived::providers::install::{Installer, Recipe, routes};
use hived::store::{SessionRole, SessionStatus};
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
mod common;
use common::supervisor;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn write_exec(p: &Path, body: &str) {
    std::fs::write(p, body).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A fake `codex` printing `version`.
fn fake_codex(bin: &Path, version: &str) {
    write_exec(
        &bin.join("codex"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && echo 'codex-cli {version}' && exit 0\nexit 2\n"
        ),
    );
}

struct Env {
    bin: PathBuf,
    /// Created by any recipe that runs.
    marker: PathBuf,
}

fn env(tag: &str) -> Env {
    let root = std::env::temp_dir().join(format!("hived-inst-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    Env {
        marker: root.join("ran"),
        bin,
    }
}

/// Recipes whose scripts write a fake codex at version 2.0 and print `lines` lines.
fn recipes(e: &Env, lines: usize, sleep: u32) -> Vec<Recipe> {
    let script = e.bin.parent().unwrap().join("recipe.sh");
    write_exec(
        &script,
        &format!(
            "#!/bin/sh\ntouch {m}\nsleep {sleep}\ni=0\nwhile [ $i -lt {lines} ]; do echo \"line $i $1\"; i=$((i+1)); done\n\
             echo oops >&2\nprintf '#!/bin/sh\\necho codex-cli 2.0\\n' > {b}/codex\nchmod +x {b}/codex\nexit 3\n",
            m = e.marker.display(),
            b = e.bin.display()
        ),
    );
    let s = script.display().to_string();
    vec![Recipe {
        cli: "codex".into(),
        install: vec![s.clone(), "install".into()],
        update: vec![s, "update".into()],
    }]
}

async fn serve(sup: Arc<Supervisor>, inst: Installer) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .merge(routes(Arc::new(inst)))
        .with_state(sup);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

async fn http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split(' ').nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn events(sup: &Supervisor, kind: &str) -> Vec<Value> {
    let (_, start, _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()));
    let Start::Replay(events) = start else {
        panic!("expected replay")
    };
    events
        .iter()
        .map(|e| serde_json::from_str::<Value>(e).unwrap())
        .filter(|e| e["type"] == kind)
        .collect()
}

async fn wait_for(sup: &Supervisor, kind: &str) -> Value {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(e) = events(sup, kind).pop() {
            return e;
        }
        assert!(Instant::now() < end, "no {kind} event");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn installer(e: &Env, lines: usize, sleep: u32) -> Installer {
    Installer::new(recipes(e, lines, sleep), e.bin.display().to_string())
}

#[tokio::test]
async fn without_confirm_nothing_runs_and_a_plan_with_a_token_returns() {
    let e = env("plan");
    fake_codex(&e.bin, "1.0");
    let sup = supervisor(None);
    let addr = serve(sup.clone(), installer(&e, 1, 0)).await;
    // Extra fields can never supply a command.
    let body = json!({"argv": ["touch", e.marker.display().to_string()], "command": "rm -rf /"});
    let (code, v) = http(addr, "POST", "/api/providers/codex/update", Some(body)).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["plan"]["action"], "update");
    assert_eq!(v["plan"]["argv"][1], "update");
    assert!(
        v["plan"]["display"]
            .as_str()
            .unwrap()
            .ends_with("recipe.sh update")
    );
    assert!(v["confirm"].as_str().unwrap().len() >= 16);
    assert!(v["expires_at"].as_i64().unwrap() > 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!e.marker.exists(), "the installer ran without confirm");
}

#[tokio::test]
async fn a_confirmed_update_streams_lines_finishes_and_detects_again() {
    let e = env("run");
    fake_codex(&e.bin, "1.0");
    let sup = supervisor(None);
    let addr = serve(sup.clone(), installer(&e, 3, 0)).await;
    let (_, plan) = http(addr, "POST", "/api/providers/codex/update", None).await;
    let token = plan["confirm"].clone();
    let (code, v) = http(
        addr,
        "POST",
        "/api/providers/codex/update",
        Some(json!({"confirm": token})),
    )
    .await;
    assert_eq!(code, 202, "{v}");
    let job = v["job_id"].as_str().unwrap().to_string();
    let fin = wait_for(&sup, "provider_job_finished").await;
    assert_eq!(fin["job_id"], job.as_str());
    assert_eq!(fin["cli"], "codex");
    assert_eq!(fin["exit_code"], 3);
    assert_eq!(fin["version_before"], "codex-cli 1.0");
    assert_eq!(fin["version_after"], "codex-cli 2.0");
    let lines: Vec<String> = events(&sup, "provider_job")
        .iter()
        .filter(|l| l["job_id"] == job.as_str() && l["cli"] == "codex")
        .map(|l| l["line"].as_str().unwrap().to_string())
        .collect();
    assert!(lines.contains(&"line 0 update".to_string()), "{lines:?}");
    assert!(lines.contains(&"oops".to_string()), "{lines:?}");
    let changed = wait_for(&sup, "providers_changed").await;
    let codex = changed["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["cli"] == "codex")
        .unwrap();
    assert_eq!(codex["version"], "codex-cli 2.0");
    let (code, j) = http(addr, "GET", &format!("/api/providers/jobs/{job}"), None).await;
    assert_eq!(code, 200);
    assert_eq!(j["running"], false);
    assert!(j["output"].as_str().unwrap().contains("line 2 update"));
    // The token is single-use.
    let (code, _) = http(
        addr,
        "POST",
        "/api/providers/codex/update",
        Some(json!({"confirm": token})),
    )
    .await;
    assert_eq!(code, 409);
}

#[tokio::test]
async fn install_runs_when_missing_and_reports_no_version_before() {
    let e = env("install");
    let sup = supervisor(None);
    let addr = serve(sup.clone(), installer(&e, 1, 0)).await;
    let (code, _) = http(addr, "POST", "/api/providers/codex/update", None).await;
    assert_eq!(code, 409, "update when missing");
    let (_, plan) = http(addr, "POST", "/api/providers/codex/install", None).await;
    let (code, _) = http(
        addr,
        "POST",
        "/api/providers/codex/install",
        Some(json!({"confirm": plan["confirm"]})),
    )
    .await;
    assert_eq!(code, 202);
    let fin = wait_for(&sup, "provider_job_finished").await;
    assert_eq!(fin["version_before"], Value::Null);
    assert_eq!(fin["version_after"], "codex-cli 2.0");
    let (code, _) = http(addr, "POST", "/api/providers/codex/install", None).await;
    assert_eq!(code, 409, "install when installed");
}

#[tokio::test]
async fn tokens_are_bound_to_cli_and_action_and_expire() {
    let e = env("tokens");
    fake_codex(&e.bin, "1.0");
    let sup = supervisor(None);
    let mut rs = recipes(&e, 1, 0);
    rs.push(Recipe {
        cli: "pi".into(),
        install: rs[0].install.clone(),
        update: rs[0].update.clone(),
    });
    write_exec(&e.bin.join("pi"), "#!/bin/sh\necho 1.0\n");
    let inst =
        Installer::new(rs, e.bin.display().to_string()).with_token_ttl(Duration::from_millis(300));
    let addr = serve(sup.clone(), inst).await;
    let (_, plan) = http(addr, "POST", "/api/providers/codex/update", None).await;
    let t = json!({"confirm": plan["confirm"]});
    let (code, _) = http(addr, "POST", "/api/providers/pi/update", Some(t.clone())).await;
    assert_eq!(code, 409, "other CLI");
    let (code, _) = http(
        addr,
        "POST",
        "/api/providers/codex/install",
        Some(t.clone()),
    )
    .await;
    assert_eq!(code, 409, "other action");
    let (code, _) = http(
        addr,
        "POST",
        "/api/providers/codex/update",
        Some(json!({"confirm": "made-up"})),
    )
    .await;
    assert_eq!(code, 409, "unknown token");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let (code, _) = http(addr, "POST", "/api/providers/codex/update", Some(t)).await;
    assert_eq!(code, 409, "expired");
    assert!(!e.marker.exists());
}

#[tokio::test]
async fn a_second_job_and_running_turns_are_refused() {
    let e = env("busy");
    fake_codex(&e.bin, "1.0");
    let sup = supervisor(None);
    let addr = serve(sup.clone(), installer(&e, 1, 2)).await;
    let (_, p1) = http(addr, "POST", "/api/providers/codex/update", None).await;
    let (_, p2) = http(addr, "POST", "/api/providers/codex/update", None).await;
    let (code, _) = http(
        addr,
        "POST",
        "/api/providers/codex/update",
        Some(json!({"confirm": p1["confirm"]})),
    )
    .await;
    assert_eq!(code, 202);
    let (code, v) = http(
        addr,
        "POST",
        "/api/providers/codex/update",
        Some(json!({"confirm": p2["confirm"]})),
    )
    .await;
    assert_eq!(code, 409, "{v}");
    wait_for(&sup, "provider_job_finished").await;

    let start = |role| {
        sup.start_session(StartSessionRequest {
            project: "p".into(),
            slice: None,
            role,
            worktree: String::new(),
            command: Vec::new(),
            env: HashMap::new(),
            cli: Some("codex".into()),
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap()
    };
    // The container of an agent runs also between turns: that does not block.
    let worker = start(SessionRole::Worker);
    assert_eq!(worker.status, SessionStatus::Running);
    let (code, v) = http(addr, "POST", "/api/providers/codex/update", None).await;
    assert_eq!(code, 200, "{v}");
    let prompt = serde_json::from_value(json!({"prompt": "x"})).unwrap();
    sup.submit_prompt(&worker.id, &prompt).unwrap();
    let (code, v) = http(addr, "POST", "/api/providers/codex/update", None).await;
    assert_eq!(code, 409, "{v}");
    sup.stop_session(&worker.id, "test").unwrap();

    let s = start(SessionRole::Chat);
    sup.store
        .update_status(&s.id, SessionStatus::Running, None)
        .unwrap();
    let (code, v) = http(addr, "POST", "/api/providers/codex/update", None).await;
    assert_eq!(code, 409);
    assert!(
        v["error"].as_str().unwrap().contains("turns running"),
        "{v}"
    );
}

#[tokio::test]
async fn unknown_cli_or_job_is_404_and_output_keeps_the_last_64_kib() {
    let e = env("cap");
    fake_codex(&e.bin, "1.0");
    let sup = supervisor(None);
    let addr = serve(sup.clone(), installer(&e, 8000, 0)).await;
    let (code, _) = http(addr, "POST", "/api/providers/nope/install", None).await;
    assert_eq!(code, 404);
    let (code, _) = http(addr, "GET", "/api/providers/jobs/nope", None).await;
    assert_eq!(code, 404);
    let (_, plan) = http(addr, "POST", "/api/providers/codex/update", None).await;
    let (_, v) = http(
        addr,
        "POST",
        "/api/providers/codex/update",
        Some(json!({"confirm": plan["confirm"]})),
    )
    .await;
    // 8000 lines overflow the event replay: wait on the job itself.
    let path = format!("/api/providers/jobs/{}", v["job_id"].as_str().unwrap());
    let end = Instant::now() + Duration::from_secs(20);
    let j = loop {
        let (_, j) = http(addr, "GET", &path, None).await;
        if j["running"] == false {
            break j;
        }
        assert!(Instant::now() < end, "job did not finish");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let out = j["output"].as_str().unwrap();
    assert!(out.len() <= 64 * 1024, "{}", out.len());
    assert!(out.contains("line 7999 update"));
    assert!(!out.contains("line 0 update\n"));
}

#[tokio::test]
async fn a_job_past_its_timeout_is_killed() {
    let e = env("timeout");
    fake_codex(&e.bin, "1.0");
    let sup = supervisor(None);
    let inst = installer(&e, 1, 30).with_timeout(Duration::from_millis(500));
    let addr = serve(sup.clone(), inst).await;
    let (_, plan) = http(addr, "POST", "/api/providers/codex/update", None).await;
    let started = Instant::now();
    http(
        addr,
        "POST",
        "/api/providers/codex/update",
        Some(json!({"confirm": plan["confirm"]})),
    )
    .await;
    let fin = wait_for(&sup, "provider_job_finished").await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(fin["exit_code"], Value::Null);
    assert_eq!(fin["timed_out"], true);
}

#[test]
fn the_built_in_table_follows_od3() {
    let t = Installer::system();
    let plan = |cli: &str, action: &str| t.recipe(cli).unwrap().argv(action).unwrap().join(" ");
    assert_eq!(plan("codex", "update"), "codex update");
    assert_eq!(plan("codex", "install"), "npm i -g @openai/codex");
    assert_eq!(
        plan("pi", "install"),
        "npm i -g @earendil-works/pi-coding-agent"
    );
    assert_eq!(plan("pi", "update"), "pi update self");
    assert_eq!(plan("claude", "update"), "claude update");
    assert!(plan("claude", "install").contains("https://claude.ai/install.sh"));
    assert_eq!(plan("agy", "install"), "snap install antigravity-cli");
    assert_eq!(plan("agy", "update"), "agy update");
}

/// An installer whose `codex update` runs `body` as a shell script.
fn script_installer(e: &Env, body: &str) -> Installer {
    let script = e.bin.parent().unwrap().join("custom.sh");
    write_exec(&script, &format!("#!/bin/sh\n{body}\n"));
    let s = script.display().to_string();
    let recipe = Recipe {
        cli: "codex".into(),
        install: vec![s.clone()],
        update: vec![s],
    };
    Installer::new(vec![recipe], e.bin.display().to_string())
}

async fn confirm_update(addr: std::net::SocketAddr) -> String {
    let (_, plan) = http(addr, "POST", "/api/providers/codex/update", None).await;
    let body = json!({"confirm": plan["confirm"]});
    let (code, v) = http(addr, "POST", "/api/providers/codex/update", Some(body)).await;
    assert_eq!(code, 202, "{v}");
    v["job_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_job_that_closes_its_output_still_stops_at_the_timeout() {
    let e = env("closed");
    fake_codex(&e.bin, "1.0");
    let sup = supervisor(None);
    let inst = script_installer(&e, "exec >/dev/null 2>&1\nsleep 60")
        .with_timeout(Duration::from_millis(500));
    let addr = serve(sup.clone(), inst).await;
    let started = Instant::now();
    confirm_update(addr).await;
    let fin = wait_for(&sup, "provider_job_finished").await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(fin["timed_out"], true);
}

#[tokio::test]
async fn output_after_a_non_utf8_line_is_kept() {
    let e = env("utf8");
    fake_codex(&e.bin, "1.0");
    let sup = supervisor(None);
    let inst = script_installer(&e, "printf 'bad \\377 byte\\n'\necho after");
    let addr = serve(sup.clone(), inst).await;
    let job = confirm_update(addr).await;
    let fin = wait_for(&sup, "provider_job_finished").await;
    assert_eq!(fin["exit_code"], 0, "{fin}");
    let (_, j) = http(addr, "GET", &format!("/api/providers/jobs/{job}"), None).await;
    let out = j["output"].as_str().unwrap();
    assert!(out.contains("bad \u{FFFD} byte\nafter\n"), "{out:?}");
}

#[tokio::test]
async fn a_job_ends_when_its_command_exits_even_if_a_child_holds_the_output() {
    let e = env("grandchild");
    fake_codex(&e.bin, "1.0");
    let sup = supervisor(None);
    let inst = script_installer(&e, "sleep 30 &\necho installed\nexit 0")
        .with_timeout(Duration::from_secs(60));
    let addr = serve(sup.clone(), inst).await;
    let started = Instant::now();
    let job = confirm_update(addr).await;
    let fin = wait_for(&sup, "provider_job_finished").await;
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "waited for the background child"
    );
    assert_eq!(fin["exit_code"], 0, "{fin}");
    assert_eq!(fin["timed_out"], false);
    let (_, j) = http(addr, "GET", &format!("/api/providers/jobs/{job}"), None).await;
    assert!(j["output"].as_str().unwrap().contains("installed"));
}

/// A fake npm whose global folder is `prefix`: `npm i -g quota-axi` writes quota-axi
/// `version` there. Every call goes to the marker file.
fn fake_npm(e: &Env, prefix: &Path, version: &str) {
    let usage = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/quota_axi/quota.json");
    write_exec(
        &e.bin.join("npm"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> {m}\ncase \"$*\" in\n\
             'prefix -g') echo {p};;\n\
             'i -g quota-axi') printf '#!/bin/sh\\ncase \"$1\" in --version) echo {version};; --json) cat {usage};; esac\\n' > {p}/bin/quota-axi\n\
             chmod +x {p}/bin/quota-axi;;\n*) exit 9;;\nesac\n",
            m = e.marker.display(),
            p = prefix.display(),
        ),
    );
}

#[tokio::test]
async fn quota_axi_installs_and_updates_with_the_fixed_command_only() {
    let e = env("quota");
    let root = e.bin.parent().unwrap();
    fake_npm(&e, root, "0.2.0");
    let sup = supervisor(None);
    let addr = serve(sup.clone(), Installer::system_at(e.bin.display().to_string())).await;
    let (code, v) = http(addr, "POST", "/api/providers/quota-axi/update", None).await;
    assert_eq!((code, &v["error"]), (409, &json!("not installed")));
    for (action, version) in [("install", "0.2.0"), ("update", "0.3.0")] {
        fake_npm(&e, root, version);
        std::fs::write(&e.marker, "").unwrap();
        let path = format!("/api/providers/quota-axi/{action}");
        let body = json!({"argv": ["other", "command"], "command": "other command"});
        let (code, plan) = http(addr, "POST", &path, Some(body)).await;
        assert_eq!(code, 200, "{plan}");
        assert_eq!(plan["plan"]["display"], "npm i -g quota-axi");
        let ran = || std::fs::read_to_string(&e.marker).unwrap();
        assert!(!ran().contains("i -g"), "ran without confirm");
        let (code, v) = http(addr, "POST", &path, Some(json!({"confirm": plan["confirm"]}))).await;
        assert_eq!(code, 202, "{v}");
        let end = Instant::now() + Duration::from_secs(20);
        let job = format!("/api/providers/jobs/{}", v["job_id"].as_str().unwrap());
        let j = loop {
            let (_, j) = http(addr, "GET", &job, None).await;
            if j["running"] == false {
                break j;
            }
            assert!(Instant::now() < end, "job did not finish");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!((&j["exit_code"], &j["version_after"]), (&json!(0), &json!(version)));
        let calls = ran();
        let installs: Vec<_> = calls.lines().filter(|l| *l != "prefix -g").collect();
        assert_eq!(installs, ["i -g quota-axi"]);
    }
    let (code, v) = http(addr, "POST", "/api/providers/quota-axi/install", None).await;
    assert_eq!((code, &v["error"]), (409, &json!("already installed")));

    // Usage reads again, and quota-axi stays out of the list of CLIs.
    let usage = wait_for(&sup, "usage_changed").await;
    assert_eq!(usage["usage"][0]["status"], "ok", "{usage}");
    let changed = wait_for(&sup, "providers_changed").await;
    assert_eq!(changed["usage_reader"]["installed"], true, "{changed}");
    let list = changed["providers"].as_array().unwrap();
    let clis: Vec<_> = list.iter().map(|p| p["cli"].as_str().unwrap()).collect();
    assert_eq!(clis, ["claude", "pi", "codex", "agy"]);
}

#[tokio::test]
async fn quota_axi_is_refused_when_npm_installs_where_hived_does_not_look() {
    let e = env("quota-prefix");
    let sup = supervisor(None);
    let addr = serve(sup.clone(), Installer::system_at(e.bin.display().to_string())).await;
    let (code, v) = http(addr, "POST", "/api/providers/quota-axi/install", None).await;
    assert_eq!((code, &v["error"]), (409, &json!("npm is not installed on this machine")));
    fake_npm(&e, Path::new("/elsewhere"), "0.2.0");
    write_exec(&e.bin.join("codex"), "#!/bin/sh\necho 1.0\n");
    let (code, v) = http(addr, "POST", "/api/providers/quota-axi/install", None).await;
    assert_eq!(code, 409);
    assert!(v["error"].as_str().unwrap().contains("/elsewhere/bin"), "{v}");
    write_exec(&e.bin.join("quota-axi"), "#!/bin/sh\necho 0.1.0\n");
    let (code, v) = http(addr, "POST", "/api/providers/quota-axi/update", None).await;
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("/elsewhere/bin"), "{v}");
    // The check is for quota-axi only.
    let (code, v) = http(addr, "POST", "/api/providers/codex/update", None).await;
    assert_eq!(code, 200, "{v}");
}

#[tokio::test]
async fn quota_axi_allows_symlinked_npm_prefix_matching_hived_path() {
    let e = env("quota-symlink");
    let root = e.bin.parent().unwrap();
    let link_root = root.join("link-prefix");
    std::os::unix::fs::symlink(root, &link_root).unwrap();
    fake_npm(&e, &link_root, "0.2.0");
    let sup = supervisor(None);
    let addr = serve(sup.clone(), Installer::system_at(e.bin.display().to_string())).await;
    let (code, v) = http(addr, "POST", "/api/providers/quota-axi/install", None).await;
    assert_eq!(code, 200, "symlinked prefix should match bin_path: {v}");
}
