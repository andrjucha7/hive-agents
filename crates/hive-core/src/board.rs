use crate::config::{Project, FINISHED};
use crate::queen::queen_stop;
use crate::status::{jsonl_read, live_terminals, queen_read};
use crate::{files_overlap, in_a_slice, notify, now, parse_opts, slug, HiveError, Result};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::env;
use std::fs;

const BOARD_TYPES: &[&str] = &["decision", "touches", "blocked", "merged"];
const BOARD_MAX: usize = 120;

pub fn board_read(pr: &Project) -> Vec<Map<String, Value>> {
    jsonl_read(&pr.state_dir.join("board.jsonl"))
}

fn board_key(e: &Map<String, Value>) -> (String, String) {
    let typ = e.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if typ == "decision" {
        let first = e
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
        ("decision".into(), first)
    } else {
        let slice = e
            .get("slice")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        (typ.into(), slice)
    }
}

pub fn board_line(e: &Map<String, Value>) -> String {
    let typ = e.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let sid = e.get("slice").and_then(|v| v.as_str()).unwrap_or("");
    let text = e.get("text").and_then(|v| v.as_str()).unwrap_or("");
    format!("{typ} \u{00b7} {sid} \u{00b7} {text}")
}

fn write_board(pr: &Project, items: &[Map<String, Value>]) -> Result<()> {
    let mut out = String::new();
    for item in items {
        out.push_str(&serde_json::to_string(&Value::Object(item.clone())).unwrap());
        out.push('\n');
    }
    fs::write(pr.state_dir.join("board.jsonl"), out)
        .map_err(|e| HiveError::new(format!("cannot write board.jsonl: {e}")))
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

pub fn board_post(
    pr: &Project,
    sid: &str,
    kind: &str,
    text: &str,
    files: Option<&[String]>,
    quiet: bool,
) -> Result<Map<String, Value>> {
    let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !BOARD_TYPES.contains(&kind) {
        return Err(HiveError::new(format!(
            "board types: {}",
            BOARD_TYPES.join(", ")
        )));
    }
    if text.is_empty() {
        return Err(HiveError::new("a board line needs text"));
    }
    let char_len = text.chars().count();
    if char_len > BOARD_MAX {
        if !quiet {
            return Err(HiveError::new(format!(
                "a board line has {BOARD_MAX} characters or fewer; this one has {char_len}"
            )));
        }
        let truncated: String = text.chars().take(BOARD_MAX - 1).collect();
        text = format!("{truncated}\u{2026}");
    }

    let mut e = Map::new();
    e.insert("at".into(), Value::String(now()));
    e.insert("slice".into(), Value::String(sid.to_string()));
    e.insert("type".into(), Value::String(kind.to_string()));
    e.insert("text".into(), Value::String(text.clone()));
    if let Some(fs_list) = files
        && !fs_list.is_empty()
    {
        e.insert(
            "files".into(),
            Value::Array(fs_list.iter().cloned().map(Value::String).collect()),
        );
    }

    let key = board_key(&e);
    let mut rest: Vec<Map<String, Value>> = board_read(pr)
        .into_iter()
        .filter(|x| board_key(x) != key)
        .collect();
    rest.push(e.clone());
    write_board(pr, &rest)?;
    pr.log(&format!("board: {kind} {sid}: {text}"));

    let live = live_terminals();
    let empty_files: Vec<String> = Vec::new();
    let fslice = files.unwrap_or(&empty_files);
    for (osid, st) in pr.slices() {
        let term = st.get("terminal").and_then(|v| v.as_str()).unwrap_or("");
        let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if osid == sid || !live.contains_key(term) || FINISHED.contains(&status) {
            continue;
        }
        let other_files = str_list(st.get("files"));
        if kind == "decision" || !files_overlap(&other_files, fslice).is_empty() {
            notify(Some(term), &format!("[hive] board: {}", board_line(&e)));
        }
    }
    Ok(e)
}

pub fn board_drop(pr: &Project, sid: &str, kind: &str) -> Result<()> {
    let lines = board_read(pr);
    let orig_len = lines.len();
    let keep: Vec<Map<String, Value>> = lines
        .into_iter()
        .filter(|e| {
            !(e.get("slice").and_then(|v| v.as_str()) == Some(sid)
                && e.get("type").and_then(|v| v.as_str()) == Some(kind))
        })
        .collect();
    if keep.len() != orig_len {
        write_board(pr, &keep)?;
    }
    Ok(())
}

pub fn board_for(pr: &Project, sid: &str) -> Vec<Map<String, Value>> {
    let mine = pr
        .load(sid)
        .map(|st| str_list(st.get("files")))
        .unwrap_or_default();
    board_read(pr)
        .into_iter()
        .filter(|e| {
            let esid = e.get("slice").and_then(|v| v.as_str()).unwrap_or("");
            let typ = e.get("type").and_then(|v| v.as_str()).unwrap_or("");
            esid != sid
                && (typ == "decision" || !files_overlap(&mine, &str_list(e.get("files"))).is_empty())
        })
        .collect()
}

pub fn cmd_board(args: &[String]) -> Result<()> {
    let usage = "usage: hive board [--all] | hive board decision|touches|blocked \"<text>\" [--slice S] [--files a,b] | hive board clear";
    let o = parse_opts(args, &[("all", false), ("slice", true), ("files", true)])?;
    let pr = Project::find()?;
    let sid = env::var("HIVE_SLICE").ok().filter(|s| !s.is_empty());

    if o.positionals.is_empty() {
        let lines = if o.flag("all") || sid.is_none() {
            board_read(&pr)
        } else {
            board_for(&pr, sid.as_deref().unwrap())
        };
        if lines.is_empty() {
            println!("the board is empty");
        } else {
            for e in &lines {
                println!("{}", board_line(e));
            }
        }
        return Ok(());
    }

    let kind = o.positionals[0].as_str();
    if kind == "clear" {
        if in_a_slice() {
            return Err(HiveError::new(
                "only the queen clears the board (at the end of a round)",
            ));
        }
        fs::write(pr.state_dir.join("board.jsonl"), "")
            .map_err(|e| HiveError::new(format!("cannot clear board.jsonl: {e}")))?;
        pr.log("board cleared");
        if !queen_read(&pr).is_empty() {
            queen_stop(&pr, "round finished (board cleared)")?;
        }
        println!("board cleared");
        return Ok(());
    }

    if !BOARD_TYPES.contains(&kind) || kind == "merged" {
        return Err(HiveError::new(format!(
            "{usage}\n(hive writes merged lines itself)"
        )));
    }

    let owner = if let Some(s) = o.value("slice") {
        slug(s)
    } else if let Some(s) = sid {
        s
    } else {
        "queen".to_string()
    };

    let mut files: Vec<String> = o
        .value("files")
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();

    if kind == "touches" {
        if files.is_empty() {
            return Err(HiveError::new(
                "touches needs --files a,b (the files or globs the slice changes)",
            ));
        }
        if let Some(mut st) = pr.load(&owner) {
            let mut set: BTreeSet<String> = str_list(st.get("files")).into_iter().collect();
            for f in &files {
                set.insert(f.clone());
            }
            files = set.into_iter().collect();
            st.insert(
                "files".into(),
                Value::Array(files.iter().cloned().map(Value::String).collect()),
            );
            pr.save(&owner, &mut st)?;
        }
    } else if files.is_empty()
        && let Some(st) = pr.load(&owner)
    {
        files = str_list(st.get("files"));
    }

    let text = if o.positionals.len() > 1 {
        o.positionals[1..].join(" ")
    } else {
        format!("changes {}", files.join(", "))
    };
    let quiet = kind == "touches" && o.positionals.len() == 1;
    let e = board_post(&pr, &owner, kind, &text, Some(&files), quiet)?;
    println!("{}", board_line(&e));
    Ok(())
}
