//! A session's CLI as a TUI: start, one-driver lock, OSC 7501 states and quit,
//! against stand-in CLIs on PATH.

mod common;

use common::next_json;
use futures_util::SinkExt;
use hived::chat::{ChatDriver, CliSession, FakeChatDriver, SendPromptRequest, TurnOpts, TurnOutput};
use hived::incus::FakeRuntime;
use hived::store::{Session, SessionRole, SessionStatus, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::tui::{Found, Osc};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Once};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

/// Writes its arguments (one per line), pid and environment to the session's folder, asks
/// for the 7501 state protocol and then runs each line it reads: `say <state>` reports a
/// state, `die` crashes. The file `stubborn` makes it ignore SIGTERM and SIGHUP.
/// codex and agy hold a file of their folder open from the start; `hold <path>` opens one
/// more, `nest <path>` does so in a child. The file `launcher` puts a parent before the CLI.
const FAKE: &str = r#"#!/bin/bash
[ "$1" = models ] && exit
if [ -f launcher ] && [ -z "$INNER" ]; then INNER=1 "$0" "$@"; exit; fi
case $0 in
  */codex) base=$HOME/.codex;;
  */agy) base=$HOME/.gemini/antigravity-cli;;
esac
[ -n "$base" ] && mkdir -p "$base" && exec 8>>"$base/state.sqlite"
stty -echo -icanon
for a; do echo "$a"; done > args
echo $$ > pid
env > env
[ -f stubborn ] && trap '' TERM HUP
if [ -f child ]; then (trap '' TERM HUP; exec sleep 300) & echo $! > child; fi
printf '\033]7501;?\033\\'
IFS= read -r -d '\' answer
stty icanon
printf '%s' "$answer" | od -An -c | tr -d ' \n' > answer
printf '\033]7501;state=idle:app=fake\007'
echo ready > ready
while true; do
  IFS= read -r line || { [ -f stubborn ] && sleep 1 && continue; exit 0; }
  case $line in
    say*) printf '\033]7501;state=%s:app=fake\033\\' "${line#say }";;
    ask) printf '\033]7501;?\033\\';;
    die) exit 3;;
    hold*) f=$base/${line#hold }; mkdir -p "${f%/*}"; exec {fd}>>"$f";;
    nest*) f=$base/${line#nest }; mkdir -p "${f%/*}"; (exec 8>&-; exec sleep 300 9>>"$f") & echo $! > nested;;
    *) echo "$line" >> extra;;
  esac
done
"#;

fn fakes() {
    static PATH: Once = Once::new();
    PATH.call_once(|| {
        let bin = std::env::temp_dir().join(format!("hived-tui-{}", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        for cli in ["claude", "codex", "pi", "agy"] {
            std::fs::write(bin.join(cli), FAKE).unwrap();
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(bin.join(cli), mode).unwrap();
        }
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        // SAFETY: every test waits here before it uses the environment.
        unsafe {
            std::env::set_var("PATH", path);
            std::env::set_var("HIVE_HOME", bin.join("home"));
            std::env::set_var("HOME", bin.join("home"));
        }
    });
}

struct Rig {
    sup: Arc<Supervisor>,
    addr: SocketAddr,
    id: String,
    dir: PathBuf,
}

const ID: &str = "10fe7635-965f-48e9-a29c-e7887a6842dd";

impl Rig {
    async fn with(
        cli: &str,
        mode: &str,
        native: Option<&str>,
        driver: Arc<dyn ChatDriver>,
    ) -> Self {
        Self::on(common::supervisor(Some(driver)), cli, mode, native).await
    }

    async fn new(cli: &str, mode: &str, native: Option<&str>) -> Self {
        Self::with(cli, mode, native, Arc::new(FakeChatDriver::default())).await
    }

    async fn on(sup: Arc<Supervisor>, cli: &str, mode: &str, native: Option<&str>) -> Self {
        fakes();
        let dir = std::env::temp_dir().join(format!("hived-tui-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = session(&sup, SessionRole::Chat, cli, &dir);
        let claude = native.filter(|_| cli == "claude");
        sup.store
            .update_session_runtime_opts(&id, None, Some("m1"), Some("low"), Some(mode), claude)
            .unwrap();
        if cli != "claude" && native.is_some() {
            sup.store.set_cli_resume_id(&id, Some(cli), native).unwrap();
        }
        let addr = common::serve(sup.clone()).await;
        Self { sup, addr, id, dir }
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let url = format!("http://{}/api/sessions/{}{path}", self.addr, self.id);
        http(method, url, body).await
    }

    /// Starts the TUI and waits until the fake CLI reads its input.
    async fn start(&self) -> Value {
        let (code, v) = self
            .call("POST", "/tui", json!({"cols": 100, "rows": 30}))
            .await;
        assert_eq!(code, 200, "{v}");
        until("the CLI is up", || self.dir.join("ready").exists()).await;
        v
    }

    async fn type_line(&self, terminal: &str, line: &str) {
        let url = format!("ws://{}/api/ws/terminal?id={terminal}", self.addr);
        let mut ws = tokio_tungstenite::connect_async(&url).await.unwrap().0;
        ws.send(Message::Text(format!("{line}\n").into()))
            .await
            .unwrap();
        // Closing at once could drop the line.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }

    fn args(&self) -> Vec<String> {
        self.file("args").lines().map(str::to_string).collect()
    }

    fn pid(&self) -> i32 {
        self.file("pid").trim().parse().unwrap()
    }

    fn status(&self) -> SessionStatus {
        self.sup
            .store
            .get_session(&self.id)
            .unwrap()
            .unwrap()
            .status
    }

    async fn closed(&self) {
        until("the lock is free", || !self.sup.turn_active(&self.id)).await;
    }
}

fn session(sup: &Supervisor, role: SessionRole, cli: &str, dir: &std::path::Path) -> String {
    let req = StartSessionRequest {
        project: "p".into(),
        slice: None,
        role,
        worktree: dir.display().to_string(),
        command: Vec::new(),
        env: Default::default(),
        cli: Some(cli.into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    sup.start_session(req).unwrap().id
}

async fn http(method: &str, url: String, body: Value) -> (u16, Value) {
    let method = method.to_string();
    tokio::task::spawn_blocking(move || {
        let req = ureq::http::Request::builder()
            .method(method.as_str())
            .uri(url)
            .header("content-type", "application/json")
            .body(body.to_string())
            .unwrap();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .allow_non_standard_methods(true)
            .build()
            .into();
        let mut res = agent.run(req).unwrap();
        let text = res.body_mut().read_to_string().unwrap();
        (
            res.status().as_u16(),
            serde_json::from_str(&text).unwrap_or(Value::Null),
        )
    })
    .await
    .unwrap()
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Whether the process runs; a zombie has ended.
fn alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|s| !s.rsplit(')').next().unwrap().trim().starts_with('Z'))
}

fn prompt(text: &str) -> SendPromptRequest {
    SendPromptRequest {
        prompt: text.into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    }
}

fn has(args: &[String], pair: [&str; 2]) -> bool {
    args.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1])
}

// ---- commands ----

#[tokio::test(flavor = "multi_thread")]
async fn claude_resumes_its_session_in_its_folder_and_never_with_full_access() {
    let r = Rig::new("claude", "full", Some(ID)).await;
    let v = r.start().await;
    assert_eq!(v["permission_mode"], "auto_edit", "{v}");
    let args = r.args();
    assert!(has(&args, ["--resume", ID]), "{args:?}");
    assert!(has(&args, ["--model", "m1"]), "{args:?}");
    assert!(has(&args, ["--effort", "low"]), "{args:?}");
    assert!(has(&args, ["--permission-mode", "acceptEdits"]), "{args:?}");
    // The TUI asks before a shell command.
    let allow = args.iter().find(|a| a.starts_with("--allowedTools"));
    assert!(!allow.is_some_and(|a| a.contains("Bash")), "{args:?}");
    assert!(
        !args
            .iter()
            .any(|a| a == "-p" || a.contains("skip-permissions")),
        "{args:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_pi_and_agy_get_their_own_flags() {
    let r = Rig::new("codex", "ask", Some(ID)).await;
    assert_eq!(r.start().await["permission_mode"], "ask");
    let args = r.args();
    assert_eq!(args[..3], ["resume", ID, "--no-daemon"].map(String::from));
    assert!(has(&args, ["-m", "m1"]), "{args:?}");
    assert!(
        has(&args, ["-c", "model_reasoning_effort=\"low\""]),
        "{args:?}"
    );
    assert!(has(&args, ["--sandbox", "read-only"]), "{args:?}");
    assert!(has(&args, ["-a", "on-request"]), "{args:?}");

    let r = Rig::new("pi", "plan", Some(ID)).await;
    r.start().await;
    let args = r.args();
    assert!(has(&args, ["--session", ID]), "{args:?}");
    assert!(has(&args, ["--model", "m1:low"]), "{args:?}");
    assert!(has(&args, ["--tools", "read,grep,find,ls"]), "{args:?}");

    let _mcp = mcp_lock().lock().await;
    let r = Rig::new("agy", "auto_edit", Some(ID)).await;
    r.start().await;
    let args = r.args();
    assert!(has(&args, ["--conversation", ID]), "{args:?}");
    assert!(has(&args, ["--mode", "accept-edits"]), "{args:?}");
    let settings = json!({"trustedWorkspaces": [r.dir]}).to_string();
    assert!(has(&args, ["--settings", &settings]), "{args:?}");

    // As in the chat: agy's own plan mode alone would write a file (M6-R198).
    for (mode, unsupported) in [("plan", json!([])), ("ask", json!(["ask"]))] {
        let r = Rig::new("agy", mode, Some(ID)).await;
        assert_eq!(r.start().await["unsupported"], unsupported);
        let args = r.args();
        assert!(has(&args, ["--mode", "plan"]), "{args:?}");
        let deny = ["write_file(*)", "command(*)", "mcp(*)"];
        let settings = json!({"permissions": {"deny": deny}, "trustedWorkspaces": [r.dir]});
        assert!(has(&args, ["--settings", &settings.to_string()]), "{args:?}");
    }
}

fn mcp_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_gets_an_id_that_counts_from_its_first_turn() {
    for cli in ["claude", "pi"] {
        let r = Rig::new(cli, "auto_edit", None).await;
        let term = r.start().await["terminal_id"].as_str().unwrap().to_string();
        let args = r.args();
        let at = args.iter().position(|a| a == "--session-id").unwrap();
        let known = || {
            let s = r.sup.store.get_session(&r.id).unwrap().unwrap();
            let other = r.sup.store.cli_resume_id(&r.id, cli).unwrap();
            s.native_session_id.or(other)
        };
        // Without a turn the CLI wrote no session: a resume of it would fail.
        assert_eq!(known(), None);
        r.type_line(&term, "say working").await;
        until("the id is stored", || {
            known().as_ref() == Some(&args[at + 1])
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_run_as_a_tui_is_refused_and_leaves_no_lock() {
    // An id that could be read as a flag or a path.
    for bad in ["--dangerously-skip-permissions", "../x", "a b"] {
        let r = Rig::new("claude", "ask", Some(bad)).await;
        let (code, v) = r.call("POST", "/tui", json!({})).await;
        assert_eq!(code, 409, "{v}");
        assert!(!r.sup.turn_active(&r.id));
    }
    let mut r = Rig::new("claude", "ask", Some(ID)).await;
    let chat = r.id.clone();
    r.id = session(&r.sup, SessionRole::Worker, "claude", &r.dir);
    let (code, v) = r.call("POST", "/tui", json!({})).await;
    assert_eq!(code, 409, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("not available for this session yet")
    );
    r.id = "nope".into();
    assert_eq!(r.call("POST", "/tui", json!({})).await.0, 404);
    r.id = chat;
    r.sup.archive_session(&r.id).unwrap();
    assert_eq!(r.call("POST", "/tui", json!({})).await.0, 409);
    assert_eq!(r.status(), SessionStatus::Archived);
}

// ---- one driver ----

#[tokio::test(flavor = "multi_thread")]
async fn the_second_start_returns_the_same_terminal() {
    let r = Rig::new("claude", "ask", Some(ID)).await;
    let body = json!({"cols": 80, "rows": 24});
    let (a, b) = tokio::join!(
        r.call("POST", "/tui", body.clone()),
        r.call("POST", "/tui", body)
    );
    assert_eq!((a.0, b.0), (200, 200), "{a:?} {b:?}");
    assert_eq!(a.1["terminal_id"], b.1["terminal_id"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn prompts_are_refused_and_queued_work_goes_on_after_the_tui() {
    let driver = Arc::new(FakeChatDriver::default());
    let r = Rig::with("claude", "ask", Some(ID), driver.clone()).await;
    r.start().await;
    for path in ["/prompt", "/turn/steer"] {
        let (code, v) = r.call("POST", path, json!({"prompt": "hi"})).await;
        assert_eq!(code, 409, "{path} {v}");
        assert!(v["error"].as_str().unwrap().contains("terminal"), "{v}");
    }
    assert!(r.sup.store.list_queued_prompts(&r.id).unwrap().is_empty());
    // A loop, the Director and a sequence use this way.
    let (_, started) = r.sup.submit_prompt(&r.id, &prompt("from a loop")).unwrap();
    assert!(!started);
    assert!(!r.sup.kick_queue(&r.id));
    assert_eq!(r.sup.drain_session_queue(&r.id).unwrap(), 0);
    assert!(driver.calls_snapshot().is_empty());

    assert_eq!(r.call("DELETE", "/tui", json!({})).await.0, 200);
    assert!(!alive(r.pid()));
    until("the queue goes on", || driver.calls_snapshot().len() == 1).await;
    assert_eq!(driver.calls_snapshot()[0].0, "from a loop");
}

/// Counts drivers of one session: a turn that runs while the TUI's process lives fails.
#[derive(Default)]
struct Watch {
    running: AtomicBool,
    turns: AtomicUsize,
    overlap: AtomicBool,
    pid_file: std::sync::Mutex<PathBuf>,
}

impl ChatDriver for Watch {
    fn run_turn(
        &self,
        _: &Session,
        _: &str,
        _: &str,
        _: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.running.store(true, Ordering::SeqCst);
        let file = self.pid_file.lock().unwrap().clone();
        for _ in 0..20 {
            let pid = std::fs::read_to_string(&file).ok();
            if pid.and_then(|p| p.trim().parse().ok()).is_some_and(alive) {
                self.overlap.store(true, Ordering::SeqCst);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.turns.fetch_add(1, Ordering::SeqCst);
        self.running.store(false, Ordering::SeqCst);
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_and_a_prompt_at_the_same_time_never_both_run() {
    let watch = Arc::new(Watch::default());
    let r = Rig::with("claude", "ask", Some(ID), watch.clone()).await;
    *watch.pid_file.lock().unwrap() = r.dir.join("pid");
    let rt = tokio::runtime::Handle::current();
    let (mut tui_first, mut turn_first) = (0, 0);
    for round in 0..30 {
        let gate = Arc::new(Barrier::new(2));
        let (sup, id, g) = (r.sup.clone(), r.id.clone(), gate.clone());
        let turn = std::thread::spawn(move || {
            g.wait();
            // In turns: the TUI ahead, the turn ahead, both at once.
            std::thread::sleep(Duration::from_millis(if round % 3 == 0 { 20 } else { 0 }));
            let (_, started) = sup.submit_prompt(&id, &prompt("go")).unwrap();
            if started {
                sup.drain_session_queue(&id).unwrap();
            }
        });
        let (sup, id, rt) = (r.sup.clone(), r.id.clone(), rt.clone());
        let tui = std::thread::spawn(move || {
            let _rt = rt.enter();
            gate.wait();
            std::thread::sleep(Duration::from_millis(if round % 3 == 1 { 20 } else { 0 }));
            sup.start_tui(&id, None, None).is_ok()
        });
        let tui = tokio::task::spawn_blocking(move || {
            turn.join().unwrap();
            tui.join().unwrap()
        });
        if tui.await.unwrap() {
            tui_first += 1;
            assert!(!watch.running.load(Ordering::SeqCst));
            r.sup.end_tui(&r.id);
        } else {
            turn_first += 1;
        }
        let want = round as usize + 1;
        until("the prompt ran", || {
            watch.turns.load(Ordering::SeqCst) == want
        })
        .await;
        r.closed().await;
    }
    assert!(
        !watch.overlap.load(Ordering::SeqCst),
        "a turn ran next to the TUI"
    );
    assert!(tui_first > 0 && turn_first > 0, "{tui_first} {turn_first}");
}

// ---- states ----

#[test]
fn osc_7501_is_read_over_chunk_borders_with_a_cap() {
    let stream = b"x\x1b[1mhi\x1b]7501;?\x07\x1b]0;title\x07\x1b]7501;state=blocked:kind=permission:app=a:msg=TWF5IEk/\x1b\\y\x1b]7501;state=working:app=a\x07";
    let state = |f: &Found| match f {
        Found::Query => "?".to_string(),
        Found::State(s) => format!("{} {:?} {:?}", s.state, s.kind, s.msg),
    };
    let want = [
        "?",
        "blocked Some(\"permission\") Some(\"May I?\")",
        "working None None",
    ];
    for size in 1..stream.len() {
        let mut osc = Osc::default();
        let found: Vec<_> = stream.chunks(size).flat_map(|c| osc.feed(c)).collect();
        assert_eq!(
            found.iter().map(state).collect::<Vec<_>>(),
            want,
            "chunks of {size}"
        );
    }
    let mut osc = Osc::default();
    let mut long = b"\x1b]7501;state=done:msg=".to_vec();
    long.extend(vec![b'A'; 1 << 20]);
    assert!(osc.feed(&long).is_empty());
    assert!(osc.held() <= 8192);
    assert!(osc.feed(b"\x07").is_empty());
    // Unknown states and `clear` say nothing; an unfinished sequence does not hide the next.
    let next = b"\x1b]7501;state=clear\x07\x1b]7501;state=x\x07\x1b]7501;state=wor\x1b]7501;state=done\x07";
    let found = osc.feed(next);
    assert_eq!(
        found.iter().map(state).collect::<Vec<_>>(),
        ["done None None"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn states_are_followed_without_a_browser_and_the_query_is_answered_once() {
    let r = Rig::new("claude", "ask", Some(ID)).await;
    let url = format!("ws://{}/api/ws/events", r.addr);
    let mut ws = tokio_tungstenite::connect_async(&url).await.unwrap().0;
    let term = r.start().await["terminal_id"].as_str().unwrap().to_string();
    assert_eq!(r.file("answer"), "033]7501;?033");
    let mut seen = Vec::new();
    let steps = [
        ("say working", "working", SessionStatus::Running, "working"),
        (
            "say blocked:kind=permission",
            "blocked",
            SessionStatus::Running,
            "waiting",
        ),
        ("say done", "done", SessionStatus::Idle, "finished"),
        ("say error", "error", SessionStatus::Idle, "error"),
    ];
    for (line, state, status, activity) in steps {
        r.type_line(&term, line).await;
        loop {
            let ev = next_json(&mut ws).await;
            if ev["type"] == "tui_state" {
                assert_eq!(ev["session_id"], r.id);
                assert_eq!(ev["terminal_id"], term);
                seen.push(ev["state"].as_str().unwrap().to_string());
                if ev["state"] == state {
                    assert_eq!(ev["waits_for_you"], state == "blocked");
                    break;
                }
            }
        }
        until("the status follows", || r.status() == status).await;
        let (_, d) = http("GET", format!("http://{}/api/dashboard", r.addr), json!({})).await;
        assert_eq!(d["turn_activity"][&r.id]["state"], activity);
    }
    assert_eq!(seen, ["idle", "working", "blocked", "done", "error"]);
    // Nothing else reached the CLI's input: no second answer.
    assert_eq!(r.file("extra"), "");
}

// ---- end ----

#[tokio::test(flavor = "multi_thread")]
async fn closing_a_busy_tui_needs_force() {
    let r = Rig::new("claude", "ask", Some(ID)).await;
    assert_eq!(r.call("DELETE", "/tui", json!({})).await.0, 404);
    let term = r.start().await["terminal_id"].as_str().unwrap().to_string();
    for state in ["working", "blocked"] {
        r.type_line(&term, &format!("say {state}")).await;
        let (code, v) = r.call("DELETE", "/tui", json!({})).await;
        assert_eq!((code, &v["state"]), (409, &json!(state)), "{v}");
        assert!(alive(r.pid()));
    }
    // The terminal API is no way around the question.
    let url = format!("http://{}/api/terminals/{term}", r.addr);
    assert_eq!(http("DELETE", url, json!({})).await.0, 409);
    assert_eq!(r.call("DELETE", "/tui?force=true", json!({})).await.0, 200);
    assert!(!alive(r.pid()));
    assert!(!r.sup.turn_active(&r.id));
    assert_eq!(r.status(), SessionStatus::Idle);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tui_that_ignores_the_quit_dies_with_its_children() {
    let r = Rig::new("claude", "ask", Some(ID)).await;
    std::fs::write(r.dir.join("stubborn"), "").unwrap();
    std::fs::write(r.dir.join("child"), "").unwrap();
    r.start().await;
    let child: i32 = r.file("child").trim().parse().unwrap();
    assert!(alive(child));
    assert_eq!(r.call("DELETE", "/tui", json!({})).await.0, 200);
    assert!(!alive(r.pid()));
    until("the child is gone", || !alive(child)).await;
    assert!(!r.sup.turn_active(&r.id));
}

#[tokio::test(flavor = "multi_thread")]
async fn exit_crash_stop_archive_and_sleep_free_the_session() {
    for how in ["exit", "crash", "stop", "archive", "sleep"] {
        let r = Rig::new("claude", "ask", Some(ID)).await;
        std::fs::write(r.dir.join("child"), "").unwrap();
        let term = r.start().await["terminal_id"].as_str().unwrap().to_string();
        r.type_line(&term, "say working").await;
        until("it works", || r.status() == SessionStatus::Running).await;
        let want = match how {
            "exit" => {
                r.type_line(&term, "\u{4}").await;
                SessionStatus::Idle
            }
            "crash" => {
                r.type_line(&term, "die").await;
                SessionStatus::Idle
            }
            "stop" => r.sup.stop_session(&r.id, "test").unwrap().status,
            "archive" => r.sup.archive_session(&r.id).unwrap().status,
            _ => r.sup.sleep_session(&r.id, "test").unwrap().status,
        };
        r.closed().await;
        assert!(!alive(r.pid()), "{how}");
        let child: i32 = r.file("child").trim().parse().unwrap();
        until("the child is gone", || !alive(child)).await;
        assert_eq!(r.status(), want, "{how}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_daemon_restart_no_tui_and_no_lock_is_left() {
    let db = std::env::temp_dir().join(format!("hived-tui-{}.db", uuid::Uuid::new_v4()));
    let boot = || {
        let store = Arc::new(Store::open(&db).unwrap());
        let sup = Supervisor::new(
            store,
            Arc::new(FakeRuntime::default()),
            RestartPolicy::default(),
        );
        Arc::new(sup.with_chat_driver(Arc::new(FakeChatDriver::default())))
    };
    let r = Rig::on(boot(), "claude", "ask", Some(ID)).await;
    std::fs::write(r.dir.join("stubborn"), "").unwrap();
    std::fs::write(r.dir.join("child"), "").unwrap();
    r.start().await;
    let child: i32 = r.file("child").trim().parse().unwrap();
    let again = boot();
    again.recover().unwrap();
    until("the old TUI is gone", || !alive(r.pid()) && !alive(child)).await;
    assert!(!again.turn_active(&r.id));
    assert!(again.submit_prompt(&r.id, &prompt("hi")).unwrap().1);
}

#[tokio::test(flavor = "multi_thread")]
async fn osc_7501_query_is_answered_only_once_even_when_repeated() {
    let r = Rig::new("claude", "ask", Some(ID)).await;
    let term = r.start().await["terminal_id"].as_str().unwrap().to_string();
    r.type_line(&term, "ask").await;
    r.type_line(&term, "say working").await;
    until("the CLI processed the next line without injected bytes", || {
        r.status() == SessionStatus::Running
    })
    .await;
    assert_eq!(r.file("extra"), "");
    assert_eq!(r.call("DELETE", "/tui?force=true", json!({})).await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_tui_start_does_not_overwrite_session_status() {
    let r = Rig::new("claude", "ask", Some(ID)).await;
    r.sup.stop_session(&r.id, "paused").unwrap();
    assert_eq!(r.status(), SessionStatus::Stopped);
    let mut ids = Vec::new();
    for _ in 0..hived::terminal::MAX_TERMINALS {
        let (code, v) = http("POST", format!("http://{}/api/terminals", r.addr), json!({})).await;
        assert_eq!(code, 200, "{v}");
        ids.push(v["id"].as_str().unwrap().to_string());
    }
    let (code, _) = r.call("POST", "/tui", json!({})).await;
    assert_eq!(code, 500);
    assert_eq!(r.status(), SessionStatus::Stopped);
    for id in ids {
        let _ = http("DELETE", format!("http://{}/api/terminals/{id}", r.addr), json!({})).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn restarting_a_session_ends_its_open_tui() {
    let r = Rig::new("claude", "ask", Some(ID)).await;
    std::fs::write(r.dir.join("child"), "").unwrap();
    let term = r.start().await["terminal_id"].as_str().unwrap().to_string();
    r.type_line(&term, "say working").await;
    until("it works", || r.status() == SessionStatus::Running).await;
    let s = r.sup.manual_restart(&r.id).unwrap();
    assert_eq!(s.status, SessionStatus::Idle);
    r.closed().await;
    assert!(!alive(r.pid()));
    let child: i32 = r.file("child").trim().parse().unwrap();
    until("the child is gone", || !alive(child)).await;
}

#[derive(Default)]
struct CaptureFork {
    seen: std::sync::Mutex<Vec<(String, Option<String>)>>,
}

impl ChatDriver for CaptureFork {
    fn run_turn(
        &self,
        _: &Session,
        prompt: &str,
        _: &str,
        opts: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.seen
            .lock()
            .unwrap()
            .push((prompt.to_string(), opts.fork_resume.clone()));
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pre_existing_fork_falls_back_to_preamble_while_parent_tui_is_open() {
    let driver = Arc::new(CaptureFork::default());
    let r = Rig::with("claude", "ask", Some(ID), driver.clone()).await;
    r.sup
        .store
        .append_chat_message(&r.id, 1, "user", "user", "hello parent", None)
        .unwrap();
    let msg = r
        .sup
        .store
        .append_chat_message(&r.id, 1, "assistant", "assistant", "parent reply", None)
        .unwrap();
    // Fork while parent is idle -> recorded as fork_session with parent's native id.
    let (code, v) = r
        .call(
            "POST",
            "/fork",
            json!({"message_id": msg.id, "mode": "shared"}),
        )
        .await;
    assert_eq!(code, 201, "{v}");
    let child_id = v["session"]["id"].as_str().unwrap().to_string();

    // Now open a TUI on the parent.
    r.start().await;

    // Child's first turn must not read the parent's active claude session file.
    let (_, started) = r.sup.submit_prompt(&child_id, &prompt("from child")).unwrap();
    assert!(started);
    r.sup.drain_session_queue(&child_id).unwrap();
    let seen = driver.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, None, "must not fork_resume while parent TUI is open");
    assert!(seen[0].0.contains("parent reply"), "{}", seen[0].0);

    assert_eq!(r.call("DELETE", "/tui", json!({})).await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn ended_tuis_do_not_exhaust_terminal_slots() {
    let r = Rig::new("claude", "ask", Some(ID)).await;
    r.start().await;
    assert_eq!(r.call("DELETE", "/tui", json!({})).await.0, 200);
    let (_, list) = http("GET", format!("http://{}/api/terminals", r.addr), json!({})).await;
    assert_eq!(list["terminals"].as_array().unwrap().len(), 0, "{list}");

    // A naturally crashed TUI stays inspectable, yet gets evicted once MAX_TERMINALS is reached.
    let _ = std::fs::remove_file(r.dir.join("ready"));
    let term = r.start().await["terminal_id"].as_str().unwrap().to_string();
    r.type_line(&term, "die").await;
    r.closed().await;
    let mut shells = Vec::new();
    for _ in 0..(hived::terminal::MAX_TERMINALS - 1) {
        let (code, v) = http("POST", format!("http://{}/api/terminals", r.addr), json!({})).await;
        assert_eq!(code, 200, "{v}");
        shells.push(v["id"].as_str().unwrap().to_string());
    }
    let s2 = session(&r.sup, SessionRole::Chat, "claude", &r.dir);
    r.sup
        .store
        .update_session_runtime_opts(&s2, None, Some("m1"), Some("low"), Some("ask"), Some(ID))
        .unwrap();
    let (code, v) = http(
        "POST",
        format!("http://{}/api/sessions/{s2}/tui", r.addr),
        json!({}),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let _ = http("DELETE", format!("http://{}/api/sessions/{s2}/tui", r.addr), json!({})).await;
    for id in shells {
        let _ = http("DELETE", format!("http://{}/api/terminals/{id}", r.addr), json!({})).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn end_left_tuis_skips_invalid_pid_or_missing_start_time() {
    use std::os::unix::process::CommandExt;
    let mut leader = std::process::Command::new("sh");
    leader
        .args(["-c", "sleep 30 </dev/null >/dev/null 2>&1 & echo $!"])
        .stdout(std::process::Stdio::piped())
        .process_group(0);
    let child_proc = leader.spawn().unwrap();
    let leader_pid = child_proc.id();
    let output = child_proc.wait_with_output().unwrap();
    assert!(output.status.success());
    let orphan_pid: i32 = String::from_utf8_lossy(&output.stdout).trim().parse().unwrap();
    assert!(alive(orphan_pid));

    let db = std::env::temp_dir().join(format!("hived-tui-null-{}.db", uuid::Uuid::new_v4()));
    let store = Arc::new(Store::open(&db).unwrap());
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS tui_procs (session_id TEXT PRIMARY KEY,
               pid INTEGER NOT NULL, started TEXT, boot TEXT NOT NULL);",
        )
        .unwrap();
        c.execute(
            "INSERT INTO tui_procs VALUES ('s1', ?1, NULL, ?2), ('s2', 1, '1', ?2), ('s3', 0, '1', ?2)",
            rusqlite::params![leader_pid, boot],
        )
        .unwrap();
    }
    let sup = Supervisor::new(
        store,
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    );
    sup.recover().unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let still_alive = alive(orphan_pid);
    // Clean up our test sleep process regardless of assertion result.
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &orphan_pid.to_string()])
        .status();
    assert!(still_alive, "must not SIGKILL a group whose start time was never recorded");
}

#[tokio::test(flavor = "multi_thread")]
async fn unsafe_model_or_effort_is_refused_and_leaves_no_lock() {
    for (model, effort) in [
        ("--dangerously-skip-permissions", "low"),
        ("m\"1", "low"),
        ("m 1", "low"),
        ("m1", "low\" foo=\"bar"),
        ("m1", "-x"),
    ] {
        let r = Rig::new("codex", "ask", Some(ID)).await;
        r.sup
            .store
            .update_session_runtime_opts(&r.id, None, Some(model), Some(effort), Some("ask"), None)
            .unwrap();
        let (code, v) = r.call("POST", "/tui", json!({})).await;
        assert_eq!(code, 409, "model={model:?} effort={effort:?} resp={v}");
        assert!(!r.sup.turn_active(&r.id));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn agy_merges_trusted_workspaces_with_mcp_settings() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            hived::mcp::adapters_cfg::set_files(None);
        }
    }
    let _mcp = mcp_lock().lock().await;
    let r = Rig::new("agy", "auto_edit", Some(ID)).await;
    let home = r.dir.join("mcp-home");
    std::fs::create_dir_all(&home).unwrap();
    hived::mcp::adapters_cfg::set_files(Some(hived::mcp::adapters_cfg::CliFiles::under(&home)));
    let _reset = Reset;
    let srv = serde_json::from_value(json!({
        "name": "demo",
        "command": "npx",
        "args": ["-y", "demo"],
    }))
    .unwrap();
    r.sup.store.create_mcp_server(&srv).unwrap();
    r.sup
        .store
        .set_permission("global", "", "mcp", Some("deny"))
        .unwrap();
    r.start().await;
    let args = r.args();
    let mut settings = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(inline) = args[i].strip_prefix("--settings=") {
            settings.push(inline.to_string());
        } else if args[i] == "--settings" && i + 1 < args.len() {
            settings.push(args[i + 1].clone());
            i += 1;
        }
        i += 1;
    }
    assert_eq!(
        settings.len(),
        1,
        "expected one merged --settings flag, got {args:?}"
    );
    let parsed: Value = serde_json::from_str(&settings[0]).unwrap();
    assert_eq!(parsed["trustedWorkspaces"], json!([r.dir]));
    assert_eq!(parsed["permissions"]["deny"], json!(["mcp(*)"]));
    assert_eq!(r.call("DELETE", "/tui", json!({})).await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn agy_trusts_the_canonical_folder_for_trailing_slash_and_symlink() {
    let _mcp = mcp_lock().lock().await;
    let base = std::env::temp_dir().join(format!("hived-agy-canon-{}", uuid::Uuid::new_v4()));
    let real = base.join("real");
    let link = base.join("link");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let canon = real.canonicalize().unwrap();

    for raw in [format!("{}/", real.display()), link.display().to_string()] {
        fakes();
        let sup = common::supervisor(None);
        let id = session(&sup, SessionRole::Chat, "agy", std::path::Path::new(&raw));
        let addr = common::serve(sup.clone()).await;
        let r = Rig { sup, addr, id, dir: real.clone() };
        r.start().await;
        let args = r.args();
        let settings = json!({"trustedWorkspaces": [canon]}).to_string();
        assert!(has(&args, ["--settings", &settings]), "raw={raw} args={args:?}");
        r.close().await;
    }
    let _ = std::fs::remove_dir_all(&base);
}

struct SlowDriver;

impl ChatDriver for SlowDriver {
    fn run_turn(
        &self,
        _: &Session,
        _: &str,
        _: &str,
        _: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        std::thread::sleep(Duration::from_millis(80));
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn gui_prompt_and_tui_start_never_silently_queue_behind_the_tui() {
    let r = Rig::with("claude", "ask", Some(ID), Arc::new(SlowDriver)).await;
    for _ in 0..20 {
        let tui_url = format!("http://{}/api/sessions/{}/tui", r.addr, r.id);
        let prompt_url = format!("http://{}/api/sessions/{}/prompt", r.addr, r.id);
        let (tui, prompt) = tokio::join!(
            http("POST", tui_url, json!({})),
            http("POST", prompt_url, json!({"prompt": "hi"}))
        );
        if tui.0 == 200 {
            assert_eq!(
                prompt.0, 409,
                "GUI prompt must return 409 when TUI wins the race, got {prompt:?}"
            );
            assert!(r.sup.store.list_queued_prompts(&r.id).unwrap().is_empty());
            assert!(matches!(
                r.sup.submit_gui_prompt(&r.id, &self::prompt("direct")),
                Err(hived::supervisor::SupervisorError::Conflict(_))
            ));
            assert_eq!(r.call("DELETE", "/tui?force=true", json!({})).await.0, 200);
        } else {
            assert_eq!(tui.0, 409, "{tui:?}");
            assert_eq!(prompt.0, 202, "{prompt:?}");
        }
        r.closed().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_waits_for_an_in_flight_tui_start() {
    let r = Rig::new("claude", "ask", Some(ID)).await;
    for _ in 0..10 {
        let sup = r.sup.clone();
        let id = r.id.clone();
        let tui_url = format!("http://{}/api/sessions/{}/tui", r.addr, r.id);
        let del_url = format!("http://{}/api/sessions/{}/tui?force=true", r.addr, r.id);
        let start = tokio::spawn(http("POST", tui_url, json!({})));
        // Wait until start_tui has taken Driver::Tui(None) while still holding tui_start.
        until("tui_open", || sup.tui_open(&id)).await;
        let del = http("DELETE", del_url, json!({})).await;
        let started = start.await.unwrap();
        assert_eq!(started.0, 200, "{started:?}");
        assert_eq!(del.0, 200, "DELETE must wait for in-flight start, got {del:?}");
        r.closed().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reported_turn_without_a_session_file_is_said_in_the_chat() {
    // The stand-in CLI writes no session file.
    for turn in [true, false] {
        let r = Rig::new("claude", "ask", None).await;
        let term = r.start().await["terminal_id"].as_str().unwrap().to_string();
        if turn {
            r.type_line(&term, "say working").await;
            until("it works", || r.status() == SessionStatus::Running).await;
        }
        r.type_line(&term, "\u{4}").await;
        r.closed().await;
        let said = r.sup.store.list_chat_messages(&r.id).unwrap();
        let notices = said.iter().filter(|m| m.kind == "notice").count();
        assert_eq!(notices, usize::from(turn));
    }
}
// ---- codex and agy without a known session id (M6-R168) ----

/// The file that names the CLI's session, beneath the CLI's folder.
fn sign(cli: &str, id: &str) -> String {
    match cli {
        "codex" => format!("sessions/2026/12/24/rollout-2026-12-24T10-00-00-{id}.jsonl"),
        _ => format!("presence/{id}.lock"),
    }
}

/// Writes the session's first message to the CLI's own file, as another process would.
fn write_turn(cli: &str, id: &str, text: &str) {
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let (path, line) = match cli {
        "codex" => (
            home.join(".codex").join(sign(cli, id)),
            json!({"type": "event_msg", "payload": {"type": "item_completed", "item":
                {"type": "UserMessage", "id": text, "content": [{"type": "text", "text": text}]}}}),
        ),
        _ => (
            home.join(".gemini/antigravity-cli/brain").join(id)
                .join(".system_generated/logs/transcript.jsonl"),
            json!({"step_index": 1, "created_at": text, "type": "USER_INPUT", "content": text}),
        ),
    };
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("{line}\n")).unwrap();
}

impl Rig {
    async fn open(&self) -> String {
        self.start().await["terminal_id"].as_str().unwrap().to_string()
    }

    async fn close(&self) {
        assert_eq!(self.call("DELETE", "/tui?force=true", json!({})).await.0, 200);
        std::fs::remove_file(self.dir.join("ready")).unwrap();
    }

    fn resume_id(&self, cli: &str) -> Option<String> {
        self.sup.store.cli_resume_id(&self.id, cli).unwrap()
    }

    fn chat(&self, kind: &str) -> Vec<String> {
        let all = self.sup.store.list_chat_messages(&self.id).unwrap();
        all.into_iter().filter(|m| m.kind == kind).map(|m| m.content).collect()
    }
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Longer than hived needs to look for the session again.
async fn a_few_looks() {
    tokio::time::sleep(Duration::from_millis(1200)).await;
}

#[derive(Default)]
struct CaptureResume {
    sessions: std::sync::Mutex<Vec<CliSession>>,
}

impl ChatDriver for CaptureResume {
    fn run_turn(
        &self,
        _: &Session,
        _: &str,
        _: &str,
        opts: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.sessions.lock().unwrap().push(opts.cli_session.clone());
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_codex_or_agy_is_known_from_the_file_it_holds_and_resumed_later() {
    for (cli, launcher) in [("codex", false), ("codex", true), ("agy", false)] {
        let driver = Arc::new(CaptureResume::default());
        let r = Rig::with(cli, "auto_edit", None, driver.clone()).await;
        if launcher {
            std::fs::write(r.dir.join("launcher"), "").unwrap();
        }
        let term = r.open().await;
        let alone = if cli == "codex" { "--no-daemon" } else { "--no-server" };
        assert_eq!(r.args()[0], alone);
        assert!(!r.args().iter().any(|a| a == "resume" || a == "--conversation"));
        assert!(has(&r.args(), [if cli == "codex" { "-m" } else { "--model" }, "m1"]));
        let id = new_id();
        // agy takes the lock already with /clear, before any message.
        r.type_line(&term, &format!("hold {}", sign("agy", &id))).await;
        a_few_looks().await;
        assert_eq!(r.resume_id(cli), None, "{cli}");
        write_turn(cli, &id, "hello");
        r.type_line(&term, &format!("hold {}", sign(cli, &id))).await;
        until("the id is stored", || r.resume_id(cli).as_ref() == Some(&id)).await;
        until("the turn shows", || r.chat("user") == ["hello"]).await;
        r.close().await;
        assert_eq!(r.chat("notice"), Vec::<String>::new());
        // A later chat message resumes that same CLI session.
        let (_, started) = r.sup.submit_prompt(&r.id, &prompt("follow up")).unwrap();
        assert!(started);
        r.sup.drain_session_queue(&r.id).unwrap();
        assert_eq!(
            driver.sessions.lock().unwrap().as_slice(),
            &[CliSession::Resume(id.clone())],
            "{cli}"
        );
        // A later terminal view also resumes that same CLI session.
        r.start().await;
        let flag = if cli == "codex" { "resume" } else { "--conversation" };
        assert!(has(&r.args(), [flag, &id]), "{:?}", r.args());
        assert_eq!(r.chat("user"), ["hello", "follow up"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_fresh_sessions_and_foreign_runs_in_one_folder_are_never_mixed_up() {
    for cli in ["codex", "agy"] {
        let a = Rig::new(cli, "auto_edit", None).await;
        let id_b = session(&a.sup, SessionRole::Chat, cli, &a.dir);
        let b = Rig { sup: a.sup.clone(), addr: a.addr, id: id_b, dir: a.dir.clone() };
        let term_a = a.open().await;
        std::fs::remove_file(a.dir.join("ready")).unwrap();
        let term_b = b.open().await;
        // Someone else's run in the folder, and one that the CLI itself started.
        write_turn(cli, &new_id(), "foreign");
        let nested = new_id();
        write_turn(cli, &nested, "nested");
        a.type_line(&term_a, &format!("nest {}", sign(cli, &nested))).await;
        a_few_looks().await;
        assert_eq!((a.resume_id(cli), b.resume_id(cli)), (None, None), "{cli}");
        let (one, two) = (new_id(), new_id());
        write_turn(cli, &one, "one");
        write_turn(cli, &two, "two");
        b.type_line(&term_b, &format!("hold {}", sign(cli, &two))).await;
        a.type_line(&term_a, &format!("hold {}", sign(cli, &one))).await;
        until("both ids are stored", || {
            a.resume_id(cli).as_ref() == Some(&one) && b.resume_id(cli).as_ref() == Some(&two)
        })
        .await;
        until("both turns show", || a.chat("user") == ["one"] && b.chat("user") == ["two"]).await;
        a_few_looks().await;
        assert!(a.chat("notice").is_empty() && b.chat("notice").is_empty());
        let nested = a.file("nested");
        std::process::Command::new("kill").arg(nested.trim()).status().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_is_not_new_is_not_taken_and_the_chat_says_so_once() {
    for cli in ["codex", "agy"] {
        let r = Rig::new(cli, "auto_edit", None).await;
        let (old, other) = (new_id(), new_id());
        write_turn(cli, &old, "old");
        let term = r.open().await;
        // Made since, but another Hive session has it.
        write_turn(cli, &other, "other");
        let owner = session(&r.sup, SessionRole::Chat, cli, &r.dir);
        r.sup.store.set_cli_resume_id(&owner, Some(cli), Some(&other)).unwrap();
        r.type_line(&term, &format!("hold {}", sign(cli, &old))).await;
        a_few_looks().await;
        assert_eq!(r.resume_id(cli), None, "{cli}");
        r.close().await;
        let term = r.open().await;
        r.type_line(&term, &format!("hold {}", sign(cli, &other))).await;
        r.type_line(&term, "say working").await;
        r.type_line(&term, "say done").await;
        // Longer than hived waits for the file of a session that it knows.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        r.close().await;
        assert_eq!(r.resume_id(cli), None, "{cli}");
        assert_eq!(r.chat("user"), Vec::<String>::new());
        assert_eq!(r.chat("notice").len(), 1, "{cli}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_view_ended_before_a_message_leaves_a_session_that_starts_again() {
    for cli in ["codex", "agy"] {
        let r = Rig::new(cli, "auto_edit", None).await;
        r.start().await;
        r.close().await;
        assert_eq!(r.resume_id(cli), None);
        assert_eq!(r.sup.store.list_chat_messages(&r.id).unwrap().len(), 0);
        r.start().await;
        r.close().await;
        assert!(r.sup.submit_prompt(&r.id, &prompt("hi")).unwrap().1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_restart_before_the_id_leaves_none_behind() {
    for cli in ["codex", "agy"] {
        let db = std::env::temp_dir().join(format!("hived-tui-{}.db", uuid::Uuid::new_v4()));
        let boot = || {
            let sup = Supervisor::new(
                Arc::new(Store::open(&db).unwrap()),
                Arc::new(FakeRuntime::default()),
                RestartPolicy::default(),
            );
            Arc::new(sup.with_chat_driver(Arc::new(FakeChatDriver::default())))
        };
        let r = Rig::on(boot(), cli, "ask", None).await;
        r.start().await;
        write_turn(cli, &new_id(), "foreign");
        let again = boot();
        again.recover().unwrap();
        until("the old TUI is gone", || !alive(r.pid())).await;
        assert_eq!(again.store.cli_resume_id(&r.id, cli).unwrap(), None, "{cli}");
        assert!(again.store.list_chat_messages(&r.id).unwrap().is_empty(), "{cli}");
        assert!(again.submit_prompt(&r.id, &prompt("hi")).unwrap().1, "{cli}");
    }
}

// ---- the conversation before a handoff or a fork (M6-R173) ----

const READY: &str = "only answer that you are ready, then wait.";

/// Answers every turn with a document and keeps what each one was asked.
#[derive(Default)]
struct Scribe {
    asked: std::sync::Mutex<Vec<String>>,
}

impl ChatDriver for Scribe {
    fn run_turn(
        &self,
        _: &Session,
        prompt: &str,
        _: &str,
        _: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.asked.lock().unwrap().push(prompt.into());
        TurnOutput {
            assistant_text: "The secret word is maple.".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

impl Rig {
    async fn handed_to(cli: &str, driver: Arc<Scribe>) -> Self {
        let from = if cli == "claude" { "codex" } else { "claude" };
        let r = Self::with(from, "auto_edit", None, driver).await;
        let body = json!({"to_cli": cli, "reason": "x"});
        assert_eq!(r.call("POST", "/handoff", body).await.0, 202);
        r.closed().await;
        r
    }

    /// What the CLI got as its first prompt: everything after the flag in front of it.
    fn first_prompt(&self, cli: &str) -> Option<String> {
        let flag = if cli == "agy" { "\n--prompt-interactive\n" } else { "\n--\n" };
        let args = self.file("args");
        args.split_once(flag).map(|(_, p)| p.trim_end().to_string())
    }

    /// The CLI begins the turn of its first prompt, as each one shows it.
    async fn begin(&self, cli: &str, term: &str, prompt: &str) {
        if matches!(cli, "codex" | "agy") {
            let id = new_id();
            write_turn(cli, &id, prompt);
            self.type_line(term, &format!("hold {}", sign(cli, &id))).await;
            until("the id is stored", || self.resume_id(cli).as_ref() == Some(&id)).await;
        } else {
            self.type_line(term, "say working").await;
            until("the turn runs", || self.status() == SessionStatus::Running).await;
        }
    }

    async fn chat_turn(&self, text: &str) {
        assert!(self.sup.submit_prompt(&self.id, &prompt(text)).unwrap().1);
        self.sup.drain_session_queue(&self.id).unwrap();
    }
}

async fn a_handoff_reaches_the_terminal_view_once(cli: &str) {
    let driver = Arc::new(Scribe::default());
    let r = Rig::handed_to(cli, driver.clone()).await;
    // Ended before the CLI began the turn: the next view carries it again.
    r.open().await;
    let first = r.first_prompt(cli).expect("a first prompt");
    assert!(first.starts_with("Continue the work described in this handoff"), "{first}");
    assert!(first.contains("The secret word is maple.") && first.ends_with(READY), "{first}");
    r.close().await;
    assert_eq!(r.resume_id(cli), None);
    let term = r.open().await;
    assert_eq!(r.first_prompt(cli).as_ref(), Some(&first), "{cli}");
    r.begin(cli, &term, &first).await;
    r.close().await;
    // Hive's own text is no message of the user.
    assert_eq!(r.chat("user"), Vec::<String>::new());
    // Delivered: neither the next view nor the next message has it any more.
    r.open().await;
    assert_eq!(r.first_prompt(cli), None, "{cli}");
    assert!(!r.file("args").contains("maple"), "{cli}");
    r.close().await;
    r.chat_turn("go on").await;
    assert_eq!(driver.asked.lock().unwrap().last().unwrap(), "go on", "{cli}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_reaches_claude_in_the_terminal_view_once() {
    a_handoff_reaches_the_terminal_view_once("claude").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_reaches_codex_in_the_terminal_view_once() {
    a_handoff_reaches_the_terminal_view_once("codex").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_reaches_pi_in_the_terminal_view_once() {
    a_handoff_reaches_the_terminal_view_once("pi").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_reaches_agy_in_the_terminal_view_once() {
    a_handoff_reaches_the_terminal_view_once("agy").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_that_no_view_delivered_goes_with_the_next_message() {
    for cli in ["claude", "codex"] {
        let driver = Arc::new(Scribe::default());
        let r = Rig::handed_to(cli, driver.clone()).await;
        let term = r.open().await;
        if cli == "codex" {
            // A turn in a session that hived cannot name: the next one is a new session.
            r.type_line(&term, "say working").await;
            until("the turn runs", || r.status() == SessionStatus::Running).await;
        }
        r.close().await;
        r.chat_turn("go on").await;
        let last = driver.asked.lock().unwrap().last().unwrap().clone();
        assert!(last.contains("maple") && last.ends_with("go on"), "{cli}: {last}");
        assert!(!last.contains(READY), "{cli}: {last}");
        r.chat_turn("and on").await;
        assert_eq!(driver.asked.lock().unwrap().last().unwrap(), "and on", "{cli}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_opens_in_the_terminal_view_with_the_conversation_so_far() {
    for (cli, native) in [("claude", Some(ID)), ("codex", None)] {
        let driver = Arc::new(Scribe::default());
        let mut r = Rig::with(cli, "ask", native, driver.clone()).await;
        let say = |role: &str, text: &str| {
            r.sup.store.append_chat_message(&r.id, 1, role, role, text, None).unwrap()
        };
        say("user", "remember maple");
        let last = say("assistant", "noted");
        let body = json!({"message_id": last.id, "mode": "shared"});
        let (code, v) = r.call("POST", "/fork", body).await;
        assert_eq!(code, 201, "{v}");
        r.id = v["session"]["id"].as_str().unwrap().into();
        let term = r.open().await;
        let first = r.first_prompt(cli).expect("a first prompt");
        assert!(first.starts_with("This chat was forked from another one."), "{first}");
        assert!(first.contains("user: remember maple") && first.ends_with(READY), "{first}");
        // Never the parent's own session.
        assert!(!r.file("args").contains(ID), "{cli}");
        r.begin(cli, &term, &first).await;
        r.close().await;
        assert_eq!(r.chat("user"), ["remember maple"], "{cli}");
        r.chat_turn("go on").await;
        assert_eq!(driver.asked.lock().unwrap().as_slice(), ["go on"], "{cli}");
    }
}
