//! Typed operations over the [`FoundryDb`] port.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, MutexGuard};

use super::migrate::SCHEMA_VERSION_ID;
use super::models::*;
use super::{FoundryDb, FoundryDbError, SumFilter, Table, Write};
use crate::factory::redact::RedactContext;

pub const KB_CACHE_TTL_SECS: u64 = 3600;
pub const KB_CACHE_MAX_ENTRIES: usize = 1000;

pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    pub tokens_used: u64,
    pub cost_usd: f64,
}

/// Tokens and cost added up from `token_ledger` rows.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LedgerSum {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_usd: f64,
}

impl LedgerSum {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LedgerTotals {
    pub sprint: LedgerSum,
    pub session: LedgerSum,
    pub all_time: LedgerSum,
}

const LEDGER_FIELDS: [&str; 5] = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "cost_usd",
];

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn system_clock() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64 / 1000.0)
        .unwrap_or(0.0)
}

fn missing(kind: &str, id: &str) -> FoundryDbError {
    FoundryDbError::InvalidInput(format!("no {kind} with id {id:?}"))
}

/// Clones share one database and one write lock, which serializes read-modify-write
/// operations within the single writer process.
pub struct Repo<D: FoundryDb> {
    db: Arc<D>,
    redaction: Arc<RedactContext>,
    clock: Clock,
    writes: Arc<Mutex<()>>,
    audit_sequence: Arc<AtomicU64>,
}

impl<D: FoundryDb> Clone for Repo<D> {
    fn clone(&self) -> Self {
        Self {
            db: self.db.clone(),
            redaction: self.redaction.clone(),
            clock: self.clock.clone(),
            writes: self.writes.clone(),
            audit_sequence: self.audit_sequence.clone(),
        }
    }
}

impl<D: FoundryDb> Repo<D> {
    pub fn new(db: Arc<D>) -> Self {
        Self {
            db,
            redaction: Arc::new(RedactContext::from_env()),
            clock: Arc::new(system_clock),
            writes: Arc::new(Mutex::new(())),
            audit_sequence: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn with_redaction(mut self, redaction: RedactContext) -> Self {
        self.redaction = Arc::new(redaction);
        self
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn db(&self) -> &Arc<D> {
        &self.db
    }

    pub async fn tui_state(&self) -> Result<FoundryTuiState, FoundryDbError> {
        Ok(self
            .get::<FoundryTuiState>(FOUNDRY_TUI_STATE_ID)
            .await?
            .unwrap_or_default())
    }

    pub async fn put_tui_state(&self, mut state: FoundryTuiState) -> Result<(), FoundryDbError> {
        state.id = FOUNDRY_TUI_STATE_ID.to_string();
        self.put(state).await
    }

    pub fn now(&self) -> f64 {
        (self.clock)()
    }

    /// The record as `put` would store it.
    pub(crate) fn scrubbed<R: Record>(&self, mut record: R) -> R {
        record.scrub(&self.redaction);
        record
    }

    pub async fn put<R: Record>(&self, mut record: R) -> Result<(), FoundryDbError> {
        record.validate()?;
        record.scrub(&self.redaction);
        let doc = serde_json::to_value(&record)?;
        self.db.upsert(R::TABLE, record.id(), doc).await
    }

    /// Writes `record` only if nothing has its id yet, so only one of several writers
    /// succeeds. Says whether this one did. For records without a `revision`.
    pub async fn put_new<R: Record>(&self, record: R) -> Result<bool, FoundryDbError> {
        let check = (R::TABLE, record.id().to_string(), None);
        let write = self.upsert_write(record)?;
        match self.db.apply_checked(vec![write], vec![check]).await {
            Ok(()) => Ok(true),
            Err(error) if error.is_conflict() => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The write `put` would make, for a batch that `FoundryDb::apply` makes all
    /// or nothing.
    pub(crate) fn upsert_write<R: Record>(&self, mut record: R) -> Result<Write, FoundryDbError> {
        record.validate()?;
        record.scrub(&self.redaction);
        Ok(Write::Upsert {
            table: R::TABLE,
            id: record.id().to_string(),
            doc: serde_json::to_value(&record)?,
        })
    }

    /// The write `delete` would make, for the same kind of batch.
    pub(crate) fn delete_write<R: Record>(&self, id: &str) -> Write {
        Write::Delete {
            table: R::TABLE,
            id: id.to_string(),
        }
    }

    fn decode<R: Record>(id: String, doc: Value) -> Result<R, FoundryDbError> {
        let mut record: R = serde_json::from_value(doc)?;
        record.set_id(id);
        Ok(record)
    }

    pub async fn get<R: Record>(&self, id: &str) -> Result<Option<R>, FoundryDbError> {
        self.db
            .get(R::TABLE, id)
            .await?
            .map(|doc| Self::decode(id.to_string(), doc))
            .transpose()
    }

    pub async fn list<R: Record>(&self) -> Result<Vec<R>, FoundryDbError> {
        self.db
            .list(R::TABLE)
            .await?
            .into_iter()
            .map(|(id, doc)| Self::decode(id, doc))
            .collect()
    }

    pub async fn delete<R: Record>(&self, id: &str) -> Result<(), FoundryDbError> {
        self.db.delete(R::TABLE, id).await
    }

    /// Held across a read and the write that depends on it.
    pub(crate) async fn write_guard(&self) -> MutexGuard<'_, ()> {
        self.writes.lock().await
    }

    /// Changes an existing record without losing a concurrent change made the same
    /// way. Returns the record as written, or `None` when it does not exist.
    pub async fn update<R: Record + Clone>(
        &self,
        id: &str,
        change: impl FnOnce(&mut R) + Send,
    ) -> Result<Option<R>, FoundryDbError> {
        let _guard = self.write_guard().await;
        let Some(mut record) = self.get::<R>(id).await? else {
            return Ok(None);
        };
        change(&mut record);
        self.put(record.clone()).await?;
        Ok(Some(record))
    }

    /// The singleton state record, created with defaults on first use.
    pub async fn factory_state(&self) -> Result<FactoryState, FoundryDbError> {
        let _guard = self.writes.lock().await;
        self.state_locked().await
    }

    async fn state_locked(&self) -> Result<FactoryState, FoundryDbError> {
        if let Some(state) = self.get::<FactoryState>(FACTORY_STATE_ID).await? {
            return Ok(state);
        }
        let state = FactoryState::default();
        self.put(state.clone()).await?;
        Ok(state)
    }

    pub async fn push_preempt(&self, frame: PreemptFrame) -> Result<(), FoundryDbError> {
        let _guard = self.writes.lock().await;
        let mut state = self.state_locked().await?;
        state.preempt_stack.push(frame);
        self.put(state).await
    }

    pub async fn pop_preempt(&self) -> Result<Option<PreemptFrame>, FoundryDbError> {
        let _guard = self.writes.lock().await;
        let mut state = self.state_locked().await?;
        let frame = state.preempt_stack.pop();
        if frame.is_some() {
            self.put(state).await?;
        }
        Ok(frame)
    }

    pub async fn pending_questions(&self) -> Result<Vec<QuestionRecord>, FoundryDbError> {
        let mut questions = self.list::<QuestionRecord>().await?;
        questions.retain(|q| q.status == QuestionStatus::Pending);
        Ok(questions)
    }

    /// Records the answer and the actor who gave it. A question is answered once.
    pub async fn answer_question(
        &self,
        id: &str,
        answer: &str,
        actor: Actor,
    ) -> Result<QuestionRecord, FoundryDbError> {
        let _guard = self.writes.lock().await;
        let mut question = self
            .get::<QuestionRecord>(id)
            .await?
            .ok_or_else(|| missing("question", id))?;
        if question.status == QuestionStatus::Answered {
            return Err(FoundryDbError::InvalidInput(format!(
                "question {id:?} is already answered"
            )));
        }
        question.status = QuestionStatus::Answered;
        question.answer = Some(answer.to_string());
        question.actor = actor;
        self.put(question).await?;
        self.get(id).await?.ok_or_else(|| missing("question", id))
    }

    /// Stores a message and returns its id, generating one when it is empty.
    pub async fn send_message(
        &self,
        mut message: AgentMessageRecord,
    ) -> Result<String, FoundryDbError> {
        if message.id.is_empty() {
            message.id = uuid::Uuid::new_v4().to_string();
        }
        let id = message.id.clone();
        self.put(message).await?;
        Ok(id)
    }

    /// Oldest first.
    pub async fn unread_messages(
        &self,
        slot: u32,
    ) -> Result<Vec<AgentMessageRecord>, FoundryDbError> {
        let mut messages = self.list::<AgentMessageRecord>().await?;
        messages.retain(|m| m.to_slot == slot && m.status == MessageStatus::Unread);
        messages.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
        Ok(messages)
    }

    pub async fn ack_message(&self, id: &str, slot: u32) -> Result<(), FoundryDbError> {
        let _guard = self.writes.lock().await;
        let mut message = self
            .get::<AgentMessageRecord>(id)
            .await?
            .filter(|m| m.to_slot == slot)
            .ok_or_else(|| missing("message for this slot", id))?;
        message.status = MessageStatus::Acked;
        self.put(message).await
    }

    pub async fn kb_lookup(
        &self,
        query: &str,
        kb_fingerprint: &str,
    ) -> Result<Option<KbQueryCacheRecord>, FoundryDbError> {
        let now = self.now();
        Ok(self
            .get::<KbQueryCacheRecord>(&sha256_hex(query.trim().as_bytes()))
            .await?
            .filter(|entry| entry.kb_fingerprint == kb_fingerprint && now < entry.expires_at))
    }

    pub async fn kb_put(
        &self,
        query: &str,
        kb_fingerprint: &str,
        resolution: KbResolution,
        answer: Option<String>,
        cited_paths: Vec<String>,
    ) -> Result<(), FoundryDbError> {
        let _guard = self.writes.lock().await;
        let hash = sha256_hex(query.trim().as_bytes());
        let now = self.now();
        self.put(KbQueryCacheRecord {
            id: hash.clone(),
            query_hash: hash,
            query_text: query.trim().to_string(),
            kb_fingerprint: kb_fingerprint.to_string(),
            resolution,
            answer,
            cited_paths,
            created_at: now,
            expires_at: now + KB_CACHE_TTL_SECS as f64,
        })
        .await?;
        self.evict_oldest().await
    }

    async fn evict_oldest(&self) -> Result<(), FoundryDbError> {
        let mut entries = self.list::<KbQueryCacheRecord>().await?;
        if entries.len() <= KB_CACHE_MAX_ENTRIES {
            return Ok(());
        }
        entries.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
        for entry in &entries[..entries.len() - KB_CACHE_MAX_ENTRIES] {
            self.delete::<KbQueryCacheRecord>(&entry.id).await?;
        }
        Ok(())
    }

    pub async fn kb_purge_expired(&self) -> Result<usize, FoundryDbError> {
        let _guard = self.writes.lock().await;
        let now = self.now();
        let mut purged = 0;
        for entry in self.list::<KbQueryCacheRecord>().await? {
            if now >= entry.expires_at {
                self.delete::<KbQueryCacheRecord>(&entry.id).await?;
                purged += 1;
            }
        }
        Ok(purged)
    }

    /// Token and cost totals for one sprint, or for every run.
    pub async fn usage(&self, sprint: Option<&str>) -> Result<Usage, FoundryDbError> {
        Ok(self
            .list::<WorkerRunRecord>()
            .await?
            .iter()
            .filter(|run| sprint.is_none() || run.sprint.as_deref() == sprint)
            .fold(Usage::default(), |total, run| Usage {
                tokens_used: total.tokens_used.saturating_add(run.tokens_used),
                cost_usd: total.cost_usd + run.cost_usd,
            }))
    }

    /// The store layout version, 1 when the store was never stamped.
    pub async fn schema_version(&self) -> Result<u32, FoundryDbError> {
        let stored = self.db.get(Table::SchemaVersion, SCHEMA_VERSION_ID).await?;
        Ok(stored
            .and_then(|doc| doc.get("version").and_then(Value::as_u64))
            .map_or(1, |v| u32::try_from(v).unwrap_or(u32::MAX)))
    }

    async fn ledger_sum(&self, filter: SumFilter) -> Result<LedgerSum, FoundryDbError> {
        let sums = self
            .db
            .sum(Table::TokenLedger, &LEDGER_FIELDS, &filter)
            .await?;
        let tokens = |i: usize| sums.get(i).copied().unwrap_or(0.0).max(0.0) as u64;
        Ok(LedgerSum {
            input_tokens: tokens(0),
            output_tokens: tokens(1),
            cache_read_tokens: tokens(2),
            cache_write_tokens: tokens(3),
            cost_usd: sums.get(4).copied().unwrap_or(0.0),
        })
    }

    /// Ledger totals for `sprint` (zero without one), for rows since
    /// `session_since`, and for all time, each summed by the database.
    pub async fn ledger_totals(
        &self,
        sprint: Option<&str>,
        session_since: f64,
    ) -> Result<LedgerTotals, FoundryDbError> {
        let sprint = match sprint {
            Some(sprint) => {
                self.ledger_sum(SumFilter {
                    equals: Some(("sprint", sprint.to_string())),
                    since: None,
                })
                .await?
            }
            None => LedgerSum::default(),
        };
        Ok(LedgerTotals {
            sprint,
            session: self
                .ledger_sum(SumFilter {
                    equals: None,
                    since: Some(("at", session_since)),
                })
                .await?,
            all_time: self.ledger_sum(SumFilter::default()).await?,
        })
    }

    /// Appends an audit entry.
    pub async fn audit(
        &self,
        actor: Actor,
        action: &str,
        subject: &str,
        details: Value,
    ) -> Result<(), FoundryDbError> {
        let at = self.now();
        self.put(AuditRecord {
            id: format!(
                "{at:020.3}-{:08}-{}",
                self.audit_sequence.fetch_add(1, Ordering::Relaxed),
                uuid::Uuid::new_v4()
            ),
            at,
            actor,
            action: action.to_string(),
            subject: subject.to_string(),
            details,
        })
        .await
    }
}
