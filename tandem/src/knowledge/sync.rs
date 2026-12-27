//! Moves the notes waiting as files in `knowledgebase/` into the workspace store.
//!
//! `update` writes the package's new and changed notes there; [`KnowledgeSync::apply`] stores each one, reads
//! it back, compares it and only then deletes the file.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::search::{index_document, kind_name};
use crate::factory::store::write_atomic;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::documents::{
    DocWriteOp, DocumentError, DocumentStore, ExpectedRevision,
};
use crate::foundry::store::models::{Actor, DocumentRecord};
use crate::foundry::store::repo::sha256_hex;
use crate::planning::import::{RefusedFile, ScannedEntry, scan_folder};
use crate::sources::planning::database_is_in_charge;

const FOLDER: &str = "knowledgebase";
const MAX_RECORD_BYTES: u64 = 1024 * 1024;
const MAX_LISTED: usize = 200;
const SHORT_HASH: usize = 12;
const OS_JUNK: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(
        "this workspace keeps its notes as files in knowledgebase/; nothing was synced or deleted"
    )]
    FilesInCharge,
    #[error("cannot save {0}")]
    Record(String),
    #[error(transparent)]
    Document(#[from] DocumentError),
}

/// What `update` wrote and which package version of each note has been dealt with.
/// It shares this file with `src/core/knowledge.js`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRecord {
    #[serde(default)]
    pub synced: BTreeMap<String, String>,
    #[serde(default)]
    pub waiting: BTreeMap<String, WaitingNote>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingNote {
    pub sha256: String,
    /// Managed notes are kept up to date by the package; the others are only starters.
    #[serde(default)]
    pub managed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteState {
    /// Not in the store yet.
    New,
    /// A newer package version of a note nobody edited.
    Changed,
    /// The store already holds this text.
    Same,
    /// A starter whose stored note has its own content, which stays.
    Kept,
    /// The stored note and the file differ and only the user can say which one counts.
    Edited,
    /// The note was deleted from the store.
    Deleted,
}

impl NoteState {
    fn needs_choice(self) -> bool {
        matches!(self, Self::Edited | Self::Deleted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Take {
    File,
    Stored,
}

/// The user's answer for one note, tied to the file and the revision they were asked about.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub path: String,
    pub take: Take,
    pub file_hash: String,
    #[serde(default)]
    pub stored_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteReport {
    pub path: String,
    pub state: NoteState,
    pub needs_choice: bool,
    pub file_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stored_revision: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncList {
    pub waiting: usize,
    pub same: usize,
    pub notes: Vec<NoteReport>,
    pub not_listed: usize,
    pub cannot_store: Vec<RefusedFile>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub stored: Vec<String>,
    pub kept_stored: Vec<String>,
    pub already_same: usize,
    pub needs_choice: Vec<NoteReport>,
    pub cannot_store: Vec<RefusedFile>,
    /// Stored notes whose text looks like it holds a password or key.
    pub flagged: Vec<String>,
    pub problems: Vec<RefusedFile>,
    pub folder_deleted: bool,
}

pub struct KnowledgeSync<'a, D: FoundryDb> {
    workspace: PathBuf,
    store: &'a DocumentStore<D>,
}

fn short(hash: &str) -> String {
    hash.chars().take(SHORT_HASH).collect()
}

fn refused(path: &str, reason: impl Into<String>) -> RefusedFile {
    RefusedFile {
        path: path.to_string(),
        reason: reason.into(),
    }
}

fn record_path(workspace: &Path) -> PathBuf {
    workspace.join(".factory").join("knowledge-sync.json")
}

/// A missing or damaged record counts as empty: every note is then compared with the store again.
pub fn load_record(workspace: &Path) -> SyncRecord {
    let path = record_path(workspace);
    let is_file = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file());
    let mut bytes = Vec::new();
    let read = is_file
        && fs::File::open(&path)
            .and_then(|file| file.take(MAX_RECORD_BYTES).read_to_end(&mut bytes))
            .is_ok();
    if !read {
        return SyncRecord::default();
    }
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_record(workspace: &Path, record: &SyncRecord) -> Result<(), SyncError> {
    let path = record_path(workspace);
    let failed = |e: String| SyncError::Record(format!(".factory/knowledge-sync.json: {e}"));
    let mut bytes = serde_json::to_vec_pretty(record).map_err(|e| failed(e.to_string()))?;
    bytes.push(b'\n');
    write_atomic(&path, &bytes).map_err(|e| failed(e.to_string()))
}

fn state_of(
    file_hash: &str,
    stored: Option<&DocumentRecord>,
    waiting: Option<&WaitingNote>,
    synced: Option<&String>,
) -> NoteState {
    let Some(stored) = stored else {
        return NoteState::New;
    };
    if stored.deleted {
        return NoteState::Deleted;
    }
    if stored.content_hash == file_hash {
        return NoteState::Same;
    }
    match waiting.filter(|note| note.sha256 == file_hash) {
        Some(note) if !note.managed => NoteState::Kept,
        Some(_) if synced == Some(&stored.content_hash) => NoteState::Changed,
        _ => NoteState::Edited,
    }
}

impl<'a, D: FoundryDb> KnowledgeSync<'a, D> {
    pub fn new(workspace: &Path, store: &'a DocumentStore<D>) -> Result<Self, SyncError> {
        if !database_is_in_charge(workspace) {
            return Err(SyncError::FilesInCharge);
        }
        let workspace = workspace
            .canonicalize()
            .map_err(|_| SyncError::FilesInCharge)?;
        Ok(Self { workspace, store })
    }

    async fn report(
        &self,
        record: &SyncRecord,
        entry: &ScannedEntry,
    ) -> Result<(NoteReport, Option<DocumentRecord>), SyncError> {
        let hash = sha256_hex(entry.body.as_bytes());
        let stored = self.store.get_including_deleted(&entry.rel).await?;
        let state = state_of(
            &hash,
            stored.as_ref(),
            record.waiting.get(&entry.rel),
            record.synced.get(&entry.rel),
        );
        let report = NoteReport {
            path: entry.rel.clone(),
            state,
            needs_choice: state.needs_choice(),
            file_hash: short(&hash),
            stored_revision: stored.as_ref().map(|doc| doc.revision),
        };
        Ok((report, stored))
    }

    /// Says what [`Self::apply`] would do. Changes nothing.
    pub async fn list(&self) -> Result<SyncList, SyncError> {
        let record = load_record(&self.workspace);
        let scan = scan_folder(&self.workspace, FOLDER);
        let mut list = SyncList {
            waiting: scan.entries.len(),
            ..SyncList::default()
        };
        for entry in &scan.entries {
            let (report, _) = self.report(&record, entry).await?;
            if report.state == NoteState::Same {
                list.same += 1;
            } else {
                list.notes.push(report);
            }
        }
        list.notes.sort_by_key(|note| !note.needs_choice);
        list.not_listed = list.notes.len().saturating_sub(MAX_LISTED);
        list.notes.truncate(MAX_LISTED);
        list.cannot_store = self.leftovers(scan.refused, &scan.skipped);
        Ok(list)
    }

    fn leftovers(
        &self,
        mut refused_files: Vec<RefusedFile>,
        skipped: &[String],
    ) -> Vec<RefusedFile> {
        refused_files.extend(
            skipped
                .iter()
                .filter(|rel| !is_os_junk(rel))
                .map(|rel| refused(rel, "backup file")),
        );
        refused_files.truncate(MAX_LISTED);
        refused_files
    }

    pub async fn apply(&self, choices: &[Choice], actor: &Actor) -> Result<SyncReport, SyncError> {
        let mut record = load_record(&self.workspace);
        let scan = scan_folder(&self.workspace, FOLDER);
        let mut report = SyncReport::default();

        for entry in &scan.entries {
            let (note, stored) = self.report(&record, entry).await?;
            let choice = choices
                .iter()
                .find(|c| c.path == note.path)
                .filter(|c| {
                    c.file_hash == note.file_hash && c.stored_revision == note.stored_revision
                })
                .map(|c| c.take);
            let take = match note.state {
                NoteState::New | NoteState::Changed => Take::File,
                NoteState::Same | NoteState::Kept => Take::Stored,
                NoteState::Edited | NoteState::Deleted => match choice {
                    Some(take) => take,
                    None => {
                        report.needs_choice.push(note);
                        continue;
                    }
                },
            };
            if take == Take::File {
                match self.store_note(entry, stored.as_ref(), actor).await {
                    Ok(true) => report.flagged.push(entry.rel.clone()),
                    Ok(false) => {}
                    Err(reason) => {
                        report.problems.push(refused(&entry.rel, reason));
                        continue;
                    }
                }
            }
            // An earlier sync may have stored this text and then stopped before indexing it.
            if let (NoteState::Same, Some(doc)) = (note.state, &stored)
                && let Err(reason) = self.make_searchable(doc).await
            {
                report.problems.push(refused(&entry.rel, reason));
                continue;
            }
            if let Some(waiting) = record.waiting.remove(&entry.rel) {
                record.synced.insert(entry.rel.clone(), waiting.sha256);
                save_record(&self.workspace, &record)?;
            }
            if let Err(reason) = self.delete_file(entry) {
                report.problems.push(refused(&entry.rel, reason));
                continue;
            }
            match (note.state, take) {
                (NoteState::Same, _) => report.already_same += 1,
                (_, Take::File) => report.stored.push(entry.rel.clone()),
                (_, Take::Stored) => report.kept_stored.push(entry.rel.clone()),
            }
        }

        report.cannot_store = self.leftovers(scan.refused, &scan.skipped);
        report.folder_deleted = self.delete_empty_folders(&scan.skipped);
        Ok(report)
    }

    /// Stores the note and proves it: the text read back must be the text of the file.
    /// Returns whether it may hold a secret.
    async fn store_note(
        &self,
        entry: &ScannedEntry,
        stored: Option<&DocumentRecord>,
        actor: &Actor,
    ) -> Result<bool, String> {
        let op = DocWriteOp {
            id: entry.rel.clone(),
            kind: entry.kind,
            media_type: entry.media_type,
            body: entry.body.clone(),
            meta: stored.map_or_else(|| json!({}), |doc| doc.meta.clone()),
            expected: stored.map_or(ExpectedRevision::New, |doc| {
                ExpectedRevision::Exact(doc.revision)
            }),
        };
        let outcome = self
            .store
            .put(op, actor.clone())
            .await
            .map_err(|e| e.to_string())?;
        let back = self
            .store
            .get(&entry.rel)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("the stored note could not be read back")?;
        if back.body != entry.body {
            return Err("the stored note differs from the file".to_string());
        }
        self.make_searchable(&back).await?;
        Ok(!outcome.secret_findings.is_empty())
    }

    async fn make_searchable(&self, doc: &DocumentRecord) -> Result<(), String> {
        index_document(self.store.repo(), &doc.id, &kind_name(doc), &doc.body)
            .await
            .map_err(|e| format!("stored, but not searchable yet; sync again: {e}"))
    }

    fn delete_file(&self, entry: &ScannedEntry) -> Result<(), String> {
        let path = self.workspace.join(&entry.rel);
        let is_in_place = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file())
            && path.canonicalize().is_ok_and(|real| real == path);
        if !is_in_place {
            return Err("the file was moved or replaced; it was not deleted".to_string());
        }
        match fs::read(&path) {
            Ok(bytes) if bytes == entry.body.as_bytes() => {}
            _ => return Err("the file changed during the sync; it was not deleted".to_string()),
        }
        fs::remove_file(&path).map_err(|e| format!("the file could not be deleted: {e}"))
    }

    /// Removes folders that hold nothing but the operating system's own files. Returns whether
    /// `knowledgebase/` is gone.
    fn delete_empty_folders(&self, skipped: &[String]) -> bool {
        let root = self.workspace.join(FOLDER);
        let is_folder = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
        if !is_folder(&root) {
            return fs::symlink_metadata(&root).is_err();
        }
        let mut folders = vec![root.clone()];
        let mut next = 0;
        while let Some(folder) = folders.get(next).cloned() {
            next += 1;
            let children = fs::read_dir(&folder).into_iter().flatten().flatten();
            folders.extend(children.map(|e| e.path()).filter(|path| is_folder(path)));
        }
        let junk: BTreeSet<PathBuf> = skipped
            .iter()
            .filter(|rel| is_os_junk(rel))
            .map(|rel| self.workspace.join(rel))
            .collect();
        for folder in folders.iter().rev() {
            let children: Vec<PathBuf> = fs::read_dir(folder)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .collect();
            if children.iter().all(|path| junk.contains(path)) {
                for path in &children {
                    let _ = fs::remove_file(path);
                }
                let _ = fs::remove_dir(folder);
            }
        }
        !root.exists()
    }
}

fn is_os_junk(rel: &str) -> bool {
    rel.rsplit('/')
        .next()
        .is_some_and(|name| OS_JUNK.contains(&name))
}
