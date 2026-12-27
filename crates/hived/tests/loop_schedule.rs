//! M6 S7d: loop triggers, retries with backoff, daily caps, auto-pause and edit.

use chrono::TimeZone;
use hived::events::EventHub;
use hived::incus::FakeRuntime;
use hived::loops::schedule::{local_day_start, next_run_at, retry_backoff};
use hived::loops::{GlobalLoop, LoopRunner, LoopScheduler, LoopSpec, NEVER, RunControl, Trigger};
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Returns the scripted exit codes in order, then 0.
#[derive(Default)]
struct ScriptedRunner {
    codes: Mutex<VecDeque<i32>>,
}

impl ScriptedRunner {
    fn new(codes: &[i32]) -> Arc<Self> {
        Arc::new(Self {
            codes: Mutex::new(codes.iter().copied().collect()),
        })
    }
}

impl LoopRunner for ScriptedRunner {
    fn execute(&self, _item: &GlobalLoop, _ctl: &RunControl) -> (i32, String) {
        let code = self.codes.lock().unwrap().pop_front().unwrap_or(0);
        (code, format!("exit {code}"))
    }
}

fn spec(v: Value) -> LoopSpec {
    serde_json::from_value(v).unwrap()
}

fn setup(codes: &[i32], v: Value) -> (Arc<Store>, LoopScheduler, GlobalLoop) {
    let store = Arc::new(Store::memory().unwrap());
    let sched = LoopScheduler::new(store.clone(), ScriptedRunner::new(codes), "m1");
    let mut v = v;
    v["name"] = json!("t");
    v["machine"] = json!("m1");
    v["cli"] = json!("shell");
    v["prompt_or_cmd"] = json!("x");
    let item = store.create_loop_spec(&spec(v)).unwrap();
    (store, sched, item)
}

fn statuses(store: &Store, id: &str) -> Vec<(String, u32)> {
    let mut runs = store.loop_runs(id, 50).unwrap();
    runs.reverse();
    runs.into_iter().map(|r| (r.status, r.attempt)).collect()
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

fn server_sup() -> Arc<Supervisor> {
    Arc::new(Supervisor::with_loop_runner(
        Arc::new(Store::memory().unwrap()),
        Arc::new(FakeRuntime::default()),
        ScriptedRunner::new(&[]),
        RestartPolicy::default(),
    ))
}

#[test]
fn an_old_loop_row_migrates_to_an_interval_trigger() {
    let path = std::env::temp_dir().join(format!("hived-old-loops-{}.db", uuid::Uuid::new_v4()));
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE loops (
               id TEXT PRIMARY KEY, name TEXT NOT NULL, machine TEXT NOT NULL,
               cli TEXT NOT NULL, prompt_or_cmd TEXT NOT NULL, interval_secs INTEGER NOT NULL,
               enabled INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'idle',
               last_run_at INTEGER, next_run_at INTEGER NOT NULL,
               run_count INTEGER NOT NULL DEFAULT 0, last_output TEXT,
               created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
             INSERT INTO loops (id, name, machine, cli, prompt_or_cmd, interval_secs,
               next_run_at, created_at, updated_at)
             VALUES ('old', 'old', 'm1', 'shell', 'true', 300, 10, 1, 1);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let item = store.get_loop("old").unwrap().unwrap();
    assert_eq!(item.trigger, Trigger::Interval { secs: 300 });
    assert_eq!(item.next_run_at, 10);
    assert_eq!(
        (item.max_retries, item.daily_cap, item.pause_after_failures),
        (0, 0, 3)
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_times_loop_stops_after_count_runs_and_a_manual_loop_never_schedules() {
    let (store, sched, item) = setup(
        &[],
        json!({"trigger": {"kind": "times", "secs": 10, "count": 2}}),
    );
    let t0 = item.next_run_at;
    assert_eq!(sched.tick_at(t0).unwrap(), 1);
    assert_eq!(sched.tick_at(t0 + 100).unwrap(), 1);
    assert_eq!(sched.tick_at(t0 + 1000).unwrap(), 0);
    assert_eq!(
        store.get_loop(&item.id).unwrap().unwrap().next_run_at,
        NEVER
    );

    let (_, _, manual) = setup(&[], json!({"trigger": {"kind": "manual"}}));
    assert_eq!(manual.next_run_at, NEVER);
}

#[test]
fn a_failing_run_retries_after_30s_then_2min_each_as_its_own_row() {
    let (store, sched, item) = setup(&[1, 1, 0], json!({"interval_secs": 3600, "max_retries": 2}));
    let t0 = item.next_run_at;
    assert_eq!(sched.tick_at(t0).unwrap(), 1);
    assert_eq!(sched.tick_at(t0 + 29).unwrap(), 0);
    let retry1 = store.get_loop(&item.id).unwrap().unwrap().next_run_at;
    assert!((t0 + 30..t0 + 33).contains(&retry1), "{retry1}");
    assert_eq!(sched.tick_at(retry1).unwrap(), 1);
    let retry2 = store.get_loop(&item.id).unwrap().unwrap().next_run_at;
    // The backoff counts from the end of the run, on the real clock (≈ t0).
    assert!((t0 + 120..t0 + 123).contains(&retry2), "{retry2}");
    assert_eq!(sched.tick_at(retry2).unwrap(), 1);
    assert_eq!(
        statuses(&store, &item.id),
        [("failed".into(), 1), ("failed".into(), 2), ("ok".into(), 3)]
    );
    let after = store.get_loop(&item.id).unwrap().unwrap();
    assert_eq!(after.consecutive_failures, 0);
    assert!(after.next_run_at >= t0 + 3600);
}

#[test]
fn a_daily_cap_counts_retries_and_records_one_skip_per_day() {
    let (store, sched, item) = setup(
        &[1, 0, 0, 0],
        json!({"interval_secs": 60, "max_retries": 1, "daily_cap": 2}),
    );
    let day = local_day_start(item.next_run_at) + 86_400;
    let t = day + 3600;
    assert_eq!(sched.tick_at(t).unwrap(), 1); // fails
    assert_eq!(sched.tick_at(t + 40).unwrap(), 1); // retry passes: cap reached
    for i in 1..5 {
        assert_eq!(sched.tick_at(t + 40 + i * 70).unwrap(), 0);
    }
    assert_eq!(
        statuses(&store, &item.id),
        [
            ("failed".into(), 1),
            ("ok".into(), 2),
            ("skipped_cap".into(), 1)
        ]
    );
    // The next local day runs again.
    assert_eq!(sched.tick_at(day + 86_400 + 3600).unwrap(), 1);
}

#[test]
fn repeated_failed_runs_pause_the_loop_and_resume_clears_the_counter() {
    let (store, sched, item) = setup(
        &[1, 1, 1, 1],
        json!({"interval_secs": 60, "max_retries": 1, "pause_after_failures": 2}),
    );
    let events = EventHub::new();
    let (_, _, mut rx) = events.subscribe(None, None);
    let mut now = item.next_run_at;
    for _ in 0..4 {
        sched.tick_with(now, Some(&events)).unwrap();
        now += 700;
    }
    let paused = store.get_loop(&item.id).unwrap().unwrap();
    assert!(!paused.enabled);
    assert_eq!(paused.status, "paused");
    assert_eq!(paused.consecutive_failures, 2);
    assert!(
        paused
            .paused_reason
            .as_deref()
            .unwrap()
            .contains("2 failed runs")
    );
    assert_eq!(store.loop_runs(&item.id, 50).unwrap().len(), 4);
    let mut seen = Vec::new();
    while let Ok((_, text)) = rx.try_recv() {
        seen.push(serde_json::from_str::<Value>(&text).unwrap());
    }
    assert!(
        seen.iter()
            .any(|e| e["type"] == "loop_paused" && e["loop_id"] == item.id.as_str()),
        "{seen:?}"
    );

    let resumed = store.set_loop_enabled(&item.id, true).unwrap().unwrap();
    assert!(resumed.enabled);
    assert_eq!(resumed.consecutive_failures, 0);
    assert_eq!(resumed.paused_reason, None);
}

#[test]
fn a_resumed_cron_loop_waits_for_its_next_set_time() {
    let cron = json!({"trigger": {"kind": "cron", "expr": "0 3 * * *"}, "max_retries": 1});
    let (store, sched, item) = setup(&[1], cron);
    sched.tick_at(item.next_run_at).unwrap();
    let get = || store.get_loop(&item.id).unwrap().unwrap();
    let retry = get();
    assert_eq!(retry.retry_attempt, 1);
    let resume = || {
        store.set_loop_enabled(&item.id, false).unwrap();
        store.set_loop_enabled(&item.id, true).unwrap().unwrap()
    };
    // A time still to come stays.
    let resumed = resume();
    assert_eq!((resumed.next_run_at, resumed.retry_attempt), (retry.next_run_at, 1));

    // The set time passed two days ago. Without a pause the loop stays due.
    let now = hived::store::unix_now();
    store.skip_loop_run(&item, "schedule", now - 3 * 86_400).unwrap();
    let overdue = get().next_run_at;
    assert!(overdue < now);
    let on = store.set_loop_enabled(&item.id, true).unwrap().unwrap();
    assert_eq!(on.next_run_at, overdue);

    let resumed = resume();
    assert_eq!(sched.tick_at(now).unwrap(), 0);
    assert_eq!(Some(resumed.next_run_at), next_run_at(&item.trigger, now, 1));
    // The run at the set time is a first try, not the old retry.
    assert_eq!(resumed.retry_attempt, 0);
}

#[test]
fn resuming_a_cron_loop_updates_enabled_and_next_run_at_atomically() {
    let path = std::env::temp_dir().join(format!("hived-loop-resume-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let store = Store::open(&path).unwrap();
    let cron = json!({"name": "c", "cli": "shell", "prompt_or_cmd": "true",
        "trigger": {"kind": "cron", "expr": "0 3 * * *"}});
    let item = store.create_loop_spec(&spec(cron)).unwrap();
    let now = hived::store::unix_now();
    store.skip_loop_run(&item, "schedule", now - 3 * 86_400).unwrap();
    store.set_loop_enabled(&item.id, false).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_split_resume BEFORE UPDATE ON loops
             WHEN NEW.enabled = 0 AND NEW.next_run_at != OLD.next_run_at
             BEGIN SELECT RAISE(ABORT, 'split update'); END;",
        )
        .unwrap();
    let resumed = store.set_loop_enabled(&item.id, true).unwrap().unwrap();
    assert!(resumed.enabled);
    assert_eq!(Some(resumed.next_run_at), next_run_at(&item.trigger, now, 1));
    let _ = std::fs::remove_file(&path);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_cron_is_a_400_with_the_parser_message() {
    let addr = serve(server_sup()).await;
    let (code, body) = http(
        addr,
        "POST",
        "/api/loops",
        Some(json!({"name": "c", "cli": "shell", "prompt_or_cmd": "true",
                    "trigger": {"kind": "cron", "expr": "61 * * * *"}})),
    )
    .await;
    assert_eq!(code, 400, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("invalid cron"),
        "{body}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn put_edits_name_target_trigger_and_caps() {
    let addr = serve(server_sup()).await;
    let (code, body) = http(
        addr,
        "POST",
        "/api/loops",
        Some(json!({"name": "a", "cli": "shell", "prompt_or_cmd": "true", "interval_secs": 60})),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    let id = body["loop"]["id"].as_str().unwrap().to_string();

    let (code, body) = http(
        addr,
        "PUT",
        &format!("/api/loops/{id}"),
        Some(json!({"name": "b", "cli": "claude", "prompt_or_cmd": "hi",
                    "trigger": {"kind": "cron", "expr": "*/1 * * * *", "tz": "Europe/Zurich"},
                    "max_retries": 1, "daily_cap": 5, "pause_after_failures": 4,
                    "timeout_secs": 30})),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let l = &body["loop"];
    assert_eq!(l["name"], "b");
    assert_eq!(l["cli"], "claude");
    assert_eq!(l["prompt_or_cmd"], "hi");
    assert_eq!(l["trigger"]["kind"], "cron");
    assert_eq!(l["trigger"]["tz"], "Europe/Zurich");
    assert_eq!(
        (
            &l["max_retries"],
            &l["daily_cap"],
            &l["pause_after_failures"],
            &l["timeout_secs"]
        ),
        (&json!(1), &json!(5), &json!(4), &json!(30))
    );
    assert_eq!(l["next_run_at"].as_i64().unwrap() % 60, 0);

    let (code, body) = http(
        addr,
        "PUT",
        &format!("/api/loops/{id}"),
        Some(json!({"trigger": {"kind": "cron", "expr": "nope"}})),
    )
    .await;
    assert_eq!(code, 400, "{body}");
    let (code, _) = http(
        addr,
        "PUT",
        "/api/loops/missing",
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(code, 404);
}

fn zurich(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
    chrono_tz::Europe::Zurich
        .with_ymd_and_hms(y, mo, d, h, mi, 0)
        .single()
        .unwrap()
        .timestamp()
}

#[test]
fn interval_runs_at_once_then_every_secs() {
    let t = Trigger::Interval { secs: 60 };
    assert_eq!(next_run_at(&t, 1000, 0), Some(1000));
    assert_eq!(next_run_at(&t, 1000, 3), Some(1060));
}

#[test]
fn times_stops_after_count_runs() {
    let t = Trigger::Times { secs: 10, count: 2 };
    assert_eq!(next_run_at(&t, 100, 0), Some(100));
    assert_eq!(next_run_at(&t, 100, 1), Some(110));
    assert_eq!(next_run_at(&t, 100, 2), None);
}

#[test]
fn once_in_the_past_runs_once_now() {
    let t = Trigger::Once { at: 50 };
    assert_eq!(next_run_at(&t, 100, 0), Some(100));
    assert_eq!(next_run_at(&t, 100, 1), None);
    assert_eq!(next_run_at(&Trigger::Once { at: 500 }, 100, 0), Some(500));
}

#[test]
fn manual_never_runs_on_its_own() {
    assert_eq!(next_run_at(&Trigger::Manual, 100, 0), None);
}

#[test]
fn cron_keeps_local_time_across_the_dst_change_in_zurich() {
    let t = Trigger::Cron {
        expr: "0 9 * * *".into(),
        tz: "Europe/Zurich".into(),
    };
    // 2026-03-29: clocks go from 02:00 CET to 03:00 CEST.
    let before = zurich(2026, 3, 28, 9, 0);
    let next = next_run_at(&t, before, 1).unwrap();
    assert_eq!(next, zurich(2026, 3, 29, 9, 0));
    assert_eq!(next - before, 23 * 3600);
}

#[test]
fn cron_every_minute_runs_at_the_next_minute() {
    let t = Trigger::Cron {
        expr: "*/1 * * * *".into(),
        tz: "UTC".into(),
    };
    assert_eq!(next_run_at(&t, 120, 0), Some(180));
    assert_eq!(next_run_at(&t, 150, 0), Some(180));
}

#[test]
fn a_bad_cron_or_tz_fails_with_the_parser_message() {
    let bad = Trigger::Cron {
        expr: "61 * * * *".into(),
        tz: "UTC".into(),
    };
    let err = bad.validate().unwrap_err();
    assert!(err.starts_with("invalid cron"), "{err}");
    let tz = Trigger::Cron {
        expr: "* * * * *".into(),
        tz: "Mars/Base".into(),
    };
    assert!(tz.validate().unwrap_err().contains("time zone"));
}

#[test]
fn retries_back_off_30s_2min_10min() {
    assert_eq!([1, 2, 3, 4].map(retry_backoff), [30, 120, 600, 600]);
}

#[test]
fn a_new_trigger_on_a_loop_that_ran_starts_fresh() {
    let (store, sched, item) = setup(&[], json!({"interval_secs": 60}));
    let t0 = item.next_run_at;
    assert_eq!(sched.tick_at(t0).unwrap(), 1);
    let at = t0 + 86_400;
    let once = store
        .update_loop(
            &item.id,
            &spec(json!({"trigger": {"kind": "once", "at": at}})),
        )
        .unwrap()
        .unwrap();
    assert_eq!(once.next_run_at, at);
    assert_eq!(sched.tick_at(at).unwrap(), 1);
    let done = store.get_loop(&item.id).unwrap().unwrap();
    assert_eq!(done.next_run_at, NEVER);

    let times = store
        .update_loop(
            &item.id,
            &spec(json!({"trigger": {"kind": "times", "secs": 10, "count": 2}})),
        )
        .unwrap()
        .unwrap();
    assert_ne!(times.next_run_at, NEVER);
    let t = times.next_run_at;
    assert_eq!(sched.tick_at(t).unwrap(), 1);
    assert_eq!(sched.tick_at(t + 100).unwrap(), 1);
    assert_eq!(sched.tick_at(t + 1000).unwrap(), 0);
}

#[test]
fn a_huge_interval_is_rejected() {
    for t in [
        json!({"kind": "interval", "secs": i64::MAX}),
        json!({"kind": "times", "secs": i64::MAX, "count": 2}),
    ] {
        let store = Store::memory().unwrap();
        let err = store
            .create_loop_spec(&spec(
                json!({"name": "t", "cli": "shell", "prompt_or_cmd": "x",
                                           "trigger": t}),
            ))
            .unwrap_err();
        assert!(err.contains("trigger"), "{err}");
    }
}

#[test]
fn a_run_under_the_old_trigger_keeps_the_new_triggers_next_run() {
    for (code, status) in [(0, "ok"), (1, "failed")] {
        let (store, _, item) = setup(&[], json!({"interval_secs": 60, "max_retries": 1}));
        let now = item.next_run_at;
        let run = store.begin_loop_run(&item, "schedule", now).unwrap();
        let at = now + 86_400;
        let once = spec(json!({"trigger": {"kind": "once", "at": at}}));
        store.update_loop(&item.id, &once).unwrap().unwrap();
        store.finish_loop_run(&item, run, status, code, "").unwrap();
        let after = store.get_loop(&item.id).unwrap().unwrap();
        assert_eq!(
            (after.next_run_at, after.retry_attempt),
            (at, 0),
            "{status}"
        );
    }
}

#[test]
fn a_skip_before_the_first_run_keeps_a_once_loop_due() {
    let (store, sched, item) = setup(&[], json!({"trigger": {"kind": "once", "at": 50}}));
    let now = item.next_run_at;
    store.skip_loop_run(&item, "schedule", now).unwrap();
    assert_ne!(
        store.get_loop(&item.id).unwrap().unwrap().next_run_at,
        NEVER
    );
    assert_eq!(sched.tick_at(now + 5).unwrap(), 1);

    let day = local_day_start(now) + 86_400;
    let at = day + 3600;
    let (store, sched, item) = setup(
        &[],
        json!({"trigger": {"kind": "once", "at": at}, "daily_cap": 1}),
    );
    let manual = store.begin_loop_run(&item, "manual", at - 10).unwrap();
    store.finish_loop_run(&item, manual, "ok", 0, "").unwrap();
    assert_eq!(sched.tick_at(at).unwrap(), 0);
    assert_ne!(
        store.get_loop(&item.id).unwrap().unwrap().next_run_at,
        NEVER
    );
    assert_eq!(sched.tick_at(day + 86_400 + 60).unwrap(), 1);
}

#[test]
fn a_put_with_the_same_trigger_keeps_the_schedule() {
    let (store, sched, item) = setup(&[], json!({"interval_secs": 60}));
    assert_eq!(sched.tick_at(item.next_run_at).unwrap(), 1);
    let before = store.get_loop(&item.id).unwrap().unwrap();
    let same = spec(json!({"name": "n", "trigger": {"kind": "interval", "secs": 60}}));
    let after = store.update_loop(&item.id, &same).unwrap().unwrap();
    assert_eq!(after.name, "n");
    assert_eq!(after.next_run_at, before.next_run_at);
}

#[test]
fn a_retry_skipped_by_the_cap_still_counts_towards_the_pause() {
    let (store, sched, item) = setup(
        &[1, 1],
        json!({"interval_secs": 60, "max_retries": 1, "daily_cap": 1,
               "pause_after_failures": 1}),
    );
    let day = local_day_start(item.next_run_at) + 86_400;
    assert_eq!(sched.tick_at(day + 3600).unwrap(), 1); // attempt 1 fails
    assert_eq!(sched.tick_at(day + 3700).unwrap(), 0); // the retry hits the cap
    assert_eq!(sched.tick_at(day + 86_400 + 60).unwrap(), 1); // the retry fails
    let after = store.get_loop(&item.id).unwrap().unwrap();
    assert!(!after.enabled, "{:?}", statuses(&store, &item.id));
}

#[test]
fn a_migration_cut_off_before_its_update_finishes_on_the_next_boot() {
    let path = std::env::temp_dir().join(format!("hived-cut-loops-{}.db", uuid::Uuid::new_v4()));
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE loops (
               id TEXT PRIMARY KEY, name TEXT NOT NULL, machine TEXT NOT NULL,
               cli TEXT NOT NULL, prompt_or_cmd TEXT NOT NULL, interval_secs INTEGER NOT NULL,
               enabled INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'idle',
               last_run_at INTEGER, next_run_at INTEGER NOT NULL,
               run_count INTEGER NOT NULL DEFAULT 0, last_output TEXT,
               created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, trigger_json TEXT);
             INSERT INTO loops (id, name, machine, cli, prompt_or_cmd, interval_secs,
               next_run_at, created_at, updated_at)
             VALUES ('old', 'old', 'm1', 'shell', 'true', 300, 10, 1, 1);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let item = store.get_loop("old").unwrap().unwrap();
    assert_eq!(item.trigger, Trigger::Interval { secs: 300 });
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_cron_that_never_fires_is_rejected() {
    let t = Trigger::Cron {
        expr: "0 0 30 2 *".into(),
        tz: "UTC".into(),
    };
    let err = t.validate().unwrap_err();
    assert!(err.starts_with("invalid cron"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_gives_the_next_three_cron_runs_or_a_400() {
    let addr = serve(server_sup()).await;
    let trigger = json!({"kind": "cron", "expr": "0 9 * * 1-5", "tz": "Europe/Zurich"});
    let (code, body) = http(
        addr,
        "POST",
        "/api/loops/preview",
        Some(json!({ "trigger": trigger })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let next: Vec<i64> = serde_json::from_value(body["next"].clone()).unwrap();
    assert_eq!(next.len(), 3, "{body}");
    let now = chrono::Utc::now().timestamp();
    assert!(
        next[0] > now && next[0] < next[1] && next[1] < next[2],
        "{body}"
    );
    for t in next {
        let local = chrono::Utc
            .timestamp_opt(t, 0)
            .unwrap()
            .with_timezone(&chrono_tz::Europe::Zurich);
        assert_eq!(local.format("%H:%M").to_string(), "09:00");
    }
    let bad = json!({"trigger": {"kind": "cron", "expr": "61 * * * *"}});
    let (code, body) = http(addr, "POST", "/api/loops/preview", Some(bad)).await;
    assert_eq!(code, 400, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("invalid cron"),
        "{body}"
    );
}

#[test]
fn preview_of_an_interval_starts_now_and_of_manual_is_empty() {
    use hived::loops::schedule::preview_runs;
    let every = Trigger::Interval { secs: 300 };
    assert_eq!(preview_runs(&every, 1000, 3), vec![1000, 1300, 1600]);
    assert_eq!(preview_runs(&Trigger::Manual, 1000, 3), Vec::<i64>::new());
    let twice = Trigger::Times { secs: 60, count: 2 };
    assert_eq!(preview_runs(&twice, 0, 3), vec![0, 60]);
}
