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
    let forbidden = ["unlock", "cleanup", "restore", "purge"];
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

#[tokio::test]
async fn mcp_kb_list_and_delete_purge_chunks_and_forget_sections() {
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
                    "category": "guidelines",
                    "slug": "ops",
                    "title": "Ops",
                    "body": "# Ops\n\n## Keep\nKeep alpha fact.\n\n## Forget Me\nStale xylophone detail.\n"
                }
            }
        }),
    )
    .await;
    assert_eq!(add["result"]["isError"], false);

    let list = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "kb_list", "arguments": { "category": "guidelines" } }
        }),
    )
    .await;
    assert!(list.to_string().contains("knowledgebase/guidelines/ops.md"));

    let forget_sec = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "kb_delete",
                "arguments": {
                    "id": "guidelines/ops.md",
                    "base_revision": 1,
                    "section": "Forget Me",
                    "reason": "obsolete"
                }
            }
        }),
    )
    .await;
    assert_eq!(forget_sec["result"]["isError"], false);
    let forget_val: Value =
        serde_json::from_str(forget_sec["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(forget_val["removed"], true);
    assert_eq!(forget_val["revision"], 2);

    let search_removed = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "kb_search", "arguments": { "query": "xylophone" } }
        }),
    )
    .await;
    assert!(!search_removed.to_string().contains("ops.md"));

    let stale_del = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "kb_delete",
                "arguments": { "id": "guidelines/ops.md", "base_revision": 1 }
            }
        }),
    )
    .await;
    assert_eq!(stale_del["result"]["isError"], true);

    let full_del = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "kb_delete",
                "arguments": { "id": "guidelines/ops.md", "base_revision": 2, "reason": "cleanup" }
            }
        }),
    )
    .await;
    assert_eq!(full_del["result"]["isError"], false);

    let search_gone = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "kb_search", "arguments": { "query": "alpha" } }
        }),
    )
    .await;
    assert!(!search_gone.to_string().contains("ops.md"));
}

#[tokio::test]
async fn mcp_spec_and_sprint_full_crud_and_worker_guards() {
    let repo = make_repo();
    let new_phase = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "spec_new",
                "arguments": {
                    "kind": "phase",
                    "repo": "demo",
                    "title": "Demo Phase",
                    "branch": "feature/demo",
                    "target": "trunk",
                    "no_fresh_start": "unit test"
                }
            }
        }),
    )
    .await;
    assert_eq!(new_phase["result"]["isError"], false);
    let phase_val: Value =
        serde_json::from_str(new_phase["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let phase = phase_val["phase"].as_str().unwrap().to_string();

    let new_task = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "spec_new",
                "arguments": {
                    "kind": "task",
                    "phase": phase,
                    "title": "Build widget",
                    "paths": ["src/widget.rs"]
                }
            }
        }),
    )
    .await;
    assert_eq!(new_task["result"]["isError"], false);

    let show = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "spec_show", "arguments": { "phase": phase } }
        }),
    )
    .await;
    assert_eq!(show["result"]["isError"], false);

    let waves = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "spec_waves", "arguments": { "phase": phase, "write": true } }
        }),
    )
    .await;
    assert_eq!(waves["result"]["isError"], false);

    let read_t1 = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 50,
            "method": "tools/call",
            "params": { "name": "spec_read", "arguments": { "id": format!("specs/{phase}/t-001.md") } }
        }),
    )
    .await;
    let t1_rev: u64 =
        serde_json::from_str::<Value>(read_t1["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()["revision"]
            .as_u64()
            .unwrap();

    let del_task = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "spec_delete",
                "arguments": { "phase": phase, "task": "t-001", "base_revision": t1_rev }
            }
        }),
    )
    .await;
    assert_eq!(del_task["result"]["isError"], false, "del_task: {del_task}");

    let create_sp = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "sprint_plan",
                "arguments": {
                    "action": "create",
                    "slug": "demo-sprint",
                    "title": "Demo Sprint",
                    "start_date": "2027-01-01",
                    "end_date": "2027-01-14",
                    "capacity_days": 10.0
                }
            }
        }),
    )
    .await;
    assert_eq!(create_sp["result"]["isError"], false);
    let sp_val: Value =
        serde_json::from_str(create_sp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let sp_id = sp_val["sprint"].as_str().unwrap().to_string();

    let upd = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "sprint_update",
                "arguments": {
                    "sprint": sp_id,
                    "base_revision": 1,
                    "title": "Demo Sprint v2",
                    "status": "planned"
                }
            }
        }),
    )
    .await;
    assert_eq!(upd["result"]["isError"], false);
    assert!(upd.to_string().contains("Demo Sprint v2"));

    let sp_list = call_json(
        &repo,
        json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": { "name": "sprint_list", "arguments": {} } }),
    )
    .await;
    assert!(sp_list.to_string().contains(&sp_id));

    let worker = Actor {
        kind: ActorKind::Agent,
        id: "worker:s-test".to_string(),
    };
    let parsed_mode = parse_request_line(
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "tandem_mode_switch", "arguments": { "mode": "foundry" } }
        })
        .to_string(),
    )
    .unwrap();
    let refused_mode = handle_request(
        &parsed_mode,
        &repo,
        worker.clone(),
        &RedactContext::default(),
        None,
    )
    .await
    .unwrap();
    assert!(refused_mode.error.is_some());

    let parsed_del = parse_request_line(
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": "sprint_delete", "arguments": { "sprint": sp_id, "base_revision": 2 } }
        })
        .to_string(),
    )
    .unwrap();
    let refused_del = handle_request(&parsed_del, &repo, worker, &RedactContext::default(), None)
        .await
        .unwrap();
    assert!(refused_del.error.is_some());

    let del_sp = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "sprint_delete", "arguments": { "sprint": sp_id, "base_revision": 2 } }
        }),
    )
    .await;
    assert_eq!(del_sp["result"]["isError"], false);

    let show_rev = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 120,
            "method": "tools/call",
            "params": { "name": "spec_show", "arguments": { "phase": phase } }
        }),
    )
    .await;
    let impl_rev: u64 =
        serde_json::from_str::<Value>(show_rev["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()["revision"]
            .as_u64()
            .unwrap();

    let del_phase = call_json(
        &repo,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "spec_delete", "arguments": { "phase": phase, "base_revision": impl_rev } }
        }),
    )
    .await;
    assert_eq!(
        del_phase["result"]["isError"], false,
        "del_phase: {del_phase}"
    );
}
