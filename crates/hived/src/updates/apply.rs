//! Installs a release (M6 S12c, M6-R102): waits until no work runs, downloads
//! and verifies the release, then hands over to `hived update-apply` in its own
//! systemd unit. That helper points the hived link at the new binary, restarts
//! the service, checks its health and puts the old binary back when it fails.
//! The record file carries the job to the helper and the result to the next daemon.

use super::{
    CURRENT, NO_RELEASE, Release, Source, TOKEN_REFUSED, allowed_asset_url, load, newer,
    parse_origin, parse_version,
};
use crate::inbox::{Inbox, NewItem};
use crate::server::{AppState, parse_loopback_addr};
use crate::store::{StoreResult, unix_now};
use crate::supervisor::Supervisor;
use crate::terminal::Registry;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_ARCHIVE: u64 = 200 << 20;
const MAX_CHECKSUM: u64 = 4096;
/// A helper that has not finished after this long is dead.
const HELPER_LIMIT_SECS: i64 = 15 * 60;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static RECORD_LOCK: Mutex<()> = Mutex::new(());

fn record_lock() -> std::sync::MutexGuard<'static, ()> {
    RECORD_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "[::1]")
}

/// Starts the helper binary for a version, outside this daemon's own unit.
pub type Launch = Arc<dyn Fn(&Path, &str) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct Config {
    /// Holds one folder per version, the rollback copy and the record.
    pub versions: PathBuf,
    /// The symlink the service starts.
    pub link: PathBuf,
    /// The binary that runs now, also after a build replaced its file.
    pub running: PathBuf,
    pub restart_cmd: String,
    pub health_url: String,
    pub health_secs: u64,
    /// The most bytes an archive may unpack to.
    pub max_unpacked: u64,
    /// How often to look for idle, and for the helper's result.
    pub poll: Duration,
    /// How long to wait for commands, `hive rpc` and installs, which each end by themselves.
    pub short_work: Duration,
    pub launch: Launch,
}

impl Config {
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let home = hive_core::home_dir();
        let health_url = parse_loopback_addr(var("HIVED_LISTEN").as_deref())
            .map(|addr| format!("http://{addr}/healthz"))
            .unwrap_or_default();
        Self {
            versions: hive_core::hive_home().join("versions"),
            link: var("HIVED_BIN_LINK")
                .map_or_else(|| home.join(".local/bin/hived"), PathBuf::from),
            running: "/proc/self/exe".into(),
            // A version that crash-loops can use up the unit's start limit.
            restart_cmd: var("HIVED_RESTART_CMD")
                .unwrap_or_else(|| "systemctl reset-failed hived; systemctl restart hived".into()),
            health_url,
            health_secs: 60,
            max_unpacked: 500 << 20,
            poll: Duration::from_secs(2),
            short_work: Duration::from_secs(20 * 60),
            launch: Arc::new(systemd_launch),
        }
    }
}

/// The service's unit kills its whole control group on a restart, so the helper
/// needs a unit of its own. The fixed name also keeps a second helper out.
fn systemd_launch(helper: &Path, version: &str) -> Result<(), String> {
    let mut cmd = crate::child_start::command("systemd-run");
    cmd.args(["--collect", "--unit=hived-update", "--property=Type=exec"])
        .arg(format!(
            "--setenv=HIVE_HOME={}",
            hive_core::hive_home().display()
        ))
        .arg(format!("--setenv=HOME={}", hive_core::home_dir().display()));
    for key in ["PATH", "HIVED_BIN_LINK", "HIVED_RESTART_CMD"] {
        if let Ok(val) = std::env::var(key)
            && !val.trim().is_empty()
        {
            cmd.arg(format!("--setenv={key}={val}"));
        }
    }
    let out = cmd
        .arg("--")
        .arg(helper)
        .args(["update-apply", "--to", version])
        .output()
        .map_err(|e| format!("cannot start systemd-run: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(format!("systemd-run failed: {}", err.trim()))
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Idle,
    Deferred,
    Downloading,
    Applying,
    RolledBack,
    Done,
}

/// The helper's job, and later its result.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    /// applying, done or rolled_back
    state: Phase,
    version: String,
    from: String,
    old_target: PathBuf,
    /// A copy of the binary that ran before the update, and its sha256.
    rollback: PathBuf,
    old_sha256: String,
    new_sha256: String,
    health_url: String,
    health_secs: u64,
    started_at: i64,
    error: Option<String>,
    /// Whether a daemon has announced the result.
    reported: bool,
}

impl Record {
    fn path(versions: &Path) -> PathBuf {
        versions.join("update.json")
    }

    fn load(versions: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(Self::path(versions)).ok()?).ok()
    }

    fn save(&self, versions: &Path) -> io::Result<()> {
        let raw = serde_json::to_vec_pretty(self)?;
        write_file(&Self::path(versions), 0o600, &mut raw.as_slice())
    }

    /// Points the link at the old binary, or at its copy if a build replaced it.
    fn restore_link(&self, link: &Path) -> io::Result<()> {
        let dir = link.parent().unwrap_or(Path::new("/"));
        let old = sha256_of(&dir.join(&self.old_target));
        let target = if old.is_ok_and(|sha| sha == self.old_sha256) {
            &self.old_target
        } else {
            &self.rollback
        };
        point_link(link, target)
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".tmp.{}.{n}", std::process::id()));
    PathBuf::from(name)
}

/// Writes `path` through a unique temp file and a rename.
fn write_file(path: &Path, mode: u32, from: &mut dyn Read) -> io::Result<()> {
    let tmp = tmp_path(path);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    io::copy(from, &mut file)
        .and_then(|_| file.sync_all())
        .and_then(|()| fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
}

/// Replaces the symlink `link` in one step: it never goes missing.
fn point_link(link: &Path, target: &Path) -> io::Result<()> {
    let tmp = tmp_path(link);
    symlink(target, &tmp)?;
    fs::rename(&tmp, link).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn sha256_of(path: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// The archive name of `version` for this machine (M6-R149).
pub fn asset_name(version: &str) -> String {
    format!("hived-{version}-{}-linux.tar.gz", std::env::consts::ARCH)
}

/// https, or a server on this machine.
fn secure_url(url: &str) -> bool {
    parse_origin(url).is_some_and(|(scheme, host, _)| scheme == "https" || is_loopback_host(&host))
}

/// The sha256 for `name` in a `sha256sum` file.
fn parse_checksum(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (sha, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        let valid = sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit());
        (valid && file == name).then(|| sha.to_ascii_lowercase())
    })
}

/// Follows at most 5 redirects, checking `allowed` before every request. Only the
/// first request may carry the token of `source`, never one after a redirect.
pub(super) fn get_checked(
    url: &str,
    timeout: Duration,
    allowed: impl Fn(&str) -> bool,
    source: Option<&Source>,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let mut current = url.to_string();
    for hop in 0..=5 {
        if !allowed(&current) {
            return Err("its address is not allowed".into());
        }
        let https = parse_origin(&current).is_some_and(|(s, _, _)| s == "https");
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .https_only(https)
            .max_redirects(0)
            .build()
            .into();
        let first = source.filter(|_| hop == 0);
        let token = first.and_then(|s| s.token_for(&current));
        let mut req = agent.get(&current).header("User-Agent", "hived");
        if let Some(token) = token {
            req = req.header("Authorization", format!("Bearer {token}"));
            // Without this, an asset's API address answers with its description.
            if first.is_some_and(|s| s.url != current) {
                req = req.header("Accept", "application/octet-stream");
            }
        }
        let resp = req.call().map_err(|e| match e {
            ureq::Error::StatusCode(401 | 403) if token.is_some() => TOKEN_REFUSED.into(),
            ureq::Error::StatusCode(404)
                if first.is_some_and(|s| s.token.is_none() && s.at_token_origin(&current)) =>
            {
                NO_RELEASE.into()
            }
            e => e.to_string(),
        })?;
        if !resp.status().is_redirection() {
            return Ok(resp);
        }
        current = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or("redirect has no location")?
            .to_string();
    }
    Err("too many redirects".into())
}

fn asset_urls<'a>(release: &'a Release, source: &Source) -> Option<(&'a str, &'a str)> {
    Some((
        source.pick(
            release.archive_url.as_deref(),
            release.archive_api_url.as_deref(),
        )?,
        source.pick(
            release.checksum_url.as_deref(),
            release.checksum_api_url.as_deref(),
        )?,
    ))
}

/// Downloads `release` and puts its verified binary at `<versions>/<v>/hived`.
fn download(cfg: &Config, release: &Release, source: &Source) -> Result<(), String> {
    let name = asset_name(&release.version);
    let fail = |e: &dyn std::fmt::Display| format!("cannot download {name}: {e}");
    let Some((archive_url, sum_url)) = asset_urls(release, source) else {
        return Err(no_archive(&release.version));
    };
    let allow = |u: &str| secure_url(u) && allowed_asset_url(&source.url, u);
    let open = |url: &str, limit: u64| {
        get_checked(url, DOWNLOAD_TIMEOUT, allow, Some(source))
            .map(|r| r.into_body().into_with_config().limit(limit).reader())
            .map_err(|e| fail(&e))
    };
    let mut sums = String::new();
    open(sum_url, MAX_CHECKSUM)?
        .read_to_string(&mut sums)
        .map_err(|e| fail(&e))?;
    let expected = parse_checksum(&sums, &name)
        .ok_or_else(|| format!("the checksum file has no sha256 for {name}"))?;

    let dir = cfg.versions.join(&release.version);
    fs::create_dir_all(&dir).map_err(|e| fail(&e))?;
    let archive = dir.join("hived.tar.gz");
    write_file(&archive, 0o600, &mut open(archive_url, MAX_ARCHIVE)?).map_err(|e| fail(&e))?;
    let done = match sha256_of(&archive) {
        Ok(sha) if sha == expected => unpack(&archive, &dir.join("hived"), cfg.max_unpacked)
            .map_err(|e| format!("cannot unpack {name}: {e}")),
        Ok(_) => Err(format!("the sha256 of {name} does not match its checksum")),
        Err(e) => Err(fail(&e)),
    };
    let _ = fs::remove_file(&archive);
    done
}

/// Takes the binary out of an archive that holds one regular file `hived` and
/// nothing else, unpacked at most `max` bytes.
fn unpack(archive: &Path, to: &Path, max: u64) -> io::Result<()> {
    let staged = to.with_extension("new");
    let one_binary = || {
        // The tar headers and padding need a little more than the binary.
        let raw = flate2::read::GzDecoder::new(fs::File::open(archive)?).take(max + (64 << 10));
        let mut tar = tar::Archive::new(raw);
        let mut found = false;
        for entry in tar.entries()?.raw(true) {
            let mut entry = entry?;
            let regular = entry.header().entry_type() == tar::EntryType::Regular;
            if found || !regular || entry.path_bytes().as_ref() != b"hived" {
                return Err(io::Error::other(
                    "it must hold one regular file named hived",
                ));
            }
            if entry.size() > max {
                return Err(io::Error::other("it unpacks to too much data"));
            }
            write_file(&staged, 0o755, &mut entry)?;
            found = true;
        }
        if tar.into_inner().limit() == 0 {
            return Err(io::Error::other("it unpacks to too much data"));
        }
        if !found {
            return Err(io::Error::other("it is empty"));
        }
        fs::rename(&staged, to)
    };
    one_binary().inspect_err(|_| {
        let _ = fs::remove_file(&staged);
    })
}

/// The helper's job. Copies the running binary aside, for the helper to run and
/// to roll back to.
fn job(cfg: &Config, version: &str) -> Result<Record, String> {
    let old_target = link_target(&cfg.link)?;
    let new_sha256 = sha256_of(&cfg.versions.join(version).join("hived"))
        .map_err(|e| format!("cannot read unpacked hived: {e}"))?;
    let dir = cfg.versions.join("rollback");
    let rollback = dir.join("hived");
    let old_sha256 = fs::create_dir_all(&dir)
        .and_then(|()| fs::File::open(&cfg.running))
        .and_then(|mut exe| write_file(&rollback, 0o755, &mut exe))
        .and_then(|()| sha256_of(&rollback))
        .map_err(|e| format!("cannot copy the running hived: {e}"))?;
    Ok(Record {
        state: Phase::Applying,
        version: version.into(),
        from: CURRENT.into(),
        old_target,
        rollback,
        old_sha256,
        new_sha256,
        health_url: cfg.health_url.clone(),
        health_secs: cfg.health_secs,
        started_at: unix_now(),
        error: None,
        reported: false,
    })
}

fn link_target(link: &Path) -> Result<PathBuf, String> {
    fs::read_link(link).map_err(|_| {
        format!(
            "{} is not a symlink; hived cannot update it",
            link.display()
        )
    })
}

fn no_archive(version: &str) -> String {
    format!("the release has no {} with a checksum", asset_name(version))
}

/// Runs the restart command, then waits until the service answers as `version`.
fn restart(restart_cmd: &str, rec: &Record, version: &str) -> Result<(), String> {
    let loopback =
        parse_origin(&rec.health_url).is_some_and(|(s, h, _)| s == "http" && is_loopback_host(&h));
    if !loopback {
        return Err("the health URL is not on loopback".into());
    }
    let status = crate::child_start::command("sh").args(["-c", restart_cmd]).status();
    if !status.is_ok_and(|s| s.success()) {
        return Err("the restart command failed".into());
    }
    let end = Instant::now() + Duration::from_secs(rec.health_secs);
    loop {
        let same = |u: &str| u == rec.health_url;
        let ok = super::get_json(&rec.health_url, Duration::from_secs(3), same, None)
            .is_ok_and(|h| h["ok"] == true && h["version"] == version);
        if ok {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(format!("no healthy answer within {} s", rec.health_secs));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// `hived update-apply --to <version>`: swaps, restarts, checks, and rolls back
/// on failure. The arguments after `update-apply`; an error when there is no such job.
pub fn run_helper(args: &[String]) -> Result<(), String> {
    let [flag, version] = args else {
        return Err("usage: hived update-apply --to <version>".into());
    };
    if flag != "--to" || parse_version(version).is_none() {
        return Err(format!("invalid update target: {version}"));
    }
    let cfg = Config::from_env();
    let mut rec = Record::load(&cfg.versions)
        .filter(|r| r.state == Phase::Applying && r.version == *version)
        .ok_or_else(|| format!("no update to {version} is waiting"))?;
    let new_bin = cfg.versions.join(version).join("hived");
    let swapped = link_target(&cfg.link)
        .and_then(|_| {
            sha256_of(&new_bin)
                .ok()
                .filter(|s| s == &rec.new_sha256)
                .ok_or_else(|| "the unpacked binary sha256 does not match".into())
        })
        .and_then(|_| {
            point_link(&cfg.link, &new_bin).map_err(|e| format!("cannot replace the link: {e}"))
        });
    if let Err(why) = swapped {
        rec.state = Phase::RolledBack;
        rec.error = Some(format!(
            "hived {version}: {why}. hived {} was not replaced.",
            rec.from
        ));
    } else if let Err(why) = restart(&cfg.restart_cmd, &rec, version) {
        let back = rec
            .restore_link(&cfg.link)
            .map_err(|e| format!("cannot restore the link: {e}"))
            .and_then(|()| restart(&cfg.restart_cmd, &rec, &rec.from));
        rec.state = Phase::RolledBack;
        rec.error = Some(match back {
            Ok(()) => format!("hived {version}: {why}. hived {} runs again.", rec.from),
            Err(e) => format!("hived {version}: {why}. Rollback to {}: {e}.", rec.from),
        });
    } else {
        rec.state = Phase::Done;
    }
    rec.save(&cfg.versions)
        .map_err(|e| format!("cannot write the update result: {e}"))
}

/// Announces the result of the last update once; waits while its helper runs.
/// Runs at boot, and after a launch in case the restart never happens.
pub async fn watch(svc: Arc<Supervisor>, cfg: Config) {
    let seen = loop {
        match Record::load(&cfg.versions) {
            Some(r) if r.reported => return,
            Some(r) if r.state != Phase::Applying => break r,
            Some(r) if unix_now() - r.started_at >= HELPER_LIMIT_SECS => break r,
            Some(_) => tokio::time::sleep(cfg.poll).await,
            None => return,
        }
    };
    let _lock = record_lock();
    let Some(cur) = Record::load(&cfg.versions) else {
        return;
    };
    if cur.reported
        || (&cur.version, cur.started_at) != (&seen.version, seen.started_at)
        || (seen.state != Phase::Applying && cur.state == Phase::Applying)
    {
        return;
    }
    let mut rec = if cur.state == Phase::Applying {
        abandoned(cur, &cfg.link)
    } else {
        cur
    };
    report(&svc, &rec);
    rec.reported = true;
    if let Err(e) = rec.save(&cfg.versions) {
        eprintln!("hived: cannot write the update result: {e}");
    }
}

/// The helper died, for example in a reboot: the version that runs now decides.
fn abandoned(mut rec: Record, link: &Path) -> Record {
    rec.state = Phase::Done;
    if rec.version != CURRENT {
        rec.state = Phase::RolledBack;
        rec.error = Some(match rec.restore_link(link) {
            Ok(()) => "the update did not finish".into(),
            Err(e) => format!("the update did not finish; cannot restore the link: {e}"),
        });
    }
    rec
}

fn report(svc: &Supervisor, rec: &Record) {
    if rec.state == Phase::RolledBack {
        let failed = Inbox::new(svc.store.clone(), svc.events.clone()).record(NewItem {
            kind: "failure".into(),
            source: "update".into(),
            source_id: format!("{}@{}", rec.version, rec.started_at),
            title: format!("Update to hived {} rolled back", rec.version),
            body: rec.error.clone().unwrap_or_default(),
            once: true,
            ..Default::default()
        });
        if let Err(e) = failed {
            eprintln!("hived: inbox cannot record the rollback: {e}");
        }
    }
    publish(svc, rec.state, &rec.version, rec.error.as_deref());
}

fn publish(svc: &Supervisor, state: Phase, version: &str, error: Option<&str>) {
    svc.events.publish(json!({
        "type": "update_result", "state": state, "version": version, "error": error,
    }));
}

#[derive(Debug, Serialize)]
struct Waiting {
    turns: usize,
    loops: usize,
    queues: usize,
    /// Command snippets.
    commands: usize,
    /// `hive rpc` on this host: commands of role containers and passes of the watcher.
    hive: usize,
    installs: usize,
    /// Only reported: an open terminal does not hold an update back.
    terminals: usize,
}

impl Waiting {
    fn busy(&self) -> bool {
        self.no_limit() || self.commands + self.hive + self.installs > 0
    }

    /// Whether work runs that has no time limit of its own.
    fn no_limit(&self) -> bool {
        self.turns + self.loops + self.queues > 0
    }
}

fn waiting(svc: &Supervisor, terminals: usize) -> StoreResult<Waiting> {
    let (loops, queued) = svc.store.with_conn(|c| {
        let sql = "SELECT COUNT(*) FROM loop_runs WHERE status = 'running'";
        let loops: i64 = c.query_row(sql, [], |r| r.get(0))?;
        let queued = c
            .prepare("SELECT DISTINCT session_id FROM prompt_queue WHERE status = 'queued'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok((loops as usize, queued))
    })?;
    let mut queues = 0;
    for sid in &queued {
        queues += usize::from(svc.store.has_runnable_prompt(sid)?);
    }
    let sessions = svc.store.list_sessions()?;
    Ok(Waiting {
        turns: sessions.iter().filter(|s| svc.turn_active(&s.id)).count(),
        loops,
        queues,
        commands: svc.store.running_commands(None)?.len(),
        hive: Arc::strong_count(&svc.hive_calls) - 1,
        installs: Arc::strong_count(&svc.installs) - 1,
        terminals,
    })
}

/// This daemon's part of an update; the record file has the helper's part.
#[derive(Default)]
struct Active {
    /// The running apply's state and version.
    now: Option<(Phase, String)>,
    /// Why the last apply ended before the helper started.
    error: Option<String>,
}

#[derive(Clone)]
pub(super) struct Updater {
    cfg: Config,
    source: Source,
    active: Arc<Mutex<Active>>,
}

impl Updater {
    pub(super) fn new(cfg: Config, source: Source) -> Self {
        Self {
            cfg,
            source,
            active: Arc::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Active> {
        self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The fields `GET /api/system/update` adds to the release check.
    pub(super) fn view(&self, svc: &Supervisor, terminals: usize) -> StoreResult<Value> {
        let waiting = waiting(svc, terminals)?;
        let active = self.lock();
        let (state, version, error) = match (&active.now, &active.error) {
            (Some((state, v)), _) => (*state, Some(v.clone()), None),
            (None, Some(e)) => (Phase::Idle, None, Some(e.clone())),
            (None, None) => match Record::load(&self.cfg.versions) {
                Some(r) => (r.state, Some(r.version), r.error),
                None => (Phase::Idle, None, None),
            },
        };
        Ok(json!({
            "state": state, "apply_version": version, "apply_error": error, "waiting": waiting,
        }))
    }

    /// Takes the one apply slot for `version`; false when an update already runs.
    fn claim(&self, state: Phase, version: &str) -> bool {
        let mut active = self.lock();
        let helper = Record::load(&self.cfg.versions).is_some_and(|r| r.state == Phase::Applying);
        if active.now.is_some() || helper {
            return false;
        }
        active.now = Some((state, version.into()));
        active.error = None;
        true
    }

    /// Waits for idle, downloads, waits again if work started, then launches.
    async fn run(&self, svc: &Supervisor, release: Release) -> Result<(), String> {
        let version = release.version.clone();
        let set = |state| self.lock().now = Some((state, version.clone()));
        self.until_idle(svc, &set).await?;
        set(Phase::Downloading);
        let me = self.clone();
        let rec = blocking(move || {
            download(&me.cfg, &release, &me.source)?;
            job(&me.cfg, &release.version)
        })
        .await?;
        self.until_idle(svc, &set).await?;
        set(Phase::Applying);
        let cfg = self.cfg.clone();
        blocking(move || launch(&cfg, rec)).await
    }

    async fn until_idle(&self, svc: &Supervisor, set: &impl Fn(Phase)) -> Result<(), String> {
        let mut since = None;
        loop {
            let w = waiting(svc, 0).map_err(|e| e.to_string())?;
            if !w.busy() {
                return Ok(());
            }
            // Each piece of short work ends by itself, but new pieces can follow without a gap.
            if w.no_limit() {
                since = None;
            } else if since.get_or_insert_with(Instant::now).elapsed() >= self.cfg.short_work {
                return Err(format!(
                    "after {} min this still runs: command snippets {}, hive commands {}, CLI installs {}. \
                     hived was not replaced; try again later",
                    self.cfg.short_work.as_secs() / 60, w.commands, w.hive, w.installs
                ));
            }
            set(Phase::Deferred);
            tokio::time::sleep(self.cfg.poll).await;
        }
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
}

fn launch(cfg: &Config, mut rec: Record) -> Result<(), String> {
    {
        let _lock = record_lock();
        rec.started_at = unix_now();
        rec.save(&cfg.versions)
            .map_err(|e| format!("cannot write the update job: {e}"))?;
    }
    (cfg.launch)(&rec.rollback, &rec.version).inspect_err(|_| {
        let _lock = record_lock();
        let _ = fs::remove_file(Record::path(&cfg.versions));
    })
}

#[derive(Deserialize)]
pub(super) struct ApplyRequest {
    version: String,
}

/// `POST /api/system/update/apply {version}`: 202, then the update runs on its own.
/// Only the version the release check found is accepted.
pub(super) async fn apply(
    State(svc): State<AppState>,
    Extension(updater): Extension<Updater>,
    terminals: Option<Extension<Arc<Registry>>>,
    Json(req): Json<ApplyRequest>,
) -> Response {
    let refuse = |code: StatusCode, e: String| (code, Json(json!({ "error": e }))).into_response();
    let version = req.version;
    if parse_version(&version).is_none() {
        return refuse(StatusCode::BAD_REQUEST, "that is not a version".into());
    }
    let open = terminals.map_or(0, |Extension(t)| t.open());
    let (saved, waiting) = match load(&svc.store).and_then(|s| Ok((s, waiting(&svc, open)?))) {
        Ok(both) => both,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let found = saved
        .latest
        .filter(|r| r.version == version && newer(&version, CURRENT));
    let Some(release) = found else {
        let e = format!("{version} is not a newer release that the check found");
        return refuse(StatusCode::CONFLICT, e);
    };
    if asset_urls(&release, &updater.source).is_none() {
        return refuse(StatusCode::CONFLICT, no_archive(&version));
    }
    if let Err(e) = link_target(&updater.cfg.link) {
        return refuse(StatusCode::CONFLICT, e);
    }
    let state = if waiting.busy() {
        Phase::Deferred
    } else {
        Phase::Downloading
    };
    if !updater.claim(state, &version) {
        return refuse(StatusCode::CONFLICT, "an update is already running".into());
    }
    struct Slot(Option<Updater>);
    impl Drop for Slot {
        fn drop(&mut self) {
            if let Some(u) = self.0.take() {
                u.lock().now = None;
            }
        }
    }
    tokio::spawn(async move {
        let mut slot = Slot(Some(updater.clone()));
        let result = updater.run(&svc, release).await;
        *updater.lock() = Active {
            now: None,
            error: result.as_ref().err().cloned(),
        };
        slot.0 = None;
        match result {
            Ok(()) => watch(svc, updater.cfg).await,
            Err(e) => publish(&svc, Phase::Idle, &version, Some(&e)),
        }
    });
    let body = json!({ "state": state, "waiting": waiting });
    (StatusCode::ACCEPTED, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_http_only_on_this_machine() {
        assert!(secure_url("https://github.com/a"));
        assert!(secure_url("http://127.0.0.1:4000/a"));
        for bad in [
            "http://github.com/a",
            "http://127.0.0.1.evil.com/a",
            "file:///a",
        ] {
            assert!(!secure_url(bad), "{bad}");
        }
    }

    #[test]
    fn checksum_must_name_the_archive() {
        let sha = "A".repeat(64);
        for ok in [format!("{sha}  a.tar.gz\n"), format!("{sha} *a.tar.gz")] {
            assert_eq!(parse_checksum(&ok, "a.tar.gz"), Some(sha.to_lowercase()));
        }
        for bad in [
            sha.clone(),
            format!("{sha}  b.tar.gz"),
            "abc  a.tar.gz".into(),
        ] {
            assert_eq!(parse_checksum(&bad, "a.tar.gz"), None, "{bad}");
        }
    }
}
