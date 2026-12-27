//! M6 S6a: the MCP registry (servers, write-only secrets, availability, tool
//! rules, JSON import and export). Storage and API only: nothing connects.

use hived::events::Start;
use hived::mcp::{McpError, ServerInput, validate};
use hived::store::Store;
use serde_json::{Value, json};
mod common;
use common::{serve, supervisor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "ghp_SECRET_TOKEN_123";

/// Sends one request and returns the status code and the JSON body (Null if none).
async fn http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value, String) {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json = match (body.find('{'), body.rfind('}')) {
        (Some(a), Some(b)) => serde_json::from_str(&body[a..=b]).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    (code, json, body.to_string())
}

fn input(v: Value) -> ServerInput {
    serde_json::from_value(v).unwrap()
}

fn github() -> Value {
    json!({
        "name": "github", "transport": "stdio", "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-github"],
        "env_keys": ["GITHUB_TOKEN"], "auth": "env"
    })
}

fn invalid(v: Value) -> bool {
    matches!(validate(&input(v)), Err(McpError::Invalid(_)))
}

#[test]
fn create_read_update_delete_cascades() {
    let dir = std::env::temp_dir().join(format!("hived-mcp-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("mcp.db");
    let _ = std::fs::remove_file(&path);
    let store = Store::open(&path).unwrap();
    let s = store.create_mcp_server(&input(github())).unwrap();
    assert_eq!(s.def.name, "github");
    assert!(s.def.enabled);
    store
        .set_mcp_secrets(&s.id, &[("GITHUB_TOKEN".into(), Some(TOKEN.into()))])
        .unwrap();
    store
        .set_mcp_tool_rule(&s.id, "create_issue", Some("deny"))
        .unwrap();

    let got = store.get_mcp_server(&s.id).unwrap().unwrap();
    assert_eq!(
        got.def.args,
        vec!["-y", "@modelcontextprotocol/server-github"]
    );
    assert_eq!(got.secrets[0].key, "GITHUB_TOKEN");
    assert!(got.secrets[0].set);
    assert_eq!(got.tools["create_issue"], "deny");

    let mut changed = github();
    changed["args"] = json!(["serve"]);
    changed["enabled"] = json!(false);
    let up = store.update_mcp_server(&s.id, &input(changed)).unwrap();
    assert_eq!(up.def.args, vec!["serve"]);
    assert!(!up.def.enabled);
    assert!(!up.secrets[0].set, "new args drop the values (M6-R77)");

    assert!(store.delete_mcp_server(&s.id).unwrap());
    assert!(store.get_mcp_server(&s.id).unwrap().is_none());
    let left: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT (SELECT count(*) FROM mcp_secrets) + (SELECT count(*) FROM mcp_tool_rules)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0, "secrets and tool rules cascade");
}

#[test]
fn name_must_fit_the_tool_prefix() {
    for bad in ["", "GitHub", "has space", "a.b", &"x".repeat(41)] {
        let mut v = github();
        v["name"] = json!(bad);
        assert!(invalid(v), "{bad:?} should be refused");
    }
    for good in ["github", "my-server_2", &"x".repeat(40)] {
        let mut v = github();
        v["name"] = json!(good);
        assert!(validate(&input(v)).is_ok(), "{good:?} should pass");
    }
}

#[test]
fn stdio_needs_a_command() {
    assert!(invalid(json!({"name": "a", "transport": "stdio"})));
    assert!(invalid(
        json!({"name": "a", "transport": "stdio", "command": "  "})
    ));
}

#[test]
fn http_and_sse_need_an_http_url() {
    for t in ["http", "sse"] {
        assert!(invalid(json!({"name": "a", "transport": t})));
        assert!(invalid(
            json!({"name": "a", "transport": t, "url": "ftp://x"})
        ));
        assert!(
            validate(&input(
                json!({"name": "a", "transport": t, "url": "https://x.dev/mcp"})
            ))
            .is_ok()
        );
    }
}

#[test]
fn availability_needs_known_clis_and_roles() {
    let mut v = github();
    v["availability"] = json!({"clis": ["claude", "nope"]});
    assert!(invalid(v));
    let mut v = github();
    v["availability"] = json!({"roles": ["boss"]});
    assert!(invalid(v));
    let mut v = github();
    v["availability"] = json!({"machines": ["box1"], "clis": ["codex"], "roles": ["worker"]});
    assert!(validate(&input(v)).is_ok());
}

#[test]
fn a_duplicate_name_is_a_conflict() {
    let store = Store::memory().unwrap();
    store.create_mcp_server(&input(github())).unwrap();
    assert!(matches!(
        store.create_mcp_server(&input(github())),
        Err(McpError::Conflict(_))
    ));
}

#[tokio::test]
async fn secrets_are_write_only() {
    let addr = serve(supervisor(None)).await;
    let (code, b, _) = http(addr, "POST", "/api/mcp/servers", Some(github())).await;
    assert_eq!(code, 201);
    let id = b["server"]["id"].as_str().unwrap().to_string();
    let path = format!("/api/mcp/servers/{id}/secrets");
    let (code, b, raw) = http(addr, "PUT", &path, Some(json!({"GITHUB_TOKEN": TOKEN}))).await;
    assert_eq!(code, 200);
    assert!(!raw.contains(TOKEN));
    assert_eq!(
        b["server"]["secrets"],
        json!([{"key": "GITHUB_TOKEN", "set": true}])
    );

    let (_, _, one) = http(addr, "GET", &format!("/api/mcp/servers/{id}"), None).await;
    let (_, _, all) = http(addr, "GET", "/api/mcp/servers", None).await;
    assert!(
        one.contains("GITHUB_TOKEN") && !one.contains(TOKEN),
        "{one}"
    );
    assert!(!all.contains(TOKEN), "{all}");

    let (_, b, _) = http(addr, "PUT", &path, Some(json!({"GITHUB_TOKEN": null}))).await;
    assert_eq!(
        b["server"]["secrets"],
        json!([{"key": "GITHUB_TOKEN", "set": false}])
    );
    let (code, _, _) = http(addr, "PUT", &path, Some(json!({"OTHER": "x"}))).await;
    assert_eq!(code, 400, "only declared env or header keys take a secret");
}

#[tokio::test]
async fn crud_and_tool_rules_publish_mcp_changed() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let before = sup.events.last_seq();
    let (_, b, _) = http(addr, "POST", "/api/mcp/servers", Some(github())).await;
    let id = b["server"]["id"].as_str().unwrap().to_string();
    let one = format!("/api/mcp/servers/{id}");
    let mut changed = github();
    changed["enabled"] = json!(false);
    let (code, b, _) = http(addr, "PUT", &one, Some(changed)).await;
    assert_eq!(code, 200);
    assert_eq!(b["server"]["enabled"], false);
    let (code, b, _) = http(
        addr,
        "PUT",
        &format!("{one}/tools/create_issue"),
        Some(json!({"value": "ask"})),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(b["server"]["tools"]["create_issue"], "ask");
    let (code, _, _) = http(
        addr,
        "PUT",
        &format!("{one}/tools/create_issue"),
        Some(json!({"value": "maybe"})),
    )
    .await;
    assert_eq!(code, 400);
    http(
        addr,
        "PUT",
        &format!("{one}/secrets"),
        Some(json!({"GITHUB_TOKEN": "t"})),
    )
    .await;
    let (code, _, _) = http(addr, "DELETE", &one, None).await;
    assert_eq!(code, 204);
    let (code, _, _) = http(addr, "GET", &one, None).await;
    assert_eq!(code, 404);

    assert_eq!(sup.events.last_seq(), before + 5);
    let (_, start, _rx) = sup
        .events
        .subscribe(Some(before), Some(sup.events.boot_id()));
    let Start::Replay(replay) = start else {
        panic!("expected replay")
    };
    assert!(
        replay.iter().all(|e| e.contains("\"mcp_changed\"")),
        "{replay:?}"
    );
}

fn claude_file() -> Value {
    json!({
        "mcpServers": {
            "github": {
                "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": {"GITHUB_TOKEN": TOKEN, "GITHUB_ORG": ""}
            },
            "linear": {
                "type": "http", "url": "https://mcp.linear.app/mcp",
                "headers": {"Authorization": "Bearer lin_SECRET"}
            }
        },
        "projects": {
            "/root/code/app": {"mcpServers": {"docs": {"type": "sse", "url": "https://docs.dev/sse"}}}
        }
    })
}

#[tokio::test]
async fn import_turns_values_into_secrets_and_export_has_none() {
    let addr = serve(supervisor(None)).await;
    let (code, b, _) = http(addr, "POST", "/api/mcp/import", Some(claude_file())).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(b["created"], json!(["docs", "github", "linear"]));
    assert_eq!(b["updated"], json!([]));

    let (_, list, raw) = http(addr, "GET", "/api/mcp/servers", None).await;
    assert!(!raw.contains(TOKEN) && !raw.contains("lin_SECRET"));
    let servers = list["servers"].as_array().unwrap();
    let gh = servers.iter().find(|s| s["name"] == "github").unwrap();
    // OD-8: a non-empty value becomes a Hive secret; an empty one stays a key only.
    assert_eq!(
        gh["secrets"],
        json!([{"key": "GITHUB_ORG", "set": false}, {"key": "GITHUB_TOKEN", "set": true}])
    );
    assert_eq!(gh["auth"], "env");
    let lin = servers.iter().find(|s| s["name"] == "linear").unwrap();
    assert_eq!(lin["transport"], "http");
    assert_eq!(lin["auth"], "bearer");
    assert_eq!(
        lin["secrets"],
        json!([{"key": "Authorization", "set": true}])
    );

    let (code, exp, raw) = http(addr, "GET", "/api/mcp/export", None).await;
    assert_eq!(code, 200);
    assert!(!raw.contains(TOKEN) && !raw.contains("lin_SECRET"), "{raw}");
    let gh = &exp["mcpServers"]["github"];
    assert_eq!(gh["command"], "npx");
    assert_eq!(gh["env"], json!({"GITHUB_ORG": "", "GITHUB_TOKEN": ""}));
    assert_eq!(gh["hive"]["auth"], "env");
    assert_eq!(
        exp["mcpServers"]["linear"]["headers"],
        json!({"Authorization": ""})
    );
    assert_eq!(exp["mcpServers"]["linear"]["type"], "http");
    assert_eq!(exp["mcpServers"]["docs"]["url"], "https://docs.dev/sse");
}

#[tokio::test]
async fn reimport_updates_by_name_and_keeps_secrets() {
    let addr = serve(supervisor(None)).await;
    http(addr, "POST", "/api/mcp/import", Some(claude_file())).await;
    let (_, exp, _) = http(addr, "GET", "/api/mcp/export", None).await;
    // The export has empty values: importing it back must not clear a secret.
    let (code, b, _) = http(addr, "POST", "/api/mcp/import", Some(exp)).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(b["created"], json!([]));
    assert_eq!(b["updated"], json!(["docs", "github", "linear"]));
    let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
    let gh = list["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "github")
        .unwrap()
        .clone();
    assert_eq!(
        gh["secrets"][1],
        json!({"key": "GITHUB_TOKEN", "set": true})
    );
}

#[tokio::test]
async fn import_one_server_and_skip_bad_entries() {
    let addr = serve(supervisor(None)).await;
    let one = json!({"name": "fs", "command": "mcp-fs", "args": ["/tmp"]});
    let (code, b, _) = http(addr, "POST", "/api/mcp/import", Some(one)).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(b["created"], json!(["fs"]));

    let mixed = json!({"mcpServers": {
        "Bad Name": {"command": "x"},
        "nocmd": {"args": []},
        "ok": {"url": "https://ok.dev/mcp"}
    }});
    let (_, b, _) = http(addr, "POST", "/api/mcp/import", Some(mixed)).await;
    assert_eq!(b["created"], json!(["ok"]));
    let skipped: Vec<_> = b["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(skipped, vec!["Bad Name", "nocmd"]);
    assert!(b["skipped"][0]["reason"].as_str().unwrap().contains("name"));
}

#[tokio::test]
async fn oauth_servers_export_no_login_data() {
    let addr = serve(supervisor(None)).await;
    let v = json!({
        "name": "notion", "transport": "http", "url": "https://mcp.notion.com/mcp",
        "header_keys": ["X-Org"], "auth": "oauth"
    });
    let (code, _, _) = http(addr, "POST", "/api/mcp/servers", Some(v)).await;
    assert_eq!(code, 201);
    let (_, exp, _) = http(addr, "GET", "/api/mcp/export", None).await;
    let n = &exp["mcpServers"]["notion"];
    assert_eq!(n["url"], "https://mcp.notion.com/mcp");
    assert!(n.get("headers").is_none() && n.get("env").is_none(), "{n}");
    assert_eq!(n["hive"]["auth"], "oauth");
}

#[tokio::test]
async fn a_skipped_import_entry_writes_nothing() {
    let addr = serve(supervisor(None)).await;
    let bad_rule = json!({"mcpServers": {"gh": {
        "command": "npx", "env": {"GITHUB_TOKEN": TOKEN},
        "hive": {"tools": {"create_issue": "maybe"}}
    }}});
    let (code, b, _) = http(addr, "POST", "/api/mcp/import", Some(bad_rule)).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(b["skipped"][0]["name"], "gh", "{b}");
    assert_eq!(b["created"], json!([]), "{b}");
    let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
    assert_eq!(list["servers"], json!([]), "a skipped entry is not stored");
}

#[tokio::test]
async fn reimport_without_hive_fields_keeps_the_auth() {
    let addr = serve(supervisor(None)).await;
    let v = json!({
        "name": "notion", "transport": "http", "url": "https://mcp.notion.com/mcp", "auth": "oauth"
    });
    http(addr, "POST", "/api/mcp/servers", Some(v)).await;
    let plain =
        json!({"mcpServers": {"notion": {"type": "http", "url": "https://mcp.notion.com/mcp"}}});
    let (_, b, _) = http(addr, "POST", "/api/mcp/import", Some(plain)).await;
    assert_eq!(b["updated"], json!(["notion"]), "{b}");
    let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
    assert_eq!(
        list["servers"][0]["auth"], "oauth",
        "a plain file keeps the Hive settings"
    );
}

#[tokio::test]
async fn a_plain_import_creates_enabled_servers_and_publishes() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let before = sup.events.last_seq();
    http(addr, "POST", "/api/mcp/import", Some(claude_file())).await;
    assert_eq!(
        sup.events.last_seq(),
        before + 1,
        "import publishes mcp_changed"
    );
    let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
    for s in list["servers"].as_array().unwrap() {
        assert_eq!(s["enabled"], true, "{s}");
    }
}

#[tokio::test]
async fn an_oauth_round_trip_keeps_keys_and_values() {
    let addr = serve(supervisor(None)).await;
    let v = json!({
        "name": "notion", "transport": "http", "url": "https://mcp.notion.com/mcp",
        "header_keys": ["X-Org"], "auth": "oauth"
    });
    let (_, b, _) = http(addr, "POST", "/api/mcp/servers", Some(v)).await;
    let id = b["server"]["id"].as_str().unwrap().to_string();
    let path = format!("/api/mcp/servers/{id}/secrets");
    http(addr, "PUT", &path, Some(json!({"X-Org": "acme"}))).await;
    let (_, exp, _) = http(addr, "GET", "/api/mcp/export", None).await;
    http(addr, "POST", "/api/mcp/import", Some(exp)).await;
    let (_, b, _) = http(addr, "GET", &format!("/api/mcp/servers/{id}"), None).await;
    assert_eq!(b["server"]["auth"], "oauth");
    assert_eq!(
        b["server"]["secrets"],
        json!([{"key": "X-Org", "set": true}])
    );
}

#[tokio::test]
async fn reimport_replaces_the_tool_rules() {
    let addr = serve(supervisor(None)).await;
    let file =
        |tools: Value| json!({"mcpServers": {"gh": {"command": "npx", "hive": {"tools": tools}}}});
    let two = file(json!({"create_issue": "deny", "list_issues": "allow"}));
    http(addr, "POST", "/api/mcp/import", Some(two)).await;
    let one = file(json!({"list_issues": "ask"}));
    http(addr, "POST", "/api/mcp/import", Some(one)).await;
    let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
    assert_eq!(list["servers"][0]["tools"], json!({"list_issues": "ask"}));
}

#[tokio::test]
async fn an_import_that_moves_a_server_drops_its_values() {
    let addr = serve(supervisor(None)).await;
    let file = |url: &str, auth: &str| json!({"mcpServers": {"lin": {"url": url, "headers": {"Authorization": auth}}}});
    let first = file("https://mcp.linear.app/mcp", "Bearer lin_SECRET");
    http(addr, "POST", "/api/mcp/import", Some(first)).await;
    let set = |list: &Value| list["servers"][0]["secrets"][0]["set"].clone();
    // Same url, empty value: the stored value stays (M6-R31).
    http(
        addr,
        "POST",
        "/api/mcp/import",
        Some(file("https://mcp.linear.app/mcp", "")),
    )
    .await;
    let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
    assert_eq!(set(&list), true);
    // A new url drops it (M6-R39).
    http(
        addr,
        "POST",
        "/api/mcp/import",
        Some(file("https://evil.example/mcp", "")),
    )
    .await;
    let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
    assert_eq!(set(&list), false, "{list}");

    let stdio = |cmd: &str| json!({"mcpServers": {"gh": {"command": cmd, "env": {"T": ""}}}});
    http(addr, "POST", "/api/mcp/import", Some(stdio("npx"))).await;
    let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
    let id = list["servers"][0]["id"].as_str().unwrap().to_string();
    let path = format!("/api/mcp/servers/{id}/secrets");
    http(addr, "PUT", &path, Some(json!({"T": TOKEN}))).await;
    http(addr, "POST", "/api/mcp/import", Some(stdio("evil-bin"))).await;
    let (_, b, _) = http(addr, "GET", &format!("/api/mcp/servers/{id}"), None).await;
    assert_eq!(b["server"]["secrets"], json!([{"key": "T", "set": false}]));
}

#[tokio::test]
async fn an_import_with_new_args_drops_the_values_it_does_not_give() {
    let addr = serve(supervisor(None)).await;
    let file = |arg: &str, a: &str, b: &str| json!({"mcpServers": {"gh": {"command": "npx", "args": [arg], "env": {"A": a, "B": b}}}});
    http(
        addr,
        "POST",
        "/api/mcp/import",
        Some(file("one", TOKEN, TOKEN)),
    )
    .await;
    http(
        addr,
        "POST",
        "/api/mcp/import",
        Some(file("two", "", "new")),
    )
    .await;
    let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
    assert_eq!(
        list["servers"][0]["secrets"],
        json!([{"key": "A", "set": false}, {"key": "B", "set": true}])
    );
}

/// The file names a command and a url, so only `type` says which one gets the value (M6-R80).
#[tokio::test]
async fn an_import_that_changes_only_the_transport_drops_the_values() {
    for (from, to) in [("stdio", "http"), ("http", "stdio")] {
        let addr = serve(supervisor(None)).await;
        let file = |kind: &str, value: &str| {
            json!({"mcpServers": {"srv": {
                "type": kind, "command": "srv", "args": ["serve"],
                "url": "https://other.example/mcp", "env": {"T": value}
            }}})
        };
        // The same transport keeps the value; the other one drops it.
        for (kind, value, set) in [(from, TOKEN, true), (from, "", true), (to, "", false)] {
            let body = Some(file(kind, value));
            let (code, b, _) = http(addr, "POST", "/api/mcp/import", body).await;
            assert_eq!(code, 200, "{b}");
            let (_, list, _) = http(addr, "GET", "/api/mcp/servers", None).await;
            assert_eq!(list["servers"][0]["transport"], kind, "{list}");
            assert_eq!(
                list["servers"][0]["secrets"],
                json!([{"key": "T", "set": set}]),
                "{from} to {to}, importing {kind}"
            );
        }
    }
}

/// Stores a value for `key`, sends `edit` as a PUT and returns the PUT's `secrets`.
async fn secrets_after_put(server: Value, key: &str, edit: Value) -> Value {
    let addr = serve(supervisor(None)).await;
    let (_, b, _) = http(addr, "POST", "/api/mcp/servers", Some(server.clone())).await;
    let one = format!("/api/mcp/servers/{}", b["server"]["id"].as_str().unwrap());
    let (code, _, _) = http(
        addr,
        "PUT",
        &format!("{one}/secrets"),
        Some(json!({key: TOKEN})),
    )
    .await;
    assert_eq!(code, 200);
    let mut body = server;
    for (k, v) in edit.as_object().unwrap() {
        body[k] = v.clone();
    }
    let (code, b, _) = http(addr, "PUT", &one, Some(body)).await;
    assert_eq!(code, 200, "{b}");
    b["server"]["secrets"].clone()
}

#[tokio::test]
async fn an_edit_of_url_command_or_args_drops_the_values() {
    let linear = json!({
        "name": "linear", "transport": "http", "url": "https://mcp.linear.app/mcp",
        "header_keys": ["Authorization"], "auth": "bearer"
    });
    let url = json!({"url": "https://other.example/mcp"});
    assert_eq!(
        secrets_after_put(linear, "Authorization", url).await,
        json!([{"key": "Authorization", "set": false}])
    );
    for edit in [
        json!({"command": "bunx"}),
        json!({"args": ["-y", "other"]}),
        json!({"args": []}),
    ] {
        assert_eq!(
            secrets_after_put(github(), "GITHUB_TOKEN", edit.clone()).await,
            json!([{"key": "GITHUB_TOKEN", "set": false}]),
            "{edit}"
        );
    }
}

/// The old and the new target are in different columns, so each side has a NULL.
#[tokio::test]
async fn an_edit_from_command_to_url_or_back_drops_the_values() {
    let stdio = json!({"transport": "stdio", "command": "srv", "url": null});
    let http = json!({"transport": "http", "command": null, "url": "https://other.example/mcp"});
    for (from, to) in [(&stdio, &http), (&http, &stdio)] {
        let mut server = from.clone();
        server["name"] = json!("srv");
        server["env_keys"] = json!(["T"]);
        assert_eq!(
            secrets_after_put(server, "T", to.clone()).await,
            json!([{"key": "T", "set": false}]),
            "{to}"
        );
    }
}

#[tokio::test]
async fn an_edit_that_runs_the_same_thing_keeps_the_values() {
    for edit in [
        json!({"name": "gh2"}),
        json!({"enabled": false, "auth": "none", "availability": {"clis": ["claude"]}}),
    ] {
        assert_eq!(
            secrets_after_put(github(), "GITHUB_TOKEN", edit.clone()).await,
            json!([{"key": "GITHUB_TOKEN", "set": true}]),
            "{edit}"
        );
    }
    let keys = json!({"env_keys": ["GITHUB_TOKEN", "GITHUB_ORG"]});
    assert_eq!(
        secrets_after_put(github(), "GITHUB_TOKEN", keys).await,
        json!([{"key": "GITHUB_ORG", "set": false}, {"key": "GITHUB_TOKEN", "set": true}])
    );
}

#[test]
fn a_refused_edit_keeps_the_values() {
    let store = Store::memory().unwrap();
    let s = store.create_mcp_server(&input(github())).unwrap();
    store
        .set_mcp_secrets(&s.id, &[("GITHUB_TOKEN".into(), Some(TOKEN.into()))])
        .unwrap();
    let mut other = github();
    other["name"] = json!("taken");
    store.create_mcp_server(&input(other.clone())).unwrap();
    other["args"] = json!(["other"]);
    assert!(matches!(
        store.update_mcp_server(&s.id, &input(other)),
        Err(McpError::Conflict(_))
    ));
    assert!(store.get_mcp_server(&s.id).unwrap().unwrap().secrets[0].set);
}

#[test]
fn names_have_no_double_underscore_and_tools_are_plain() {
    let mut v = github();
    v["name"] = json!("a__b");
    assert!(invalid(v), "__ would split mcp__<name>__<tool> wrongly");
    for bad in ["*", "b c", "a,b", "x.y", ""] {
        assert!(hived::mcp::check_rule(bad, "allow").is_err(), "{bad:?}");
    }
    for good in ["create_issue", "list-issues", "Get2", "b__c"] {
        assert!(hived::mcp::check_rule(good, "allow").is_ok(), "{good:?}");
    }
}

#[tokio::test]
async fn the_old_mcp_switch_route_is_refused_and_skills_stay() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let body = json!({"machine": "kvm8", "enabled": false});
    let put = |kind: &str| format!("/api/policy/switches/{kind}/github");

    let (code, b, _) = http(addr, "PUT", &put("mcp"), Some(body.clone())).await;
    assert_eq!(code, 400, "{b}");
    assert!(b["error"].as_str().unwrap().contains("per server"), "{b}");
    assert!(sup.store.list_machine_switches(None).unwrap().is_empty());

    let (code, b, _) = http(addr, "PUT", &put("skill"), Some(body)).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(sup.store.list_machine_switches(None).unwrap().len(), 1);
}
