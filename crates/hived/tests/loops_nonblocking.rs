//! M6 S7c: loops run on their own scheduler, off the supervision tick, with a
//! timeout, cancel and no overlap; a run never blocks the daemon.

use hived::events::Start;
use hived::incus::FakeRuntime;
use hived::loops::{GlobalLoop, LoopRunner, RunControl};
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Blocks for 3 s, or until the run is stopped.
#[derive(Default)]
struct BlockingRunner {
    started: AtomicUsize,
}

impl LoopRunner for BlockingRunner {
    fn execute(&self, _item: &GlobalLoop, ctl: &RunControl) -> (i32, String) {
        self.started.fetch_add(1, Ordering::SeqCst);
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) && ctl.stopped().is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
        (0, "done".into())
    }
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

fn blocking_sup() -> (Arc<Supervisor>, Arc<BlockingRunner>) {
    let runner = Arc::new(BlockingRunner::default());
    let sup = Supervisor::with_loop_runner(
        Arc::new(Store::memory().unwrap()),
        Arc::new(FakeRuntime::default()),
        runner.clone(),
        RestartPolicy::default(),
    );
    (Arc::new(sup), runner)
}

async fn create(addr: std::net::SocketAddr, cli: &str, cmd: &str, timeout: Option<i64>) -> String {
    let (code, body) = http(
        addr,
        "POST",
        "/api/loops",
        Some(json!({"name": "t", "cli": cli, "prompt_or_cmd": cmd,
                    "interval_secs": 3600, "timeout_secs": timeout})),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    body["loop"]["id"].as_str().unwrap().to_string()
}

async fn runs(addr: std::net::SocketAddr, id: &str) -> Vec<Value> {
    let (_, body) = http(addr, "GET", &format!("/api/loops/{id}"), None).await;
    body["runs"].as_array().cloned().unwrap_or_default()
}

/// Waits until the newest run of `id` is no longer running; returns it.
async fn finished_run(addr: std::net::SocketAddr, id: &str) -> Value {
    let t = Instant::now();
    loop {
        let r = runs(addr, id).await;
        if let Some(last) = r.first()
            && last["status"] != "running"
        {
            return last.clone();
        }
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "run never finished: {r:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_started(runner: &BlockingRunner, n: usize) {
    let t = Instant::now();
    while runner.started.load(Ordering::SeqCst) < n {
        assert!(t.elapsed() < Duration::from_secs(5), "runner never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_scheduled_loop_blocks_neither_the_tick_nor_the_api() {
    let (sup, runner) = blocking_sup();
    let addr = serve(sup.clone()).await;
    let id = create(addr, "shell", "slow", None).await;
    let _sched = hived::loops::spawn_scheduler(sup.clone(), Duration::from_millis(100));
    wait_started(&runner, 1).await;

    let t = Instant::now();
    let s = sup.clone();
    tokio::task::spawn_blocking(move || s.tick().unwrap())
        .await
        .unwrap();
    let (code, _) = http(addr, "GET", "/api/dashboard", None).await;
    assert_eq!(code, 200);
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "took {:?}",
        t.elapsed()
    );

    let r = runs(addr, &id).await;
    assert_eq!(r[0]["status"], "running");
    assert_eq!(r[0]["trigger"], "schedule");
    assert_eq!(finished_run(addr, &id).await["status"], "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn run_returns_202_at_once_and_an_overlapping_run_is_skipped() {
    let (sup, runner) = blocking_sup();
    let addr = serve(sup.clone()).await;
    let id = create(addr, "shell", "slow", None).await;

    let t = Instant::now();
    let (code, body) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
    assert_eq!(code, 202, "{body}");
    assert!(t.elapsed() < Duration::from_secs(1));
    let run_id = body["run_id"].as_i64().expect("run id");
    wait_started(&runner, 1).await;

    let (code, _) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
    assert_eq!(code, 409);
    // A due scheduled run is skipped too.
    sup.loops.start_due(&sup.events, i64::MAX / 2).unwrap();

    let r = runs(addr, &id).await;
    let skipped: Vec<_> = r
        .iter()
        .filter(|x| x["status"] == "skipped_overlap")
        .collect();
    assert_eq!(skipped.len(), 2, "{r:?}");
    assert_eq!(runner.started.load(Ordering::SeqCst), 1);
    let first = r.iter().find(|x| x["id"] == json!(run_id)).unwrap();
    assert_eq!(first["trigger"], "manual");
    assert_eq!(first["status"], "running");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_past_its_timeout_is_killed_as_timed_out() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    let id = create(addr, "shell", "sleep 30; echo never", Some(1)).await;
    let t = Instant::now();
    let (code, _) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
    assert_eq!(code, 202);
    let run = finished_run(addr, &id).await;
    assert_eq!(run["status"], "timed_out", "{run}");
    assert!(
        t.elapsed() < Duration::from_secs(5),
        "took {:?}",
        t.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_kills_the_running_run() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    let id = create(addr, "shell", "sleep 30", None).await;
    let (code, _) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
    assert_eq!(code, 202);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let t = Instant::now();
    let (code, body) = http(addr, "POST", &format!("/api/loops/{id}/cancel"), None).await;
    assert_eq!(code, 202, "{body}");
    let run = finished_run(addr, &id).await;
    assert_eq!(run["status"], "cancelled", "{run}");
    assert!(t.elapsed() < Duration::from_secs(3));
    // Nothing left to cancel.
    let (code, _) = http(addr, "POST", &format!("/api/loops/{id}/cancel"), None).await;
    assert_eq!(code, 409);
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_publish_started_and_finished_events() {
    let (sup, _runner) = blocking_sup();
    let addr = serve(sup.clone()).await;
    let id = create(addr, "shell", "slow", None).await;
    let (_, _, mut rx) = sup.events.subscribe(None, None);
    let (_, body) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
    let run_id = body["run_id"].clone();
    http(addr, "POST", &format!("/api/loops/{id}/cancel"), None).await;

    // The run is stored as finished before its event goes out: wait for the event.
    let mut events: Vec<Value> = Vec::new();
    while events.last().is_none_or(|e| e["type"] != "loop_run_finished") {
        let next = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await;
        let (_, text) = next.expect("no loop_run_finished event").unwrap();
        events.push(serde_json::from_str(&text).unwrap());
    }
    let started = events
        .iter()
        .find(|e| e["type"] == "loop_run_started")
        .expect("started");
    assert_eq!(started["loop_id"], json!(id));
    assert_eq!(started["run_id"], run_id);
    let fin = events
        .iter()
        .find(|e| e["type"] == "loop_run_finished")
        .expect("finished");
    assert_eq!(fin["run_id"], run_id);
    assert_eq!(fin["status"], "cancelled");
}

#[test]
fn runs_left_running_at_boot_become_failed() {
    let tmp = std::env::temp_dir().join(format!("hived-loopboot-{}.db", uuid::Uuid::new_v4()));
    let id = {
        let store = Store::open(&tmp).unwrap();
        let l = store
            .create_loop(
                &serde_json::from_value(json!({
                    "name": "x", "cli": "shell", "prompt_or_cmd": "true", "interval_secs": 60
                }))
                .unwrap(),
            )
            .unwrap();
        store.begin_loop_run(&l, "schedule", l.next_run_at).unwrap();
        l.id
    };
    let store = Store::open(&tmp).unwrap();
    let r = store.loop_runs(&id, 10).unwrap();
    assert_eq!(r[0].status, "failed");
    assert_eq!(r[0].output, "daemon restarted");
    assert_eq!(store.get_loop(&id).unwrap().unwrap().status, "error");
    let _ = std::fs::remove_file(&tmp);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_background_child_holding_stdout_does_not_keep_the_run_going() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    let id = create(addr, "shell", "sleep 30 & echo started", Some(2)).await;
    let t = Instant::now();
    let (code, _) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
    assert_eq!(code, 202);
    let run = finished_run(addr, &id).await;
    assert_eq!(run["status"], "ok", "{run}");
    assert_eq!(run["output"], "started", "{run}");
    assert!(t.elapsed() < Duration::from_secs(2), "took {:?}", t.elapsed());
    // A new run can start at once.
    let (code, _) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
    assert_eq!(code, 202);
}

/// The processes whose command line is `sleep <secs>`.
fn sleepers(secs: &str) -> usize {
    let want = format!("sleep\0{secs}\0");
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|e| std::fs::read(e.ok()?.path().join("cmdline")).ok())
        .filter(|c| c == want.as_bytes())
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_left_the_group_neither_holds_the_run_nor_outlives_it() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    // (command, whether the test cancels the run, status); the odd times name the processes.
    for (secs, cmd, cancel, status) in [
        ("25.731", "setsid sleep 25.731 & echo started; exit 0", false, "ok"),
        ("25.732", "setsid sleep 25.732 & echo started; wait", false, "timed_out"),
        ("25.733", "setsid sleep 25.733 & echo started; wait", true, "cancelled"),
        ("25.734", "setsid sleep 25.734 </dev/null >/dev/null 2>&1 & echo started; exit 0", false, "ok"),
    ] {
        let timeout = if cancel { 60 } else { 2 };
        let id = create(addr, "shell", cmd, Some(timeout)).await;
        let t = Instant::now();
        let (code, _) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
        assert_eq!(code, 202);
        if cancel {
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(sup.loops.cancel(&id));
        }
        let run = finished_run(addr, &id).await;
        assert_eq!(run["status"], status, "{run}");
        assert_eq!(run["output"], "started", "{run}");
        assert!(t.elapsed() < Duration::from_secs(8), "took {:?}", t.elapsed());
        assert_eq!(sleepers(secs), 0, "{cmd}");
    }
}

/// The most memory this process has used, in KiB.
fn peak_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:")).unwrap();
    line.trim().trim_end_matches(" kB").parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_loop_with_large_output_keeps_only_its_start() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    let before = peak_kib();
    let id = create(addr, "shell", "echo first; yes | head -c 200000000", Some(60)).await;
    let (code, _) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
    assert_eq!(code, 202);
    let run = finished_run(addr, &id).await;
    assert_eq!(run["status"], "ok");
    let out = run["output"].as_str().unwrap();
    assert!(out.starts_with("first\ny\n"), "{:?}", &out[..20]);
    assert!(out.len() <= 4000);
    let grew = peak_kib() - before;
    assert!(grew < 50_000, "the run took {grew} KiB");
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_loop_cancels_its_running_run() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    let id = create(addr, "shell", "sleep 30", None).await;
    let (code, _) = http(addr, "POST", &format!("/api/loops/{id}/run"), None).await;
    assert_eq!(code, 202);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (code, _) = http(addr, "DELETE", &format!("/api/loops/{id}"), None).await;
    assert_eq!(code, 204);

    let t = Instant::now();
    loop {
        let (_, start, _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()));
        let Start::Replay(events) = start else {
            panic!("expected replay")
        };
        let fin = events
            .iter()
            .map(|e| serde_json::from_str::<Value>(e).unwrap())
            .find(|e| e["type"] == "loop_run_finished");
        if let Some(fin) = fin {
            assert_eq!(fin["status"], "cancelled", "{fin}");
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(3), "run kept going");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
