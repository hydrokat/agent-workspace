#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use tandem::coordination::store::CoordStore;
use tandem::foundry::store::client::RemoteDb;
use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use tandem::foundry::store::models::{Actor, ActorKind, DocumentKind, DocumentMediaType};
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::service::StoreService;
use tandem::sources::feed::PlanningFeed;
use tandem::sources::planning::PlanningView;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tdm-feed-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(path.join(".factory")).unwrap();
        std::fs::write(
            path.join(".factory/workspace.json"),
            "{\"authority\":\"store\"}",
        )
        .unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn store_task(workspace: &std::path::Path, status: &str) {
    let store = DocumentStore::new(Repo::new(Arc::new(RemoteDb::connect(workspace).unwrap())));
    let op = |file: &str, kind, body: String| DocWriteOp {
        id: format!("specs/p-001-demo/{file}"),
        kind,
        media_type: DocumentMediaType::Markdown,
        body,
        meta: json!({}),
        expected: ExpectedRevision::Any,
    };
    let ops = vec![
        op(
            "impl.md",
            DocumentKind::SpecImpl,
            "# Implementation Plan: Demo\n\n## Tasks\n- [ ] t-001: One\n".to_string(),
        ),
        op(
            "t-001.md",
            DocumentKind::SpecTask,
            format!("# t-001\n\n## Status\n- [x] {status}\n"),
        ),
    ];
    let actor = Actor {
        kind: ActorKind::User,
        id: "test".to_string(),
    };
    store.batch(ops, actor).await.unwrap();
}

async fn wait_for(
    feed: &PlanningFeed,
    what: &str,
    done: impl Fn(&PlanningView, &Option<String>) -> bool,
) -> Duration {
    let from = Instant::now();
    loop {
        let (view, notice) = feed.read();
        if done(&view, &notice) {
            return from.elapsed();
        }
        assert!(
            from.elapsed() < Duration::from_secs(20),
            "{what}: {view:?} {notice:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn status_is(view: &PlanningView, status: &str) -> bool {
    view.phases
        .first()
        .is_some_and(|p| p.tasks[0].status == status)
}

#[tokio::test(flavor = "multi_thread")]
async fn follows_changes_and_keeps_the_last_data_while_the_service_is_away() {
    let ws = TempDir::new();
    let service = StoreService::start(&ws.0, Duration::from_secs(600))
        .await
        .unwrap();
    store_task(&ws.0, "Pending").await;

    let starts = Arc::new(AtomicUsize::new(0));
    let counter = starts.clone();
    let feed = PlanningFeed::start(
        ws.0.clone(),
        Box::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    );
    feed.wait_ready(Duration::from_secs(20));
    let (view, notice) = feed.read();
    assert!(status_is(&view, "Pending"), "{view:?}");
    assert_eq!(notice, None);

    store_task(&ws.0, "Done").await;
    let took = wait_for(&feed, "the change", |v, _| status_is(v, "Done")).await;
    assert!(took < Duration::from_secs(2), "{took:?}");

    service.request_stop();
    service.wait_for_shutdown().await;
    wait_for(&feed, "the notice", |_, n| n.is_some()).await;
    let (view, notice) = feed.read();
    assert!(status_is(&view, "Done"), "the last data stays");
    let notice = notice.unwrap();
    assert!(
        notice.starts_with("Database not answering. Showing data from ") && notice.contains(':'),
        "{notice}"
    );
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        starts.load(Ordering::SeqCst),
        0,
        "a restore may be swapping the files"
    );

    let service = StoreService::start(&ws.0, Duration::from_secs(600))
        .await
        .unwrap();
    wait_for(&feed, "the reconnect", |v, n| {
        n.is_none() && status_is(v, "Done")
    })
    .await;
    drop(feed);
    service.request_stop();
    service.wait_for_shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn starts_the_service_once_and_says_so_when_that_fails() {
    let ws = TempDir::new();
    let starts = Arc::new(AtomicUsize::new(0));
    let counter = starts.clone();
    let feed = PlanningFeed::start(
        ws.0.clone(),
        Box::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(tandem::foundry::store::FoundryDbError::Backend("no".into()))
        }),
    );
    assert_eq!(feed.read().1.as_deref(), Some("Reading the database…"));
    feed.wait_ready(Duration::from_secs(20));
    assert_eq!(
        feed.read().1.as_deref(),
        Some("Database not answering. Specs and sprints cannot be shown.")
    );
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(starts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn never_starts_the_service_during_a_restore() {
    let ws = TempDir::new();
    std::fs::create_dir(ws.0.join(".factory/.restore-tmp-abc")).unwrap();
    let feed = PlanningFeed::start(
        ws.0.clone(),
        Box::new(|_| panic!("started during a restore")),
    );
    feed.wait_ready(Duration::from_secs(20));
    assert!(feed.read().1.unwrap().contains("cannot be shown"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_snapshot_of_a_migrated_workspace_shows_its_specs() {
    let ws = TempDir::new();
    let service = StoreService::start(&ws.0, Duration::from_secs(600))
        .await
        .unwrap();
    store_task(&ws.0, "In Progress").await;
    let root = ws.0.clone();
    let snapshot = tokio::task::spawn_blocking(move || {
        let coord = CoordStore::new(root.join("coordination"));
        tandem::sources::feed::feed_for(&root)
            .unwrap()
            .wait_ready(Duration::from_secs(20));
        tandem::snapshot::collect(&root, &coord, Duration::from_millis(500))
    })
    .await
    .unwrap();
    assert_eq!(snapshot.planning_notice, None);
    assert_eq!(snapshot.phases[0].tasks[0].status, "In Progress");
    assert_eq!(snapshot.ongoing_specs.len(), 1);
    service.request_stop();
}
