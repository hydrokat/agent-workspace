//! Follows the workspace database in the background, so the status views never wait for it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use chrono::{Local, TimeZone};

use super::planning::{PlanningText, PlanningView, database_is_in_charge};
use crate::foundry::store::client::RemoteDb;
use crate::foundry::store::service::{StoreClient, ensure_service_running_with};
use crate::foundry::store::{Change, ChangeAction, FoundryDb, FoundryDbError, Table};

const RETRY: Duration = Duration::from_secs(1);
const CHECK_EVERY: Duration = Duration::from_secs(5);
const ANSWER_WITHIN: Duration = Duration::from_secs(5);
const COALESCE: Duration = Duration::from_millis(50);
/// `tandem store restore` stops the service and then swaps the database files, so a service that went away
/// is not started again at once.
pub const RESTART_AFTER: Duration = Duration::from_secs(30);

pub type StartService = Box<dyn Fn(&Path) -> Result<(), FoundryDbError> + Send>;

#[derive(Debug, Clone, Default)]
struct Latest {
    view: Option<Arc<PlanningView>>,
    answered_at: f64,
    answering: bool,
    tried: bool,
}

pub struct PlanningFeed {
    latest: Mutex<Latest>,
    changed: Condvar,
}

fn epoch_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn clock(epoch: f64) -> String {
    Local
        .timestamp_opt(epoch as i64, 0)
        .single()
        .map(|at| at.format("%H:%M").to_string())
        .unwrap_or_default()
}

impl PlanningFeed {
    pub fn start(workspace: PathBuf, start_service: StartService) -> Arc<Self> {
        let feed = Arc::new(Self {
            latest: Mutex::default(),
            changed: Condvar::new(),
        });
        let weak = Arc::downgrade(&feed);
        std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(follow(&weak, &workspace, &start_service));
        });
        feed
    }

    fn latest(&self) -> MutexGuard<'_, Latest> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut Latest)) {
        change(&mut self.latest());
        self.changed.notify_all();
    }

    /// The last data read, and what to tell the user when it is not current.
    pub fn read(&self) -> (Arc<PlanningView>, Option<String>) {
        let latest = self.latest().clone();
        let notice = match (&latest.view, latest.answering) {
            (Some(_), true) => None,
            (Some(_), false) => Some(format!(
                "Database not answering. Showing data from {}.",
                clock(latest.answered_at)
            )),
            (None, _) if latest.tried => {
                Some("Database not answering. Specs and sprints cannot be shown.".to_string())
            }
            (None, _) => Some("Reading the database…".to_string()),
        };
        (latest.view.unwrap_or_default(), notice)
    }

    /// Waits for the first data, or for the first attempt to fail.
    pub fn wait_ready(&self, limit: Duration) {
        let _ = self
            .changed
            .wait_timeout_while(self.latest(), limit, |l| l.view.is_none() && !l.tried);
    }
}

fn is_restoring(workspace: &Path) -> bool {
    std::fs::read_dir(workspace.join(".factory")).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".restore-tmp-"))
    })
}

async fn follow(feed: &Weak<PlanningFeed>, workspace: &Path, start_service: &StartService) {
    let mut wait_from: Option<Instant> = None;
    while feed.strong_count() > 0 {
        let may_start =
            wait_from.is_none_or(|at| at.elapsed() >= RESTART_AFTER) && !is_restoring(workspace);
        let connected = session(feed, workspace, may_start.then_some(start_service)).await;
        if connected || may_start {
            wait_from = Some(Instant::now());
        }
        if let Some(feed) = feed.upgrade() {
            feed.update(|latest| {
                latest.answering = false;
                latest.tried = true;
            });
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// Any running service will do: only the command line replaces one of another version.
async fn connect(
    workspace: &Path,
    start_service: Option<&StartService>,
) -> Result<StoreClient, FoundryDbError> {
    if let Ok(client) = StoreClient::connect(workspace)
        && answers(&client).await
    {
        return Ok(client);
    }
    match start_service {
        Some(start) => {
            ensure_service_running_with(workspace, env!("CARGO_PKG_VERSION"), |w| start(w)).await
        }
        None => Err(FoundryDbError::Backend("no store service".to_string())),
    }
}

async fn answers(client: &StoreClient) -> bool {
    matches!(
        tokio::time::timeout(ANSWER_WITHIN, client.status()).await,
        Ok(Ok(_))
    )
}

/// Reads everything once and then follows the changes. Returns whether it was connected when it ended.
async fn session(
    feed: &Weak<PlanningFeed>,
    workspace: &Path,
    start_service: Option<&StartService>,
) -> bool {
    let Ok(client) = connect(workspace, start_service).await else {
        return false;
    };
    let db = RemoteDb::from_client(client.clone());
    let Ok(mut changes) = db.watch(&[Table::Document]).await else {
        return true;
    };
    let Ok(rows) = db.list(Table::Document).await else {
        return true;
    };
    let mut text = PlanningText::default();
    for (id, row) in &rows {
        text.apply_row(id, row);
    }
    drop(rows);
    let mut publish = Some(Arc::new(text.view()));

    loop {
        let Some(feed) = feed.upgrade() else {
            return true;
        };
        feed.update(|latest| {
            if let Some(view) = publish.take() {
                latest.view = Some(view);
            }
            latest.answered_at = epoch_now();
            latest.answering = true;
        });
        drop(feed);
        tokio::select! {
            change = changes.recv() => {
                let Some(change) = change else { return true };
                let mut touched = take_over(&mut text, change);
                tokio::time::sleep(COALESCE).await;
                while let Some(change) = changes.try_recv() {
                    touched |= take_over(&mut text, change);
                }
                if touched {
                    publish = Some(Arc::new(text.view()));
                }
            }
            () = tokio::time::sleep(CHECK_EVERY) => {
                if !answers(&client).await {
                    return true;
                }
            }
        }
    }
}

fn take_over(text: &mut PlanningText, change: Change) -> bool {
    match change.action {
        ChangeAction::Delete => text.apply_row(&change.id, &serde_json::Value::Null),
        _ => text.apply_row(&change.id, &change.doc),
    }
}

/// The feed of this workspace, started on first use; `None` when the folders are in charge.
pub fn feed_for(workspace: &Path) -> Option<Arc<PlanningFeed>> {
    static FEEDS: OnceLock<Mutex<HashMap<PathBuf, Arc<PlanningFeed>>>> = OnceLock::new();
    if !database_is_in_charge(workspace) {
        return None;
    }
    let mut feeds = FEEDS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let feed = feeds.entry(workspace.to_path_buf()).or_insert_with(|| {
        PlanningFeed::start(
            workspace.to_path_buf(),
            Box::new(crate::store_cmd::spawn_service),
        )
    });
    Some(feed.clone())
}
