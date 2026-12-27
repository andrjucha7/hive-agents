use crate::role_api::{MAX_RUN, founder_on_host, hive_in};
use crate::role_preview::Previews;
use crate::server::AppState;
use crate::store::Store;
use crate::supervisor::Supervisor;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, Serialize)]
pub struct SliceOverview {
    pub project: String,
    pub slice: String,
    pub status: String,
    pub role: Option<String>,
    pub pr: Option<Value>,
    pub preview_url: Option<String>,
    pub preview_slot: Option<String>,
    pub bugs_open: bool,
    /// The founder signed off the commit that the PR has now.
    pub founder_signed_off: bool,
    /// The sign-off is for an older commit.
    pub founder_signed_off_old: bool,
    /// Its worker and guard run in containers.
    #[serde(skip)]
    pub boxed: bool,
    /// The named lane, such as "contracts".
    pub lane: Option<String>,
    /// "fast" or "full", once the queen has chosen.
    pub merge: Option<&'static str>,
    pub after: Vec<String>,
    /// What `hive size` counted last.
    pub size: Option<Value>,
    pub summary: Option<String>,
    pub report: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectOverview {
    pub name: String,
    pub slices: Vec<SliceOverview>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BugRoundRequest {
    pub description: String,
}

/// As in `bin/hive`.
pub const BUG_MAX: usize = 8000;
/// Maximum size of a slice's state or report file read for the dashboard.
const STATE_FILE_MAX: u64 = 1024 * 1024;

fn state_root() -> PathBuf {
    hive_core::hive_home().join("state")
}

/// Reads `state/<project>/slices/<slice>/<name>` without following symlinks or blocking on pipes.
fn read_slice_file(project: &str, slice: &str, name: &str) -> Option<String> {
    use std::io::Read as _;
    let (p, s) = (hive_core::slug(project), hive_core::slug(slice));
    if p.is_empty() || s.is_empty() || p != project || s != slice { return None; }
    let root = cap_std::fs::Dir::open_ambient_dir(state_root().join(&p), cap_std::ambient_authority()).ok()?;
    let slices = root.symlink_metadata("slices").ok()?.is_dir().then(|| root.open_dir("slices").ok())??;
    let dir = slices.symlink_metadata(&s).ok()?.is_dir().then(|| slices.open_dir(&s).ok())??;
    let mut opts = cap_std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    cap_std::fs::OpenOptionsExt::custom_flags(&mut opts, 0x800);
    let file = dir.symlink_metadata(name).ok()?.is_file().then(|| dir.open_with(name, &opts).ok())??.into_std();
    if !file.metadata().ok().is_some_and(|m| m.is_file() && m.len() < STATE_FILE_MAX) { return None; }
    let mut text = String::new();
    file.take(STATE_FILE_MAX).read_to_string(&mut text).ok()?;
    Some(text)
}

fn is_boxed(project: &str, st: &Value) -> bool {
    st["box"] == true || hive_core::hive_home().join("role-hooks").join(project).is_dir()
}

/// The folders in `dir`, by name, without following symlinks.
fn folders(dir: &Path) -> Vec<(String, PathBuf)> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut out: Vec<_> = entries
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .collect();
    out.sort();
    out
}

pub fn scan_projects() -> Vec<ProjectOverview> {
    folders(&state_root())
        .into_iter()
        .filter(|(_, dir)| dir.join("slices").is_dir())
        .map(|(name, dir)| ProjectOverview {
            slices: scan_slices_in(&name, &dir.join("slices")),
            name,
        })
        .collect()
}

/// The slices of the state folder `project`; none if there is no such project.
pub fn scan_slices(project: &str) -> Vec<SliceOverview> {
    let project = hive_core::slug(project);
    if project.is_empty() {
        return Vec::new();
    }
    scan_slices_in(&project, &state_root().join(&project).join("slices"))
}

fn scan_slices_in(project: &str, slices_dir: &Path) -> Vec<SliceOverview> {
    folders(slices_dir)
        .into_iter()
        .filter_map(|(slice, _)| read_slice(project, slice))
        .collect()
}

/// The change time and length of every slice's state file, by project and slice.
pub fn state_files() -> BTreeMap<(String, String), (SystemTime, u64)> {
    let mut out = BTreeMap::new();
    for (project, dir) in folders(&state_root()) {
        for (slice, dir) in folders(&dir.join("slices")) {
            let meta = fs::metadata(dir.join("state.json"));
            if let Ok((at, len)) = meta.and_then(|m| Ok((m.modified()?, m.len()))) {
                out.insert((project.clone(), slice), (at, len));
            }
        }
    }
    out
}

fn read_slice(project: &str, slice: String) -> Option<SliceOverview> {
    let raw: Value = serde_json::from_str(&read_slice_file(project, &slice, "state.json")?).ok()?;
    let boxed = is_boxed(project, &raw);
    let st = raw.as_object()?;
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    let file = |name: &str| {
        let text = read_slice_file(project, &slice, name)?;
        Some(text.trim().to_string()).filter(|s| !s.is_empty())
    };
    let preview = st.get("preview");
    let after = st.get("after").and_then(Value::as_array);
    let bugs_open = st.get("bugs_open").and_then(Value::as_bool) == Some(true);
    let signed = text(st.get("founder_approved_at")).is_some_and(|s| !s.is_empty());
    let commit = |k: &str| st.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    let current = commit("pushed_sha").is_some() && commit("founder_approved_sha") == commit("pushed_sha");
    Some(SliceOverview {
        project: project.to_string(),
        slice: slice.clone(),
        status: text(st.get("status")).unwrap_or_else(|| "unknown".into()),
        role: text(st.get("role")),
        pr: st.get("pr").cloned(),
        preview_url: text(preview.and_then(|p| p.get("url"))),
        preview_slot: text(preview.and_then(|p| p.get("slot"))),
        bugs_open,
        founder_signed_off: signed && current && !bugs_open,
        founder_signed_off_old: signed && !current && !bugs_open,
        boxed,
        lane: text(st.get("lane")),
        merge: (st.get("fast").and_then(Value::as_bool))
            .map(|fast| if fast { "fast" } else { "full" }),
        after: (after.into_iter().flatten())
            .filter_map(|v| text(Some(v)))
            .collect(),
        size: st.get("size").filter(|v| !v.is_null()).cloned(),
        summary: file("summary.md"),
        report: file("report.md"),
    })
}

/// Adds the previews that are up in containers of their own: `state.json` does not name them.
pub fn add_box_previews<'a>(svc: &Supervisor, slices: impl Iterator<Item = &'a mut SliceOverview>) {
    let ended = |s: &SliceOverview| matches!(s.status.as_str(), "merged" | "closed" | "cleaned");
    let mut slices: Vec<_> = slices.filter(|s| s.boxed && !ended(s)).collect();
    let (Some(rt), Some(settings), false) = (svc.runtime.incus(), svc.role_box.as_deref(), slices.is_empty()) else {
        return;
    };
    let want: HashSet<(&str, &str)> = slices.iter().map(|s| (s.project.as_str(), s.slice.as_str())).collect();
    match Previews::new(rt, settings).links(|p, s| want.contains(&(p, s))) {
        Ok(links) => {
            for (project, p) in links {
                for s in slices.iter_mut().filter(|s| s.project == project && s.slice == p.slice) {
                    (s.preview_url, s.preview_slot) = (Some(p.url.clone()), Some(p.slot.clone()));
                }
            }
        }
        Err(e) => eprintln!("hived: cannot read the previews: {e}"),
    }
}

/// How long a click on Start waits for a preview in a container. A proxy ends a request after about 100 s.
const PREVIEW_WAIT: Duration = Duration::from_secs(60);

/// Runs a command of the founder on a slice, `bug`, `signoff` or `preview`, and returns what `hive` says.
/// It runs in the project's main checkout: a worker can write the settings in the slice's worktree,
/// and they name commands that run on the host. No shell reads `args`.
pub async fn founder_command(svc: AppState, project: &str, slice: &str, cmd: &'static str, before: &[&str], after: &[&str]) -> Result<String, String> {
    let (project, slice) = (hive_core::slug(project), hive_core::slug(slice));
    if project.is_empty() || slice.is_empty() {
        return Err("invalid project or slice name".into());
    }
    let args: Vec<String> = before.iter().copied().chain([slice.as_str()]).chain(after.iter().copied()).map(str::to_string).collect();
    // In a task of its own: a page that goes away must not leave the command half done.
    let task = tokio::spawn(async move {
        let (store, name) = (svc.store.clone(), project.clone());
        let found = tokio::task::spawn_blocking(move || main_of(&store, &name, &slice));
        let (main, boxed) = found.await.map_err(|e| e.to_string())??;
        let until = Instant::now() + PREVIEW_WAIT;
        loop {
            let (code, out, err) = if boxed {
                let a = founder_on_host(&svc, &project, &main, cmd, &args).await?;
                let text = |k: &str| a[k].as_str().unwrap_or_default().trim().to_string();
                (a["code"].as_i64(), text("out"), text("err"))
            } else {
                let mut hive = hive_in(&main);
                hive.arg(cmd).args((cmd == "bug").then_some("--app")).args(&args);
                let running = svc.hive_calls.clone();
                let run = tokio::task::spawn_blocking(move || {
                    let _running = running;
                    // `hive` ends a preview's own command by the project's settings.
                    hive_core::run_command_with_timeout(hive, (cmd != "preview").then_some(MAX_RUN))
                });
                let o = run.await.map_err(|e| e.to_string())?.map_err(|e| format!("cannot run hive {cmd}: {e}"))?;
                if o.timed_out {
                    return Err(format!("hive {cmd} took too long and was stopped"));
                }
                (Some(o.status_code.into()), o.stdout.trim().to_string(), o.stderr.trim().to_string())
            };
            let starts = boxed && code == Some(75) && out.starts_with("the preview starts");
            if starts && Instant::now() < until {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            if cmd == "preview" {
                svc.events.publish(json!({"type": "round_changed", "project": project}));
            }
            return match code {
                _ if starts => Ok("The preview still starts. Click Start Preview again in a minute to see how it ends.".into()),
                Some(0) => Ok(out),
                _ => Err(if err.is_empty() { out } else { err.trim_start_matches("hive: ").to_string() }),
            };
        }
    });
    task.await.map_err(|e| e.to_string())?
}

/// The main checkout of the slice's project, and whether the slice belongs to a container round.
fn main_of(store: &Store, project: &str, slice: &str) -> Result<(PathBuf, bool), String> {
    let text = read_slice_file(project, slice, "state.json").ok_or_else(|| format!("slice {project}/{slice} not found"))?;
    let st: Value = serde_json::from_str(&text).map_err(|_| "invalid slice state.json")?;
    let field = |k: &str| st[k].as_str().filter(|s| !s.is_empty());
    let wt = field("worktree").ok_or_else(|| format!("slice {project}/{slice} has no worktree"))?;
    let main = crate::role_box::main_checkout(store, project, Path::new(wt), field("main"))?;
    Ok((main, is_boxed(project, &st)))
}
