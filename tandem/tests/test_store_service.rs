#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use tandem::foundry::store::bootstrap::{ensure_host_token, resolve_workspace};
use tandem::foundry::store::ipc::MAX_REQUEST_BYTES;
use tandem::foundry::store::service::{
    Request, SERVICE_PROTOCOL_VERSION, StoreClient, StoreService, ensure_service_running_with,
};
use tandem::foundry::store::{FoundryDbError, MAX_DOCUMENT_BYTES};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("store_svc_{tag}_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn send_raw(path: &std::path::Path, line: &str) -> serde_json::Value {
    let stream = UnixStream::connect(path).await.unwrap();
    let (read, mut write) = stream.into_split();
    write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    let mut reader = BufReader::new(read);
    let mut out = String::new();
    reader.read_line(&mut out).await.unwrap();
    serde_json::from_str(out.trim()).unwrap()
}

#[test]
fn resolve_workspace_handles_explicit_env_subfolder_and_worktree() {
    let root = TempDir::new("resolve");
    let sub = root.0.join("nested/deep");
    let wt = root.0.join(".factory/worktrees/task-1/src");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::create_dir_all(root.0.join(".factory")).unwrap();

    assert_eq!(
        resolve_workspace(Some(&root.0), None, &sub).unwrap(),
        root.0
    );
    assert_eq!(
        resolve_workspace(None, Some(&root.0), std::path::Path::new("/tmp")).unwrap(),
        root.0
    );
    assert_eq!(resolve_workspace(None, None, &sub).unwrap(), root.0);
    assert_eq!(resolve_workspace(None, None, &wt).unwrap(), root.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn second_service_is_refused_by_database_lock() {
    let ws = TempDir::new("lock");
    let first = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let second = StoreService::start(&ws.0, Duration::from_secs(60)).await;
    assert!(matches!(second, Err(FoundryDbError::DatabaseLocked(_))));
    first.request_stop();
    first.wait_for_shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_separation_worker_limits_and_revocation() {
    let ws = TempDir::new("auth");
    let service = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let sock = service.path().to_path_buf();
    let host = StoreClient::connect(&ws.0).unwrap();

    let status = host.status().await.unwrap();
    assert_eq!(status.protocol_version, SERVICE_PROTOCOL_VERSION);
    assert_eq!(status.tandem_version, env!("CARGO_PKG_VERSION"));

    let bad = send_raw(
        &sock,
        &json!({"token": "wrong", "request": {"op": "status"}}).to_string(),
    )
    .await;
    assert_eq!(bad["ok"], false);

    let issued = host.call(&Request::RegisterSlot { slot: 3 }).await.unwrap();
    let worker_token = issued["token"].as_str().unwrap().to_string();
    let worker = StoreClient::with_token(sock.clone(), worker_token.clone());

    let denied = worker
        .call(&Request::DbUpsert {
            table: "task".into(),
            id: "t-1".into(),
            doc: json!({}),
        })
        .await;
    assert!(denied.is_err());

    let denied_stop = worker.call(&Request::Stop {}).await;
    assert!(denied_stop.is_err());

    let big_worker_payload = "x".repeat(MAX_REQUEST_BYTES + 1024);
    let oversized_worker = send_raw(
        &sock,
        &json!({
            "token": worker_token,
            "request": {"op": "ack_message", "id": big_worker_payload}
        })
        .to_string(),
    )
    .await;
    assert_eq!(oversized_worker["ok"], false);

    host.call(&Request::RevokeSlot { slot: 3 }).await.unwrap();
    let revoked = worker.call(&Request::ListMessages {}).await;
    assert!(revoked.is_err());

    let big_body = "b".repeat(MAX_DOCUMENT_BYTES);
    let hash = tandem::foundry::store::repo::sha256_hex(big_body.as_bytes());
    host.call(&Request::DbUpsert {
        table: "document".into(),
        id: "specs/big.md".into(),
        doc: json!({
            "kind": "spec_task",
            "body": big_body,
            "media_type": "text/markdown",
            "content_hash": hash,
            "revision": 1,
            "meta": {},
            "updated_by": {"kind": "user", "id": "u"},
            "updated_at": 1.0,
        }),
    })
    .await
    .unwrap();
    let fetched = host
        .call(&Request::DbGet {
            table: "document".into(),
            id: "specs/big.md".into(),
        })
        .await
        .unwrap();
    assert_eq!(fetched["body"].as_str().unwrap().len(), MAX_DOCUMENT_BYTES);

    service.request_stop();
    service.wait_for_shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_timeout_exits_cleanly_and_removes_socket() {
    let ws = TempDir::new("idle");
    let service = StoreService::start(&ws.0, Duration::from_millis(200))
        .await
        .unwrap();
    let sock = service.path().to_path_buf();
    assert!(sock.exists());
    tokio::time::timeout(Duration::from_secs(5), service.wait_for_shutdown())
        .await
        .expect("service did not shut down when idle");
    assert!(!sock.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn ensure_service_running_checks_version_and_spawns_once() {
    let ws = TempDir::new("version");
    let service = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let _ = ensure_host_token(&ws.0).unwrap();

    let mut spawned = 0;
    let client = ensure_service_running_with(&ws.0, env!("CARGO_PKG_VERSION"), |_| {
        spawned += 1;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(spawned, 0);
    assert_eq!(
        client.status().await.unwrap().tandem_version,
        env!("CARGO_PKG_VERSION")
    );

    service.request_stop();
    service.wait_for_shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_cap_rejects_excess_connections_without_blocking() {
    let ws = TempDir::new("cap");
    let service = StoreService::start(&ws.0, Duration::from_secs(60))
        .await
        .unwrap();
    let sock = service.path().to_path_buf();

    let mut held = Vec::new();
    for _ in 0..32 {
        held.push(UnixStream::connect(&sock).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    let extra = UnixStream::connect(&sock).await.unwrap();
    let mut reader = BufReader::new(extra);
    let mut buf = String::new();
    let n = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut buf))
        .await
        .expect("33rd connection hung")
        .unwrap_or(0);
    assert_eq!(n, 0);

    drop(held);
    service.request_stop();
    service.wait_for_shutdown().await;
}
