use crate::config::{current_slice, Project, FINISHED};
use crate::size::full_lane_if_oversize;
use crate::spawn::cmd_spawn;
use crate::status::{quarantine_line, quarantine_read, quota_remaining};
use crate::{git, hive_root, notify, notify_queen, now, parse_opts, slug, HiveError, Result};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

const QUARANTINE_MAX_DAYS: i64 = 7;

pub fn cmd_init(_args: &[String]) -> Result<()> {
    let top = PathBuf::from(git(&["rev-parse", "--show-toplevel"], None, true)?);
    let f = top.join(".hive.toml");
    if f.exists() {
        return Err(HiveError::new(format!("{} exists already", f.display())));
    }
    let tpl_path = hive_root().join("templates").join("hive.toml");
    let tpl = fs::read_to_string(&tpl_path)
        .map_err(|e| HiveError::new(format!("cannot read {}: {e}", tpl_path.display())))?;
    let name = top
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    fs::write(&f, tpl.replace("NAME", &name))
        .map_err(|e| HiveError::new(format!("cannot write {}: {e}", f.display())))?;
    println!(
        "wrote {}; fill in the commands, then run `hive` in a Herdr tab",
        f.display()
    );
    Ok(())
}

pub fn cmd_quota(_args: &[String]) -> Result<()> {
    match quota_remaining() {
        None => println!("usage left: unknown"),
        Some(left) => println!("usage left: {left}%"),
    }
    Ok(())
}

pub fn cmd_inbox(args: &[String]) -> Result<()> {
    let pr = Project::find()?;
    let f = pr.state_dir.join("queen-inbox.md");
    let content = fs::read_to_string(&f).unwrap_or_default();
    if content.trim().is_empty() {
        println!("no missed messages");
        return Ok(());
    }
    println!("{}", content.trim_end());
    if !args.iter().any(|a| a == "--keep") {
        let _ = fs::write(&f, "");
    }
    Ok(())
}

pub fn cmd_set(args: &[String]) -> Result<()> {
    if args.len() < 2 {
        return Err(HiveError::new(
            "usage: hive set <slice> key=value ...   (lists: after=a,b)",
        ));
    }
    let pr = Project::find()?;
    let sid = slug(&args[0]);
    if matches!(
        env::var("HIVE_ROLE").ok().as_deref(),
        Some("worker" | "guard")
    ) {
        return Err(HiveError::new(
            "only the queen (or the founder) changes a slice's state",
        ));
    }
    let mut st = pr.load(&sid).unwrap_or_else(|| {
        let mut m = Map::new();
        m.insert("slice".into(), Value::String(sid.clone()));
        m.insert("created_at".into(), Value::String(now()));
        m.insert("status".into(), Value::String("planned".into()));
        m
    });
    for kv in &args[1..] {
        let (k, v) = kv.split_once('=').unwrap_or((kv.as_str(), ""));
        if k == "after" {
            let list: Vec<Value> = v
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(slug(s)))
                .collect();
            st.insert(k.to_string(), Value::Array(list));
        } else if k == "oversize" && !v.is_empty() {
            let b = matches!(v.to_lowercase().as_str(), "true" | "1" | "yes");
            st.insert(k.to_string(), Value::Bool(b));
            full_lane_if_oversize(&mut st);
        } else if v.is_empty() {
            st.remove(k);
        } else {
            st.insert(k.to_string(), Value::String(v.to_string()));
        }
    }
    pr.save(&sid, &mut st)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&Value::Object(st)).unwrap()
    );
    Ok(())
}

pub fn cmd_ask(args: &[String]) -> Result<()> {
    if args.is_empty() {
        return Err(HiveError::new(
            "usage: hive ask \"<question>\"   (blocks only what depends on the answer)",
        ));
    }
    let pr = Project::find()?;
    let (sid, mut st) = current_slice(&pr)?;
    let q = args.join(" ").trim().to_string();
    let role = st.get("role").and_then(|v| v.as_str()).unwrap_or("None");
    let q_path = pr.slice_dir(&sid)?.join("question.md");
    let mut fh = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&q_path)
        .map_err(|e| HiveError::new(format!("cannot open question.md: {e}")))?;
    writeln!(fh, "## {} ({role})\n\n{q}\n", now())
        .map_err(|e| HiveError::new(format!("cannot write question.md: {e}")))?;
    st.insert("question".into(), Value::String(q));
    pr.save(&sid, &mut st)?;
    let sent = notify_queen(
        &pr,
        &format!("[hive] question from {sid} \u{2192} {}", q_path.display()),
    );
    let tail = if sent {
        "; the queen has it"
    } else {
        "; the queen is not reachable, it waits in her `hive inbox`"
    };
    println!(
        "question recorded{tail}. Carry on with work the answer does not block; stop when nothing is left."
    );
    Ok(())
}

pub fn cmd_answer(args: &[String]) -> Result<()> {
    if args.len() < 2 {
        return Err(HiveError::new("usage: hive answer <slice> \"<answer>\""));
    }
    let pr = Project::find()?;
    let sid = slug(&args[0]);
    let mut st = pr.load(&sid).unwrap_or_default();
    let a = args[1..].join(" ").trim().to_string();
    let sd = pr.slice_dir(&sid)?;
    let q_path = sd.join("question.md");
    let q_text = fs::read_to_string(&q_path).unwrap_or_default();
    let ans_path = sd.join("answers.md");
    let mut fh = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&ans_path)
        .map_err(|e| HiveError::new(format!("cannot open answers.md: {e}")))?;
    write!(fh, "{q_text}**Answer ({}):** {a}\n\n", now())
        .map_err(|e| HiveError::new(format!("cannot write answers.md: {e}")))?;
    let _ = fs::remove_file(&q_path);
    st.remove("question");
    if st.get("status").and_then(|v| v.as_str()) == Some("red") {
        let next = if st.get("role").and_then(|v| v.as_str()) == Some("worker") {
            "building"
        } else {
            "reviewing"
        };
        st.insert("status".into(), Value::String(next.into()));
        st.insert("red_stops".into(), Value::Number(0.into()));
    }
    pr.save(&sid, &mut st)?;
    let term = st.get("terminal").and_then(|v| v.as_str());
    if notify(term, &format!("[hive] answer from the founder: {a}")) {
        println!("answer sent to {sid}");
    } else {
        println!(
            "answer saved; {sid} has no live session, it reads answers.md when it restarts"
        );
    }
    Ok(())
}

pub fn cmd_bug(args: &[String]) -> Result<()> {
    if args.len() < 2 {
        return Err(HiveError::new(
            "usage: hive bug <slice> \"<what you saw>\"   (queen: sends the slice back to a worker)",
        ));
    }
    let pr = Project::find()?;
    let sid = slug(&args[0]);
    let Some(mut st) = pr.load(&sid) else {
        return Err(HiveError::new(format!("unknown slice {sid}")));
    };
    let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if FINISHED.contains(&status) {
        return Err(HiveError::new(format!(
            "{sid} is {status}; start a new slice for this bug"
        )));
    }
    let n = st.get("bugs").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
    let bugs_path = pr.slice_dir(&sid)?.join("bugs.md");
    let mut fh = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&bugs_path)
        .map_err(|e| HiveError::new(format!("cannot open bugs.md: {e}")))?;
    writeln!(
        fh,
        "## Bug {n} ({})\n\n{}\n",
        now(),
        args[1..].join(" ").trim()
    )
    .map_err(|e| HiveError::new(format!("cannot write bugs.md: {e}")))?;
    st.insert("bugs".into(), Value::Number(n.into()));
    st.insert("bugs_open".into(), Value::Bool(true));
    pr.save(&sid, &mut st)?;
    cmd_spawn(&[sid, "--role".into(), "worker".into()])
}

pub fn cmd_quarantine(args: &[String]) -> Result<()> {
    let usage = "usage: hive quarantine <test-id> --slice <fix-slice> [--days N]  (N at most 7) | hive quarantine";
    let o = parse_opts(args, &[("slice", true), ("days", true)])?;
    let pr = Project::find()?;
    let items = quarantine_read(&pr);
    if o.positionals.is_empty() {
        if items.is_empty() {
            println!("no quarantined tests");
        } else {
            for q in &items {
                println!("{}", quarantine_line(q));
            }
        }
        return Ok(());
    }
    if o.positionals.len() != 1 || o.value("slice").is_none() {
        return Err(HiveError::new(usage));
    }
    let days: i64 = match o.value("days") {
        Some(d) => d.parse().map_err(|_| HiveError::new(usage))?,
        None => QUARANTINE_MAX_DAYS,
    };
    if !(1..=QUARANTINE_MAX_DAYS).contains(&days) {
        return Err(HiveError::new(format!(
            "a quarantine lasts 1 to {QUARANTINE_MAX_DAYS} days"
        )));
    }

    let test_id = o.positionals[0].clone();
    let fix_slice = slug(o.value("slice").unwrap());
    let now_dt = Utc::now();
    let now_s = now_dt.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let until = (now_dt + Duration::days(days))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();

    let mut q = Map::new();
    q.insert("test".into(), Value::String(test_id.clone()));
    q.insert("slice".into(), Value::String(fix_slice.clone()));
    q.insert("at".into(), Value::String(now_s.clone()));
    q.insert("expires".into(), Value::String(until.clone()));

    if let Some(old) = items
        .iter()
        .find(|x| x.get("test").and_then(|v| v.as_str()) == Some(test_id.as_str()))
    {
        let old_at = old.get("at").and_then(|v| v.as_str()).unwrap_or("");
        if let Ok(first) = DateTime::parse_from_rfc3339(old_at) {
            let cap = (first.with_timezone(&Utc) + Duration::days(QUARANTINE_MAX_DAYS))
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string();
            if cap <= now_s {
                return Err(HiveError::new(format!(
                    "{test_id} was quarantined on {old_at}; a test stays in quarantine 7 days at most. Fix it or take it out"
                )));
            }
            q.insert("at".into(), Value::String(old_at.to_string()));
            q.insert("expires".into(), Value::String(until.clone().min(cap)));
        }
    }

    let mut keep: Vec<Value> = items
        .into_iter()
        .filter(|x| x.get("test").and_then(|v| v.as_str()) != Some(test_id.as_str()))
        .map(Value::Object)
        .collect();
    let expires_final = q["expires"].as_str().unwrap_or("").to_string();
    keep.push(Value::Object(q));
    fs::write(
        pr.state_dir.join("quarantine.json"),
        format!("{}\n", serde_json::to_string_pretty(&keep).unwrap()),
    )
    .map_err(|e| HiveError::new(format!("cannot write quarantine.json: {e}")))?;

    pr.log(&format!("quarantine: {test_id} for {fix_slice} until {until}"));
    println!("quarantined {test_id} until {expires_final} (fix slice {fix_slice})");
    Ok(())
}
