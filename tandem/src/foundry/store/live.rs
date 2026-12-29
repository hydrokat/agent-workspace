//! Turns `LIVE SELECT` notifications into typed events, batching bursts.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout_at};

use super::models::*;
use super::{Change, ChangeAction, ChangeStream, FoundryDb, FoundryDbError, Table};

pub const BUS_CAPACITY: usize = 1024;
pub const COALESCE_WINDOW: Duration = Duration::from_millis(33);

/// The knowledgebase cache, the audit log and the schema stamp are too chatty or
/// too internal to push.
const WATCHED: [Table; 15] = [
    Table::FactoryState,
    Table::Spec,
    Table::Sprint,
    Table::Task,
    Table::Question,
    Table::AgentSlot,
    Table::WorkerRun,
    Table::PullRequest,
    Table::AgentMessage,
    Table::TokenLedger,
    Table::ReviewCycle,
    Table::DeployRun,
    Table::Idea,
    Table::Repo,
    Table::FoundryTuiState,
];

#[derive(Debug, Clone, PartialEq)]
pub enum FoundryEvent {
    StateChanged(FactoryState),
    TaskUpdated(TaskRecord),
    ProgressUpdated {
        table: Table,
        id: String,
        status: String,
        progress_pct: f64,
    },
    QuestionPosted(QuestionRecord),
    QuestionAnswered(QuestionRecord),
    AgentMessageReceived(AgentMessageRecord),
    AgentSlotUpdated(AgentSlot),
    WorkerRunUpdated(WorkerRunRecord),
    PrUpdated(PullRequestRecord),
    LedgerUpdated(TokenLedgerRecord),
    ReviewCycleUpdated(ReviewCycleRecord),
    DeployRunUpdated(DeployRunRecord),
    IdeaUpdated(IdeaRecord),
    RepoUpdated(RepoRecord),
    TuiStateUpdated(FoundryTuiState),
    Removed {
        table: Table,
        id: String,
    },
    /// Events were missed: read a fresh snapshot.
    ResyncRequired,
}

fn record<R: Record>(id: String, doc: Value) -> Option<R> {
    let mut record: R = serde_json::from_value(doc).ok()?;
    record.set_id(id);
    Some(record)
}

fn to_event(change: Change) -> Option<FoundryEvent> {
    let Change {
        table,
        id,
        action,
        doc,
    } = change;
    if action == ChangeAction::Delete {
        return Some(FoundryEvent::Removed { table, id });
    }
    let event = match table {
        Table::FactoryState => record(id, doc).map(FoundryEvent::StateChanged),
        Table::Spec | Table::Sprint => {
            record::<SpecRecord>(id, doc).map(|r| FoundryEvent::ProgressUpdated {
                table,
                id: r.id,
                status: r.status,
                progress_pct: r.progress_pct,
            })
        }
        Table::Task => record(id, doc).map(FoundryEvent::TaskUpdated),
        Table::Question => record::<QuestionRecord>(id, doc).map(|q| match q.status {
            QuestionStatus::Pending => FoundryEvent::QuestionPosted(q),
            QuestionStatus::Processing | QuestionStatus::Answered | QuestionStatus::Dismissed => {
                FoundryEvent::QuestionAnswered(q)
            }
        }),
        // Only a new message is news; an acknowledgement is not.
        Table::AgentMessage if action == ChangeAction::Update => return None,
        Table::AgentMessage => record(id, doc).map(FoundryEvent::AgentMessageReceived),
        Table::AgentSlot => record(id, doc).map(FoundryEvent::AgentSlotUpdated),
        Table::WorkerRun => record(id, doc).map(FoundryEvent::WorkerRunUpdated),
        Table::PullRequest => record(id, doc).map(FoundryEvent::PrUpdated),
        Table::TokenLedger => record(id, doc).map(FoundryEvent::LedgerUpdated),
        Table::ReviewCycle => record(id, doc).map(FoundryEvent::ReviewCycleUpdated),
        Table::DeployRun => record(id, doc).map(FoundryEvent::DeployRunUpdated),
        Table::Idea => record(id, doc).map(FoundryEvent::IdeaUpdated),
        Table::Repo => record(id, doc).map(FoundryEvent::RepoUpdated),
        Table::FoundryTuiState => record(id, doc).map(FoundryEvent::TuiStateUpdated),
        Table::KbQueryCache
        | Table::AuditLog
        | Table::SchemaVersion
        | Table::Document
        | Table::DocumentRevision
        | Table::WorkspaceMeta
        | Table::KbChunk
        | Table::DocLink
        | Table::Staffing => return None,
    };
    Some(event.unwrap_or(FoundryEvent::ResyncRequired))
}

/// The latest change per record, in the order the records first changed.
#[derive(Default)]
struct Batch {
    changes: Vec<Change>,
    positions: HashMap<(Table, String), usize>,
}

impl Batch {
    fn add(&mut self, mut change: Change) {
        match self.positions.get(&(change.table, change.id.clone())) {
            Some(&at) => {
                let first = self.changes[at].action;
                if first == ChangeAction::Create && change.action == ChangeAction::Update {
                    change.action = ChangeAction::Create;
                }
                self.changes[at] = change;
            }
            None => {
                self.positions
                    .insert((change.table, change.id.clone()), self.changes.len());
                self.changes.push(change);
            }
        }
    }
}

async fn pump(mut changes: ChangeStream, bus: broadcast::Sender<FoundryEvent>) {
    while let Some(first) = changes.recv().await {
        let mut batch = Batch::default();
        batch.add(first);
        let deadline = Instant::now() + COALESCE_WINDOW;
        while let Ok(Some(change)) = timeout_at(deadline, changes.recv()).await {
            batch.add(change);
        }
        for event in batch.changes.into_iter().filter_map(to_event) {
            // An error only means nobody is subscribed.
            let _ = bus.send(event);
        }
    }
    let _ = bus.send(FoundryEvent::ResyncRequired);
}

pub struct EventReceiver(broadcast::Receiver<FoundryEvent>);

impl EventReceiver {
    /// The next event, or `None` once the bridge has shut down. A subscriber that
    /// fell behind receives `ResyncRequired` in place of what it missed.
    pub async fn recv(&mut self) -> Option<FoundryEvent> {
        match self.0.recv().await {
            Ok(event) => Some(event),
            Err(RecvError::Lagged(_)) => Some(FoundryEvent::ResyncRequired),
            Err(RecvError::Closed) => None,
        }
    }
}

pub struct LiveBridge {
    bus: broadcast::Sender<FoundryEvent>,
    pump: JoinHandle<()>,
}

impl LiveBridge {
    pub async fn start<D: FoundryDb>(db: Arc<D>) -> Result<Self, FoundryDbError> {
        let changes = db.watch(&WATCHED).await?;
        let (bus, _) = broadcast::channel(BUS_CAPACITY);
        let pump = tokio::spawn(pump(changes, bus.clone()));
        Ok(Self { bus, pump })
    }

    pub fn subscribe(&self) -> EventReceiver {
        EventReceiver(self.bus.subscribe())
    }

    /// Stops the subscriptions; subscribers then see the end of the stream.
    pub async fn shutdown(mut self) {
        self.pump.abort();
        let _ = (&mut self.pump).await;
    }
}

impl Drop for LiveBridge {
    fn drop(&mut self) {
        self.pump.abort();
    }
}
