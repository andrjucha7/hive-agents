use crate::config::{current_slice, Project, FINISHED};
use crate::{git, hive_push, now, run_shell, run_with_timeout, slug, ts_age, CmdOutput, HiveError, Result, EXIT_QUEUED};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

fn preview_env(pr: &Project, sid: &str, slot: &Map<String, Value>) -> Vec<(String, String)> {
    let slot_name = slot
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let slot_url = slot
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let slot_port = match slot.get("port") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };

    let mut env_pairs = vec![
        ("HIVE_SLICE".to_string(), sid.to_string()),
        ("HIVE_PREVIEW_SLOT".to_string(), slot_name.clone()),
        ("HIVE_PREVIEW_URL".to_string(), slot_url.clone()),
    ];
    let port_env = pr.cfg["ports"]["env"].as_str().unwrap_or("");
    if !slot_port.is_empty() && !port_env.is_empty() {
        env_pairs.push((port_env.to_string(), slot_port.clone()));
    }
    if let Some(env_map) = pr.cfg["preview"]["env"].as_object() {
        for (k, v) in env_map {
            let raw = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let formatted = raw
                .replace("{slice}", sid)
                .replace("{slot}", &slot_name)
                .replace("{port}", &slot_port)
                .replace("{url}", &slot_url);
            env_pairs.push((k.clone(), formatted));
        }
    }
    env_pairs
}

fn preview_run(
    pr: &Project,
    sid: &str,
    which: &str,
    slot: &Map<String, Value>,
) -> Option<CmdOutput> {
    let cmd = pr.cfg["preview"][which].as_str().unwrap_or("");
    if cmd.is_empty() {
        return None;
    }
    let cwd = pr
        .load(sid)
        .and_then(|st| st.get("worktree").and_then(|v| v.as_str()).map(PathBuf::from))
        .filter(|p| p.exists())
        .unwrap_or_else(|| pr.main.clone());
    let timeout_secs = pr.cfg["preview"]["timeout"].as_u64().unwrap_or(900);
    let env_pairs = preview_env(pr, sid, slot);
    let env_refs: Vec<(&str, &str)> = env_pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    match run_shell(
        cmd,
        Some(&cwd),
        Some(&env_refs),
        Some(Duration::from_secs(timeout_secs)),
    ) {
        Ok(res) if res.timed_out => Some(CmdOutput {
            status_code: 124,
            stdout: String::new(),
            stderr: format!("`{which}` timed out"),
            timed_out: true,
        }),
        Ok(res) => Some(res),
        Err(e) => Some(CmdOutput {
            status_code: 127,
            stdout: String::new(),
            stderr: e.to_string(),
            timed_out: false,
        }),
    }
}

pub fn preview_idle(pr: &Project, st: &Map<String, Value>) -> bool {
    let touched = st
        .get("preview")
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("touched_at"))
        .and_then(|v| v.as_str());
    let Some(t) = touched else {
        return false;
    };
    let idle_hours = pr.cfg["preview"]["idle_hours"].as_f64().unwrap_or(48.0);
    ts_age(t).is_some_and(|age| age > idle_hours * 3600.0)
}

pub fn preview_stop(pr: &Project, sid: &str) -> Result<()> {
    let mut st = pr.load(sid).unwrap_or_default();
    let Some(Value::Object(pv)) = st.remove("preview") else {
        return Ok(());
    };
    let pv_slot = pv
        .get("slot")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let slot = pr.cfg["preview"]["slots"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .filter_map(|v| v.as_object())
                .find(|s| s.get("name").and_then(|v| v.as_str()) == Some(pv_slot.as_str()))
                .cloned()
        })
        .unwrap_or_else(|| {
            let mut m = pv.clone();
            m.insert("name".into(), Value::String(pv_slot.clone()));
            m
        });
    if let Some(res) = preview_run(pr, sid, "stop", &slot)
        && res.status_code != 0
    {
        let msg = if !res.stderr.trim().is_empty() {
            res.stderr.trim()
        } else {
            res.stdout.trim()
        };
        let tail: String = msg
            .chars()
            .rev()
            .take(500)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        eprintln!("hive: stopping the preview of {sid} failed: {tail}");
    }
    pr.save(sid, &mut st)?;
    pr.log(&format!("{sid}: preview {pv_slot} stopped"));
    Ok(())
}

pub fn cmd_preview(args: &[String]) -> Result<()> {
    let usage = "usage: hive preview start [<slice>] | stop <slice> | list";
    let Some((sub, rest)) = args.split_first() else {
        return Err(HiveError::new(usage));
    };
    let pr = Project::find()?;
    let pc = &pr.cfg["preview"];
    let slots: Vec<Map<String, Value>> = pc["slots"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_object().cloned()).collect())
        .unwrap_or_default();

    if sub == "list" {
        let mut held: HashMap<String, String> = HashMap::new();
        for (k, s) in pr.slices() {
            if let Some(sn) = s
                .get("preview")
                .and_then(|v| v.as_object())
                .and_then(|m| m.get("slot"))
                .and_then(|v| v.as_str())
            {
                held.insert(sn.to_string(), k);
            }
        }
        for slot in &slots {
            let name = slot.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let url = slot.get("url").and_then(|v| v.as_str()).unwrap_or("-");
            let owner = held.get(name).map(|s| s.as_str()).unwrap_or("free");
            println!("{name}  {url}  {owner}");
        }
        return Ok(());
    }

    let sid = if let Some(s) = rest.first() {
        slug(s)
    } else if let Ok(env_s) = env::var("HIVE_SLICE")
        && !env_s.is_empty()
    {
        env_s
    } else {
        return Err(HiveError::new(usage));
    };
    if sub != "start" && sub != "stop" {
        return Err(HiveError::new(usage));
    }
    let Some(st) = pr.load(&sid) else {
        return Err(HiveError::new(format!("unknown slice {sid}")));
    };
    if sub == "stop" {
        preview_stop(&pr, &sid)?;
        println!("preview of {sid} stopped");
        return Ok(());
    }
    let start_cmd = pc["start"].as_str().unwrap_or("");
    if slots.is_empty() || start_cmd.is_empty() {
        return Err(HiveError::new(
            "this project has no previews; set [preview] start and [[preview.slots]] in .hive.toml or this machine's config",
        ));
    }
    let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if FINISHED.contains(&status) {
        return Err(HiveError::new(format!("{sid} is {status}; no preview")));
    }

    let mine = st
        .get("preview")
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("slot"))
        .and_then(|v| v.as_str());
    let mut held: Vec<(String, String)> = Vec::new();
    for (k, s) in pr.slices() {
        let s_status = s.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if k != sid
            && !FINISHED.contains(&s_status)
            && let Some(sn) = s
                .get("preview")
                .and_then(|v| v.as_object())
                .and_then(|m| m.get("slot"))
                .and_then(|v| v.as_str())
        {
            held.push((sn.to_string(), k));
        }
    }

    let slot = mine
        .and_then(|m| {
            slots
                .iter()
                .find(|s| s.get("name").and_then(|v| v.as_str()) == Some(m))
        })
        .or_else(|| {
            slots.iter().find(|s| {
                let name = s.get("name").and_then(|v| v.as_str()).unwrap_or("");
                !held.iter().any(|(h, _)| h == name)
            })
        });

    let Some(slot) = slot else {
        let busy = held
            .iter()
            .map(|(k, v)| format!("{k} ({v})"))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "all preview slots are busy: {busy}. Stop one with `hive preview stop <slice>`, or wait."
        );
        return Err(HiveError::with_code("", EXIT_QUEUED));
    };

    let res = preview_run(&pr, &sid, "start", slot).unwrap();
    if res.status_code != 0 {
        let combined = format!("{}{}", res.stdout, res.stderr);
        let lines: Vec<&str> = combined.trim().lines().collect();
        let tail = lines[lines.len().saturating_sub(40)..].join("\n");
        return Err(HiveError::new(format!(
            "the preview start command failed (exit {}):\n{tail}",
            res.status_code
        )));
    }
    let mut st = pr.load(&sid).unwrap_or_default();
    let old_started = st
        .get("preview")
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("started_at"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(now);
    let slot_name = slot.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let slot_url = slot.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let slot_port = slot.get("port").cloned().unwrap_or(Value::Null);
    st.insert(
        "preview".into(),
        json!({
            "slot": slot_name,
            "url": slot_url,
            "port": slot_port,
            "started_at": old_started,
            "touched_at": now(),
        }),
    );
    pr.save(&sid, &mut st)?;
    println!("preview of {sid}: {slot_url} (slot {slot_name})");
    Ok(())
}

pub fn cmd_screens(args: &[String]) -> Result<()> {
    if args.is_empty() {
        return Err(HiveError::new(
            "usage: hive screens <image> ...   (guard: puts screenshots on the screens branch for the PR)",
        ));
    }
    let pr = Project::find()?;
    let (sid, _) = current_slice(&pr)?;
    let files: Vec<PathBuf> = args.iter().map(PathBuf::from).collect();
    for f in &files {
        if !f.is_file() {
            return Err(HiveError::new(format!("no such file: {}", f.display())));
        }
    }
    let branch = pr.cfg["review"]["screens_branch"]
        .as_str()
        .unwrap_or("hive-screens")
        .to_string();
    let repo = pr.repo_slug()?;
    let idx = pr.slice_dir(&sid)?.join("screens.index");
    let idx_str = idx.to_string_lossy().into_owned();
    let env_idx = [("GIT_INDEX_FILE", idx_str.as_str())];

    let mut pushed = false;
    let mut last_err = String::new();
    for attempt in 0..4u64 {
        let remote_out = git(
            &["ls-remote", "origin", &format!("refs/heads/{branch}")],
            Some(&pr.main),
            false,
        )?;
        let parent = remote_out.split_whitespace().next().map(|s| s.to_string());
        let _ = fs::remove_file(&idx);
        if let Some(ref p) = parent {
            git(
                &[
                    "fetch",
                    "-q",
                    "origin",
                    &format!("+refs/heads/{branch}:refs/hive/screens"),
                ],
                Some(&pr.main),
                true,
            )?;
            let r = run_with_timeout("git", &["read-tree", p], Some(&pr.main), Some(&env_idx), None)
                .map_err(|e| HiveError::new(format!("git read-tree failed: {e}")))?;
            if r.status_code != 0 {
                return Err(HiveError::new(format!("git read-tree failed: {}", r.stderr.trim())));
            }
        } else {
            let r = run_with_timeout(
                "git",
                &["read-tree", "--empty"],
                Some(&pr.main),
                Some(&env_idx),
                None,
            )
            .map_err(|e| HiveError::new(format!("git read-tree failed: {e}")))?;
            if r.status_code != 0 {
                return Err(HiveError::new(format!("git read-tree failed: {}", r.stderr.trim())));
            }
        }
        for f in &files {
            let abs = fs::canonicalize(f).unwrap_or_else(|_| f.clone());
            let blob = git(
                &["hash-object", "-w", &abs.to_string_lossy()],
                Some(&pr.main),
                true,
            )?;
            let fname = f.file_name().unwrap_or_default().to_string_lossy();
            let cacheinfo = format!("100644,{blob},{sid}/{fname}");
            let r = run_with_timeout(
                "git",
                &["update-index", "--add", "--cacheinfo", &cacheinfo],
                Some(&pr.main),
                Some(&env_idx),
                None,
            )
            .map_err(|e| HiveError::new(format!("git update-index failed: {e}")))?;
            if r.status_code != 0 {
                return Err(HiveError::new(format!(
                    "git update-index failed: {}",
                    r.stderr.trim()
                )));
            }
        }
        let tree_res = run_with_timeout("git", &["write-tree"], Some(&pr.main), Some(&env_idx), None)
            .map_err(|e| HiveError::new(format!("git write-tree failed: {e}")))?;
        let tree = tree_res.stdout.trim().to_string();
        let mut ct_args = vec!["commit-tree", &tree];
        if let Some(ref p) = parent {
            ct_args.push("-p");
            ct_args.push(p);
        }
        ct_args.push("-F");
        ct_args.push("/dev/null");
        let commit = git(&ct_args, Some(&pr.main), true)?;
        let res = hive_push(&pr.main, &format!("{commit}:refs/heads/{branch}"), false)?;
        if res.status_code == 0 {
            pushed = true;
            break;
        }
        last_err = res.stderr.trim().to_string();
        thread::sleep(Duration::from_secs(1 + attempt));
    }
    if !pushed {
        return Err(HiveError::new(format!(
            "could not push the screenshots to {branch}: {last_err}"
        )));
    }
    let _ = fs::remove_file(&idx);
    for f in &files {
        let stem = Path::new(f)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let fname = f.file_name().unwrap_or_default().to_string_lossy();
        println!("![{stem}](https://github.com/{repo}/blob/{branch}/{sid}/{fname}?raw=true)");
    }
    Ok(())
}
