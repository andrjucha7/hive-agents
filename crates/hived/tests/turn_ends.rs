//! A turn ends when its CLI ends, and its output has a limit: the real driver against a
//! stand-in `pi`.

use hived::chat::{ChatDriver, CliChatDriver, TurnOutput};
use hived::store::Session;
use hived::stream::TurnPiece;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

/// What the CLI does is its prompt, a shell script.
const PI: &str = "#!/bin/bash\nfor a; do p=$a; done\neval \"$p\"\n";

fn turn(script: &str, limit: Duration) -> TurnOutput {
    turn_with_notes(script, limit).0
}

/// Runs one turn of `script`; panics if it takes longer than `limit`.
fn turn_with_notes(script: &str, limit: Duration) -> (TurnOutput, Vec<String>) {
    static PATH: OnceLock<()> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("hived-turn-ends-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pi"), PI).unwrap();
        std::fs::set_permissions(dir.join("pi"), std::fs::Permissions::from_mode(0o755)).unwrap();
        // SAFETY: every test waits here before it uses the environment.
        unsafe { std::env::set_var("PATH", format!("{}:/usr/bin:/bin", dir.display())) };
    });
    let session: Session = serde_json::from_value(json!({
        "id": uuid::Uuid::new_v4().to_string(), "project": "p", "slice": null, "role": "chat",
        "container": "", "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0,
    }))
    .unwrap();
    let (tx, rx) = mpsc::channel();
    let script = script.to_string();
    std::thread::spawn(move || {
        let mut notes = Vec::new();
        let emit = &mut |p| {
            if let TurnPiece::Message { content, .. } = p {
                notes.push(content);
            }
        };
        let out = CliChatDriver::default().run_turn(&session, &script, "pi", &Default::default(), emit);
        let _ = tx.send((out, notes));
    });
    rx.recv_timeout(limit).expect("the turn did not end with its CLI")
}

const SOON: Duration = Duration::from_secs(8);

#[test]
fn a_child_that_holds_a_pipe_does_not_hold_the_turn() {
    for held in ["sleep 30 >/dev/null", "sleep 30 2>/dev/null", "setsid sleep 30"] {
        let out = turn(&format!("{held} </dev/null & echo done; exit 0"), SOON);
        assert_eq!((out.assistant_text.trim(), out.exit_code), ("done", 0), "{held}");
    }
}

#[test]
fn a_child_that_writes_without_end_does_not_hold_the_turn() {
    let out = turn("(setsid sh -c 'for i in $(seq 400); do echo x; sleep 0.05; done' &) ; echo done; exit 0", SOON);
    assert!(out.assistant_text.starts_with("done") || out.assistant_text.starts_with('x'));
    assert_eq!(out.exit_code, 0);
}

#[test]
fn the_end_of_the_turn_ends_the_cli_group() {
    let file = std::env::temp_dir().join(format!("hived-left-{}", uuid::Uuid::new_v4()));
    let f = file.display();
    turn(&format!("sleep 60 >/dev/null 2>&1 </dev/null & echo $! > {f}; echo done"), SOON);
    let pid = std::fs::read_to_string(&file).unwrap();
    let _ = std::fs::remove_file(&file);
    let stat = format!("/proc/{}/stat", pid.trim());
    let began = Instant::now();
    // A process that has ended can stay as a zombie until init takes it.
    while std::fs::read_to_string(&stat).is_ok_and(|s| !s.contains(") Z ")) {
        assert!(began.elapsed() < Duration::from_secs(5), "the child of the CLI still runs");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn all_output_before_the_end_is_kept() {
    let out = turn("seq -f 'line %.0f' 20000; exit 0", Duration::from_secs(20));
    assert_eq!(out.assistant_text.lines().filter(|l| !l.is_empty()).count(), 20000);
}

#[test]
fn a_line_that_is_not_utf8_does_not_end_the_reading() {
    let out = turn(r"printf 'a\xff\nlast\n'", SOON);
    assert!(out.assistant_text.contains("last"), "{}", out.assistant_text);
}

#[test]
fn a_line_without_end_is_left_out_with_a_note() {
    let (out, notes) = turn_with_notes("echo first; head -c 40000000 /dev/zero | tr '\\0' x; echo; echo last", Duration::from_secs(30));
    let text = &out.assistant_text;
    assert!(text.len() < 1000, "the reply has {} bytes", text.len());
    assert!(text.contains("first") && text.contains("last"), "{text}");
    assert_eq!(notes, ["Hive left out one line of the output: it had 38.1 MB, the limit is 8.0 MB."]);
}

#[test]
fn a_reply_without_end_is_cut_with_a_note() {
    let (out, notes) = turn_with_notes("yes 'one line of the reply' | head -c 9000000; echo last", Duration::from_secs(60));
    assert!(out.assistant_text.len() <= 2 * 1024 * 1024 && out.assistant_text.len() > 1024 * 1024);
    assert_eq!(notes, ["The reply was too long: Hive kept the first 2.0 MB."]);
}

#[test]
fn small_deltas_and_exact_limit_are_not_falsely_cut() {
    use hived::stream::{MAX_TEXT_BYTES, TurnParser};

    // 1.75 MB streamed in 5-byte Claude text_delta chunks must neither truncate nor report cut().
    let mut parser = TurnParser::default();
    let mut streamed = 0usize;
    let mut emit = |p| {
        if let TurnPiece::Text(t) = p {
            streamed += t.len();
        }
    };
    let delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"abcde"}}}"#;
    let chunks = 350_000;
    for _ in 0..chunks {
        parser.feed(delta, &mut emit);
    }
    assert_eq!(streamed, chunks * 5);
    assert!(!parser.cut(), "1.75 MB of 5-byte deltas must not be marked cut");

    // A single reply of exactly MAX_TEXT_BYTES bytes is within the limit: not cut.
    let mut exact = TurnParser::default();
    let exact_text = "x".repeat(MAX_TEXT_BYTES);
    exact.feed(&exact_text, &mut |_| {});
    assert_eq!(exact.reply().len(), MAX_TEXT_BYTES);
    assert!(!exact.cut(), "exact MAX_TEXT_BYTES must not be marked cut");

    // One byte over MAX_TEXT_BYTES is cut.
    let mut over = TurnParser::default();
    let over_text = "x".repeat(MAX_TEXT_BYTES + 1);
    over.feed(&over_text, &mut |_| {});
    assert_eq!(over.reply().len(), MAX_TEXT_BYTES);
    assert!(over.cut(), "MAX_TEXT_BYTES + 1 must be marked cut");
}

#[test]
fn read_lines_stops_when_the_caller_stops_reading() {
    use hived::stream::{OutLine, read_lines};
    use std::io::Cursor;

    let input = Cursor::new(b"one\ntwo\nthree\nfour\n");
    let mut seen = Vec::new();
    read_lines(input, |line| {
        if let OutLine::Text(s) = line {
            seen.push(s.trim().to_string());
        }
        seen.len() < 2
    });
    assert_eq!(seen, ["one", "two"]);
}
