//! M6-R175, M6-R177: a CLI that the user starts in a Hive shell becomes a session, only when
//! its conversation is certain. Real shells and processes, stand-in CLIs on PATH.

mod common;

use common::{Ws, next_json};
use futures_util::SinkExt;
use hived::chat::{ChatDriver, FakeChatDriver, SendPromptRequest, TurnOpts, TurnOutput};
use hived::incus::FakeRuntime;
use hived::store::{Session, SessionRole, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

/// `<cli> <tag> [id]`: writes its pid to `<tag>.pid` and its arguments to `<tag>.args`, then
/// runs each line it reads. `turn <id> <text>` writes a message to the conversation's file and
/// shows the sign of the real CLI: claude its pid file, codex and agy a file held open.
/// `sign <id>` shows the sign alone; `say <state>` reports a state; `quit` ends it. `clear <old>
/// <new>` goes on in a new conversation; `tear` and `vanish` spoil claude's pid file.
const FAKE: &str = r#"#!/bin/bash
cli=${0##*/}
for a; do echo "$a"; done > "last.args"
[ "$1" = --no-daemon ] && shift
tag=${1:-x}
[ -f stubborn ] && trap '' TERM HUP
now() { date -u +%Y-%m-%dT%H:%M:%S.%3NZ; }
sign() {
  case $cli in
    claude) read -r _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ start _ < /proc/$$/stat
      mkdir -p "$HOME/.claude/sessions"
      echo "{\"pid\":$$,\"procStart\":\"${BADSTART:-$start}\",\"sessionId\":\"$1\",\"cwd\":\"$PWD\",\"kind\":\"interactive\",\"entrypoint\":\"cli\"}" > "$HOME/.claude/sessions/$$.json";;
    codex) f=$HOME/.codex/sessions/2026/12/25/rollout-2026-12-25T10-00-00-$1.jsonl
      mkdir -p "${f%/*}"; [ -z "$DAEMON" ] && exec 9>>"$f";;
    agy) f=$HOME/.gemini/antigravity-cli/presence/$1.lock; mkdir -p "${f%/*}"; exec 9>>"$f";;
  esac
}
turn() {
  id=$1; shift
  case $cli in
    claude) f=$HOME/.claude/projects/${PWD//[^a-zA-Z0-9]/-}/$id.jsonl; mkdir -p "${f%/*}"
      echo "{\"type\":\"user\",\"uuid\":\"$RANDOM-$RANDOM\",\"timestamp\":\"$(now)\",\"entrypoint\":\"cli\",\"message\":{\"content\":\"$*\"}}" >> "$f"
      echo "{\"type\":\"assistant\",\"uuid\":\"$RANDOM-$RANDOM\",\"timestamp\":\"$(now)\",\"entrypoint\":\"cli\",\"message\":{\"model\":\"m-shown\",\"content\":[{\"type\":\"text\",\"text\":\"re $*\"}]}}" >> "$f";;
    codex) f=$HOME/.codex/sessions/2026/12/25/rollout-2026-12-25T10-00-00-$id.jsonl; mkdir -p "${f%/*}"
      [ -s "$f" ] || echo "{\"type\":\"session_meta\",\"timestamp\":\"$(now)\",\"payload\":{\"cwd\":\"${CWD:-$PWD}\",\"source\":\"${SOURCE:-cli}\"}}" >> "$f"
      echo "{\"type\":\"event_msg\",\"timestamp\":\"$(now)\",\"payload\":{\"type\":\"item_completed\",\"item\":{\"type\":\"UserMessage\",\"id\":\"$RANDOM-$RANDOM\",\"content\":[{\"text\":\"$*\"}]}}}" >> "$f";;
    agy) f=$HOME/.gemini/antigravity-cli/brain/$id/.system_generated/logs/transcript.jsonl; mkdir -p "${f%/*}"
      echo "{\"step_index\":$RANDOM,\"created_at\":\"$(now)\",\"type\":\"USER_INPUT\",\"content\":\"$*\"}" >> "$f";;
  esac
  sign "$id"
}
clear_to() {
  old=$1; new=$2; shift 2
  case $cli in
    # As claude 2.1.358 does it: the new file has only the command, and does not name the old one.
    claude) f=$HOME/.claude/projects/${PWD//[^a-zA-Z0-9]/-}/$new.jsonl; mkdir -p "${f%/*}"
      echo "{\"type\":\"mode\",\"sessionId\":\"$new\"}" >> "$f"
      echo "{\"type\":\"user\",\"uuid\":\"$RANDOM-$RANDOM\",\"timestamp\":\"$(now)\",\"entrypoint\":\"cli\",\"message\":{\"content\":\"<command-name>/clear</command-name>\"}}" >> "$f"
      sign "$new";;
    codex) f=$HOME/.codex/sessions/2026/12/25/rollout-2026-12-25T10-00-00-$new.jsonl; mkdir -p "${f%/*}"
      echo "{\"type\":\"session_meta\",\"timestamp\":\"$(now)\",\"payload\":{\"cwd\":\"${CWD:-$PWD}\",\"source\":\"${SOURCE:-cli}\"}}" >> "$f"
      echo "{\"type\":\"event_msg\",\"timestamp\":\"$(now)\",\"payload\":{\"type\":\"item_completed\",\"item\":{\"type\":\"UserMessage\",\"id\":\"$RANDOM-$RANDOM\",\"content\":[{\"text\":\"$*\"}]}}}" >> "$f"
      exec 10>>"$f";;
    agy) f=$HOME/.gemini/antigravity-cli/presence/$new.lock; mkdir -p "${f%/*}"; exec 9>>"$f"
      t=$HOME/.gemini/antigravity-cli/brain/$new/.system_generated/logs/transcript.jsonl; mkdir -p "${t%/*}"
      echo "{\"step_index\":$RANDOM,\"created_at\":\"$(now)\",\"type\":\"USER_INPUT\",\"content\":\"$*\"}" >> "$t";;
  esac
}
[ -n "$SIBLING" ] && { sleep 30 & echo $! > "$tag.sibling"; }
case $cli in codex) mkdir -p "$HOME/.codex"; exec 8>>"$HOME/.codex/state.sqlite";; esac
stty -echo -icanon
printf '\033]7501;?\033\\'
IFS= read -r -t 5 -d '\' answer; [ -n "$answer" ] && echo yes > "$tag.answered"
stty icanon
printf '\033]7501;state=idle:app=fake\007'
[ -n "$FIRST" ] && turn $FIRST
echo $$ > "$tag.pid"
while IFS= read -r line; do
  case $line in
    turn*) turn ${line#turn };;
    clear*) clear_to ${line#clear };;
    sign*) sign ${line#sign };;
    tear) printf '{"pid":%s,"sessionId":"%s' $$ "$id" > "$HOME/.claude/sessions/$$.json";;
    vanish) rm "$HOME/.claude/sessions/$$.json";;
    say*) printf '\033]7501;state=%s:app=fake\007' "${line#say }";;
    quit) break;;
  esac
done
stty echo
[ "$cli" = claude ] && rm -f "$HOME/.claude/sessions/$$.json"
exit 0
"#;

fn fakes() {
    static PATH: Once = Once::new();
    PATH.call_once(|| {
        let bin = std::env::temp_dir().join(format!("hived-shell-cli-{}", std::process::id()));
        let home = bin.join("home");
        std::fs::create_dir_all(&home).unwrap();
        for cli in ["claude", "codex", "pi", "agy"] {
            std::fs::write(bin.join(cli), FAKE).unwrap();
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(bin.join(cli), mode).unwrap();
        }
        // A login shell sets PATH anew.
        let path = format!("export PATH={}:$PATH\n[ -f .rc ] && . ./.rc\n", bin.display());
        std::fs::write(home.join(".bash_profile"), path).unwrap();
        let own = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        // SAFETY: every test waits here before it uses the environment.
        unsafe {
            std::env::set_var("PATH", own);
            std::env::set_var("HIVE_HOME", home.join("hive"));
            std::env::set_var("HOME", &home);
        }
    });
}

struct Rig {
    sup: Arc<Supervisor>,
    addr: SocketAddr,
    dir: PathBuf,
}

struct Shell {
    id: String,
    ws: Ws,
}

impl Shell {
    async fn line(&mut self, line: &str) {
        self.ws.send(Message::Text(format!("{line}\n").into())).await.unwrap();
    }
}

impl Rig {
    async fn on(sup: Arc<Supervisor>) -> Self {
        fakes();
        let dir = std::env::temp_dir().join(format!("hived-shell-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let addr = common::serve(sup.clone()).await;
        Self { sup, addr, dir }
    }

    async fn new() -> Self {
        fakes();
        Self::on(common::supervisor(Some(Arc::new(FakeChatDriver::default())))).await
    }

    async fn http(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        http(method, format!("http://{}{path}", self.addr), body).await
    }

    /// A shell in the rig's folder, opened for `session` if given.
    async fn shell(&self, session: Option<&str>) -> Shell {
        self.shell_in(&self.dir, session).await
    }

    async fn shell_in(&self, dir: &Path, session: Option<&str>) -> Shell {
        let body = json!({"target": "host", "cwd": dir, "session_id": session});
        let (code, v) = self.http("POST", "/api/terminals", body).await;
        assert_eq!(code, 200, "{v}");
        let id = v["id"].as_str().unwrap().to_string();
        let url = format!("ws://{}/api/ws/terminal?id={id}", self.addr);
        let ws = tokio_tungstenite::connect_async(&url).await.unwrap().0;
        Shell { id, ws }
    }

    /// Types `line` in the shell and waits until the fake CLI with `tag` reads its input.
    async fn run(&self, sh: &mut Shell, line: &str, tag: &str) -> i32 {
        self.run_in(&self.dir, sh, line, tag).await
    }

    async fn run_in(&self, dir: &Path, sh: &mut Shell, line: &str, tag: &str) -> i32 {
        sh.line(line).await;
        let file = dir.join(format!("{tag}.pid"));
        until("the CLI is up", || std::fs::read_to_string(&file).is_ok_and(|s| s.ends_with('\n'))).await;
        let pid = std::fs::read_to_string(&file).unwrap().trim().parse().unwrap();
        std::fs::remove_file(file).unwrap();
        pid
    }

    /// What `GET /api/terminals` says about the CLI in the shell.
    async fn info(&self, sh: &Shell) -> Value {
        let (_, v) = self.http("GET", "/api/terminals", json!({})).await;
        let all = v["terminals"].as_array().unwrap();
        all.iter().find(|t| t["id"] == sh.id.as_str()).unwrap()["shell_cli"].clone()
    }

    async fn info_until(&self, sh: &Shell, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let v = self.info(sh).await;
            if ok(&v) {
                return v;
            }
            assert!(Instant::now() < deadline, "timed out: {what}: {v}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits until the shell's CLI is tied and returns the session.
    async fn tied(&self, sh: &Shell) -> String {
        let v = self.info_until(sh, "tied", |v| v["session_id"].is_string()).await;
        assert_eq!(v["terminal_id"], sh.id.as_str());
        assert!(v["reason"].is_null(), "{v}");
        v["session_id"].as_str().unwrap().to_string()
    }

    /// Waits until the shell's CLI is tied to the session `sid`.
    async fn tied_to(&self, sh: &Shell, sid: &str) {
        self.info_until(sh, sid, |v| v["session_id"] == sid).await;
    }

    fn notices(&self, id: &str) -> usize {
        let all = self.sup.store.list_chat_messages(id).unwrap();
        all.iter().filter(|m| m.kind == "notice").count()
    }

    async fn reason(&self, sh: &Shell, part: &str) {
        let is = |v: &Value| v["reason"].as_str().is_some_and(|r| r.contains(part));
        let v = self.info_until(sh, part, is).await;
        assert!(v["session_id"].is_null() && v["cli"].is_string(), "{v}");
    }

    fn session(&self, cli: Option<&str>) -> String {
        let req = StartSessionRequest {
            project: "p".into(),
            slice: None,
            role: SessionRole::Chat,
            worktree: self.dir.display().to_string(),
            command: Vec::new(),
            env: Default::default(),
            cli: cli.map(str::to_string),
            model: Some("m1".into()),
            effort: None,
            permission_mode: Some("full".into()),
        };
        self.sup.start_session(req).unwrap().id
    }

    fn get(&self, id: &str) -> Session {
        self.sup.store.get_session(id).unwrap().unwrap()
    }

    fn sessions(&self) -> usize {
        self.sup.store.list_sessions().unwrap().len()
    }

    fn said(&self, id: &str) -> Vec<String> {
        let all = self.sup.store.list_chat_messages(id).unwrap();
        all.into_iter().filter(|m| m.kind == "user").map(|m| m.content).collect()
    }

    fn cli_id(&self, id: &str, cli: &str) -> Option<String> {
        match cli {
            "claude" => self.get(id).native_session_id,
            _ => self.sup.store.cli_resume_id(id, cli).unwrap(),
        }
    }

    fn own(&self, id: &str, cli: &str, cli_id: &str) {
        let claude = (cli == "claude").then_some(cli_id);
        self.sup.store.update_session_runtime_opts(id, None, None, None, None, claude).unwrap();
        if claude.is_none() {
            self.sup.store.set_cli_resume_id(id, Some(cli), Some(cli_id)).unwrap();
        }
    }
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
        (res.status().as_u16(), serde_json::from_str(&text).unwrap_or(Value::Null))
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

/// Longer than hived needs to look at the shells twice.
async fn two_looks() {
    tokio::time::sleep(Duration::from_millis(2300)).await;
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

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

// ---- tie ----

#[tokio::test(flavor = "multi_thread")]
async fn a_cli_makes_a_new_session_with_its_first_message() {
    for cli in ["claude", "codex", "agy"] {
        let r = Rig::new().await;
        let mut sh = r.shell(None).await;
        assert_eq!(r.info(&sh).await["cli"], Value::Null);
        let alone = if cli == "codex" { "--no-daemon " } else { "" };
        r.run(&mut sh, &format!("{cli} {alone}a"), "a").await;
        let id = new_id();
        // codex shows its file with the first message, the others name the conversation before.
        if cli != "codex" {
            sh.line(&format!("sign {id}")).await;
        }
        r.reason(&sh, "no message yet").await;
        assert_eq!(r.sessions(), 0, "{cli}");
        let typed = Instant::now();
        sh.line(&format!("turn {id} hello")).await;
        let sid = r.tied(&sh).await;
        assert!(typed.elapsed() < Duration::from_millis(2500), "{cli}: {:?}", typed.elapsed());
        let s = r.get(&sid);
        assert_eq!((s.cli.as_deref(), s.role), (Some(cli), SessionRole::Chat));
        assert_eq!(s.worktree, r.dir.display().to_string());
        assert_eq!(Some(s.project.as_str()), r.dir.file_name().unwrap().to_str());
        // Nobody told Hive the mode of this CLI.
        assert_eq!(s.permission_mode, None);
        assert_eq!(r.cli_id(&sid, cli), Some(id.clone()));
        until("the first message shows", || r.said(&sid) == ["hello"]).await;
        sh.line(&format!("turn {id} more")).await;
        until("the next one too", || r.said(&sid) == ["hello", "more"]).await;
        if cli == "claude" {
            until("the model is known", || r.get(&sid).model.as_deref() == Some("m-shown")).await;
        }
        assert_eq!(r.sessions(), 1);
        // No turn runs beside it.
        assert!(r.sup.tui_open(&sid));
        assert_eq!(r.http("POST", &format!("/api/sessions/{sid}/prompt"), json!({"prompt": "x"})).await.0, 409);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_session_takes_the_cli_of_its_shell_and_one_with_messages_does_not() {
    let r = Rig::new().await;
    let sub = r.dir.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let empty = r.session(Some("claude"));
    let mut sh = r.shell(Some(&empty)).await;
    sh.line(&format!("cd {}", sub.display())).await;
    r.run_in(&sub, &mut sh, "codex a", "a").await;
    let id = new_id();
    sh.line(&format!("turn {id} hi")).await;
    assert_eq!(r.tied(&sh).await, empty);
    let s = r.get(&empty);
    assert_eq!(s.cli.as_deref(), Some("codex"));
    assert_eq!(s.worktree, sub.canonicalize().unwrap().display().to_string());
    assert_eq!((s.model, s.permission_mode), (None, None));
    assert_eq!(r.cli_id(&empty, "codex"), Some(id));

    let with_id = r.session(Some("claude"));
    let old_id = new_id();
    r.own(&with_id, "claude", &old_id);
    let mut sh = r.shell(Some(&with_id)).await;
    r.run(&mut sh, "claude c", "c").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    assert_ne!(r.tied(&sh).await, with_id);
    assert_eq!(r.cli_id(&with_id, "claude"), Some(old_id));

    let used = r.session(Some("claude"));
    r.sup.store.append_chat_message(&used, 1, "user", "user", "old", None).unwrap();
    let mut sh = r.shell(Some(&used)).await;
    r.run(&mut sh, "claude b", "b").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    assert_ne!(r.tied(&sh).await, used);
    assert_eq!(r.said(&used), ["old"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_of_a_session_goes_to_that_session_from_the_new_lines_on() {
    for cli in ["claude", "codex", "agy"] {
        let r = Rig::new().await;
        let (sid, id) = (r.session(Some(cli)), new_id());
        r.own(&sid, cli, &id);
        let mut sh = r.shell(None).await;
        r.run(&mut sh, &format!("FIRST='{id} old' {cli} a"), "a").await;
        assert_eq!(r.tied(&sh).await, sid);
        sh.line("quit").await;
        until("free", || !r.sup.turn_active(&sid)).await;
        assert_eq!(r.said(&sid), ["old"]);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        // It opens the conversation again: nothing is copied twice.
        r.run(&mut sh, &format!("FIRST='{id} new' {cli} b"), "b").await;
        assert_eq!(r.tied(&sh).await, sid);
        until("the new one shows", || r.said(&sid) == ["old", "new"]).await;
        assert_eq!(r.sessions(), 1);
        // What the user chose for this session's own turns stays.
        assert_eq!(r.get(&sid).permission_mode.as_deref(), Some("full"));
    }
}

/// A turn that runs until `go`; knows whether a CLI of the session ran beside it.
#[derive(Default)]
struct Slow {
    go: AtomicBool,
    running: AtomicBool,
    turns: AtomicUsize,
}

impl ChatDriver for Slow {
    fn run_turn(&self, _: &Session, _: &str, _: &str, _: &TurnOpts, _: &mut dyn FnMut(TurnPiece)) -> TurnOutput {
        self.running.store(true, Ordering::SeqCst);
        while !self.go.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.running.store(false, Ordering::SeqCst);
        self.turns.fetch_add(1, Ordering::SeqCst);
        TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code: 0 }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_busy_session_is_left_alone_and_the_info_says_why() {
    fakes();
    let slow = Arc::new(Slow::default());
    let r = Rig::on(common::supervisor(Some(slow.clone()))).await;
    let (sid, id) = (r.session(Some("claude")), new_id());
    r.own(&sid, "claude", &id);
    r.sup.submit_prompt(&sid, &prompt("go")).unwrap();
    let (sup, s) = (r.sup.clone(), sid.clone());
    let turn = std::thread::spawn(move || sup.drain_session_queue(&s).unwrap());
    until("the turn runs", || slow.running.load(Ordering::SeqCst)).await;
    let mut sh = r.shell(None).await;
    let pid = r.run(&mut sh, &format!("FIRST='{id} typed' claude a"), "a").await;
    r.reason(&sh, "something else").await;
    two_looks().await;
    assert!(alive(pid) && !r.sup.tui_open(&sid));
    assert_eq!(r.sessions(), 1);
    // Once the turn has ended, the CLI holds the session.
    slow.go.store(true, Ordering::SeqCst);
    turn.join().unwrap();
    assert_eq!(r.tied(&sh).await, sid);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_and_a_cli_at_the_same_time_never_both_drive_one_session() {
    fakes();
    let slow = Arc::new(Slow::default());
    let r = Rig::on(common::supervisor(Some(slow.clone()))).await;
    let (sid, id) = (r.session(Some("claude")), new_id());
    r.own(&sid, "claude", &id);
    let mut sh = r.shell(None).await;
    let (mut cli_first, mut turn_first) = (0, 0);
    for round in 0..6u64 {
        slow.go.store(false, Ordering::SeqCst);
        r.run(&mut sh, &format!("FIRST='{id} t{round}' claude a"), "a").await;
        // hived looks once a second: early, late and somewhere in between.
        tokio::time::sleep(Duration::from_millis([0, 1500, 300, 500, 700, 900][round as usize])).await;
        let (sup, s) = (r.sup.clone(), sid.clone());
        let turn = std::thread::spawn(move || {
            let started = sup.submit_gui_prompt(&s, &prompt("go")).is_ok_and(|(_, started)| started);
            started.then(|| sup.drain_session_queue(&s).unwrap());
            started
        });
        let end = Instant::now() + Duration::from_millis(1300);
        while Instant::now() < end {
            assert!(!(slow.running.load(Ordering::SeqCst) && r.sup.tui_open(&sid)), "both drive");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        slow.go.store(true, Ordering::SeqCst);
        if turn.join().unwrap() { turn_first += 1 } else { cli_first += 1 }
        assert_eq!(r.tied(&sh).await, sid);
        sh.line("quit").await;
        until("free", || !r.sup.turn_active(&sid)).await;
    }
    assert!(cli_first > 0 && turn_first > 0, "{cli_first} {turn_first}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_shells_with_the_same_cli_and_folder_are_never_mixed_up() {
    for cli in ["claude", "codex", "agy"] {
        let r = Rig::new().await;
        let (mut a, mut b) = (r.shell(None).await, r.shell(None).await);
        r.run(&mut a, &format!("{cli} a"), "a").await;
        r.run(&mut b, &format!("{cli} b"), "b").await;
        let (one, two) = (new_id(), new_id());
        b.line(&format!("turn {two} two")).await;
        a.line(&format!("turn {one} one")).await;
        let (sa, sb) = (r.tied(&a).await, r.tied(&b).await);
        assert_eq!((r.cli_id(&sa, cli), r.cli_id(&sb, cli)), (Some(one), Some(two)));
        until("both show", || r.said(&sa) == ["one"] && r.said(&sb) == ["two"]).await;
    }
}

// ---- exit, end, restart ----

#[tokio::test(flavor = "multi_thread")]
async fn after_the_exit_the_lock_is_free_and_another_cli_is_tied_anew() {
    let r = Rig::new().await;
    let url = format!("ws://{}/api/ws/events", r.addr);
    let mut events = tokio_tungstenite::connect_async(&url).await.unwrap().0;
    let mut sh = r.shell(None).await;
    r.run(&mut sh, "claude a", "a").await;
    let id = new_id();
    sh.line(&format!("turn {id} first")).await;
    let first = r.tied(&sh).await;
    sh.line(&format!("turn {id} last")).await;
    sh.line("quit").await;
    until("free", || !r.sup.turn_active(&first)).await;
    // The last turn was read before the lock was free.
    assert_eq!(r.said(&first), ["first", "last"]);
    let v = r.info(&sh).await;
    assert!(v["session_id"].is_null() && v["cli"].is_null() && v["reason"].is_null(), "{v}");
    r.run(&mut sh, "agy b", "b").await;
    sh.line(&format!("turn {} other", new_id())).await;
    let second = r.tied(&sh).await;
    assert_ne!(first, second);
    assert_eq!(r.get(&second).cli.as_deref(), Some("agy"));
    let mut seen = Vec::new();
    while seen.last() != Some(&json!(second)) {
        let e = next_json(&mut events).await;
        if e["type"] == "terminal_session" {
            assert_eq!(e["terminal_id"], sh.id.as_str());
            assert!(e.get("reason").is_some() && e.get("cli").is_some(), "{e}");
            seen.push(e["session_id"].clone());
        }
    }
    assert!(seen.contains(&json!(first)) && seen.contains(&Value::Null), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ending_the_view_ends_only_the_cli_and_a_busy_one_needs_force() {
    let r = Rig::new().await;
    let mut sh = r.shell(None).await;
    let pid = r.run(&mut sh, "claude a", "a").await;
    // hived answers the question of the CLI, as in a terminal view.
    assert!(r.dir.join("a.answered").exists());
    sh.line(&format!("turn {} hi", new_id())).await;
    let sid = r.tied(&sh).await;
    let tui = format!("/api/sessions/{sid}/tui");
    // Opening the view gives this shell; the mode is not known.
    let (code, v) = r.http("POST", &tui, json!({})).await;
    assert_eq!((code, &v["terminal_id"]), (200, &json!(sh.id)), "{v}");
    assert!(v["permission_mode"].is_null(), "{v}");
    for state in ["working", "blocked"] {
        sh.line(&format!("say {state}")).await;
        until("the state is known", || {
            r.get(&sid).status == hived::store::SessionStatus::Running
        })
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (code, v) = r.http("DELETE", &tui, json!({})).await;
        assert_eq!((code, &v["state"]), (409, &json!(state)), "{v}");
        assert!(alive(pid));
    }
    assert_eq!(r.http("DELETE", &format!("{tui}?force=true"), json!({})).await.0, 200);
    assert!(!alive(pid) && !r.sup.turn_active(&sid));
    // The shell lives on; without force an idle CLI ends too.
    let pid = r.run(&mut sh, "claude b", "b").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    let sid = r.tied(&sh).await;
    assert_eq!(r.http("DELETE", &format!("/api/sessions/{sid}/tui"), json!({})).await.0, 200);
    assert!(!alive(pid));
    sh.line("echo x > still").await;
    until("the shell runs", || r.dir.join("still").exists()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_shell_leaves_no_cli_and_no_lock() {
    let r = Rig::new().await;
    std::fs::write(r.dir.join("stubborn"), "").unwrap();
    let mut sh = r.shell(None).await;
    let pid = r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    let sid = r.tied(&sh).await;
    assert_eq!(r.http("DELETE", &format!("/api/terminals/{}", sh.id), json!({})).await.0, 200);
    until("all is gone", || !alive(pid) && !r.sup.turn_active(&sid)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_daemon_restart_no_cli_and_no_lock_is_left() {
    fakes();
    let db = std::env::temp_dir().join(format!("hived-shell-{}.db", new_id()));
    let boot = || {
        let store = Arc::new(Store::open(&db).unwrap());
        let sup = Supervisor::new(store, Arc::new(FakeRuntime::default()), RestartPolicy::default());
        Arc::new(sup.with_chat_driver(Arc::new(FakeChatDriver::default())))
    };
    let r = Rig::on(boot()).await;
    std::fs::write(r.dir.join("stubborn"), "").unwrap();
    let mut sh = r.shell(None).await;
    let pid = r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    let sid = r.tied(&sh).await;
    let again = boot();
    again.recover().unwrap();
    until("the CLI is gone", || !alive(pid)).await;
    assert!(!again.turn_active(&sid));
    assert!(again.submit_prompt(&sid, &prompt("hi")).unwrap().1);
}

// ---- not certain ----

#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_certain_stays_a_plain_shell() {
    let r = Rig::new().await;
    // codex in the shared daemon, pi, a pid file of an earlier process, and a headless run.
    let cases = [
        ("DAEMON=1 command codex", "codex --no-daemon"),
        ("pi", "pi does not tell"),
        ("BADSTART=1 claude", "no message yet"),
        ("SOURCE=exec codex", "not an interactive"),
    ];
    for (i, (line, why)) in cases.into_iter().enumerate() {
        let mut sh = r.shell(None).await;
        r.run(&mut sh, &format!("{line} c{i}"), &format!("c{i}")).await;
        sh.line(&format!("turn {} hi", new_id())).await;
        r.reason(&sh, why).await;
        two_looks().await;
        r.reason(&sh, why).await;
    }
    let mut sh = r.shell(None).await;
    r.run(&mut sh, "agy p0 --print", "p0").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    r.reason(&sh, "not an interactive").await;
    assert_eq!(r.sessions(), 0);
}

// ---- the codex function (M6-R177) ----

fn args(dir: &Path) -> String {
    let all = std::fs::read_to_string(dir.join("last.args")).unwrap_or_default();
    all.lines().collect::<Vec<_>>().join(" ")
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_runs_without_the_daemon_only_when_typed_in_the_shell() {
    let cases = [
        ("", "codex t", "t"),
        ("", "codex -m x", "--no-daemon -m x"),
        ("", "codex", "--no-daemon"),
        ("", "codex resume t", "--no-daemon resume t"),
        ("", "codex 'do this'", "--no-daemon do this"),
        ("", "codex --no-daemon t", "--no-daemon t"),
        ("", "codex --remote ws://x", "--remote ws://x"),
        ("", "codex exec t", "exec t"),
        ("", "command codex -m x", "-m x"),
        // Scripts, and shells that a CLI starts.
        ("", "bash -c 'codex -m x'", "-m x"),
        ("", "bash -ic 'codex -m x' < /dev/null", "-m x"),
        // The user's own.
        ("alias codex='codex -m own'", "codex", "-m own"),
        ("codex() { command codex -m mine; }", "codex", "-m mine"),
    ];
    let r = Rig::new().await;
    for (rc, line, want) in cases {
        std::fs::write(r.dir.join(".rc"), format!("{rc}\n")).unwrap();
        let _ = std::fs::remove_file(r.dir.join("last.args"));
        let mut sh = r.shell(None).await;
        sh.line(line).await;
        until("codex ran", || r.dir.join("last.args").exists()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(args(&r.dir), want, "{rc} {line}");
    }
}

// ---- guard review regressions ----

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_restart_kills_only_the_shell_cli_not_its_process_group() {
    fakes();
    let db = std::env::temp_dir().join(format!("hived-shell-pg-{}.db", new_id()));
    let boot = || {
        // The first supervisor's sync task is still running in this test process, so retry
        // transient SQLITE_BUSY when opening a second connection to the same file.
        let store = loop {
            match Store::open(&db) {
                Ok(s) => break Arc::new(s),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        let sup = Supervisor::new(store, Arc::new(FakeRuntime::default()), RestartPolicy::default());
        Arc::new(sup.with_chat_driver(Arc::new(FakeChatDriver::default())))
    };
    let r = Rig::on(boot()).await;
    std::fs::write(r.dir.join("stubborn"), "").unwrap();
    let mut sh = r.shell(None).await;
    let pid = r.run(&mut sh, "SIBLING=1 claude a", "a").await;
    let sib_file = r.dir.join("a.sibling");
    until("sibling pid", || std::fs::read_to_string(&sib_file).is_ok_and(|s| s.ends_with('\n'))).await;
    let sibling: i32 = std::fs::read_to_string(&sib_file).unwrap().trim().parse().unwrap();
    sh.line(&format!("turn {} hi", new_id())).await;
    let sid = r.tied(&sh).await;
    until("initial turn synced", || r.said(&sid) == ["hi"]).await;
    let again = boot();
    while again.recover().is_err() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    until("the CLI is gone", || !alive(pid)).await;
    assert!(!again.turn_active(&sid));
    let still_alive = alive(sibling);
    let _ = std::process::Command::new("kill").args(["-KILL", "--", &sibling.to_string()]).status();
    assert!(still_alive, "daemon restart must not kill another process in the shell CLI's group");
}

#[tokio::test(flavor = "multi_thread")]
async fn clearing_inside_a_cli_follows_tui_sync_rules() {
    let r = Rig::new().await;
    // codex --no-daemon keeps the old rollout open next to the new one after /clear.
    for cli in ["codex", "agy"] {
        let mut sh = r.shell(None).await;
        r.run(&mut sh, &format!("{cli} a"), "a").await;
        let (id1, id2) = (new_id(), new_id());
        sh.line(&format!("turn {id1} hi")).await;
        let sid = r.tied(&sh).await;
        until("first turn", || r.said(&sid) == ["hi"]).await;
        sh.line(&format!("clear {id1} {id2} next")).await;
        until("moved notice", || {
            r.sup.store.list_chat_messages(&sid).unwrap().iter().any(|m| {
                m.kind == "notice" && m.content.contains("moved to another session")
            })
        })
        .await;
        sh.line("quit").await;
        until("free", || !r.sup.turn_active(&sid)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hidden_director_session_is_never_tied_by_a_shell() {
    let r = Rig::new().await;
    let dir_sid = new_id();
    let owned_id = new_id();
    let director = Session {
        id: dir_sid.clone(),
        project: "__director".into(),
        slice: Some("Director".into()),
        role: SessionRole::Chat,
        container: String::new(),
        worktree: String::new(),
        command: Vec::new(),
        status: hived::store::SessionStatus::Idle,
        stop_reason: None,
        restart_count: 0,
        created_at: 1,
        updated_at: 1,
        cli: None,
        model: None,
        effort: None,
        native_session_id: None,
        last_activity_at: 1,
        permission_mode: None,
    };
    r.sup.store.insert_session(&director).unwrap();

    // Opening a shell with the director's session_id must not take over the director session.
    let mut sh = r.shell(Some(&dir_sid)).await;
    r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    let sid = r.tied(&sh).await;
    assert_ne!(sid, dir_sid);
    sh.line("quit").await;

    // Resuming a conversation owned by the director must stay untied.
    r.own(&dir_sid, "claude", &owned_id);
    let mut sh = r.shell(None).await;
    r.run(&mut sh, &format!("FIRST='{owned_id} hi' claude b"), "b").await;
    r.reason(&sh, "archived or runs in a container").await;
    sh.line("quit").await;

    // A folder named __director must still create a normal session under fallback project "shell".
    let ddir = r.dir.join("__director");
    std::fs::create_dir_all(&ddir).unwrap();
    let mut sh = r.shell_in(&ddir, None).await;
    r.run_in(&ddir, &mut sh, "claude c", "c").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    let sid = r.tied(&sh).await;
    assert_eq!(r.get(&sid).project, "shell");
    sh.line("quit").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tie_conflict_leaves_no_orphan_sessions() {
    let r = Rig::new().await;
    let existing = r.session(Some("agy"));
    let id = new_id();
    r.own(&existing, "agy", &id);
    let mut sh = r.shell(None).await;
    r.run(&mut sh, &format!("FIRST='{id} hi' codex a"), "a").await;
    r.reason(&sh, "something else").await;
    two_looks().await;
    assert_eq!(r.sessions(), 1, "tie conflict must not leak orphan empty sessions");
    sh.line("quit").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn untrusted_cwd_and_dotdot_paths_do_not_misclassify_workspace() {
    let r = Rig::new().await;
    let ws = r.dir.join("ws");
    let proj_a = ws.join("projA");
    let other = ws.join("other");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    r.sup
        .store
        .create_workspace(&hived::workspaces::CreateWorkspaceRequest {
            name: "projA".into(),
            path: proj_a.display().to_string(),
            create_dir: false,
        })
        .unwrap();

    // Relative meta.cwd must fall back to the real absolute process cwd.
    let mut sh = r.shell(None).await;
    r.run(&mut sh, "CWD=relative/bad codex a", "a").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    let s1 = r.tied(&sh).await;
    assert_eq!(r.get(&s1).worktree, r.dir.canonicalize().unwrap().display().to_string());
    sh.line("quit").await;
    until("s1 free", || !r.sup.turn_active(&s1)).await;

    // A path with `..` escaping projA must resolve to `other`, never match `projA`.
    let sneaky = format!("{}/../other", proj_a.display());
    r.run(&mut sh, &format!("CWD='{sneaky}' codex b"), "b").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    let s2 = r.tied(&sh).await;
    assert_eq!(r.get(&s2).project, "other");
    assert_eq!(r.get(&s2).worktree, other.canonicalize().unwrap().display().to_string());
    sh.line("quit").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn new_lines_in_the_same_second_and_after_oversized_lines_are_imported_cleanly() {
    let r = Rig::new().await;
    let id = new_id();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let file = home
        .join(".gemini/antigravity-cli/brain")
        .join(&id)
        .join(".system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();

    // Wait until the sub-second clock is in [250ms, 550ms] so `now - 200ms` and process start
    // share the same whole second.
    let old_ts = loop {
        let now = chrono::Utc::now();
        let ms = now.timestamp_subsec_millis();
        if (250..=550).contains(&ms) {
            break (now - chrono::Duration::milliseconds(200))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let big = "x".repeat((1 << 20) + 64);
    let content = format!(
        "{{\"step_index\":1,\"created_at\":\"{old_ts}\",\"type\":\"USER_INPUT\",\"content\":\"old\"}}\n{big}\n"
    );
    std::fs::write(&file, content).unwrap();

    let mut sh = r.shell(None).await;
    r.run(&mut sh, &format!("FIRST='{id} fresh' agy a"), "a").await;
    let sid = r.tied(&sh).await;
    until("fresh turn", || !r.said(&sid).is_empty()).await;
    assert_eq!(r.said(&sid), ["fresh"], "must skip earlier same-second line and oversized line");
    sh.line("quit").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_force_deletes_on_a_stubborn_cli_succeed_cleanly() {
    let r = Rig::new().await;
    std::fs::write(r.dir.join("stubborn"), "").unwrap();
    let mut sh = r.shell(None).await;
    let pid = r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {} hi", new_id())).await;
    let sid = r.tied(&sh).await;
    let url = format!("http://{}/api/sessions/{sid}/tui?force=true", r.addr);
    let mut handles = Vec::new();
    for _ in 0..5 {
        let u = url.clone();
        handles.push(tokio::spawn(async move { http("DELETE", u, json!({})).await.0 }));
    }
    for h in handles {
        assert_eq!(h.await.unwrap(), 200);
    }
    assert!(!alive(pid));
    sh.line("echo ok > alive_after_concurrent").await;
    until("shell still runs", || r.dir.join("alive_after_concurrent").exists()).await;
}

// ---- claude goes on with another conversation (M6-R217) ----

#[tokio::test(flavor = "multi_thread")]
async fn a_shell_follows_claude_to_the_session_of_its_conversation_and_back() {
    let r = Rig::new().await;
    let (x, y) = (new_id(), new_id());
    let other = r.session(Some("claude"));
    r.own(&other, "claude", &y);
    let mut sh = r.shell(None).await;
    let pid = r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {x} x0")).await;
    let first = r.tied(&sh).await;
    let (mut in_x, mut in_y) = (vec!["x0".to_string()], Vec::new());
    for round in 1..=2 {
        // The last message before the switch is not lost, nor the first one after it.
        sh.line(&format!("turn {x} last{round}")).await;
        sh.line(&format!("turn {y} y{round}")).await;
        in_x.push(format!("last{round}"));
        in_y.push(format!("y{round}"));
        r.tied_to(&sh, &other).await;
        until("all shows", || r.said(&first) == in_x && r.said(&other) == in_y).await;
        // The old session can be used in the chat.
        assert!(!r.sup.turn_active(&first) && r.sup.tui_open(&other));
        assert_eq!(r.cli_id(&first, "claude"), Some(x.clone()));
        sh.line(&format!("turn {x} back{round}")).await;
        in_x.push(format!("back{round}"));
        r.tied_to(&sh, &first).await;
        until("the old one goes on", || r.said(&first) == in_x).await;
        assert!(!r.sup.turn_active(&other));
    }
    two_looks().await;
    assert_eq!((r.said(&first), r.said(&other)), (in_x, in_y));
    assert_eq!((r.notices(&first), r.notices(&other), r.sessions()), (0, 0, 2));
    assert!(alive(pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn after_clear_the_first_message_makes_a_new_session() {
    let r = Rig::new().await;
    let (x, y) = (new_id(), new_id());
    let mut sh = r.shell(None).await;
    r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {x} one")).await;
    let first = r.tied(&sh).await;
    sh.line(&format!("clear {x} {y}")).await;
    r.reason(&sh, "no message yet").await;
    two_looks().await;
    assert!(!r.sup.turn_active(&first));
    assert_eq!(r.sessions(), 1);
    sh.line(&format!("turn {y} two")).await;
    let second = r.tied(&sh).await;
    assert_ne!(first, second);
    until("the message shows", || r.said(&second) == ["two"]).await;
    assert_eq!(r.said(&first), ["one"]);
    assert_eq!((r.cli_id(&first, "claude"), r.cli_id(&second, "claude")), (Some(x), Some(y)));
    // The process belongs to the second session now: the first one cannot end it.
    r.sup.end_tui(&first);
    assert!(r.sup.tui_open(&second));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_gets_a_session_of_its_own_without_the_copied_messages() {
    let r = Rig::new().await;
    let (x, y) = (new_id(), new_id());
    let mut sh = r.shell(None).await;
    r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {x} one")).await;
    let first = r.tied(&sh).await;
    until("the message shows", || r.said(&first) == ["one"]).await;
    two_looks().await;
    // `/branch` copies the lines with their ids and times.
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".claude/projects")
        .join(r.dir.display().to_string().replace(|c: char| !c.is_ascii_alphanumeric(), "-"));
    std::fs::copy(dir.join(format!("{x}.jsonl")), dir.join(format!("{y}.jsonl"))).unwrap();
    sh.line(&format!("sign {y}")).await;
    until("the first one is free", || !r.sup.turn_active(&first)).await;
    let second = r.tied(&sh).await;
    assert_ne!(first, second);
    sh.line(&format!("turn {y} two")).await;
    until("the new message shows", || !r.said(&second).is_empty()).await;
    assert_eq!((r.said(&first), r.said(&second)), (vec!["one".into()], vec!["two".into()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_switch_to_a_session_that_is_not_free_leaves_the_shell_untied() {
    fakes();
    let slow = Arc::new(Slow::default());
    let r = Rig::on(common::supervisor(Some(slow.clone()))).await;
    let mut sh = r.shell(None).await;
    r.run(&mut sh, "claude a", "a").await;
    let x = new_id();
    sh.line(&format!("turn {x} one")).await;
    let first = r.tied(&sh).await;
    let taken = || {
        let (sid, id) = (r.session(Some("claude")), new_id());
        r.own(&sid, "claude", &id);
        (sid, id)
    };
    let archived = taken();
    r.sup.archive_session(&archived.0).unwrap();
    let (boxed, id) = (new_id(), new_id());
    let s = Session { id: boxed.clone(), role: SessionRole::Worker, native_session_id: Some(id.clone()), ..r.get(&first) };
    r.sup.store.insert_session(&s).unwrap();
    for (sid, id) in [archived, (boxed, id)] {
        sh.line(&format!("turn {id} no")).await;
        r.reason(&sh, "archived or runs in a container").await;
        assert!(!r.sup.turn_active(&first) && !r.sup.tui_open(&sid));
        assert!(r.said(&sid).is_empty());
        sh.line(&format!("turn {x} back")).await;
        r.tied_to(&sh, &first).await;
    }
    let (busy, id) = taken();
    r.sup.submit_prompt(&busy, &prompt("go")).unwrap();
    let (sup, s) = (r.sup.clone(), busy.clone());
    let turn = std::thread::spawn(move || sup.drain_session_queue(&s).unwrap());
    until("the turn runs", || slow.running.load(Ordering::SeqCst)).await;
    sh.line(&format!("turn {id} typed")).await;
    r.reason(&sh, "something else").await;
    two_looks().await;
    assert!(!r.sup.tui_open(&busy));
    slow.go.store(true, Ordering::SeqCst);
    turn.join().unwrap();
    // Free again: the shell gets it, with what was typed meanwhile.
    r.tied_to(&sh, &busy).await;
    until("it shows once", || r.said(&busy) == ["go", "typed"]).await;
    assert_eq!(r.said(&first), ["one", "back", "back"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_half_written_or_missing_pid_file_changes_nothing() {
    let r = Rig::new().await;
    let x = new_id();
    let mut sh = r.shell(None).await;
    r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {x} one")).await;
    let sid = r.tied(&sh).await;
    for spoil in ["tear", "vanish"] {
        sh.line(spoil).await;
        two_looks().await;
        assert_eq!(r.info(&sh).await["session_id"], sid.as_str(), "{spoil}");
        assert!(r.sup.tui_open(&sid), "{spoil}");
        sh.line(&format!("turn {x} {spoil}")).await;
    }
    until("all shows", || r.said(&sid) == ["one", "tear", "vanish"]).await;
    assert_eq!((r.sessions(), r.notices(&sid)), (1, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_view_keeps_its_session_and_says_when_claude_is_elsewhere() {
    let r = Rig::new().await;
    let (sid, x, y) = (r.session(Some("claude")), new_id(), new_id());
    r.own(&sid, "claude", &x);
    let (code, v) = r.http("POST", &format!("/api/sessions/{sid}/tui"), json!({})).await;
    assert_eq!(code, 200, "{v}");
    let id = v["terminal_id"].as_str().unwrap().to_string();
    let url = format!("ws://{}/api/ws/terminal?id={id}", r.addr);
    let ws = tokio_tungstenite::connect_async(&url).await.unwrap().0;
    let mut sh = Shell { id, ws };
    until("the CLI is up", || r.dir.join("--resume.pid").exists()).await;
    // Another claude writes to the session's conversation.
    let file = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".claude/projects")
        .join(r.dir.display().to_string().replace(|c: char| !c.is_ascii_alphanumeric(), "-"))
        .join(format!("{x}.jsonl"));
    let mut want = Vec::new();
    for round in 1..=2 {
        sh.line(&format!("turn {x} own{round}")).await;
        sh.line(&format!("turn {y} other{round}")).await;
        want.push(format!("own{round}"));
        until("the line shows", || r.notices(&sid) == round).await;
        sh.line("tear").await;
        sh.line(&format!("turn {y} more{round}")).await;
        let line = json!({"type": "user", "uuid": format!("m{round}"), "entrypoint": "cli",
            "message": {"content": format!("meanwhile{round}")}});
        let mut all = std::fs::read_to_string(&file).unwrap();
        all.push_str(&format!("{line}\n"));
        std::fs::write(&file, all).unwrap();
        two_looks().await;
        assert_eq!((r.said(&sid), r.notices(&sid)), (want.clone(), round));
        assert_eq!(r.cli_id(&sid, "claude"), Some(x.clone()));
        sh.line(&format!("turn {x} back{round}")).await;
        want.extend([format!("meanwhile{round}"), format!("back{round}")]);
        until("it goes on", || r.said(&sid) == want).await;
    }
    two_looks().await;
    assert_eq!((r.said(&sid), r.notices(&sid), r.sessions()), (want, 2, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_terminal_view_that_clears_first_keeps_no_conversation_that_is_not_there() {
    let r = Rig::new().await;
    let (sid, y) = (r.session(Some("claude")), new_id());
    let (code, v) = r.http("POST", &format!("/api/sessions/{sid}/tui"), json!({})).await;
    assert_eq!(code, 200, "{v}");
    let id = v["terminal_id"].as_str().unwrap().to_string();
    let url = format!("ws://{}/api/ws/terminal?id={id}", r.addr);
    let ws = tokio_tungstenite::connect_async(&url).await.unwrap().0;
    let mut sh = Shell { id, ws };
    until("the CLI is up", || r.dir.join("--session-id.pid").exists()).await;
    sh.line(&format!("clear x {y}")).await;
    until("the line shows", || r.notices(&sid) == 1).await;
    sh.line("say working").await;
    sh.line(&format!("turn {y} hi")).await;
    two_looks().await;
    assert_eq!((r.cli_id(&sid, "claude"), r.said(&sid).len()), (None, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn end_tui_after_claude_switches_never_kills_the_new_conversation() {
    let r = Rig::new().await;
    let (x, y) = (new_id(), new_id());
    let mut sh = r.shell(None).await;
    let pid = r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {x} one")).await;
    let first = r.tied(&sh).await;
    until("first synced", || r.said(&first) == ["one"]).await;
    let pid_file = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(format!(".claude/sessions/{pid}.json"));
    sh.line(&format!("clear {x} {y}")).await;
    until("pid file switched", || {
        std::fs::read_to_string(&pid_file).is_ok_and(|s| s.contains(&y))
    })
    .await;
    // Immediately end the old session's TUI before the 1s poll sees the switch.
    r.sup.end_tui(&first);
    until("first released", || !r.sup.turn_active(&first)).await;
    assert!(alive(pid), "claude process was killed after switching conversations");
    sh.line(&format!("turn {y} two")).await;
    let second = r.tied(&sh).await;
    assert_ne!(first, second);
    until("second synced", || r.said(&second) == ["two"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fast_clear_and_turn_in_a_new_terminal_view_never_stores_the_unused_id() {
    let r = Rig::new().await;
    let (sid, y) = (r.session(Some("claude")), new_id());
    let (code, v) = r.http("POST", &format!("/api/sessions/{sid}/tui"), json!({})).await;
    assert_eq!(code, 200, "{v}");
    let id = v["terminal_id"].as_str().unwrap().to_string();
    let url = format!("ws://{}/api/ws/terminal?id={id}", r.addr);
    let ws = tokio_tungstenite::connect_async(&url).await.unwrap().0;
    let mut sh = Shell { id, ws };
    let pid_path = r.dir.join("--session-id.pid");
    until("the CLI is up", || {
        std::fs::read_to_string(&pid_path).is_ok_and(|s| s.ends_with('\n'))
    })
    .await;
    let pid: i32 = std::fs::read_to_string(&pid_path).unwrap().trim().parse().unwrap();
    let pid_file = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(format!(".claude/sessions/{pid}.json"));
    sh.line(&format!("clear x {y}")).await;
    until("pid file switched", || {
        std::fs::read_to_string(&pid_file).is_ok_and(|s| s.contains(&y))
    })
    .await;
    // Turn begins immediately (<1s) before the background Follower poll runs.
    sh.line("say working").await;
    sh.line(&format!("turn {y} hi")).await;
    sh.line("say idle").await;
    until("moved notice shows", || r.notices(&sid) == 1).await;
    two_looks().await;
    assert_eq!(r.cli_id(&sid, "claude"), None);
    assert!(r.said(&sid).is_empty());
    sh.line("quit").await;
    until("tui closed", || !r.sup.tui_open(&sid)).await;
    assert_eq!(r.notices(&sid), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn osc_states_after_a_claude_switch_never_leak_to_the_old_session() {
    let r = Rig::new().await;
    let (x, y) = (new_id(), new_id());
    let mut sh = r.shell(None).await;
    let pid = r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {x} one")).await;
    let first = r.tied(&sh).await;
    until("first synced", || r.said(&first) == ["one"]).await;
    let pid_file = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(format!(".claude/sessions/{pid}.json"));
    let seq = r.sup.events.last_seq();
    let boot = r.sup.events.boot_id().to_string();
    sh.line(&format!("clear {x} {y}")).await;
    until("pid file switched", || {
        std::fs::read_to_string(&pid_file).is_ok_and(|s| s.contains(&y))
    })
    .await;
    sh.line("say blocked").await;
    until("first released", || !r.sup.turn_active(&first)).await;
    let (_, start, _) = r.sup.events.subscribe(Some(seq), Some(&boot));
    let hived::events::Start::Replay(events) = start else { panic!("expected replay") };
    let leaked = events.iter().any(|raw| {
        let v: Value = serde_json::from_str(raw).unwrap_or_default();
        v["type"] == "tui_state" && v["session_id"] == first && v["state"] == "blocked"
    });
    assert!(!leaked, "blocked state from new conversation leaked to old session: {events:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_clear_before_resume_does_not_import_earlier_messages_of_the_target() {
    let r = Rig::new().await;
    let (x, y, z) = (new_id(), new_id(), new_id());
    let mut sh = r.shell(None).await;
    r.run(&mut sh, "claude a", "a").await;
    sh.line(&format!("turn {x} one")).await;
    let _first = r.tied(&sh).await;
    sh.line(&format!("clear {x} {y}")).await;
    r.reason(&sh, "no message yet").await;
    // Another conversation gets a message while this shell sits idle on `/clear`.
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".claude/projects")
        .join(r.dir.display().to_string().replace(|c: char| !c.is_ascii_alphanumeric(), "-"));
    std::fs::create_dir_all(&dir).unwrap();
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let earlier = json!({"type": "user", "uuid": "e1", "timestamp": now, "entrypoint": "cli",
        "message": {"content": "earlier"}});
    std::fs::write(dir.join(format!("{z}.jsonl")), format!("{earlier}\n")).unwrap();
    two_looks().await;
    sh.line(&format!("sign {z}")).await;
    let second = r.tied(&sh).await;
    sh.line(&format!("turn {z} after")).await;
    until("new message shows", || !r.said(&second).is_empty()).await;
    two_looks().await;
    assert_eq!(r.said(&second), ["after"]);
}
