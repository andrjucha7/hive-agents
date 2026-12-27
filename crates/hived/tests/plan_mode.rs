//! What each permission mode does with each category when claude, the one CLI that asks
//! hived, asks for a tool. Plan stays read-only: no rule or grant skips the card.

use hived::events::EventHub;
use hived::permissions::CreateGrant;
use hived::permissions::approvals::{ApprovalHub, Decision};
use hived::store::{Session, Store};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn session() -> Session {
    serde_json::from_value(json!({
        "id": "s1", "project": "demo", "slice": null, "role": "chat", "container": "",
        "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap()
}

/// A tool of the category, its input and a grant that covers it.
fn sample(category: &str) -> (&'static str, Value, &'static str) {
    match category {
        "read" => ("Read", json!({"file_path": "/w/a"}), "/w/*"),
        "edit" => ("Write", json!({"file_path": "/w/a"}), "/w/*"),
        "shell" => ("Bash", json!({"command": "git push origin"}), "git push *"),
        "web" => ("WebFetch", json!({"url": "https://example.com"}), "https://example.com"),
        "mcp" => ("mcp__srv__act", json!({}), "{}"),
        _ => ("NewTool", json!({}), "{}"),
    }
}

/// What the hub does in `mode` with `rule` on the category: allow, deny, or a card.
fn outcome(mode: &str, category: &str, rule: Option<&str>, grant: bool) -> &'static str {
    let store = Arc::new(Store::memory().unwrap());
    // Nobody answers a card here, so it expires at once.
    let hub = ApprovalHub::new(store.clone(), Arc::new(EventHub::new())).with_timeout(Duration::ZERO);
    let (tool, input, pattern) = sample(category);
    if rule.is_some() {
        store.set_permission("project", "demo", category, rule).unwrap();
    }
    if grant {
        let grant = CreateGrant {
            scope: "project".into(),
            scope_id: "demo".into(),
            tool: tool.into(),
            pattern: pattern.into(),
        };
        store.create_grant(&grant).unwrap();
    }
    let decision = hub.decide(&session(), tool, input, mode);
    let row = hub.list(None, Some("s1")).unwrap().remove(0);
    match (decision, row.status.as_str()) {
        (Decision::Allow { .. }, "allowed") => "allow",
        (Decision::Deny { .. }, "denied") => "deny",
        (Decision::Deny { .. }, "expired") => "card",
        other => panic!("{mode} {category} {rule:?} {grant}: {other:?}"),
    }
}

/// Columns: the defaults, an allow rule, an ask rule with a grant.
type Row = (&'static str, &'static str, [&'static str; 3]);

const TABLE: [Row; 20] = [
    ("plan", "read", ["allow", "allow", "allow"]),
    ("plan", "edit", ["card", "card", "card"]),
    ("plan", "shell", ["card", "card", "card"]),
    ("plan", "web", ["card", "allow", "allow"]),
    ("plan", "mcp", ["card", "card", "card"]),
    ("ask", "read", ["card", "allow", "allow"]),
    ("ask", "edit", ["card", "allow", "allow"]),
    ("ask", "shell", ["card", "allow", "allow"]),
    ("ask", "web", ["card", "allow", "allow"]),
    ("ask", "mcp", ["card", "allow", "allow"]),
    ("auto_edit", "read", ["allow", "allow", "allow"]),
    ("auto_edit", "edit", ["allow", "allow", "allow"]),
    ("auto_edit", "shell", ["card", "allow", "allow"]),
    ("auto_edit", "web", ["card", "allow", "allow"]),
    ("auto_edit", "mcp", ["card", "allow", "allow"]),
    ("full", "read", ["allow", "allow", "allow"]),
    ("full", "edit", ["allow", "allow", "allow"]),
    ("full", "shell", ["allow", "allow", "allow"]),
    ("full", "web", ["allow", "allow", "allow"]),
    ("full", "mcp", ["allow", "allow", "allow"]),
];

#[test]
fn each_mode_and_category_gives_an_allow_or_a_card() {
    let got = TABLE.map(|(mode, category, _)| {
        let cells = [(None, false), (Some("allow"), false), (Some("ask"), true)];
        (mode, category, cells.map(|(rule, grant)| outcome(mode, category, rule, grant)))
    });
    let wrong: Vec<_> = got.iter().zip(&TABLE).filter(|(got, want)| got != want).collect();
    assert!(wrong.is_empty(), "(got, want): {wrong:#?}");
}

#[test]
fn a_deny_stays_a_deny_in_every_mode_also_with_a_grant() {
    for (mode, category, _) in TABLE {
        assert_eq!(outcome(mode, category, Some("deny"), true), "deny", "{mode} {category}");
    }
}

/// hived does not know what such a tool does: it can write.
#[test]
fn a_grant_for_an_unknown_tool_does_not_count_in_plan() {
    assert_eq!(outcome("plan", "other", None, true), "card");
    assert_eq!(outcome("auto_edit", "other", None, true), "allow");
}
