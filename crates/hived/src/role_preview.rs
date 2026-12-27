//! Previews of a container round (M6-R225): each slot has a container of its own, without a folder,
//! token or sign-in of the host. Incus is the only record: labels on the container name slice, slot
//! and commit, so a restart of hived loses nothing. Which slots there are is in `bin/hive`.

use crate::incus::IncusCliRuntime;
use crate::passkey::hash_token;
use crate::role_api::Caller;
use crate::role_box::{Settings, host_git};
use crate::store::{SessionRole, unix_now};
use crate::supervisor::Supervisor;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};

const DISK: &str = "20GiB";
/// How much of the start's output is read. `bin/hive` takes the settings out of it and cuts it again.
const LOG_MAX: usize = 8000;
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// In the container's memory: the start script with its settings, its output and its exit code.
const RUN: &str = "/run/hive-preview";
const APP: &str = "/srv/app";

/// What `hive` on the host asks for. No `Debug`: `env` can hold keys.
#[derive(Deserialize)]
pub struct Want {
    pub slice: String,
    pub slot: String,
    pub port: u16,
    pub commit: String,
    pub command: String,
    pub env: BTreeMap<String, String>,
    /// Seconds for the start command.
    pub timeout: u32,
    /// Seconds after which the preview stops.
    pub idle: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Preview {
    #[serde(skip)]
    pub name: String,
    pub slice: String,
    pub slot: String,
    pub port: u16,
    pub commit: String,
    /// The slot's address, for the app.
    pub url: String,
    /// `starting`, `up` or `failed`.
    pub state: &'static str,
    pub since: i64,
    /// The end of the output of a start that failed: text of the worker's code.
    pub log: String,
}

pub struct Previews<'a> {
    rt: &'a IncusCliRuntime,
    settings: &'a Settings,
}

/// Whoever holds it sees no container that is half made: what is not ready then has no maker any more.
fn lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn label<'a>(c: &'a Value, key: &str) -> &'a str {
    c["config"][format!("user.hive.{key}")].as_str().unwrap_or_default()
}

/// Whether a container has no use any more: never ready, stopped (a reboot of the host) or idle.
fn is_over(c: &Value, now: i64) -> bool {
    let number = |k| label(c, k).parse::<i64>().unwrap_or(0);
    label(c, "ready") != "1" || c["status"] != "Running" || now - number("since") > number("idle")
}

impl<'a> Previews<'a> {
    pub fn new(rt: &'a IncusCliRuntime, settings: &'a Settings) -> Self {
        Self { rt, settings }
    }

    /// The label of this hived's containers: another HIVE_HOME on the machine has its own.
    pub fn home(&self) -> String {
        hash_token(&self.settings.role_socket().to_string_lossy())[..16].into()
    }

    fn incus(&self, args: &[&str]) -> Result<String, String> {
        let (ok, out, err) = self.rt.run_incus(args)?;
        ok.then_some(out).ok_or_else(|| format!("incus {}: {}", args[..args.len().min(2)].join(" "), err.trim()))
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        crate::incus::ContainerRuntime::stop_and_delete(self.rt, name)
    }

    /// The containers of this HIVE_HOME.
    fn all(&self) -> Result<Vec<Value>, String> {
        let home = self.home();
        let all = self.incus(&["list", &format!("user.hive.home={home}"), "--format", "json"])?;
        let mut all: Vec<Value> = serde_json::from_str(&all).map_err(|e| format!("incus list: {e}"))?;
        all.retain(|c| label(c, "home") == home);
        Ok(all)
    }

    /// The project and preview of each matching app that is up. Without `lock`, which a start can
    /// hold for minutes, so it removes nothing and does not read container logs.
    pub fn links(&self, mut keep: impl FnMut(&str, &str) -> bool) -> Result<Vec<(String, Preview)>, String> {
        let now = unix_now();
        let links = self.all()?.into_iter()
            .filter(|c| !is_over(c, now) && !label(c, "url").is_empty() && keep(label(c, "project"), label(c, "slice")))
            .map(|c| (label(&c, "project").to_string(), self.read_state(&c, false)));
        Ok(links.filter(|(_, p)| p.state == "up").collect())
    }

    /// `all`, after those that are over are gone. Call it under `lock`.
    fn tidy(&self, now: i64) -> Result<Vec<Value>, String> {
        let all = self.all()?;
        let (over, live): (Vec<_>, Vec<_>) = all.into_iter().partition(|c| is_over(c, now) || self.finished(c));
        for c in over {
            self.delete(c["name"].as_str().unwrap_or_default())?;
        }
        Ok(live)
    }

    /// Whether the slice is merged, closed or cleaned up, also by a `hive cleanup` on the host.
    fn finished(&self, c: &Value) -> bool {
        let state = read_slice_state(&self.settings.hive_home, label(c, "project"), label(c, "slice")).unwrap_or_default();
        matches!(state["status"].as_str(), Some("merged" | "closed" | "cleaned"))
            || state["cleaned_at"].as_str().is_some_and(|s| !s.is_empty())
    }

    /// Removes the previews that are over, of all projects. hived calls it about every minute.
    pub fn sweep(&self, now: i64) -> Result<(), String> {
        let _g = lock();
        self.tidy(now).map(|_| ())
    }

    pub fn list(&self, project: &str) -> Result<Vec<Preview>, String> {
        let _g = lock();
        self.of(project)
    }

    fn of(&self, project: &str) -> Result<Vec<Preview>, String> {
        let project = hive_core::slug(project);
        let all = self.tidy(unix_now())?;
        Ok(all.iter().filter(|c| label(c, "project") == project).map(|c| self.read(c)).collect())
    }

    fn read(&self, c: &Value) -> Preview {
        self.read_state(c, true)
    }

    fn read_state(&self, c: &Value, with_log: bool) -> Preview {
        let name = c["name"].as_str().unwrap_or_default();
        let tail = if with_log { format!("; echo; tail -c {LOG_MAX} log 2>/dev/null || true") } else { String::new() };
        let look = format!("cd {RUN} && head -c 8 code 2>/dev/null || exit 0{tail}");
        let mut cmd = self.rt.command();
        cmd.args(["exec", name, "--", "sh", "-c", &look]);
        let (state, log) = match read_bounded(cmd, READ_TIMEOUT, if with_log { LOG_MAX + 1024 } else { 64 }) {
            Ok(out) => {
                let (code, log) = out.split_once('\n').unwrap_or((out.as_str(), ""));
                let state = match code.trim() {
                    "" => "starting",
                    "0" => "up",
                    _ => "failed",
                };
                // Output that is not UTF-8 can grow when it is read.
                let log = if with_log && state == "failed" { log.trim() } else { "" };
                let from = log.len().saturating_sub(LOG_MAX);
                let from = (from..=log.len()).find(|i| log.is_char_boundary(*i)).unwrap_or(0);
                (state, log[from..].into())
            }
            Err(_) => ("failed", "cannot read the preview".into()),
        };
        Preview {
            name: name.into(),
            slice: label(c, "slice").into(),
            slot: label(c, "slot").into(),
            port: label(c, "port").parse().unwrap_or(0),
            commit: label(c, "commit").into(),
            url: label(c, "url").into(),
            state,
            since: label(c, "since").parse().unwrap_or(0),
            log,
        }
    }

    /// Makes the slot's container and begins the start command in it; `list` says how that ends.
    /// `git`: [`crate::role_box::host_git`] on the slice's worktree.
    pub fn start(&self, project: &str, want: &Want, git: Command) -> Result<(), String> {
        valid_want(want)?;
        let _g = lock();
        let existing = self.of(project)?;
        if let Some(p) = existing.iter().find(|p| p.slice != want.slice && p.slot == want.slot && p.state != "failed") {
            return Err(format!("the slot {} belongs to {}", p.slot, p.slice));
        }
        for p in existing.iter().filter(|p| p.slice == want.slice || p.slot == want.slot) {
            self.delete(&p.name)?;
        }
        port_free(want)?;
        // One name for one slot: Incus itself refuses a second container.
        let key = format!("{}\n{}\n{}", self.home(), hive_core::slug(project), want.slot);
        let name = format!("hive-pv-{}", &hash_token(&key)[..16]);
        let made = self.make(project, want, git, &name);
        if made.is_err() {
            let _ = self.delete(&name);
        }
        made
    }

    fn make(&self, project: &str, want: &Want, git: Command, name: &str) -> Result<(), String> {
        let network = self.settings.network.as_deref();
        let network = network.ok_or("HIVED_INCUS_NETWORK is not set (docs/role-containers.md)")?;
        self.rt.check_network(network)?;
        for step in self.steps(project, want, network, name) {
            let step: Vec<&str> = step.iter().map(String::as_str).collect();
            self.incus(&step).map_err(|e| why_not_started(want, e))?;
        }
        self.rt.wait_for_route(name)?;

        let mut git = git;
        git.args(["archive", "--format=tar", &want.commit]);
        let mut git = git.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let tar = git.stdout.take().ok_or("git has no output")?;
        let unpack = format!("mkdir -p {APP} && tar -x --no-same-owner -C {APP}");
        let unpacked = self.rt.exec_with(name, &unpack, tar.into());
        let packed = git.wait().is_ok_and(|s| s.success());
        if !packed || !unpacked {
            return Err(format!("cannot copy the commit {} into the preview", want.commit));
        }

        let (read, mut write) = std::io::pipe().map_err(|e| e.to_string())?;
        let script = script(want);
        // From a thread: it can be longer than the pipe.
        let sender = std::thread::spawn(move || std::io::Write::write_all(&mut write, script.as_bytes()).is_ok());
        let put = format!("umask 077 && mkdir -p {RUN} && cat > {RUN}/start.sh");
        let put = self.rt.exec_with(name, &put, read.into());
        if !sender.join().unwrap_or(false) || !put {
            return Err("cannot hand the start command to the preview".into());
        }
        let begin = format!(
            "cd {RUN} && setsid sh -c 'timeout -k 10 {} sh start.sh > log 2>&1; echo $? > code.x; mv code.x code' \
             > /dev/null 2>&1 < /dev/null &",
            want.timeout
        );
        self.incus(&["exec", name, "--", "sh", "-c", &begin])?;
        self.incus(&["config", "set", name, "user.hive.ready=1"]).map(|_| ())
    }

    /// The `incus` calls that make and start the container. Nothing of `command` is in them, and of `env`
    /// only the slot's address.
    fn steps(&self, project: &str, want: &Want, network: &str, name: &str) -> Vec<Vec<String>> {
        let s = self.settings;
        let mut init = vec!["init".to_string(), self.rt.image.clone(), name.into()];
        for kv in [
            format!("limits.cpu={}", s.cpus),
            format!("limits.memory={}", s.memory),
            "limits.memory.swap=false".into(),
            format!("limits.processes={}", s.processes),
            "security.privileged=false".into(),
            "security.nesting=false".into(),
            // After a reboot its app would not run: it stays stopped, and the sweep frees the slot.
            "boot.autostart=false".into(),
            format!("user.hive.home={}", self.home()),
            format!("user.hive.project={}", hive_core::slug(project)),
            format!("user.hive.slot={}", want.slot),
            format!("user.hive.slice={}", want.slice),
            format!("user.hive.port={}", want.port),
            format!("user.hive.commit={}", want.commit),
            format!("user.hive.url={}", want.env.get("HIVE_PREVIEW_URL").map_or("", String::as_str)),
            format!("user.hive.since={}", unix_now()),
            format!("user.hive.idle={}", want.idle),
        ] {
            init.extend(["--config".into(), kv]);
        }
        let to = |side: &str| format!("{side}=tcp:127.0.0.1:{}", want.port);
        let words = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        vec![
            init,
            words(&["config", "device", "override", name, "root", &format!("size={DISK}")]),
            words(&[
                "config", "device", "add", name, "eth0", "nic", &format!("network={network}"), "name=eth0",
                "security.port_isolation=true", "security.mac_filtering=true", "security.ipv4_filtering=true",
            ]),
            words(&["config", "device", "add", name, "web", "proxy", &to("listen"), &to("connect")]),
            words(&["start", name]),
        ]
    }

    /// Ends the slice's preview, if it has one.
    pub fn stop(&self, project: &str, slice: &str) -> Result<(), String> {
        let _g = lock();
        let project = hive_core::slug(project);
        for c in self.tidy(unix_now())? {
            if label(&c, "project") == project && label(&c, "slice") == slice {
                self.delete(c["name"].as_str().unwrap_or_default())?;
            }
        }
        Ok(())
    }
}

/// The answer to a line of `hive rpc` about previews; `None` for every other line.
pub(crate) fn reply(svc: &Supervisor, who: &Caller, msg: &Value) -> Option<Value> {
    let (start, stop) = (&msg["preview_start"], msg["preview_stop"].as_str());
    if msg["previews"] != true && !start.is_object() && stop.is_none() {
        return None;
    }
    let slice = stop.or(start["slice"].as_str());
    let own = who.role == SessionRole::Queen
        || (who.role == SessionRole::Guard && (slice.is_none() || slice == who.slice.as_deref()));
    let run = || {
        if !own {
            return Err("only the Queen and the slice's guard have its preview".to_string());
        }
        let settings = svc.role_box.as_deref().ok_or("hived has no settings for role containers")?;
        let all = Previews::new(svc.runtime.incus().ok_or("previews need Incus")?, settings);
        if let Some(slice) = stop {
            return all.stop(&who.project, slice).map(|()| json!({ "stopped": true }));
        }
        if !start.is_object() {
            return all.list(&who.project).map(|p| json!({ "previews": p }));
        }
        // Not serde's own words: they can repeat a value.
        let want: Want = serde_json::from_value(start.clone()).map_err(|_| "not a start of a preview")?;
        valid_want(&want)?;
        let tree = settings.hive_home.join("worktrees").join(hive_core::slug(&who.project)).join(&want.slice);
        let git = host_git(&svc.store, &who.project, &tree)?.ok_or("add the project's main folder in Hive")?;
        all.start(&who.project, &want, git).map(|()| json!({ "started": true }))
    };
    Some(run().unwrap_or_else(|e| json!({ "error": e })))
}

/// Whether the slot's port is free, in words of our own: those of Incus differ from time to time.
fn port_free(want: &Want) -> Result<(), String> {
    match std::net::TcpListener::bind(("127.0.0.1", want.port)) {
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Err(format!(
            "the port {} of the slot {} is in use by another program on this machine", want.port, want.slot
        )),
        _ => Ok(()),
    }
}

/// The error of Incus, after ours if the port was taken since the check.
fn why_not_started(want: &Want, e: String) -> String {
    match port_free(want) {
        Err(ours) => format!("{ours}: {e}"),
        Ok(()) => e,
    }
}

fn valid_want(want: &Want) -> Result<(), String> {
    let hex = want.commit.len() >= 40 && want.commit.chars().all(|c| c.is_ascii_hexdigit());
    let slot_ok = !want.slot.is_empty() && want.slot.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    let slice_ok = !want.slice.is_empty() && want.slice == hive_core::slug(&want.slice);
    let var = |k: &String| {
        !k.starts_with(|c: char| c.is_ascii_digit()) && !k.is_empty()
            && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    if !hex || want.port == 0 || !slice_ok || !slot_ok || want.timeout == 0 || want.idle <= 0 {
        return Err("a preview needs a slice, a slot, a commit, a port, a timeout and an idle time".into());
    }
    if !want.env.keys().all(var) {
        return Err("preview.env has a name that is not a variable".into());
    }
    Ok(())
}

/// Runs `cmd` with a hard timeout and stdout byte cap (stderr dropped), so an untrusted container
/// cannot hang `LOCK` or exhaust host memory.
fn read_bounded(mut cmd: Command, timeout: std::time::Duration, limit: usize) -> Result<String, String> {
    use std::io::Read as _;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take((limit + 1) as u64).read_to_end(&mut buf);
        buf
    });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err("timed out".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let bytes = reader.join().unwrap_or_default();
    if !status.success() || bytes.len() > limit {
        return Err("failed".into());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads `state/<project>/slices/<slice>/state.json` without following symlinks in any component.
fn read_slice_state(hive_home: &std::path::Path, project: &str, slice: &str) -> Option<Value> {
    use std::io::Read as _;
    if project.is_empty() || slice.is_empty() || project != hive_core::slug(project) || slice != hive_core::slug(slice) {
        return None;
    }
    let root = cap_std::fs::Dir::open_ambient_dir(hive_home.join("state").join(project), cap_std::ambient_authority()).ok()?;
    let slices = root.symlink_metadata("slices").ok()?.is_dir().then(|| root.open_dir("slices").ok())??;
    let dir = slices.symlink_metadata(slice).ok()?.is_dir().then(|| slices.open_dir(slice).ok())??;
    let mut opts = cap_std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    cap_std::fs::OpenOptionsExt::custom_flags(&mut opts, 0x800);
    let file = dir.symlink_metadata("state.json").ok()?.is_file().then(|| dir.open_with("state.json", &opts).ok())??.into_std();
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() >= 64 * 1024 {
        return None;
    }
    let mut text = String::new();
    file.take(64 * 1024).read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok()
}

/// One look at all previews of this hived, if it has role containers at all.
pub(crate) fn sweep(svc: &Supervisor) -> Result<(), String> {
    match (svc.runtime.incus(), svc.role_box.as_deref()) {
        (Some(rt), Some(settings)) if settings.network.is_some() => Previews::new(rt, settings).sweep(unix_now()),
        _ => Ok(()),
    }
}

fn script(want: &Want) -> String {
    let quote = |v: &String| hive_core::shlex_join(std::slice::from_ref(v));
    let vars: String = want.env.iter().map(|(k, v)| format!("export {k}={}\n", quote(v))).collect();
    format!("{vars}cd {APP} || exit 1\n{}\n", want.command)
}

#[cfg(test)]
#[path = "../tests/unit/role_preview.rs"]
mod tests;
