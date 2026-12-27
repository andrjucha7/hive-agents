//! M6 S8c: in Autonomous mode the Director continues a paused queue or nudges
//! an idle worker or guard; it never acts on a Queen, an open approval or
//! question, and the old rule tick restarts nothing (M6-R94).

use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::director::CreateDirectorRule;
use hived::director::act::{self, RATE_LIMIT_SECS, STALL_SECS};
use hived::inbox::activity::{self, Filter};
use hived::inbox::recorder::Recorder;
use hived::inbox::{Inbox, InboxItem};
use hived::incus::{ContainerRuntime, ContainerSpec, FakeRuntime};
use hived::permissions::approvals::ApprovalHub;
use hived::store::{Session, SessionRole, SessionStatus, Store, unix_now};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, Once};
use std::time::{Duration, Instant};
mod common;
use common::serve;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Records each prompt; every turn fails, so the queue pauses again, unless `ok` is set.
#[derive(Default)]
struct Failing {
    ok: AtomicBool,
    /// The text of each turn; "crashed" when empty.
    text: Mutex<String>,
    prompts: Mutex<Vec<(String, String)>>,
}

impl ChatDriver for Failing {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        _cli: &str,
        _opts: &TurnOpts,
        _emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.prompts
            .lock()
            .unwrap()
            .push((session.id.clone(), prompt.into()));
        let text = self.text.lock().unwrap().clone();
        TurnOutput {
            assistant_text: if text.is_empty() {
                "crashed".into()
            } else {
                text
            },
            native_session_id: None,
            exit_code: i32::from(!self.ok.load(Ordering::SeqCst)),
        }
    }
}

struct Env {
    sup: Arc<Supervisor>,
    driver: Arc<Failing>,
    db: rusqlite::Connection,
    _path: PathBuf,
}

impl Env {
    fn new(mode: &str) -> Self {
        static HOME: Once = Once::new();
        HOME.call_once(|| {
            let dir = std::env::temp_dir().join(format!("hived-act-home-{}", std::process::id()));
            // SAFETY: set once before any test spawns threads that read HIVE_HOME.
            unsafe { std::env::set_var("HIVE_HOME", dir) };
        });
        let path = std::env::temp_dir().join(format!("hived-act-{}.db", uuid::Uuid::new_v4()));
        let store = Arc::new(Store::open(&path).unwrap());
        let db = rusqlite::Connection::open(&path).unwrap();
        let cfg = json!({ "mode": mode }).to_string();
        db.execute(
            "UPDATE director_state SET config_json = ?1 WHERE id = 1",
            [cfg],
        )
        .unwrap();
        let driver = Arc::new(Failing::default());
        let sup = Supervisor::new(
            store,
            Arc::new(FakeRuntime::default()),
            RestartPolicy::default(),
        )
        .with_chat_driver(driver.clone());
        let sup = Arc::new(sup);
        let _ = ApprovalHub::new(sup.store.clone(), sup.events.clone());
        Self {
            sup,
            driver,
            db,
            _path: path,
        }
    }

    fn session(&self, role: SessionRole) -> String {
        self.session_in("demo", Some(&format!("{role:?}")), role)
    }

    fn session_in(&self, project: &str, slice: Option<&str>, role: SessionRole) -> String {
        self.sup
            .start_session(StartSessionRequest {
                project: project.into(),
                slice: slice.map(Into::into),
                role,
                worktree: String::new(),
                command: Vec::new(),
                env: Default::default(),
                cli: Some("claude".into()),
                model: None,
                effort: None,
                permission_mode: None,
            })
            .unwrap()
            .id
    }

    /// Pauses the session's queue with a failed prompt.
    fn pause(&self, id: &str) {
        let req = serde_json::from_value(json!({"prompt": "build it"})).unwrap();
        self.sup.store.enqueue_prompt(id, &req).unwrap();
        let p = self.sup.store.pop_next_queued_prompt(id).unwrap().unwrap();
        self.sup.store.finish_queued_prompt(p.id, "failed").unwrap();
    }

    /// Pauses the session's queue as if the user clicked Stop.
    fn stop_turn(&self, id: &str) {
        let req = serde_json::from_value(json!({"prompt": "build it"})).unwrap();
        self.sup.store.enqueue_prompt(id, &req).unwrap();
        let p = self.sup.store.pop_next_queued_prompt(id).unwrap().unwrap();
        self.sup
            .store
            .mark_interrupt(id, "stopping", Some(p.id))
            .unwrap();
        self.sup.store.finish_queued_prompt(p.id, "failed").unwrap();
    }

    /// Makes the session idle since an hour ago.
    fn idle(&self, id: &str) {
        self.sup
            .store
            .update_status(id, SessionStatus::Idle, None)
            .unwrap();
        self.sup
            .store
            .touch_session_activity(id, unix_now() - 3600)
            .unwrap();
    }

    fn director_messages(&self, id: &str) -> Vec<String> {
        let all = self.sup.store.list_chat_messages(id).unwrap();
        all.into_iter()
            .filter(|m| m.role == "director")
            .map(|m| m.content)
            .collect()
    }

    /// The prompts the driver ran for `id`, once there are `n`, waiting up to 3 s.
    fn prompts(&self, id: &str, n: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let got: Vec<String> = self
                .driver
                .prompts
                .lock()
                .unwrap()
                .iter()
                .filter(|(s, _)| s == id)
                .map(|(_, p)| p.clone())
                .collect();
            if got.len() >= n || Instant::now() > deadline {
                return got;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until the session's turn ended and its queue is paused again.
    fn settle(&self, id: &str) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while (self.sup.turn_active(id) || self.sup.store.paused_prompt(id).unwrap().is_none())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn learning_mode_never_acts() {
    for mode in ["off", "learning"] {
        let env = Env::new(mode);
        let paused = env.session(SessionRole::Worker);
        env.pause(&paused);
        let idle = env.session(SessionRole::Guard);
        env.idle(&idle);
        assert!(act::tick(&env.sup, unix_now()).is_empty(), "{mode}");
        assert!(env.director_messages(&paused).is_empty());
        assert!(env.director_messages(&idle).is_empty());
        assert!(
            env.sup.store.paused_prompt(&paused).unwrap().is_some(),
            "queue stays paused"
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(env.driver.prompts.lock().unwrap().is_empty(), "{mode}");
    }
}

#[test]
fn autonomous_nudges_paused_worker_with_attribution() {
    let env = Env::new("autonomous");
    let mut rec = Recorder::new(env.sup.store.clone(), env.sup.events.clone());
    let (_, _, mut rx) = env.sup.events.subscribe(None, None);
    let worker = env.session(SessionRole::Worker);
    env.pause(&worker);
    let guard = env.session(SessionRole::Guard);
    env.idle(&guard);

    let mut done = act::tick(&env.sup, unix_now());
    done.sort_by(|a, b| a.action.cmp(&b.action));
    let kinds: Vec<(&str, &str)> = done
        .iter()
        .map(|a| (a.session_id.as_str(), a.action.as_str()))
        .collect();
    assert_eq!(
        kinds,
        vec![(worker.as_str(), "continue"), (guard.as_str(), "nudge")]
    );

    // The paused worker runs "continue" in the same CLI session (M6-R2).
    assert_eq!(env.prompts(&worker, 1), vec!["continue".to_string()]);
    let nudge = env.prompts(&guard, 1);
    assert_eq!(nudge.len(), 1);
    assert!(nudge[0].contains("Director"), "{nudge:?}");

    // A director chat message in each session.
    assert_eq!(env.director_messages(&worker).len(), 1);
    assert_eq!(env.director_messages(&guard).len(), 1);

    // A director_action event for each.
    let mut events = Vec::new();
    while let Ok((_, text)) = rx.try_recv() {
        let v: Value = serde_json::from_str(&text).unwrap();
        if v["type"] == "director_action" {
            events.push(v);
        }
    }
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(
        events
            .iter()
            .any(|e| e["session_id"] == worker.as_str() && e["action"] == "continue")
    );

    // An activity row for each.
    rec.pump();
    let rows = activity::list(
        &env.sup.store,
        &Filter {
            r#type: Some("director_action".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows.iter().all(|r| r.summary.starts_with("Director")),
        "{rows:?}"
    );
}

#[test]
fn never_targets_queen_or_pending_approval() {
    let env = Env::new("autonomous");
    let queen = env.session(SessionRole::Queen);
    env.pause(&queen);
    let idle_queen = env.session(SessionRole::Queen);
    env.idle(&idle_queen);
    // A paused worker and an idle guard that each wait on the user.
    let asking = env.session(SessionRole::Worker);
    env.pause(&asking);
    let question = env.session(SessionRole::Guard);
    env.idle(&question);
    for (id, cat) in [(&asking, "shell"), (&question, "question")] {
        env.db.execute(
            "INSERT INTO approvals (id, session_id, turn, tool, category, input_json, status, created_at)
             VALUES (?1, ?2, 1, 'Bash', ?3, '{}', 'pending', 0)",
            rusqlite::params![format!("a-{id}"), id, cat],
        ).unwrap();
    }
    // An idle chat session is no worker or guard: only a paused queue counts.
    let chat = env.session(SessionRole::Chat);
    env.idle(&chat);

    assert!(act::tick(&env.sup, unix_now()).is_empty());
    for id in [&queen, &idle_queen, &asking, &question, &chat] {
        assert!(env.director_messages(id).is_empty());
    }
    let status: String = env
        .db
        .query_row(
            "SELECT status FROM approvals WHERE session_id = ?1",
            [&asking],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "pending", "the Director never answers an approval");
}

#[test]
fn rate_limit_per_session() {
    let env = Env::new("autonomous");
    let w = env.session(SessionRole::Worker);
    env.pause(&w);
    let now = unix_now();
    assert_eq!(act::tick(&env.sup, now).len(), 1);
    env.prompts(&w, 1);
    env.settle(&w);
    // The continue failed and paused the queue again: too soon to act.
    assert!(act::tick(&env.sup, now + 60).is_empty());
    assert!(act::tick(&env.sup, now + RATE_LIMIT_SECS - 10).is_empty());
    assert_eq!(act::tick(&env.sup, now + RATE_LIMIT_SECS + 10).len(), 1);
    assert_eq!(env.prompts(&w, 2).len(), 2);
    assert_eq!(env.director_messages(&w).len(), 2);

    // An idle guard is nudged once per idle stretch, not every half hour.
    let g = env.session(SessionRole::Guard);
    env.idle(&g);
    assert_eq!(
        act::tick(&env.sup, now)
            .iter()
            .filter(|a| a.session_id == g)
            .count(),
        1
    );
    env.prompts(&g, 1);
    env.settle(&g);
    env.sup
        .store
        .resume_queue(&g, &hived::chat::ResumeAction::Cancel)
        .unwrap();
    env.idle(&g);
    let later = now + RATE_LIMIT_SECS + STALL_SECS + 10;
    assert!(act::tick(&env.sup, later).iter().all(|a| a.session_id != g));
}

async fn http(addr: std::net::SocketAddr, method: &str, path: &str, body: &str) -> u16 {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    out.split(' ').nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn rule_tick_no_longer_restarts_sessions() {
    let env = Env::new("autonomous");
    let rule = env
        .sup
        .store
        .create_director_rule(&CreateDirectorRule {
            pattern: "boom".into(),
            answer: "go on".into(),
            approved: true,
        })
        .unwrap();
    let w = env.session(SessionRole::Worker);
    env.sup
        .store
        .update_status(&w, SessionStatus::Failed, Some("boom"))
        .unwrap();

    let addr = serve(env.sup.clone()).await;
    let rule_body = r#"{"pattern":"x","answer":"y"}"#;
    for (method, path, body) in [
        ("POST", "/api/director/tick", ""),
        ("GET", "/api/director/rules", ""),
        ("POST", "/api/director/rules", rule_body),
        (
            "DELETE",
            &format!("/api/director/rules/{}", rule.id) as &str,
            "",
        ),
        (
            "POST",
            &format!("/api/director/rules/{}/approve", rule.id),
            "",
        ),
    ] {
        assert_eq!(http(addr, method, path, body).await, 410, "{method} {path}");
    }
    let sup = env.sup.clone();
    let acted = tokio::task::spawn_blocking(move || act::tick(&sup, unix_now()))
        .await
        .unwrap();
    assert!(acted.is_empty());
    let s = env.sup.store.get_session(&w).unwrap().unwrap();
    assert_eq!((s.status, s.restart_count), (SessionStatus::Failed, 0));
}

#[test]
fn never_continues_user_stopped_turn() {
    let env = Env::new("autonomous");
    let worker = env.session(SessionRole::Worker);
    env.stop_turn(&worker);
    let chat = env.session(SessionRole::Chat);
    env.stop_turn(&chat);

    assert!(act::tick(&env.sup, unix_now()).is_empty());
    for id in [&worker, &chat] {
        assert!(env.director_messages(id).is_empty());
        assert_eq!(
            env.sup.store.paused_prompt(id).unwrap().map(|p| p.status),
            Some("stopped".into())
        );
    }
}

#[test]
fn never_targets_open_hive_question() {
    let env = Env::new("autonomous");
    let project = format!("q-{}", uuid::Uuid::new_v4());
    let paused_w = env.session_in(&project, Some("s1"), SessionRole::Worker);
    env.pause(&paused_w);
    let idle_g = env.session_in(&project, Some("s2"), SessionRole::Guard);
    env.idle(&idle_g);
    let free_w = env.session_in(&project, Some("s3"), SessionRole::Worker);
    env.pause(&free_w);

    let q_path = |slice: &str| {
        let dir = hive_core::hive_home()
            .join("state")
            .join(hive_core::slug(&project))
            .join("slices")
            .join(hive_core::slug(slice));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("question.md")
    };
    let q1 = q_path("s1");
    let q2 = q_path("s2");
    std::fs::write(&q1, "Option A or B?").unwrap();
    std::fs::write(&q2, "Need founder decision").unwrap();

    let acted = act::tick(&env.sup, unix_now());
    let ids: Vec<&str> = acted.iter().map(|a| a.session_id.as_str()).collect();
    assert_eq!(ids, vec![free_w.as_str()]);
    assert!(env.director_messages(&paused_w).is_empty());
    assert!(env.director_messages(&idle_g).is_empty());

    // Once the question is answered (removed), the Director may act.
    std::fs::remove_file(&q1).unwrap();
    std::fs::remove_file(&q2).unwrap();
    let after = act::tick(&env.sup, unix_now());
    assert!(after.iter().any(|a| a.session_id == paused_w));
    assert!(after.iter().any(|a| a.session_id == idle_g));
}

#[test]
fn waits_while_turn_is_active() {
    use std::sync::mpsc;

    struct Blocking {
        started: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl ChatDriver for Blocking {
        fn run_turn(
            &self,
            _session: &Session,
            _prompt: &str,
            _cli: &str,
            _opts: &TurnOpts,
            _emit: &mut dyn FnMut(TurnPiece),
        ) -> TurnOutput {
            let _ = self.started.send(());
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3));
            TurnOutput {
                assistant_text: "done".into(),
                native_session_id: None,
                exit_code: 0,
            }
        }
    }

    let env = Env::new("autonomous");
    let (tx_start, rx_start) = mpsc::channel();
    let (tx_rel, rx_rel) = mpsc::channel();
    let blocking = Arc::new(Blocking {
        started: tx_start,
        release: Mutex::new(rx_rel),
    });
    let sup = Arc::new(
        Supervisor::new(
            env.sup.store.clone(),
            Arc::new(FakeRuntime::default()),
            RestartPolicy::default(),
        )
        .with_chat_driver(blocking),
    );
    let w = sup
        .start_session(StartSessionRequest {
            project: "demo".into(),
            slice: Some("active".into()),
            role: SessionRole::Worker,
            worktree: String::new(),
            command: Vec::new(),
            env: Default::default(),
            cli: Some("claude".into()),
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap()
        .id;
    let req = serde_json::from_value(json!({"prompt": "work"})).unwrap();
    let (_, started) = sup.submit_prompt(&w, &req).unwrap();
    assert!(started);
    let bg = sup.clone();
    let wid = w.clone();
    let handle = std::thread::spawn(move || bg.drain_session_queue(&wid));
    rx_start.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(sup.turn_active(&w));

    // Simulate the teardown window after finish_queued_prompt("failed") while turn_active is still true.
    let failed_req = serde_json::from_value(json!({"prompt": "prev"})).unwrap();
    let q = sup.store.enqueue_prompt(&w, &failed_req).unwrap();
    env.db
        .execute(
            "UPDATE prompt_queue SET status = 'failed' WHERE id = ?1",
            [q.id],
        )
        .unwrap();

    assert!(act::tick(&sup, unix_now()).is_empty());
    assert!(env.director_messages(&w).is_empty());

    let _ = tx_rel.send(());
    let _ = handle.join().unwrap();
}

#[test]
fn director_prompts_excluded_from_scans() {
    let env = Env::new("autonomous");
    let worker = env.session(SessionRole::Worker);
    env.pause(&worker);
    let guard = env.session(SessionRole::Guard);
    env.idle(&guard);

    assert_eq!(act::tick(&env.sup, unix_now()).len(), 2);
    assert_eq!(env.prompts(&worker, 1), vec!["continue".to_string()]);
    assert_eq!(env.prompts(&guard, 1).len(), 1);
    env.settle(&worker);
    env.settle(&guard);

    // Every user-role chat message created by the Director must be marked in director_loop_prompts
    // so director::scan::new_messages skips it.
    let total: i64 = env
        .db
        .query_row(
            "SELECT COUNT(*) FROM chat_messages
             WHERE session_id IN (?1, ?2) AND role = 'user' AND kind = 'user'",
            rusqlite::params![&worker, &guard],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(total, 2, "both prompts wrote chat_messages");

    let unexcluded: i64 = env
        .db
        .query_row(
            "SELECT COUNT(*) FROM chat_messages m
             WHERE m.session_id IN (?1, ?2) AND m.role = 'user' AND m.kind = 'user'
               AND NOT EXISTS (
                 SELECT 1 FROM director_loop_prompts p
                 WHERE p.prompt_id = json_extract(m.meta_json, '$.prompt_id'))",
            rusqlite::params![&worker, &guard],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unexcluded, 0, "Director prompts must be skipped by scans");
}

#[test]
fn autonomous_continues_paused_chat_session() {
    let env = Env::new("autonomous");
    let mut rec = Recorder::new(env.sup.store.clone(), env.sup.events.clone());
    let chat = env.session_in("demo", None, SessionRole::Chat);
    env.pause(&chat);

    let done = act::tick(&env.sup, unix_now());
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].session_id, chat);
    assert_eq!(done[0].action, "continue");
    assert_eq!(env.prompts(&chat, 1), vec!["continue".to_string()]);
    assert_eq!(env.director_messages(&chat).len(), 1);

    rec.pump();
    let rows = activity::list(
        &env.sup.store,
        &Filter {
            r#type: Some("director_action".into()),
            session_id: Some(chat),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
}

/// One Director tick after the rate limit has passed; waits for the turn it starts.
fn late_tick(sup: &Arc<Supervisor>, id: &str) -> usize {
    let n = act::tick(sup, unix_now() + RATE_LIMIT_SECS + 10).len();
    let deadline = Instant::now() + Duration::from_secs(3);
    while (sup.turn_active(id) || sup.store.has_runnable_prompt(id).unwrap())
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    n
}

/// How many of `n` late ticks acted.
fn late_ticks(env: &Env, id: &str, n: usize) -> usize {
    (0..n).map(|_| late_tick(&env.sup, id)).sum()
}

/// The Director's own Inbox items.
fn director_items(sup: &Supervisor) -> Vec<InboxItem> {
    let inbox = Inbox::new(sup.store.clone(), sup.events.clone());
    let mut all = inbox.list(None, None).unwrap();
    all.retain(|i| i.source == "director");
    all
}

/// Fails a prompt that a loop sent: the user did not write it.
fn fail_loop_prompt(env: &Env, id: &str) {
    let req = serde_json::from_value(json!({"prompt": "loop work"})).unwrap();
    let q = env.sup.store.enqueue_prompt(id, &req).unwrap();
    env.db
        .execute("INSERT INTO director_loop_prompts VALUES (?1)", [q.id])
        .unwrap();
    env.sup.store.finish_queued_prompt(q.id, "failed").unwrap();
}

#[test]
fn stops_after_three_failed_continues_with_one_inbox_item() {
    let env = Env::new("autonomous");
    let w = env.session(SessionRole::Worker);
    env.pause(&w);
    assert_eq!(late_ticks(&env, &w, act::MAX_CONTINUES as usize), 3);
    assert!(director_items(&env.sup).is_empty(), "not before the limit");

    // The item comes at once, without waiting for the rate limit.
    assert!(act::tick(&env.sup, unix_now()).is_empty());
    assert_eq!(late_ticks(&env, &w, 3), 0);
    assert_eq!(env.prompts(&w, 3), vec!["continue"; 3]);
    let items = director_items(&env.sup);
    assert_eq!(items.len(), 1, "{items:?}");
    let i = &items[0];
    assert_eq!((i.kind.as_str(), i.status.as_str()), ("failure", "open"));
    assert_eq!(i.session_id.as_deref(), Some(w.as_str()));
    assert_eq!(i.project.as_deref(), Some("demo"));
    assert!(i.title.contains("Worker"), "{i:?}");
    for part in ["3 times", "crashed", "You decide"] {
        assert!(i.body.contains(part), "{part}: {i:?}");
    }

    // A dismissed item does not come back, and another session has its own count.
    let inbox = Inbox::new(env.sup.store.clone(), env.sup.events.clone());
    inbox.dismiss(i.id).unwrap().unwrap();
    let other = env.session(SessionRole::Guard);
    env.pause(&other);
    assert_eq!(late_tick(&env.sup, &other), 1);
    assert_eq!(director_items(&env.sup).len(), 1);
}

#[test]
fn a_good_turn_resets_the_continue_count() {
    let env = Env::new("autonomous");
    let w = env.session(SessionRole::Worker);
    env.pause(&w);
    assert_eq!(late_ticks(&env, &w, 2), 2);
    env.driver.ok.store(true, Ordering::SeqCst);
    assert_eq!(late_tick(&env.sup, &w), 1);
    assert!(env.sup.store.paused_prompt(&w).unwrap().is_none());

    env.driver.ok.store(false, Ordering::SeqCst);
    fail_loop_prompt(&env, &w);
    assert_eq!(late_ticks(&env, &w, 5), 3);
    // A failure of a loop's prompt is no message of the user: no reset.
    env.sup
        .store
        .resume_queue(&w, &hived::chat::ResumeAction::Cancel)
        .unwrap();
    fail_loop_prompt(&env, &w);
    assert_eq!(late_ticks(&env, &w, 2), 0);
    assert_eq!(director_items(&env.sup).len(), 1);
}

#[test]
fn a_user_message_resets_the_continue_count() {
    let env = Env::new("autonomous");
    let w = env.session(SessionRole::Worker);
    env.pause(&w);
    assert_eq!(late_ticks(&env, &w, 4), 3);

    // It waits behind the pause, but the user has sent it.
    let req = serde_json::from_value(json!({"prompt": "try the other way"})).unwrap();
    env.sup.store.enqueue_prompt(&w, &req).unwrap();
    assert_eq!(late_ticks(&env, &w, 5), 3);
    assert_eq!(director_items(&env.sup).len(), 2);

    // The user edits the Director's failed "continue": that is a message too.
    let prompt = "use the backup".to_string();
    env.sup
        .store
        .resume_queue(&w, &hived::chat::ResumeAction::Edit { prompt })
        .unwrap();
    env.sup.kick_queue(&w);
    env.prompts(&w, 7);
    env.settle(&w);
    assert_eq!(late_ticks(&env, &w, 5), 3);
    assert_eq!(director_items(&env.sup).len(), 3);
}

#[test]
fn continue_count_survives_a_restart() {
    let env = Env::new("autonomous");
    let w = env.session(SessionRole::Worker);
    env.pause(&w);
    assert_eq!(late_ticks(&env, &w, 2), 2);

    let sup = Supervisor::new(
        Arc::new(Store::open(&env._path).unwrap()),
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    )
    .with_chat_driver(env.driver.clone());
    let sup = Arc::new(sup);
    assert_eq!((0..4).map(|_| late_tick(&sup, &w)).sum::<usize>(), 1);
    assert_eq!(env.prompts(&w, 3).len(), 3);
    assert_eq!(director_items(&sup).len(), 1);
}

#[test]
fn triggers_at_the_same_time_cannot_pass_the_limit() {
    let env = Env::new("autonomous");
    let w = env.session(SessionRole::Worker);
    env.pause(&w);
    assert_eq!(late_ticks(&env, &w, 2), 2);

    let race = || {
        let gate = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (sup, gate) = (env.sup.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    act::tick(&sup, unix_now() + RATE_LIMIT_SECS + 10).len()
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .sum::<usize>()
    };
    assert_eq!(race(), 1);
    env.prompts(&w, 3);
    env.settle(&w);
    assert_eq!(race(), 0);
    assert_eq!(env.prompts(&w, 3).len(), 3);
    assert_eq!(env.director_messages(&w).len(), 3);
    assert_eq!(director_items(&env.sup).len(), 1);
}

#[test]
fn never_nudges_while_a_prompt_waits_runs_or_holds_the_queue() {
    let env = Env::new("autonomous");
    let w = env.session(SessionRole::Worker);
    env.pause(&w);
    env.idle(&w);
    for status in ["queued", "running", "stopping", "steering", "stopped"] {
        env.db
            .execute("UPDATE prompt_queue SET status = ?1", [status])
            .unwrap();
        assert!(act::tick(&env.sup, unix_now()).is_empty(), "{status}");
    }
    env.db
        .execute("UPDATE prompt_queue SET status = 'done'", [])
        .unwrap();
    assert_eq!(act::tick(&env.sup, unix_now()).len(), 1);
}

#[test]
fn triggers_at_the_same_time_send_one_nudge() {
    let env = Env::new("autonomous");
    env.driver.ok.store(true, Ordering::SeqCst);
    let w = env.session(SessionRole::Worker);
    env.idle(&w);
    let gate = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let (sup, gate) = (env.sup.clone(), gate.clone());
            std::thread::spawn(move || {
                gate.wait();
                act::tick(&sup, unix_now()).len()
            })
        })
        .collect();
    let sent: usize = threads.into_iter().map(|t| t.join().unwrap()).sum();
    assert_eq!(sent, 1);
    assert_eq!(env.director_messages(&w).len(), 1);
}

#[test]
fn never_continues_a_usage_pause() {
    let env = Env::new("autonomous");
    for status in ["usage", "usage_fallback"] {
        let w = env.session(SessionRole::Worker);
        env.pause(&w);
        env.db
            .execute(
                "UPDATE prompt_queue SET status = ?1 WHERE status = 'failed'",
                [status],
            )
            .unwrap();
        assert_eq!(late_ticks(&env, &w, 4), 0, "{status}");
        assert!(env.director_messages(&w).is_empty());
        let held = env.sup.store.paused_prompt(&w).unwrap().unwrap();
        assert_eq!(held.status, status);
    }
    assert!(director_items(&env.sup).is_empty());
}

#[test]
fn a_sign_in_failure_stops_at_the_limit_with_its_error() {
    let env = Env::new("autonomous");
    let error = format!("{}\nNot logged in · Please run /login", "log ".repeat(500));
    *env.driver.text.lock().unwrap() = error;
    let w = env.session(SessionRole::Worker);
    env.pause(&w);
    assert_eq!(late_ticks(&env, &w, 5), 3);
    let items = director_items(&env.sup);
    assert_eq!(items.len(), 1);
    let body = &items[0].body;
    assert!(
        body.ends_with("Not logged in · Please run /login"),
        "{body}"
    );
    assert!(body.chars().count() < 600, "the error is short: {body}");
}

type StartHook = Box<dyn FnMut(&ContainerSpec) -> Result<(), String> + Send>;

struct HookRuntime {
    on_start: Mutex<StartHook>,
}

impl ContainerRuntime for HookRuntime {
    fn runtime_name(&self) -> &'static str {
        "hook"
    }
    fn start_container(&self, spec: &ContainerSpec) -> Result<(), String> {
        (self.on_start.lock().unwrap())(spec)
    }
    fn is_alive(&self, _container: &str) -> Result<bool, String> {
        Ok(true)
    }
    fn stop_and_delete(&self, _container: &str) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn a_wake_failure_pauses_and_counts_toward_the_limit() {
    let env = Env::new("autonomous");
    let fail = Arc::new(AtomicBool::new(false));
    let flag = fail.clone();
    let rt = Arc::new(HookRuntime {
        on_start: Mutex::new(Box::new(move |_| {
            if flag.load(Ordering::SeqCst) {
                Err("container pool full".into())
            } else {
                Ok(())
            }
        })),
    });
    let sup = Arc::new(
        Supervisor::new(env.sup.store.clone(), rt, RestartPolicy::default())
            .with_chat_driver(env.driver.clone()),
    );
    let w = sup
        .start_session(StartSessionRequest {
            project: "demo".into(),
            slice: Some("sleepy".into()),
            role: SessionRole::Worker,
            worktree: String::new(),
            command: Vec::new(),
            env: Default::default(),
            cli: Some("claude".into()),
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap()
        .id;
    let req = serde_json::from_value(json!({"prompt": "build it"})).unwrap();
    sup.store.enqueue_prompt(&w, &req).unwrap();
    let p = sup.store.pop_next_queued_prompt(&w).unwrap().unwrap();
    sup.store.finish_queued_prompt(p.id, "failed").unwrap();
    sup.store
        .update_status(&w, SessionStatus::Sleeping, Some("idle"))
        .unwrap();
    fail.store(true, Ordering::SeqCst);

    // Each failed wake leaves the queue paused (never stranded queued) and counts toward the cap.
    for attempt in 0..act::MAX_CONTINUES {
        let now = unix_now() + (attempt + 1) * (RATE_LIMIT_SECS + 10);
        assert!(act::tick(&sup, now).is_empty());
        let paused = sup
            .store
            .paused_prompt(&w)
            .unwrap()
            .expect("queue stays paused after wake failure");
        assert_eq!(paused.status, "failed");
        assert!(
            sup.store.list_queued_prompts(&w).unwrap().is_empty(),
            "no stranded queued prompt"
        );
    }

    // After 3 failed tries the Director stops and posts one Inbox item with the wake error.
    let after = unix_now() + (act::MAX_CONTINUES + 2) * (RATE_LIMIT_SECS + 10);
    assert!(act::tick(&sup, after).is_empty());
    let items = director_items(&sup);
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(items[0].body.contains("3 times"), "{items:?}");
    assert!(items[0].body.contains("container pool full"), "{items:?}");
}

#[tokio::test]
async fn forked_chat_starts_with_zero_continues() {
    let env = Env::new("autonomous");
    let parent = env.session_in("demo", None, SessionRole::Chat);
    env.pause(&parent);
    assert_eq!(late_ticks(&env, &parent, act::MAX_CONTINUES as usize), 3);
    let last_msg_id = env
        .sup
        .store
        .list_chat_messages(&parent)
        .unwrap()
        .last()
        .unwrap()
        .id;

    let addr = serve(env.sup.clone()).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body = json!({"message_id": last_msg_id, "mode": "shared"}).to_string();
    let req = format!(
        "POST /api/sessions/{parent}/fork HTTP/1.1\r\nHost: localhost\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).await.unwrap();
    let (_, json_body) = resp.split_once("\r\n\r\n").unwrap();
    let v: Value = serde_json::from_str(json_body).unwrap();
    let child = v["session"]["id"].as_str().unwrap().to_string();

    // A loop prompt failing in the forked session must not inherit the parent's continue cap.
    fail_loop_prompt(&env, &child);
    let sup = env.sup.clone();
    let child_id = child.clone();
    let acted = tokio::task::spawn_blocking(move || late_tick(&sup, &child_id))
        .await
        .unwrap();
    assert_eq!(acted, 1, "forked chat must start with 0 continues");
    assert!(
        director_items(&env.sup)
            .into_iter()
            .all(|i| i.session_id.as_deref() != Some(child.as_str())),
        "no premature give-up item on forked chat"
    );
}

#[test]
fn tick_rechecks_mode_and_session_status_atomically() {
    // Part 1: mid-tick archive and pending approval are respected while Autonomous stays on.
    let env = Env::new("autonomous");
    let db_path = env._path.clone();
    let archived_target = Arc::new(Mutex::new(String::new()));
    let approval_target = Arc::new(Mutex::new(String::new()));
    let a1 = archived_target.clone();
    let a2 = approval_target.clone();
    let armed = Arc::new(AtomicBool::new(false));
    let armed_flag = armed.clone();
    let rt = Arc::new(HookRuntime {
        on_start: Mutex::new(Box::new(move |_| {
            if armed_flag.swap(false, Ordering::SeqCst) {
                let conn = rusqlite::Connection::open(&db_path).unwrap();
                let s_arch = a1.lock().unwrap().clone();
                let s_appr = a2.lock().unwrap().clone();
                conn.execute(
                    "UPDATE sessions SET status = 'archived' WHERE id = ?1",
                    [&s_arch],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO approvals (id, session_id, turn, tool, category, input_json, status, created_at)
                     VALUES ('mid-tick-a', ?1, 1, 'Bash', 'shell', '{}', 'pending', 0)",
                    [&s_appr],
                )
                .unwrap();
            }
            Ok(())
        })),
    });
    let sup = Arc::new(
        Supervisor::new(env.sup.store.clone(), rt, RestartPolicy::default())
            .with_chat_driver(env.driver.clone()),
    );
    let make_worker = |sup: &Supervisor, slice: &str| {
        let id = sup
            .start_session(StartSessionRequest {
                project: "demo".into(),
                slice: Some(slice.into()),
                role: SessionRole::Worker,
                worktree: String::new(),
                command: Vec::new(),
                env: Default::default(),
                cli: Some("claude".into()),
                model: None,
                effort: None,
                permission_mode: None,
            })
            .unwrap()
            .id;
        let req = serde_json::from_value(json!({"prompt": "work"})).unwrap();
        sup.store.enqueue_prompt(&id, &req).unwrap();
        let p = sup.store.pop_next_queued_prompt(&id).unwrap().unwrap();
        sup.store.finish_queued_prompt(p.id, "failed").unwrap();
        id
    };
    let s1 = make_worker(&sup, "first");
    let s_arch = make_worker(&sup, "archived");
    let s_appr = make_worker(&sup, "approval");
    let s_ok = make_worker(&sup, "still-ok");
    sup.store
        .update_status(&s1, SessionStatus::Sleeping, Some("idle"))
        .unwrap();
    sup.store
        .touch_session_activity(&s1, unix_now() + 100)
        .unwrap();
    *archived_target.lock().unwrap() = s_arch.clone();
    *approval_target.lock().unwrap() = s_appr.clone();
    armed.store(true, Ordering::SeqCst);

    let acted = act::tick(&sup, unix_now());
    let ids: Vec<&str> = acted.iter().map(|a| a.session_id.as_str()).collect();
    assert_eq!(
        ids,
        vec![s1.as_str(), s_ok.as_str()],
        "s1 and s_ok run; archived and pending-approval sessions are skipped"
    );
    assert_eq!(
        sup.store.get_session(&s_arch).unwrap().unwrap().status,
        SessionStatus::Archived
    );
    assert!(env.director_messages(&s_arch).is_empty());
    assert!(env.director_messages(&s_appr).is_empty());

    // Part 2: turning Autonomous mode off mid-tick stops later sessions in the same tick.
    let env2 = Env::new("autonomous");
    let db_path2 = env2._path.clone();
    let armed2 = Arc::new(AtomicBool::new(false));
    let armed2_flag = armed2.clone();
    let rt2 = Arc::new(HookRuntime {
        on_start: Mutex::new(Box::new(move |_| {
            if armed2_flag.swap(false, Ordering::SeqCst) {
                let conn = rusqlite::Connection::open(&db_path2).unwrap();
                conn.execute(
                    "UPDATE director_state SET config_json = '{\"mode\":\"learning\"}' WHERE id = 1",
                    [],
                )
                .unwrap();
            }
            Ok(())
        })),
    });
    let sup2 = Arc::new(
        Supervisor::new(env2.sup.store.clone(), rt2, RestartPolicy::default())
            .with_chat_driver(env2.driver.clone()),
    );
    let m1 = make_worker(&sup2, "first-mode");
    let m2 = make_worker(&sup2, "after-mode-off");
    sup2.store
        .update_status(&m1, SessionStatus::Sleeping, Some("idle"))
        .unwrap();
    sup2.store
        .touch_session_activity(&m1, unix_now() + 100)
        .unwrap();
    armed2.store(true, Ordering::SeqCst);

    let acted2 = act::tick(&sup2, unix_now());
    let ids2: Vec<&str> = acted2.iter().map(|a| a.session_id.as_str()).collect();
    assert_eq!(
        ids2,
        vec![m1.as_str()],
        "sessions after Autonomous is turned off mid-tick must not run"
    );
    assert!(env2.director_messages(&m2).is_empty());
}
