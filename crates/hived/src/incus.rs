use crate::role_box::{self, RoleBox};
use crate::snippets::run::run_quiet;
use crate::store::SessionRole;
use serde_json::Value;
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct ContainerSpec {
    pub name: String,
    pub project: String,
    pub slice: Option<String>,
    pub role: SessionRole,
    pub worktree: String,
    pub command: Vec<String>,
    pub env: HashMap<String, String>,
    /// Folders, sign-in, network and limits. `None`: only the worktree at `/work`.
    pub role_box: Option<RoleBox>,
}

impl ContainerSpec {
    pub fn role_env(&self) -> HashMap<String, String> {
        let mut out = self.env.clone();
        out.insert("HIVE_PROJECT".into(), self.project.clone());
        out.insert("HIVE_ROLE".into(), self.role.as_str().into());
        if let Some(ref s) = self.slice {
            out.insert("HIVE_SLICE".into(), s.clone());
        }
        if self.role != SessionRole::Chat { // the host pushes: no role has a GitHub sign-in
            out.insert("GH_TOKEN".into(), String::new());
            out.insert("GITHUB_TOKEN".into(), String::new());
            out.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
            out.insert("GIT_ASKPASS".into(), "/bin/false".into());
        }
        out
    }
}

pub trait ContainerRuntime: Send + Sync {
    fn runtime_name(&self) -> &'static str;
    fn start_container(&self, spec: &ContainerSpec) -> Result<(), String>;
    /// An error means that nobody could look: the container may well be alive.
    fn is_alive(&self, container: &str) -> Result<bool, String>;
    /// The same without a look inside, for a container that runs no command of its own.
    fn is_up(&self, container: &str) -> Result<bool, String> {
        self.is_alive(container)
    }
    fn stop_and_delete(&self, container: &str) -> Result<(), String>;
    /// For previews, which need more than the calls above.
    fn incus(&self) -> Option<&IncusCliRuntime> {
        None
    }
}

/// How long `incus` may take to answer what it knows, such as a list.
const LOOK_LIMIT: Duration = Duration::from_secs(10);
/// How long the look at the process inside a container may take.
const CHECK_LIMIT: Duration = Duration::from_secs(5);
/// How long any other call may take, such as making a container.
const CALL_LIMIT: Duration = Duration::from_secs(5 * 60);

pub struct IncusCliRuntime {
    pub image: String,
    pub incus_project: String,
}

impl IncusCliRuntime {
    pub fn new(image: impl Into<String>, incus_project: impl Into<String>) -> Self {
        Self {
            image: image.into(),
            incus_project: incus_project.into(),
        }
    }

    pub(crate) fn command(&self) -> std::process::Command {
        let mut cmd = crate::child_start::command("incus");
        if !self.incus_project.is_empty() && self.incus_project != "default" {
            cmd.args(["--project", &self.incus_project]);
        }
        cmd
    }

    /// Runs `script` in the container with `input`. Whether it worked, and never what it said.
    pub(crate) fn exec_with(&self, name: &str, script: &str, input: std::process::Stdio) -> bool {
        let mut cmd = self.command();
        cmd.args(["exec", name, "--", "sh", "-c", script]).stdin(input);
        run_quiet(cmd, CALL_LIMIT).is_some_and(|status| status.success())
    }

    pub(crate) fn run_incus(&self, args: &[&str]) -> Result<(bool, String, String), String> {
        let looks = matches!(args.first(), Some(&"list" | &"query"));
        let limit = if looks { LOOK_LIMIT } else { CALL_LIMIT };
        let mut cmd = self.command();
        cmd.args(args);
        let out = hive_core::run_command_with_timeout(cmd, Some(limit))
            .map_err(|e| format!("failed to execute incus: {e}"))?;
        if out.timed_out {
            let what = args.first().unwrap_or(&"");
            return Err(format!("incus {what} did not answer within {} s", limit.as_secs()));
        }
        Ok((out.status_code == 0, out.stdout, out.stderr))
    }

    /// Reads `/1.0/<path>` of the Incus project.
    fn query(&self, path: &str) -> Result<Value, String> {
        let project = match self.incus_project.as_str() {
            "" => "default",
            p => p,
        };
        let (ok, out, err) = self.run_incus(&["query", &format!("/1.0/{path}?project={project}")])?;
        if !ok {
            return Err(format!("cannot read {path} from incus: {}", err.trim()));
        }
        serde_json::from_str(&out).map_err(|e| format!("cannot read {path} from incus: {e}"))
    }

    /// Whether the network keeps its containers away from this machine.
    pub(crate) fn check_network(&self, network: &str) -> Result<(), String> {
        let net = self.query(&format!("networks/{}", role_box::api_name(network)?))?;
        let acls = net["config"]["security.acls"].as_str().unwrap_or_default();
        let acls = acls.split(',').map(str::trim).filter(|a| !a.is_empty());
        let acls = acls.map(|a| self.query(&format!("network-acls/{}", role_box::api_name(a)?)));
        let acls = acls.collect::<Result<Vec<_>, _>>()?;
        role_box::check_network(&net, &acls, &host_addresses()?)
    }

    /// Up to 20 s for a default route.
    pub(crate) fn wait_for_route(&self, name: &str) -> Result<(), String> {
        let ready = "for i in $(seq 100); do grep -q '^eth0.00000000' /proc/net/route && exit 0; sleep 0.2; done; \
                     echo 'eth0 got no default route' >&2; exit 1";
        let (ok, _, err) = self.run_incus(&["exec", name, "--", "sh", "-c", ready])?;
        ok.then_some(()).ok_or_else(|| format!("cannot prepare {name}: {}", err.trim()))
    }

    /// Checks the network, then makes and starts the container and waits for its address.
    fn start_box(&self, b: &RoleBox, name: &str) -> Result<(), String> {
        self.check_network(&b.network)?;
        for step in b.incus_steps(&self.image, name) {
            let args: Vec<&str> = step.iter().map(String::as_str).collect();
            let (ok, _, err) = self.run_incus(&args)?;
            if !ok {
                let what = args[..args.len().min(5)].join(" ");
                return Err(format!("incus {what} failed: {}", err.trim()));
            }
        }
        self.wait_for_route(name)?;
        // A slice's git hooks call hive by its host path.
        let ready = "[ -z \"$1\" ] || [ -e \"$1\" ] || \
                     { mkdir -p \"${1%/*}\" && ln -s /usr/local/bin/hive \"$1\"; }";
        let hive = b.hive.as_deref().map(|p| p.to_string_lossy()).unwrap_or_default();
        let (ok, _, err) =
            self.run_incus(&["exec", name, "--", "sh", "-c", ready, "hive-ready", &hive])?;
        if !ok {
            return Err(format!("cannot prepare {name}: {}", err.trim()));
        }
        b.hand_session_token(&self.incus_project, name)
    }
}

/// This machine's IPv4 addresses, without loopback.
fn host_addresses() -> Result<Vec<Ipv4Addr>, String> {
    let out = crate::child_start::command("ip").args(["-j", "-4", "addr"]).output();
    let out = out.map_err(|e| format!("cannot list this machine's addresses: {e}"))?;
    let links: Vec<Value> = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("cannot list this machine's addresses: {e}"))?;
    let all = links.iter().flat_map(|l| l["addr_info"].as_array().into_iter().flatten());
    let all = all.filter_map(|a| a["local"].as_str()?.parse().ok());
    Ok(all.filter(|ip: &Ipv4Addr| !ip.is_loopback()).collect())
}

impl ContainerRuntime for IncusCliRuntime {
    fn runtime_name(&self) -> &'static str {
        "incus"
    }

    fn incus(&self) -> Option<&IncusCliRuntime> {
        Some(self)
    }

    fn start_container(&self, spec: &ContainerSpec) -> Result<(), String> {
        // Ensure no stale container with the same name exists before launch.
        let _ = self.run_incus(&["delete", "--force", &spec.name]);

        if let Some(b) = &spec.role_box {
            if let Err(e) = self.start_box(b, &spec.name) {
                let _ = self.run_incus(&["delete", "--force", &spec.name]);
                return Err(e);
            }
        } else {
            let (ok, _, err) = self.run_incus(&["launch", &self.image, &spec.name])?;
            if !ok {
                return Err(format!("incus launch {} failed: {}", spec.name, err.trim()));
            }
        }

        let cleanup_err = |e: String| {
            let _ = self.run_incus(&["delete", "--force", &spec.name]);
            e
        };
        if spec.role_box.is_none()
            && !spec.worktree.is_empty() && std::path::Path::new(&spec.worktree).exists() {
            let source_arg = format!("source={}", spec.worktree);
            let (ok, _, err) = self.run_incus(&[
                "config",
                "device",
                "add",
                &spec.name,
                "work",
                "disk",
                &source_arg,
                "path=/work",
                "shift=true",
            ]).map_err(cleanup_err)?;
            if !ok {
                let _ = self.run_incus(&["delete", "--force", &spec.name]);
                return Err(format!(
                    "incus mount worktree failed for {}: {}",
                    spec.name,
                    err.trim()
                ));
            }
        }

        if !spec.command.is_empty() {
            let cwd = spec.role_box.as_ref().map_or("/work", |b| b.cwd.as_str());
            let mut exec_args: Vec<String> =
                vec!["exec".into(), spec.name.clone(), "--cwd".into(), cwd.into()];
            for (k, v) in spec.role_env() {
                exec_args.push("--env".into());
                exec_args.push(format!("{k}={v}"));
            }
            let joined = hive_core::shlex_join(&spec.command);
            let bg = format!("nohup {joined} >/tmp/hive-session.log 2>&1 </dev/null & echo $! > /tmp/hive-session.pid");
            exec_args.push("--".into());
            exec_args.push("sh".into());
            exec_args.push("-c".into());
            exec_args.push(bg);

            let refs: Vec<&str> = exec_args.iter().map(|s| s.as_str()).collect();
            let (ok, _, err) = self.run_incus(&refs).map_err(cleanup_err)?;
            if !ok {
                let _ = self.run_incus(&["delete", "--force", &spec.name]);
                return Err(format!(
                    "incus exec failed for {}: {}",
                    spec.name,
                    err.trim()
                ));
            }
        }

        Ok(())
    }

    fn is_up(&self, container: &str) -> Result<bool, String> {
        let (ok, stdout, err) = self.run_incus(&["list", container, "--format", "csv", "-c", "ns"])?;
        if !ok {
            return Err(format!("cannot list {container}: {}", err.trim()));
        }
        Ok(stdout.lines().any(|line| {
            let mut parts = line.split(',');
            parts.next() == Some(container) && parts.next() == Some("RUNNING")
        }))
    }

    fn is_alive(&self, container: &str) -> Result<bool, String> {
        if !self.is_up(container)? {
            return Ok(false);
        }
        // If a session pid file exists, verify that process is still alive inside the container.
        // Only code 3 says that it ended: a full container or a restart of Incus gives others.
        let look = "[ ! -f /tmp/hive-session.pid ] || kill -0 $(cat /tmp/hive-session.pid) 2>/dev/null || exit 3";
        let mut cmd = self.command();
        cmd.args(["exec", container, "--", "sh", "-c", look]).stdin(std::process::Stdio::null());
        match run_quiet(cmd, CHECK_LIMIT).and_then(|status| status.code()) {
            Some(0) => Ok(true),
            Some(3) => Ok(false),
            _ => Err(format!("cannot look into {container}")),
        }
    }

    fn stop_and_delete(&self, container: &str) -> Result<(), String> {
        let (ok, _, err) = self.run_incus(&["delete", "--force", container])?;
        if !ok && !err.contains("not found") && !err.contains("Instance not found") {
            return Err(format!(
                "incus delete {} failed: {}",
                container,
                err.trim()
            ));
        }
        Ok(())
    }
}

/// In-memory fake runtime for fast, deterministic unit and integration tests.
#[derive(Default)]
pub struct FakeRuntime {
    state: Mutex<FakeState>,
}

#[derive(Default)]
struct FakeState {
    containers: HashMap<String, FakeContainer>,
    starts: Vec<ContainerSpec>,
    deletes: Vec<String>,
    fail_starts: bool,
}

#[derive(Clone)]
struct FakeContainer {
    alive: bool,
    spec: ContainerSpec,
}

impl FakeRuntime {
    pub fn kill_container(&self, name: &str) {
        let mut st = self.state.lock().unwrap();
        if let Some(c) = st.containers.get_mut(name) {
            c.alive = false;
        }
    }

    pub fn set_fail_starts(&self, fail: bool) {
        self.state.lock().unwrap().fail_starts = fail;
    }

    pub fn start_count(&self, name: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .starts
            .iter()
            .filter(|s| s.name == name)
            .count()
    }

    pub fn delete_count(&self, name: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .deletes
            .iter()
            .filter(|n| n.as_str() == name)
            .count()
    }

    pub fn last_spec(&self, name: &str) -> Option<ContainerSpec> {
        self.state
            .lock()
            .unwrap()
            .containers
            .get(name)
            .map(|c| c.spec.clone())
    }
}

impl ContainerRuntime for FakeRuntime {
    fn runtime_name(&self) -> &'static str {
        "fake"
    }

    fn start_container(&self, spec: &ContainerSpec) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        if st.fail_starts {
            return Err("simulated start failure".into());
        }
        st.starts.push(spec.clone());
        st.containers.insert(
            spec.name.clone(),
            FakeContainer {
                alive: true,
                spec: spec.clone(),
            },
        );
        Ok(())
    }

    fn is_alive(&self, container: &str) -> Result<bool, String> {
        let st = self.state.lock().unwrap();
        Ok(st.containers.get(container).is_some_and(|c| c.alive))
    }

    fn stop_and_delete(&self, container: &str) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        st.deletes.push(container.to_string());
        st.containers.remove(container);
        Ok(())
    }
}
