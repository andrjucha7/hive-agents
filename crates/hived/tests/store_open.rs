//! Opening the database while another connection writes to it.
use hived::store::Store;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const WRITE: &str = "BEGIN IMMEDIATE;
    INSERT INTO daemon_settings (key, value) VALUES ('held', 'yes');";

/// The path of a database that an earlier daemon set up.
fn used_db() -> PathBuf {
    let path = std::env::temp_dir().join(format!("hived-open-{}.db", uuid::Uuid::new_v4()));
    drop(Store::open(&path).unwrap());
    path
}

#[test]
fn opening_waits_for_a_write_in_progress() {
    let db = used_db();
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer.execute_batch(WRITE).unwrap();
    let (tx, rx) = mpsc::channel();
    let path = db.clone();
    std::thread::spawn(move || tx.send(Store::open(&path).map(drop)));
    let early = rx.recv_timeout(Duration::from_millis(500));
    assert!(early.is_err(), "it did not wait for the write: {early:?}");
    writer.execute_batch("COMMIT").unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
}

#[test]
fn a_database_locked_for_good_is_an_error_after_the_timeout() {
    let db = used_db();
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer.execute_batch(WRITE).unwrap();
    let start = Instant::now();
    let err = Store::open(&db).map(drop).unwrap_err();
    assert_eq!(err.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy), "{err}");
    assert!(err.to_string().contains("database is locked"), "{err}");
    assert!(start.elapsed() >= Duration::from_secs(4), "gave up after {:?}", start.elapsed());
}

/// Every table, index and column of a database.
fn schema(db: &Path) -> Vec<String> {
    let c = rusqlite::Connection::open(db).unwrap();
    let sql = "SELECT m.type || ' ' || m.name || ' ' || COALESCE(p.name, '') FROM sqlite_master m
               LEFT JOIN pragma_table_info(m.name) p ORDER BY 1";
    let mut stmt = c.prepare(sql).unwrap();
    stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

/// Set for the processes that `hiveds_that_open_one_new_database_all_get_it_complete` starts.
const CHILD_DB: &str = "HIVED_TEST_OPEN_DB";

#[test]
fn child_opens_the_database() {
    let Some(db) = std::env::var_os(CHILD_DB).map(PathBuf::from) else { return };
    // All children go at the same moment.
    while !db.with_extension("go").exists() {
        std::hint::spin_loop();
    }
    Store::open(&db).map(drop).unwrap();
}

#[test]
fn hiveds_that_open_one_new_database_all_get_it_complete() {
    let want = schema(&used_db());
    let dir = std::env::temp_dir().join(format!("hived-open-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..30 {
        let db = dir.join(format!("{i}.db"));
        let children: Vec<_> = (0..4)
            .map(|_| {
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "child_opens_the_database", "--nocapture"])
                    .env(CHILD_DB, &db)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(db.with_extension("go"), "").unwrap();
        for c in children {
            let out = c.wait_with_output().unwrap();
            assert!(out.status.success(), "try {i}: {}", String::from_utf8_lossy(&out.stderr));
        }
        assert_eq!(schema(&db), want, "try {i}");
    }
}

#[test]
fn a_column_that_cannot_be_added_is_an_error() {
    let db = used_db();
    let c = rusqlite::Connection::open(&db).unwrap();
    c.execute_batch("ALTER TABLE sessions DROP COLUMN resume_id").unwrap();
    c.execute_batch(WRITE).unwrap();
    // The wait for the column ends after 5 s, a later one would not.
    let commit = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(7));
        c.execute_batch("COMMIT").unwrap();
    });
    let opened = Store::open(&db).map(drop);
    commit.join().unwrap();
    assert!(opened.is_err(), "it opened without the column");
    Store::open(&db).unwrap();
    assert_eq!(schema(&db), schema(&used_db()));
}

#[test]
fn a_setup_that_does_not_finish_is_a_clear_error() {
    let db = used_db();
    let mut lock = db.clone().into_os_string();
    lock.push(".setup-lock");
    let held = std::fs::File::create(&lock).unwrap();
    held.lock().unwrap();
    let err = Store::open(&db).map(drop).unwrap_err();
    assert!(err.to_string().contains("another hived sets up this database"), "{err}");
    drop(held);
    Store::open(&db).unwrap();
}
