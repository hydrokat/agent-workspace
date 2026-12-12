use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use tandem::cli::{Command, parse_from};
use tandem::factory::foundry_db::ipc::IpcServer;
use tandem::factory::foundry_db::models::*;
use tandem::factory::foundry_db::repo::Repo;
use tandem::factory::foundry_db::sync::MarkdownSync;
use tandem::factory::foundry_db::{FakeFoundryDb, bootstrap};
use tandem::factory::orchestrator::act::{
    ActArgs, FoundryAction, SOCKET_VAR, TOKEN_VAR, build_request, run, send,
};

fn act(argv: &[&str]) -> ActArgs {
    let mut full = vec!["tandem", "foundry", "act"];
    full.extend_from_slice(argv);
    match parse_from(full).unwrap().command {
        Some(Command::Foundry(args)) => {
            let Some(FoundryAction::Act(act)) = args.action else {
                panic!("not a worker action");
            };
            act
        }
        other => panic!("not a foundry command: {other:?}"),
    }
}

fn request(argv: &[&str]) -> Result<Value, String> {
    build_request(&act(argv))
}

#[test]
fn each_operation_becomes_one_fixed_request() {
    assert_eq!(request(&["query"]).unwrap(), json!({"op": "query_state"}));
    assert_eq!(request(&["inbox"]).unwrap(), json!({"op": "list_messages"}));
    assert_eq!(
        request(&["ack", "--id", "m-1"]).unwrap(),
        json!({"op": "ack_message", "id": "m-1"})
    );
    assert_eq!(
        request(&["kb-lookup", "--query", "how?"]).unwrap(),
        json!({"op": "kb_lookup", "query": "how?"})
    );
    assert_eq!(
        request(&[
            "tick",
            "--spec",
            "p-1",
            "--task",
            "t-1",
            "--section",
            "Code-Quality",
            "--index",
            "2"
        ])
        .unwrap(),
        json!({"op": "tick_checkbox", "spec": "p-1", "task": "t-1", "section": "code_quality", "index": 2})
    );
    assert_eq!(
        request(&[
            "status",
            "--spec",
            "p-1",
            "--task",
            "t-1",
            "--status",
            "in-progress"
        ])
        .unwrap(),
        json!({"op": "set_status", "spec": "p-1", "task": "t-1", "status": "IN_PROGRESS"})
    );
    assert_eq!(
        request(&[
            "msg",
            "--to",
            "0",
            "--kind",
            "status_note",
            "--payload",
            r#"{"checkpoint":"t-1"}"#,
            "--task",
            "t-1"
        ])
        .unwrap(),
        json!({"op": "send_message", "to_slot": 0, "kind": "STATUS_NOTE", "payload": {"checkpoint": "t-1"}, "sprint": null, "task": "t-1"})
    );
    assert_eq!(
        request(&["summon", "--to", "3"]).unwrap()["kind"],
        json!("SUMMON")
    );
}

#[test]
fn bad_arguments_are_refused_before_anything_is_sent() {
    for argv in [
        &[
            "tick",
            "--spec",
            "p",
            "--task",
            "t",
            "--section",
            "secrets",
            "--index",
            "0",
        ][..],
        &[
            "tick",
            "--spec",
            "p",
            "--task",
            "t",
            "--section",
            "objectives",
        ],
        &["status", "--spec", "p", "--task", "t", "--status", "merged"],
        &["msg", "--to", "1", "--kind", "shout"],
        &["msg", "--kind", "handoff"],
        &[
            "msg",
            "--to",
            "1",
            "--kind",
            "handoff",
            "--payload",
            "{nope",
        ],
        &["ack"],
        &["kb-lookup"],
    ] {
        assert!(request(argv).is_err(), "{argv:?}");
    }
}

#[test]
fn no_free_form_operation_exists() {
    assert!(parse_from(["tandem", "foundry", "act", "sql"]).is_err());
    assert!(parse_from(["tandem", "foundry", "act", "despawn"]).is_err());
}

#[test]
fn without_a_socket_and_token_it_reports_and_exits_nonzero() {
    let args = act(&["query"]);
    assert_eq!(run(&args, |_| None), 2);
    assert_eq!(
        run(&args, |name| (name == SOCKET_VAR)
            .then(|| "/nowhere".to_string())),
        2
    );
    let both = |name: &str| match name {
        SOCKET_VAR => Some("/nonexistent/foundry.sock".to_string()),
        TOKEN_VAR => Some("t".to_string()),
        _ => None,
    };
    assert_eq!(run(&args, both), 1);
    assert_eq!(run(&act(&["ack"]), both), 2);
}

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn a_worker_reaches_the_store_through_the_socket_and_a_wrong_token_is_refused() {
    let dir = Workspace(std::env::temp_dir().join(format!("foundry-act-{}", uuid::Uuid::new_v4())));
    fs::create_dir_all(&dir.0).unwrap();
    bootstrap::ensure_factory_layout(&dir.0).unwrap();
    let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
    let sync = Arc::new(MarkdownSync::new(repo.clone(), &dir.0));
    let server = IpcServer::start(&dir.0, repo.clone(), sync).await.unwrap();
    let token = server.register_slot(2);
    let socket = server.path().to_path_buf();

    let sent = {
        let (socket, token) = (socket.clone(), token.clone());
        let req = request(&[
            "msg",
            "--to",
            "0",
            "--kind",
            "status_note",
            "--payload",
            r#"{"checkpoint":"t-1"}"#,
        ])
        .unwrap();
        tokio::task::spawn_blocking(move || send(&socket, &token, &req))
            .await
            .unwrap()
    };
    assert!(sent.unwrap()["id"].is_string());
    let inbox: Vec<AgentMessageRecord> = repo.unread_messages(0).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].from_slot, Some(2));
    assert_eq!(inbox[0].kind, MessageKind::StatusNote);

    let state = {
        let (socket, token) = (socket.clone(), token.clone());
        tokio::task::spawn_blocking(move || send(&socket, &token, &json!({"op": "query_state"})))
            .await
            .unwrap()
            .unwrap()
    };
    assert!(state["factory_state"].is_object());

    let refused =
        tokio::task::spawn_blocking(move || send(&socket, "wrong", &json!({"op": "query_state"})))
            .await
            .unwrap();
    assert_eq!(refused.unwrap_err(), "unknown token");
}
