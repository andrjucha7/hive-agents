//! Stop and Archive of a chat end its running turn with everything it started, also a program
//! that left the process group; Sleep lets the turn end first. The real driver against a
//! stand-in `pi`.

mod common;

use futures_util::SinkExt;
use hived::chat::{CliChatDriver, SendPromptRequest};
use hived::store::{SessionRole, SessionStatus};
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

/// What the CLI does is its prompt, a shell script, in the folder of its session.
const PI: &str = "#!/bin/bash\nfor a; do p=$a; done\neval \"$p\"\n";

/// Shows a part of the reply, starts a program in a session of its own that holds the output
/// of the CLI, and works on. `left` and `cli` are the pids.
const WORK: &str = "echo part; setsid sleep 60 & echo $! > left; echo $$ > cli; sleep 60; echo end";

struct Chat {
    sup: Arc<Supervisor>,
    id: String,
    dir: PathBuf,
}

fn supervisor() -> Arc<Supervisor> {
    static PATH: OnceLock<()> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("hived-stop-ends-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pi"), PI).unwrap();
        std::fs::set_permissions(dir.join("pi"), std::fs::Permissions::from_mode(0o755)).unwrap();
        // SAFETY: every test waits here before it uses the environment.
        unsafe { std::env::set_var("PATH", format!("{}:/usr/bin:/bin", dir.display())) };
    });
    common::supervisor(Some(Arc::new(CliChatDriver::default())))
}

fn chat(sup: &Arc<Supervisor>) -> Chat {
    let dir = std::env::temp_dir().join(format!("hived-stop-ends-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let s = sup
        .start_session(StartSessionRequest {
            project: "p".into(),
            slice: None,
            role: SessionRole::Chat,
            worktree: dir.display().to_string(),
            command: vec![],
            env: Default::default(),
            cli: Some("pi".into()),
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap();
    Chat { sup: sup.clone(), id: s.id, dir }
}

fn wait_for(what: &str, ok: impl Fn() -> bool) {
    let began = Instant::now();
    while !ok() {
        assert!(began.elapsed() < Duration::from_secs(15), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn runs(pid: u32) -> bool {
    // A process that has ended can stay as a zombie until init takes it.
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
}

fn end(pid: u32) {
    let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
    let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
}

impl Chat {
    /// Queues `prompt`; its turn starts `late` after that.
    fn send(&self, prompt: &str, late: Duration) -> i64 {
        let req: SendPromptRequest = serde_json::from_value(json!({"prompt": prompt})).unwrap();
        let (item, start) = self.sup.submit_prompt(&self.id, &req).unwrap();
        if start {
            let (sup, id) = (self.sup.clone(), self.id.clone());
            std::thread::spawn(move || {
                std::thread::sleep(late);
                sup.drain_session_queue(&id).unwrap()
            });
        }
        item.id
    }

    fn pid(&self, file: &str) -> u32 {
        let read = || std::fs::read_to_string(self.dir.join(file)).ok()?.trim().parse().ok();
        wait_for(file, || read().is_some());
        read().unwrap()
    }

    fn prompt(&self, id: i64) -> String {
        self.sup.store.queued_status(id).unwrap().unwrap()
    }

    fn status(&self) -> SessionStatus {
        self.sup.store.get_session(&self.id).unwrap().unwrap().status
    }

    /// Text and `status` of the last reply.
    fn reply(&self) -> (String, Value) {
        let all = self.sup.store.list_chat_messages(&self.id).unwrap();
        let m = all.into_iter().rfind(|m| m.role == "assistant").expect("no reply");
        (m.content.trim().into(), m.meta.unwrap()["status"].clone())
    }
}

type Act = fn(&Chat);
const ENDS: [(SessionStatus, Act); 2] = [
    (SessionStatus::Stopped, |c| drop(c.sup.stop_session(&c.id, "user").unwrap())),
    (SessionStatus::Archived, |c| drop(c.sup.archive_session(&c.id).unwrap())),
];

#[test]
fn stop_and_archive_end_the_turn_with_a_program_that_used_setsid() {
    for (want, act) in ENDS {
        let c = chat(&supervisor());
        let first = c.send(WORK, Duration::ZERO);
        let next = c.send("echo next > next", Duration::ZERO);
        let (left, cli) = (c.pid("left"), c.pid("cli"));
        act(&c);
        let still = (runs(cli), runs(left));
        end(left);
        assert_eq!(still, (false, false), "{want:?}: (CLI, setsid program) still run");
        assert!(!c.sup.turn_active(&c.id));
        assert_eq!(c.status(), want);
        assert_eq!(c.reply(), ("part".into(), json!("stopped")));
        // The queue holds, as after Cancel of the turn.
        assert_eq!((c.prompt(first).as_str(), c.prompt(next).as_str()), ("stopped", "queued"));
        assert!(!c.dir.join("next").exists());
    }
}

#[test]
fn a_cli_that_ignores_the_signal_ends_too() {
    let c = chat(&supervisor());
    c.send("trap '' TERM; setsid sleep 60 & echo $! > left; echo $$ > cli; while :; do sleep 0.1; done", Duration::ZERO);
    let (left, cli) = (c.pid("left"), c.pid("cli"));
    c.sup.stop_session(&c.id, "user").unwrap();
    let still = (runs(cli), runs(left));
    end(left);
    assert_eq!(still, (false, false));
}

#[tokio::test]
async fn programs_of_other_sessions_and_of_terminals_stay() {
    let sup = supervisor();
    let addr = common::serve(sup.clone()).await;
    let [mine, other] = [chat(&sup), chat(&sup)];
    mine.send(WORK, Duration::ZERO);
    other.send(WORK, Duration::ZERO);
    let body = json!({"target": "host", "cwd": mine.dir, "cols": 80, "rows": 24}).to_string();
    let made = tokio::process::Command::new("curl")
        .args(["-s", "-H", "Content-Type: application/json", "-d", &body, &format!("http://{addr}/api/terminals")])
        .output()
        .await
        .unwrap();
    let term: Value = serde_json::from_slice(&made.stdout).unwrap();
    let url = format!("ws://{addr}/api/ws/terminal?id={}", term["id"].as_str().unwrap());
    let mut ws = tokio_tungstenite::connect_async(&url).await.unwrap().0;
    ws.send(Message::Text("setsid sh -c 'echo $$ > typed; exec sleep 60' &\n".into())).await.unwrap();
    tokio::task::spawn_blocking(move || {
        let gone = [mine.pid("left"), mine.pid("cli")];
        let stay = [other.pid("left"), other.pid("cli"), mine.pid("typed")];
        mine.sup.stop_session(&mine.id, "user").unwrap();
        let seen = (gone.map(runs), stay.map(runs));
        gone.into_iter().chain(stay).for_each(end);
        assert_eq!(seen, ([false; 2], [true; 3]));
    })
    .await
    .unwrap();
}

/// Between the message and the start of its CLI there is no process to end.
#[test]
fn stop_and_archive_end_a_turn_that_is_about_to_start() {
    for (want, act) in ENDS {
        let c = chat(&supervisor());
        let id = c.send("sleep 3; echo end > end", Duration::from_millis(300));
        act(&c);
        assert_eq!((c.status(), c.prompt(id).as_str()), (want, "stopped"));
        assert!(!c.sup.turn_active(&c.id));
        assert!(!c.dir.join("end").exists());
    }
}

#[test]
fn sleep_lets_the_turn_end_first() {
    let c = chat(&supervisor());
    let id = c.send("echo $$ > cli; sleep 1; echo end", Duration::ZERO);
    c.pid("cli");
    c.sup.sleep_session(&c.id, "user").unwrap();
    wait_for("the turn ends", || !c.sup.turn_active(&c.id));
    assert_eq!((c.status(), c.prompt(id).as_str()), (SessionStatus::Sleeping, "done"));
    assert_eq!(c.reply(), ("end".into(), Value::Null));
}

/// If the CLI exits while a setsid child still holds stdout and keeps writing, Stop and Archive
/// must end the child and the turn promptly instead of waiting out the pipe drain past TURN_END.
#[test]
fn stop_and_archive_end_a_setsid_child_that_outlives_the_cli_and_holds_stdout() {
    let script = "echo part; setsid sh -c 'echo $$ > left; while :; do echo noise; sleep 0.05; done' & while [ ! -s left ]; do sleep 0.01; done; echo $$ > cli";
    for (want, act) in ENDS {
        let c = chat(&supervisor());
        c.send(script, Duration::ZERO);
        let (left, cli) = (c.pid("left"), c.pid("cli"));
        wait_for("the CLI exits while its child holds stdout", || !runs(cli));
        assert!(c.sup.turn_active(&c.id));
        let began = Instant::now();
        act(&c);
        let elapsed = began.elapsed();
        let still = runs(left);
        end(left);
        assert!(!still, "{want:?}: setsid child outlived Stop/Archive");
        assert!(!c.sup.turn_active(&c.id), "{want:?}: turn still active after Stop/Archive");
        assert!(elapsed < Duration::from_secs(3), "{want:?}: took {elapsed:?}");
        assert_eq!(c.status(), want);
    }
}
