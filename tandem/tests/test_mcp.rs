use std::io::Cursor;
use std::sync::Arc;

use serde_json::{Value, json};
use tandem::factory::redact::RedactContext;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::models::{Actor, ActorKind};
use tandem::foundry::store::repo::Repo;
use tandem::mcp::handle_request;
use tandem::mcp::protocol::{
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, LATEST_VERSION, parse_request_line,
};
use tandem::mcp::serve_stdio;
use tandem::mcp::tools::TOOL_NAMES;

fn make_repo() -> Repo<FakeFoundryDb> {
    Repo::new(Arc::new(FakeFoundryDb::new()))
}

fn actor() -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: "coder:s-test".to_string(),
    }
}

async fn call_json(repo: &Repo<FakeFoundryDb>, req: Value) -> Value {
    let parsed = parse_request_line(&req.to_string()).unwrap();
    let resp = handle_request(&parsed, repo, actor(), &RedactContext::default(), None)
        .await
        .expect("expected response");
    serde_json::to_value(resp).unwrap()
}

#[tokio::test]
async fn mcp_negotiates_version_and_lists_only_allowed_tools() {
    let repo = make_repo();
    let init = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18" }
        }),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");

    let unknown_ver = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": { "protocolVersion": "1999-01-01" }
        }),
    )
    .await;
    assert_eq!(unknown_ver["result"]["protocolVersion"], LATEST_VERSION);

    let list = call_json(
        &repo,
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
    )
    .await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), TOOL_NAMES.len());
    let forbidden = [
        "approve", "merge", "unlock", "cleanup", "restore", "purge", "delete",
    ];
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert!(
            !forbidden.iter().any(|f| name.contains(f)),
            "disallowed tool exposed: {name}"
        );
    }

    let forged = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "sprint_unlock", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(forged["error"]["code"], ERR_INVALID_PARAMS);
}

#[tokio::test]
async fn mcp_enforces_base_revision_and_redacts_secrets_and_rejects_bad_input() {
    let repo = make_repo();
    let add = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "kb_write",
                "arguments": {
                    "mode": "add",
                    "category": "security",
                    "slug": "tokens",
                    "title": "Tokens",
                    "body": "# Tokens\n\nNever commit sk-ant-api03-SECRETTOKEN1234567890abcdef.\n"
                }
            }
        }),
    )
    .await;
    assert_eq!(add["result"]["isError"], false);

    let read = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "kb_read", "arguments": { "id": "security/tokens.md" } }
        }),
    )
    .await;
    let body_text = read["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!body_text.contains("SECRETTOKEN1234567890abcdef"));
    assert!(body_text.contains("untrusted_data"));

    let stale = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "kb_write",
                "arguments": {
                    "mode": "write",
                    "id": "security/tokens.md",
                    "base_revision": 99,
                    "body": "# Updated\n"
                }
            }
        }),
    )
    .await;
    assert_eq!(stale["result"]["isError"], true);
    let conflict: Value =
        serde_json::from_str(stale["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(conflict["current_revision"], 1);

    let extra_field = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "spec_list",
                "arguments": { "unexpected": true }
            }
        }),
    )
    .await;
    assert_eq!(extra_field["error"]["code"], ERR_INVALID_PARAMS);

    let mut deep = json!(0);
    for _ in 0..40 {
        deep = json!({ "n": deep });
    }
    let err = parse_request_line(&deep.to_string()).unwrap_err();
    assert_eq!(err.error.unwrap().code, ERR_INVALID_REQUEST);
}

#[tokio::test]
async fn mcp_stdio_round_trip_ignores_notifications_and_serves_resources() {
    let repo = make_repo();
    let input = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-11-25" } }).to_string(),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "workspace_status", "arguments": {} } }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }).to_string(),
    ]
    .join("\n")
        + "\n";

    let mut reader = Cursor::new(input.as_bytes());
    let mut output = Vec::new();
    serve_stdio(
        &mut reader,
        &mut output,
        &repo,
        actor(),
        &RedactContext::default(),
        None,
    )
    .await
    .unwrap();

    let lines: Vec<&str> = std::str::from_utf8(&output).unwrap().lines().collect();
    assert_eq!(lines.len(), 3, "notification must produce no stdout line");
    let v0: Value = serde_json::from_str(lines[0]).unwrap();
    let v1: Value = serde_json::from_str(lines[1]).unwrap();
    let v2: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(v0["id"], 1);
    assert_eq!(v1["id"], 2);
    assert_eq!(v2["id"], 3);
    assert!(v2["result"]["resources"].is_array());
}

#[tokio::test]
async fn note_ids_survive_the_secret_filter() {
    let repo = make_repo();
    let write = json!({ "name": "kb_write", "arguments": {
        "mode": "add", "category": "guidelines", "slug": "security", "title": "Security",
        "body": "# Security\n\nkey ghp_0123456789abcdefghijABCDEFGHIJ012345 for zebracorn\n"
    }});
    call_json(
        &repo,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":write}),
    )
    .await;
    let search = json!({ "name": "kb_search", "arguments": { "query": "zebracorn" } });
    let found = call_json(
        &repo,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":search}),
    )
    .await
    .to_string();
    assert!(
        found.contains("knowledgebase/guidelines/security.md"),
        "{found}"
    );
    assert!(!found.contains("ghp_0123"), "{found}");
}
