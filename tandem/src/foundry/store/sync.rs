//! Keeps spec and sprint Markdown, the canonical source, in step with the database.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::json;
use tokio::sync::Mutex;

use super::markdown::{
    Line, bold_field, checkbox, code_spans, is_task_code, list_items, parse_status, paths_in, scan,
    set_plan_status, set_sprint_progress, set_task_status, task_refs, tick,
};
use super::models::*;
use super::repo::{Repo, sha256_hex};
use super::{FoundryDb, FoundryDbError};

pub const MAX_MARKDOWN_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_TASKS_PER_SPRINT: usize = 500;
const MAX_CONTEXT_FILES: usize = 5000;
/// Directories no task may claim: version control and the records that say what
/// agents are allowed to do.
const PROTECTED_DIRS: [&str; 3] = [".git", ".factory", ".agent-workspace"];

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Db(#[from] FoundryDbError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("refusing to follow symlink at {0}")]
    Symlink(String),
    #[error("{0} is larger than {MAX_MARKDOWN_BYTES} bytes")]
    TooLarge(String),
    #[error("{0} has more than {MAX_TASKS_PER_SPRINT} tasks")]
    TooManyTasks(String),
    #[error("{task}: owned path {path:?} is not a safe repository-relative path")]
    UnsafePath { task: String, path: String },
    #[error("tasks depend on each other in a cycle: {}", .0.join(", "))]
    Cycle(Vec<String>),
    #[error("{task} depends on {dependency}, which does not exist")]
    DanglingDependency { task: String, dependency: String },
    #[error("{0} changed on disk since the last sync; sync before writing to it")]
    Stale(String),
    #[error("no such item: {0}")]
    NoSuchItem(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    pub old_hash: Option<String>,
    pub new_hash: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncDiff {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub removed: Vec<String>,
    /// Tasks whose file is gone but which are running or merged, so are kept.
    pub orphaned: Vec<String>,
    pub files: Vec<FileChange>,
}

impl SyncDiff {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Default)]
pub struct SyncReport {
    pub diff: SyncDiff,
    /// Files that failed validation, with the reason. Their records are left as they were.
    pub rejected: Vec<(String, SyncError)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Objectives,
    Testing,
    Security,
    CodeQuality,
}

impl Section {
    fn heading_prefix(self) -> &'static str {
        match self {
            Section::Objectives => "objectives",
            Section::Testing => "testing",
            Section::Security => "security",
            Section::CodeQuality => "code quality",
        }
    }
}

/// Checklist ticks and a status change for one task of a directory-layout spec.
#[derive(Debug, Clone)]
pub struct WriteBack {
    pub spec: String,
    pub task: String,
    /// `(section, checkbox number from 0)`.
    pub ticks: Vec<(Section, usize)>,
    pub status: Option<TaskStatus>,
}

/// A task as its task file states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTask {
    pub code: String,
    pub title: String,
    pub owned_paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub verify_cmd: Option<String>,
}

struct ParsedTask {
    code: String,
    title: String,
    file_path: String,
    hash: String,
    owned_paths: Vec<String>,
    depends_on: Vec<String>,
    verify_cmd: Option<String>,
    status: TaskStatus,
    done: u32,
    total: u32,
}

struct ParsedSpec {
    id: String,
    file_path: String,
    hash: String,
    is_hotfix: bool,
    tasks: Vec<ParsedTask>,
}

struct ParsedSprint {
    id: String,
    file_path: String,
    hash: String,
    status: String,
    specs: Vec<String>,
}

fn percent(done: u32, total: u32) -> f64 {
    if total == 0 {
        return 0.0;
    }
    f64::from(done) * 100.0 / f64::from(total)
}

fn read_markdown(path: &Path, rel: &str) -> Result<String, SyncError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Err(SyncError::Symlink(rel.to_string()));
    }
    let mut text = String::new();
    File::open(path)?
        .take(MAX_MARKDOWN_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_MARKDOWN_BYTES {
        return Err(SyncError::TooLarge(rel.to_string()));
    }
    Ok(text)
}

/// Replaces a file in one step and keeps its permissions.
fn replace_file(path: &Path, text: &str) -> Result<(), SyncError> {
    let permissions = fs::symlink_metadata(path)?.permissions();
    let temp = path.with_file_name(format!(".sync-{}.tmp", uuid::Uuid::new_v4()));
    let written = (|| {
        let mut file = File::options().write(true).create_new(true).open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(permissions)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(written?)
}

/// Directory entries in name order. A missing directory is empty; a symlinked one
/// is refused.
fn entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, SyncError> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_symlink() => {
            return Err(SyncError::Symlink(dir.display().to_string()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if let Ok(name) = entry.file_name().into_string() {
            found.push((name, entry.path()));
        }
    }
    found.sort();
    Ok(found)
}

fn is_numbered_dir(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|rest| {
        rest.len() > 4
            && rest.bytes().take(3).all(|b| b.is_ascii_digit())
            && rest.as_bytes()[3] == b'-'
    })
}

fn is_flat_spec(name: &str) -> bool {
    name.ends_with(".md") && is_numbered_dir(name, "")
}

/// Normalizes a task's owned path, or `None` when it could reach outside the
/// repository or into a protected directory.
fn owned_path(root: &Path, raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let unsafe_text = raw.starts_with(['/', '~'])
        || raw.contains(['\\', ':'])
        || raw.chars().any(char::is_control)
        || ["%2e", "%2f", "%5c"]
            .iter()
            .any(|code| lower.contains(code));
    if unsafe_text {
        return None;
    }
    let parts: Vec<&str> = raw
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let protected = |part: &str| PROTECTED_DIRS.iter().any(|d| part.eq_ignore_ascii_case(d));
    if parts.is_empty() || parts.iter().any(|p| *p == ".." || protected(p)) {
        return None;
    }
    let canonical_root = root.canonicalize().ok()?;
    let mut current = root.to_path_buf();
    for part in &parts {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_symlink() => {
                let target = current.canonicalize().ok()?;
                let inside = target.strip_prefix(&canonical_root).ok()?;
                if inside
                    .components()
                    .any(|c| protected(&c.as_os_str().to_string_lossy()))
                {
                    return None;
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Some(parts.join("/"))
}

fn checklist_counts<'a>(lines: impl Iterator<Item = &'a Line<'a>>) -> (u32, u32) {
    lines
        .filter_map(|l| checkbox(l.text))
        .fold((0, 0), |(done, total), (checked, _)| {
            (done + u32::from(checked), total + 1)
        })
}

/// Rejects dangling dependencies and cycles.
fn check_dag(tasks: &[ParsedTask]) -> Result<(), SyncError> {
    let mut remaining: BTreeMap<&str, BTreeSet<&str>> = tasks
        .iter()
        .map(|t| {
            (
                t.code.as_str(),
                t.depends_on.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    for task in tasks {
        if let Some(missing) = task
            .depends_on
            .iter()
            .find(|d| !remaining.contains_key(d.as_str()))
        {
            return Err(SyncError::DanglingDependency {
                task: task.code.clone(),
                dependency: missing.clone(),
            });
        }
    }
    loop {
        let ready: Vec<&str> = remaining
            .iter()
            .filter(|(_, deps)| deps.is_empty())
            .map(|(code, _)| *code)
            .collect();
        if ready.is_empty() {
            break;
        }
        for code in &ready {
            remaining.remove(code);
        }
        for deps in remaining.values_mut() {
            deps.retain(|d| !ready.contains(d));
        }
    }
    if remaining.is_empty() {
        return Ok(());
    }
    Err(SyncError::Cycle(
        remaining.keys().map(|c| c.to_string()).collect(),
    ))
}

pub struct MarkdownSync<D: FoundryDb> {
    repo: Repo<D>,
    workspace: PathBuf,
    code_root: PathBuf,
    context_roots: Vec<PathBuf>,
    serial: Mutex<()>,
}

impl<D: FoundryDb> MarkdownSync<D> {
    pub fn new(repo: Repo<D>, workspace: impl Into<PathBuf>) -> Self {
        let workspace = workspace.into();
        Self {
            repo,
            code_root: workspace.clone(),
            workspace,
            context_roots: vec!["docs".into(), "knowledgebase".into()],
            serial: Mutex::new(()),
        }
    }

    /// The directory that tasks' owned paths are relative to, when it is not the workspace.
    pub fn with_code_root(mut self, code_root: impl Into<PathBuf>) -> Self {
        self.code_root = code_root.into();
        self
    }

    /// Read-only context directories, relative to the workspace.
    pub fn with_context_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.context_roots = roots;
        self
    }

    /// The tasks of the spec folder `specs/<id>/`, read the way a sync reads them.
    pub fn spec_tasks(&self, id: &str) -> Result<Vec<PlannedTask>, SyncError> {
        if !is_numbered_dir(id, "p-") || id.contains(['/', '\\']) {
            return Err(SyncError::NoSuchItem(id.to_string()));
        }
        let dir = self.workspace.join("specs").join(id);
        let meta = fs::symlink_metadata(&dir).map_err(|_| SyncError::NoSuchItem(id.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(SyncError::Symlink(self.relative(&dir)));
        }
        let spec = self.parse_spec_dir(id, &dir)?;
        Ok(spec
            .tasks
            .into_iter()
            .map(|t| PlannedTask {
                code: t.code,
                title: t.title,
                owned_paths: t.owned_paths,
                depends_on: t.depends_on,
                verify_cmd: t.verify_cmd,
            })
            .collect())
    }

    /// An owned path as a sync stores it, or `None` when it could leave the
    /// repository.
    pub fn safe_owned_path(&self, raw: &str) -> Option<String> {
        owned_path(&self.code_root, raw)
    }

    /// A hash over every Markdown file in the context roots.
    pub fn context_fingerprint(&self) -> Result<String, SyncError> {
        let mut pending: Vec<PathBuf> = self
            .context_roots
            .iter()
            .map(|r| self.workspace.join(r))
            .filter(|r| !r.is_symlink())
            .collect();
        let mut hashes = BTreeMap::new();
        while let Some(dir) = pending.pop() {
            for (name, path) in entries(&dir)? {
                if path.is_symlink() {
                    continue;
                }
                if path.is_dir() {
                    pending.push(path);
                } else if name.ends_with(".md") && hashes.len() < MAX_CONTEXT_FILES {
                    let rel = self.relative(&path);
                    match read_markdown(&path, &rel) {
                        Ok(text) => hashes.insert(rel, sha256_hex(text.as_bytes())),
                        Err(SyncError::TooLarge(_)) => hashes.insert(rel, "oversized".into()),
                        Err(e) => return Err(e),
                    };
                }
            }
        }
        let listing: String = hashes
            .into_iter()
            .map(|(path, hash)| format!("{path}\0{hash}\n"))
            .collect();
        Ok(sha256_hex(listing.as_bytes()))
    }

    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(&self.workspace)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn owned_paths(&self, task: &str, raw: Vec<String>) -> Result<Vec<String>, SyncError> {
        raw.into_iter()
            .map(|path| {
                owned_path(&self.code_root, &path).ok_or_else(|| SyncError::UnsafePath {
                    task: task.to_string(),
                    path,
                })
            })
            .collect()
    }

    /// Returns `true` when `workspace_meta:main` declares the shared store as authority.
    /// Propagates DB/IPC errors rather than falling back to disk mode.
    pub async fn is_store_authority(&self) -> Result<bool, SyncError> {
        Ok(matches!(
            self.repo
                .get::<WorkspaceMetaRecord>(WORKSPACE_META_ID)
                .await?
                .map(|m| m.authority),
            Some(WorkspaceAuthority::Store)
        ))
    }

    /// SHA-256 hashes of every stored plan document under `specs/<spec>/` keyed by file name.
    pub async fn stored_plan_hashes(
        &self,
        spec: &str,
    ) -> Result<BTreeMap<String, String>, SyncError> {
        use super::documents::DocumentStore;
        let prefix = format!("specs/{spec}/");
        let store = DocumentStore::new(self.repo.clone());
        let docs = store
            .list_prefix(&prefix, false)
            .await
            .map_err(|e| SyncError::Stale(e.to_string()))?;
        let mut out = BTreeMap::new();
        for doc in docs {
            if let Some(name) = doc.id.strip_prefix(&prefix)
                && !name.contains('/')
            {
                out.insert(name.to_string(), doc.content_hash);
            }
        }
        Ok(out)
    }

    /// Revision numbers of every stored plan document under `specs/<spec>/` keyed by file name.
    pub async fn stored_plan_revisions(
        &self,
        spec: &str,
    ) -> Result<BTreeMap<String, u64>, SyncError> {
        use super::documents::DocumentStore;
        let prefix = format!("specs/{spec}/");
        let store = DocumentStore::new(self.repo.clone());
        let docs = store
            .list_prefix(&prefix, false)
            .await
            .map_err(|e| SyncError::Stale(e.to_string()))?;
        let mut out = BTreeMap::new();
        for doc in docs {
            if let Some(name) = doc.id.strip_prefix(&prefix)
                && !name.contains('/')
            {
                out.insert(name.to_string(), doc.revision);
            }
        }
        Ok(out)
    }

    /// Reads a document body from `DocumentStore` in store mode, or from disk in folder mode.
    pub async fn read_doc_text(&self, id: &str) -> Result<Option<String>, SyncError> {
        use super::documents::{DocumentStore, validate_doc_id};
        validate_doc_id(id).map_err(|e| SyncError::UnsafePath {
            task: id.to_string(),
            path: e.to_string(),
        })?;
        if self.is_store_authority().await? {
            let store = DocumentStore::new(self.repo.clone());
            return Ok(store
                .get(id)
                .await
                .map_err(|e| SyncError::Stale(e.to_string()))?
                .map(|doc| doc.body));
        }
        let mut cursor = self.workspace.clone();
        for part in id.split('/') {
            cursor.push(part);
            if fs::symlink_metadata(&cursor).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(SyncError::Symlink(self.relative(&cursor)));
            }
        }
        let plain = fs::symlink_metadata(&cursor)
            .is_ok_and(|m| m.file_type().is_file() && m.len() <= MAX_MARKDOWN_BYTES);
        Ok(plain.then(|| fs::read_to_string(&cursor).ok()).flatten())
    }

    /// Lists spec directory names matching `prefix` from the store or disk.
    pub async fn spec_dirs_with_prefix(&self, prefix: &str) -> Result<Vec<String>, SyncError> {
        if self.is_store_authority().await? {
            use super::documents::DocumentStore;
            let store = DocumentStore::new(self.repo.clone());
            let docs = store
                .list_prefix("specs/", false)
                .await
                .map_err(|e| SyncError::Stale(e.to_string()))?;
            let mut found = BTreeSet::new();
            for doc in docs {
                if let Some(rest) = doc.id.strip_prefix("specs/")
                    && let Some((name, _)) = rest.split_once('/')
                    && is_numbered_dir(name, "p-")
                    && name.starts_with(prefix)
                {
                    found.insert(name.to_string());
                }
            }
            return Ok(found.into_iter().collect());
        }
        let specs_dir = self.workspace.join("specs");
        if fs::symlink_metadata(&specs_dir).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(SyncError::Symlink(self.relative(&specs_dir)));
        }
        Ok(fs::read_dir(&specs_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.starts_with(prefix))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Reads tasks for `specs/<id>/` from the store in store mode, or from disk in folder mode.
    pub async fn spec_tasks_auto(&self, id: &str) -> Result<Vec<PlannedTask>, SyncError> {
        if !self.is_store_authority().await? {
            return self.spec_tasks(id);
        }
        if !is_numbered_dir(id, "p-") || id.contains(['/', '\\']) {
            return Err(SyncError::NoSuchItem(id.to_string()));
        }
        use super::documents::DocumentStore;
        let store = DocumentStore::new(self.repo.clone());
        let prefix = format!("specs/{id}/");
        let docs = store
            .list_prefix(&prefix, false)
            .await
            .map_err(|e| SyncError::Stale(e.to_string()))?;
        let mut tasks = Vec::new();
        for doc in docs {
            if matches!(doc.kind, DocumentKind::SpecTask | DocumentKind::Other)
                && let Some(file) = doc.id.strip_prefix(&prefix)
                && let Some(code) = file.strip_suffix(".md").filter(|c| is_task_code(c))
            {
                let code = code.to_string();
                let parsed = self.parse_task_text(&code, doc.id, &doc.body)?;
                tasks.push(PlannedTask {
                    code: parsed.code,
                    title: parsed.title,
                    owned_paths: parsed.owned_paths,
                    depends_on: parsed.depends_on,
                    verify_cmd: parsed.verify_cmd,
                });
            }
        }
        if tasks.is_empty() {
            return Err(SyncError::NoSuchItem(id.to_string()));
        }
        tasks.sort_by(|a, b| a.code.cmp(&b.code));
        Ok(tasks)
    }

    fn parse_task_text(
        &self,
        code: &str,
        rel: String,
        text: &str,
    ) -> Result<ParsedTask, SyncError> {
        let lines = scan(text);
        let title = lines
            .iter()
            .find_map(|l| l.text.strip_prefix("# "))
            .map(|t| t.strip_prefix(&format!("{code}:")).unwrap_or(t).trim())
            .unwrap_or(code)
            .to_string();
        let (done, total) =
            checklist_counts(lines.iter().filter(|l| l.section.starts_with("objectives")));
        let status = lines
            .iter()
            .filter(|l| l.section.starts_with("status"))
            .find_map(|l| checkbox(l.text))
            .map(|(checked, label)| {
                parse_status(label).unwrap_or(if checked {
                    TaskStatus::Merged
                } else {
                    TaskStatus::Queued
                })
            })
            .unwrap_or(TaskStatus::Queued);
        let verify_cmd = lines
            .iter()
            .filter(|l| l.section.starts_with("verify"))
            .flat_map(|l| code_spans(l.text))
            .next()
            .map(str::to_string);
        let raw_paths = list_items(&lines, "affected paths")
            .iter()
            .flat_map(|item| paths_in(item))
            .collect();
        let depends_on = list_items(&lines, "depends on")
            .iter()
            .flat_map(|item| task_refs(item))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Ok(ParsedTask {
            owned_paths: self.owned_paths(code, raw_paths)?,
            code: code.to_string(),
            title,
            file_path: rel,
            hash: sha256_hex(text.as_bytes()),
            depends_on,
            verify_cmd,
            status,
            done,
            total,
        })
    }

    fn parse_task_file(&self, code: &str, path: &Path) -> Result<ParsedTask, SyncError> {
        let rel = self.relative(path);
        let text = read_markdown(path, &rel)?;
        self.parse_task_text(code, rel, &text)
    }

    fn parse_spec_dir(&self, id: &str, dir: &Path) -> Result<ParsedSpec, SyncError> {
        let plan = dir.join("impl.md");
        let rel = self.relative(&plan);
        let text = read_markdown(&plan, &rel)?;
        let mut tasks = Vec::new();
        for (name, path) in entries(dir)? {
            let Some(code) = name.strip_suffix(".md").filter(|c| is_task_code(c)) else {
                continue;
            };
            if tasks.len() == MAX_TASKS_PER_SPRINT {
                return Err(SyncError::TooManyTasks(rel));
            }
            tasks.push(self.parse_task_file(code, &path)?);
        }
        check_dag(&tasks)?;
        Ok(ParsedSpec {
            id: id.to_string(),
            is_hotfix: id.contains("hotfix"),
            hash: sha256_hex(text.as_bytes()),
            file_path: rel,
            tasks,
        })
    }

    /// A single file with one `### t-###: Title` block per task.
    fn parse_flat_spec(&self, id: &str, path: &Path) -> Result<ParsedSpec, SyncError> {
        let rel = self.relative(path);
        let text = read_markdown(path, &rel)?;
        let mut blocks: Vec<(String, String, Vec<Line<'_>>)> = Vec::new();
        let mut open = false;
        for line in scan(&text) {
            if let Some(heading) = line.text.strip_prefix("### ") {
                let (code, title) = heading.split_once(':').unwrap_or((heading, ""));
                open = is_task_code(code.trim());
                if open {
                    if blocks.len() == MAX_TASKS_PER_SPRINT {
                        return Err(SyncError::TooManyTasks(rel));
                    }
                    blocks.push((code.trim().into(), title.trim().into(), Vec::new()));
                }
            } else if line.text.starts_with("## ") {
                open = false;
            } else if open && let Some(block) = blocks.last_mut() {
                block.2.push(line);
            }
        }
        let mut tasks = Vec::new();
        for (code, title, lines) in blocks {
            let field = |name| lines.iter().find_map(|l| bold_field(l.text, name));
            let raw_paths = field("Owned Paths").map(paths_in).unwrap_or_default();
            let (done, total) = checklist_counts(lines.iter());
            let body: Vec<&str> = lines.iter().map(|l| l.text).collect();
            tasks.push(ParsedTask {
                owned_paths: self.owned_paths(&code, raw_paths)?,
                depends_on: field("Depends On").map(task_refs).unwrap_or_default(),
                verify_cmd: field("Verify")
                    .and_then(|v| code_spans(v).first().map(|s| s.to_string())),
                status: field("Status")
                    .and_then(parse_status)
                    .unwrap_or(TaskStatus::Queued),
                hash: sha256_hex(format!("{title}\n{}", body.join("\n")).as_bytes()),
                file_path: rel.clone(),
                code,
                title,
                done,
                total,
            });
        }
        let unique: BTreeSet<&str> = tasks.iter().map(|t| t.code.as_str()).collect();
        if unique.len() != tasks.len() {
            return Err(SyncError::NoSuchItem(format!("{rel} repeats a task code")));
        }
        check_dag(&tasks)?;
        Ok(ParsedSpec {
            id: id.to_string(),
            is_hotfix: id.contains("hotfix"),
            hash: sha256_hex(text.as_bytes()),
            file_path: rel,
            tasks,
        })
    }

    fn parse_specs(&self, report: &mut SyncReport) -> Result<Vec<ParsedSpec>, SyncError> {
        let mut specs = Vec::new();
        for (name, path) in entries(&self.workspace.join("specs"))? {
            let parsed = if is_numbered_dir(&name, "p-") && path.join("impl.md").exists() {
                self.parse_spec_dir(&name, &path)
            } else if is_flat_spec(&name) {
                self.parse_flat_spec(name.trim_end_matches(".md"), &path)
            } else {
                continue;
            };
            match parsed {
                Ok(spec) => specs.push(spec),
                Err(error) => report.rejected.push((self.relative(&path), error)),
            }
        }
        Ok(specs)
    }

    fn parse_sprint_text(&self, id: &str, rel: String, text: &str) -> ParsedSprint {
        let lines = scan(text);
        let status = lines
            .iter()
            .find_map(|l| bold_field(l.text, "Status"))
            .unwrap_or("planned")
            .to_ascii_lowercase();
        let specs = lines
            .iter()
            .filter_map(|l| {
                l.text
                    .strip_prefix("| ")
                    .or_else(|| l.text.strip_prefix("- "))
            })
            .filter_map(|rest| rest.split([' ', '|']).next())
            .map(|word| word.trim_matches(['`', '[', ']']).to_string())
            .filter(|word| is_numbered_dir(word, "p-") || is_numbered_dir(word, ""))
            .collect();
        ParsedSprint {
            id: id.to_string(),
            hash: sha256_hex(text.as_bytes()),
            file_path: rel,
            status,
            specs,
        }
    }

    fn parse_sprint(&self, id: &str, path: &Path) -> Result<ParsedSprint, SyncError> {
        let rel = self.relative(path);
        let text = read_markdown(path, &rel)?;
        Ok(self.parse_sprint_text(id, rel, &text))
    }

    fn parse_sprints(&self, report: &mut SyncReport) -> Result<Vec<ParsedSprint>, SyncError> {
        let mut sprints = Vec::new();
        for (name, path) in entries(&self.workspace.join("sprints"))? {
            let (id, file) = if is_numbered_dir(&name, "s-") && path.join("sprint.md").exists() {
                (name.as_str(), path.join("sprint.md"))
            } else if let Some(stem) = name.strip_suffix(".md")
                && stem.starts_with("sprint-")
            {
                (stem, path.clone())
            } else {
                continue;
            };
            match self.parse_sprint(id, &file) {
                Ok(sprint) => sprints.push(sprint),
                Err(error) => report.rejected.push((self.relative(&file), error)),
            }
        }
        Ok(sprints)
    }

    /// Records a hand edit of a file the database already knows.
    async fn note_file(
        &self,
        diff: &mut SyncDiff,
        path: &str,
        old: Option<&str>,
        new: &str,
    ) -> Result<(), SyncError> {
        if old == Some(new) {
            return Ok(());
        }
        diff.files.push(FileChange {
            path: path.to_string(),
            old_hash: old.map(str::to_string),
            new_hash: Some(new.to_string()),
        });
        if let Some(old) = old {
            let actor = Actor {
                kind: ActorKind::System,
                id: "markdown-sync".to_string(),
            };
            let details = json!({ "old_sha256": old, "new_sha256": new });
            self.repo
                .audit(actor, "markdown_edit", path, details)
                .await?;
        }
        Ok(())
    }

    async fn apply_spec(
        &self,
        spec: &ParsedSpec,
        sprint: Option<&str>,
        diff: &mut SyncDiff,
    ) -> Result<(), SyncError> {
        let _writes = self.repo.write_guard().await;
        let mut existing: BTreeMap<String, TaskRecord> = self
            .repo
            .list::<TaskRecord>()
            .await?
            .into_iter()
            .filter(|t| t.spec.as_deref() == Some(spec.id.as_str()))
            .map(|t| (t.id.clone(), t))
            .collect();
        // A task blocked on a question stays blocked until the question is settled,
        // whatever its Markdown says.
        let asking: BTreeSet<String> = self
            .repo
            .pending_questions()
            .await?
            .into_iter()
            .filter_map(|q| q.task)
            .collect();
        for task in &spec.tasks {
            let id = format!("{}/{}", spec.id, task.code);
            let old = existing.remove(&id);
            let running = old.as_ref().map(|o| o.status).filter(|status| {
                status.is_foundry_owned()
                    || (*status == TaskStatus::Failed && task.status == TaskStatus::BlockedUser)
                    || (*status == TaskStatus::BlockedUser && asking.contains(&id))
            });
            let new = self.repo.scrubbed(TaskRecord {
                id: id.clone(),
                spec: Some(spec.id.clone()),
                sprint: sprint
                    .map(str::to_string)
                    .or_else(|| old.as_ref().and_then(|o| o.sprint.clone())),
                code: task.code.clone(),
                title: task.title.clone(),
                file_path: Some(task.file_path.clone()),
                content_hash: Some(task.hash.clone()),
                owned_paths: task.owned_paths.clone(),
                depends_on: task.depends_on.clone(),
                verify_cmd: task.verify_cmd.clone(),
                status: running.unwrap_or(task.status),
                objectives_done: task.done,
                objectives_total: task.total,
                progress_pct: percent(task.done, task.total),
                worktree_path: old.as_ref().and_then(|o| o.worktree_path.clone()),
                branch_name: old.as_ref().and_then(|o| o.branch_name.clone()),
                retry_count: old.as_ref().map_or(0, |o| o.retry_count),
                review_rounds: old.as_ref().map_or(0, |o| o.review_rounds),
                repo_id: None,
                room_id: None,
                assignee: None,
            });
            let old_hash = old.as_ref().and_then(|o| o.content_hash.as_deref());
            self.note_file(diff, &task.file_path, old_hash, &task.hash)
                .await?;
            if old.as_ref() != Some(&new) {
                self.repo.put(new).await?;
                if old.is_some() {
                    diff.updated.push(id);
                } else {
                    diff.added.push(id);
                }
            }
        }
        for (id, task) in existing {
            if task.status.is_foundry_owned() {
                diff.orphaned.push(id);
            } else {
                self.repo.delete::<TaskRecord>(&id).await?;
                diff.removed.push(id);
            }
        }

        let old = self.repo.get::<SpecRecord>(&spec.id).await?;
        self.note_file(
            diff,
            &spec.file_path,
            old.as_ref().map(|o| o.content_hash.as_str()),
            &spec.hash,
        )
        .await?;
        let (status, progress_pct) = self.spec_summary(&spec.id).await?;
        let new = SpecRecord {
            id: spec.id.clone(),
            file_path: spec.file_path.clone(),
            content_hash: spec.hash.clone(),
            status,
            progress_pct,
            is_hotfix: spec.is_hotfix || old.as_ref().is_some_and(|o| o.is_hotfix),
            staging_url: old.as_ref().and_then(|o| o.staging_url.clone()),
            synced_at: old.as_ref().map_or(0.0, |o| o.synced_at),
        };
        if old.as_ref() != Some(&new) {
            let synced_at = self.repo.now();
            self.repo.put(SpecRecord { synced_at, ..new }).await?;
        }
        Ok(())
    }

    async fn spec_summary(&self, spec: &str) -> Result<(String, f64), SyncError> {
        let tasks: Vec<TaskRecord> = self
            .repo
            .list::<TaskRecord>()
            .await?
            .into_iter()
            .filter(|t| t.spec.as_deref() == Some(spec))
            .collect();
        let finished = |t: &TaskRecord| t.status.is_finished();
        let status = if !tasks.is_empty() && tasks.iter().all(finished) {
            "done"
        } else if tasks.iter().any(|t| t.status == TaskStatus::Coding) {
            "in_progress"
        } else {
            "pending"
        };
        let done = tasks.iter().map(|t| t.objectives_done).sum();
        let total = tasks.iter().map(|t| t.objectives_total).sum();
        Ok((status.to_string(), percent(done, total)))
    }

    async fn sprint_progress(&self, specs: &[String]) -> Result<(usize, f64), SyncError> {
        let tasks: Vec<TaskRecord> = self
            .repo
            .list::<TaskRecord>()
            .await?
            .into_iter()
            .filter(|t| t.spec.as_ref().is_some_and(|s| specs.contains(s)))
            .collect();
        let done = tasks.iter().map(|t| t.objectives_done).sum();
        let total = tasks.iter().map(|t| t.objectives_total).sum();
        Ok((tasks.len(), percent(done, total)))
    }

    async fn apply_sprint(
        &self,
        sprint: &ParsedSprint,
        diff: &mut SyncDiff,
    ) -> Result<(), SyncError> {
        let (count, progress_pct) = self.sprint_progress(&sprint.specs).await?;
        if count > MAX_TASKS_PER_SPRINT {
            return Err(SyncError::TooManyTasks(sprint.file_path.clone()));
        }
        let old = self.repo.get::<SprintRecord>(&sprint.id).await?;
        self.note_file(
            diff,
            &sprint.file_path,
            old.as_ref().map(|o| o.content_hash.as_str()),
            &sprint.hash,
        )
        .await?;
        let new = SprintRecord {
            id: sprint.id.clone(),
            file_path: sprint.file_path.clone(),
            content_hash: sprint.hash.clone(),
            status: sprint.status.clone(),
            progress_pct,
            is_hotfix: sprint.id.contains("hotfix") || old.as_ref().is_some_and(|o| o.is_hotfix),
            staging_url: old.as_ref().and_then(|o| o.staging_url.clone()),
            synced_at: old.as_ref().map_or(0.0, |o| o.synced_at),
        };
        if old.as_ref() != Some(&new) {
            let synced_at = self.repo.now();
            self.repo.put(SprintRecord { synced_at, ..new }).await?;
        }
        Ok(())
    }

    /// Moves a task's record to the code its file was renumbered to, as
    /// `specs.py new-task` does to the delivery task, so the record keeps its
    /// status, worktree, branch, pull requests and questions, and the code it left
    /// is imported as a new task.
    pub async fn renumber_task(&self, spec: &str, from: &str, to: &str) -> Result<(), SyncError> {
        let _serial = self.serial.lock().await;
        let _writes = self.repo.write_guard().await;
        let (old_id, new_id) = (format!("{spec}/{from}"), format!("{spec}/{to}"));
        if self.repo.get::<TaskRecord>(&new_id).await?.is_some() {
            return Err(SyncError::Stale(new_id));
        }
        let Some(mut record) = self.repo.get::<TaskRecord>(&old_id).await? else {
            return Ok(());
        };
        record.id = new_id.clone();
        record.code = to.to_string();
        record.file_path = record
            .file_path
            .as_deref()
            .and_then(|path| path.strip_suffix(&format!("{from}.md")))
            .map(|dir| format!("{dir}{to}.md"));
        self.repo.put(record).await?;
        self.repo.delete::<TaskRecord>(&old_id).await?;
        let pulls: Vec<PullRequestRecord> = self.repo.list().await?;
        for mut pull in pulls
            .into_iter()
            .filter(|p| p.task.as_deref() == Some(&old_id))
        {
            pull.task = Some(new_id.clone());
            self.repo.put(pull).await?;
        }
        let questions: Vec<QuestionRecord> = self.repo.list().await?;
        for mut question in questions
            .into_iter()
            .filter(|q| q.task.as_deref() == Some(&old_id))
        {
            question.task = Some(new_id.clone());
            self.repo.put(question).await?;
        }
        Ok(())
    }

    /// Reads every spec and sprint from the shared `DocumentStore` without touching disk.
    pub async fn sync_all_from_store(&self) -> Result<SyncReport, SyncError> {
        use super::documents::DocumentStore;
        let _serial = self.serial.lock().await;
        let store = DocumentStore::new(self.repo.clone());
        let docs = store
            .list_prefix("", false)
            .await
            .map_err(|e| SyncError::Stale(e.to_string()))?;
        let mut report = SyncReport::default();
        let mut impls: BTreeMap<String, (String, String)> = BTreeMap::new();
        let mut task_docs: BTreeMap<String, Vec<(String, String, String)>> = BTreeMap::new();
        let mut sprints = Vec::new();
        for doc in docs {
            if let Some(rest) = doc.id.strip_prefix("specs/") {
                if let Some(id) = rest.strip_suffix("/impl.md")
                    && is_numbered_dir(id, "p-")
                    && matches!(doc.kind, DocumentKind::SpecImpl | DocumentKind::Other)
                {
                    impls.insert(id.to_string(), (doc.id, doc.body));
                } else if let Some((spec_id, file)) = rest.split_once('/')
                    && is_numbered_dir(spec_id, "p-")
                    && let Some(code) = file.strip_suffix(".md").filter(|c| is_task_code(c))
                    && matches!(doc.kind, DocumentKind::SpecTask | DocumentKind::Other)
                {
                    task_docs.entry(spec_id.to_string()).or_default().push((
                        code.to_string(),
                        doc.id,
                        doc.body,
                    ));
                }
            } else if let Some(rest) = doc.id.strip_prefix("sprints/")
                && let Some(id) = rest.strip_suffix("/sprint.md")
                && is_numbered_dir(id, "s-")
                && matches!(doc.kind, DocumentKind::Sprint | DocumentKind::Other)
            {
                let sprint_id = id.to_string();
                sprints.push(self.parse_sprint_text(&sprint_id, doc.id, &doc.body));
            }
        }
        let mut specs = Vec::new();
        for (id, (rel, body)) in impls {
            let mut tasks = Vec::new();
            let mut ok = true;
            for (code, task_rel, task_body) in task_docs.remove(&id).unwrap_or_default() {
                if tasks.len() == MAX_TASKS_PER_SPRINT {
                    report
                        .rejected
                        .push((rel.clone(), SyncError::TooManyTasks(rel.clone())));
                    ok = false;
                    break;
                }
                match self.parse_task_text(&code, task_rel.clone(), &task_body) {
                    Ok(t) => tasks.push(t),
                    Err(e) => {
                        report.rejected.push((task_rel, e));
                        ok = false;
                    }
                }
            }
            if ok {
                if let Err(e) = check_dag(&tasks) {
                    report.rejected.push((rel, e));
                } else {
                    specs.push(ParsedSpec {
                        is_hotfix: id.contains("hotfix"),
                        hash: sha256_hex(body.as_bytes()),
                        file_path: rel,
                        id,
                        tasks,
                    });
                }
            }
        }
        sprints.sort_by_key(|s| (s.status != "closed", s.id.clone()));
        let membership: BTreeMap<&str, &str> = sprints
            .iter()
            .flat_map(|sprint| {
                sprint
                    .specs
                    .iter()
                    .map(|spec| (spec.as_str(), sprint.id.as_str()))
            })
            .collect();
        for spec in &specs {
            let sprint = membership.get(spec.id.as_str()).copied();
            self.apply_spec(spec, sprint, &mut report.diff).await?;
        }
        for sprint in &sprints {
            match self.apply_sprint(sprint, &mut report.diff).await {
                Err(error @ SyncError::TooManyTasks(_)) => {
                    report.rejected.push((sprint.file_path.clone(), error));
                }
                other => other?,
            }
        }
        Ok(report)
    }

    /// Reads every spec and sprint, and updates the records of those that are valid.
    pub async fn sync_all(&self) -> Result<SyncReport, SyncError> {
        if self.is_store_authority().await? {
            return self.sync_all_from_store().await;
        }
        let _serial = self.serial.lock().await;
        let mut report = SyncReport::default();
        let specs = self.parse_specs(&mut report)?;
        let mut sprints = self.parse_sprints(&mut report)?;
        // Open sprints come last, so they win a spec that a closed sprint also lists.
        sprints.sort_by_key(|s| (s.status != "closed", s.id.clone()));
        let membership: BTreeMap<&str, &str> = sprints
            .iter()
            .flat_map(|sprint| {
                sprint
                    .specs
                    .iter()
                    .map(|spec| (spec.as_str(), sprint.id.as_str()))
            })
            .collect();
        for spec in &specs {
            let sprint = membership.get(spec.id.as_str()).copied();
            self.apply_spec(spec, sprint, &mut report.diff).await?;
        }
        for sprint in &sprints {
            match self.apply_sprint(sprint, &mut report.diff).await {
                Err(error @ SyncError::TooManyTasks(_)) => {
                    report.rejected.push((sprint.file_path.clone(), error));
                }
                other => other?,
            }
        }
        Ok(report)
    }

    /// Writes a task's progress to its Markdown (or the shared `DocumentStore`
    /// when `authority == store`), the plan and the sprint, and records the new
    /// hashes so the change is not later mistaken for a hand edit.
    pub async fn write_back_checklist_and_status(
        &self,
        change: WriteBack,
    ) -> Result<(), SyncError> {
        if self.is_store_authority().await? {
            let actor = Actor {
                kind: ActorKind::System,
                id: "foundry".to_string(),
            };
            return self.write_back_to_store(&change, actor).await.map(|_| ());
        }
        let _serial = self.serial.lock().await;
        let id = format!("{}/{}", change.spec, change.task);
        if !is_numbered_dir(&change.spec, "p-")
            || change.spec.contains(['/', '\\'])
            || !is_task_code(&change.task)
        {
            return Err(SyncError::NoSuchItem(id));
        }
        let writes = self.repo.write_guard().await;
        let mut record = self
            .repo
            .get::<TaskRecord>(&id)
            .await?
            .ok_or_else(|| SyncError::NoSuchItem(id.clone()))?;
        // A status report never moves a merged task: only its ticks are written.
        let change = WriteBack {
            status: change
                .status
                .filter(|_| record.status != TaskStatus::Merged),
            ..change
        };

        let specs = self.workspace.join("specs");
        let dir = specs.join(&change.spec);
        for path in [&specs, &dir] {
            if path.is_symlink() {
                return Err(SyncError::Symlink(self.relative(path)));
            }
        }
        let path = dir.join(format!("{}.md", change.task));
        let rel = self.relative(&path);
        let mut text = read_markdown(&path, &rel)?;
        if record.content_hash != Some(sha256_hex(text.as_bytes())) {
            return Err(SyncError::Stale(rel));
        }
        for (section, ordinal) in &change.ticks {
            text = tick(&text, section.heading_prefix(), *ordinal).ok_or_else(|| {
                SyncError::NoSuchItem(format!("{rel} {section:?} checkbox {ordinal}"))
            })?;
        }
        if let Some(status) = change.status {
            text = set_task_status(&text, status);
            record.status = status;
        }
        replace_file(&path, &text)?;

        let (done, total) = checklist_counts(
            scan(&text)
                .iter()
                .filter(|l| l.section.starts_with("objectives")),
        );
        record.content_hash = Some(sha256_hex(text.as_bytes()));
        record.objectives_done = done;
        record.objectives_total = total;
        record.progress_pct = percent(done, total);
        let sprint = record.sprint.clone();
        self.repo.put(record).await?;
        drop(writes);

        self.write_back_plan(&change, &dir.join("impl.md")).await?;
        if let Some(sprint) = sprint {
            self.write_back_sprint(&sprint).await?;
        }
        Ok(())
    }

    async fn write_back_plan(&self, change: &WriteBack, path: &Path) -> Result<(), SyncError> {
        let Some(mut spec) = self.repo.get::<SpecRecord>(&change.spec).await? else {
            return Ok(());
        };
        if let Some(status) = change.status {
            let text = read_markdown(path, &self.relative(path))?;
            // A pending hand edit keeps the old hash, so the next sync still reports it.
            let synced = spec.content_hash == sha256_hex(text.as_bytes());
            let updated = set_plan_status(&text, &change.task, status);
            if updated != text {
                replace_file(path, &updated)?;
                if synced {
                    spec.content_hash = sha256_hex(updated.as_bytes());
                }
            }
        }
        (spec.status, spec.progress_pct) = self.spec_summary(&change.spec).await?;
        spec.synced_at = self.repo.now();
        Ok(self.repo.put(spec).await?)
    }

    async fn write_back_sprint(&self, id: &str) -> Result<(), SyncError> {
        let Some(mut sprint) = self.repo.get::<SprintRecord>(id).await? else {
            return Ok(());
        };
        let path = self.workspace.join(&sprint.file_path);
        if path.parent().is_some_and(Path::is_symlink) {
            return Err(SyncError::Symlink(sprint.file_path));
        }
        let text = read_markdown(&path, &sprint.file_path)?;
        let synced = sprint.content_hash == sha256_hex(text.as_bytes());
        let specs = self.parse_sprint(id, &path)?.specs;
        sprint.progress_pct = self.sprint_progress(&specs).await?.1;
        let updated = set_sprint_progress(&text, sprint.progress_pct);
        if updated != text {
            replace_file(&path, &updated)?;
            if synced {
                sprint.content_hash = sha256_hex(updated.as_bytes());
            }
        }
        sprint.synced_at = self.repo.now();
        Ok(self.repo.put(sprint).await?)
    }

    /// Writes task checklist ticks, task status, plan status, and sprint progress
    /// into the shared `DocumentStore` in a single compare-and-swap batch without
    /// touching files on disk.
    pub async fn write_back_to_store(
        &self,
        change: &WriteBack,
        actor: Actor,
    ) -> Result<u64, SyncError> {
        use super::documents::{DocWriteOp, DocumentStore, ExpectedRevision};

        let _serial = self.serial.lock().await;
        let id = format!("{}/{}", change.spec, change.task);
        if !is_numbered_dir(&change.spec, "p-")
            || change.spec.contains(['/', '\\'])
            || !is_task_code(&change.task)
        {
            return Err(SyncError::NoSuchItem(id));
        }
        let writes = self.repo.write_guard().await;
        let store = DocumentStore::new(self.repo.clone());
        let task_doc_id = format!("specs/{}/{}.md", change.spec, change.task);
        let task_doc = store
            .get(&task_doc_id)
            .await
            .map_err(|e| SyncError::Stale(e.to_string()))?
            .ok_or_else(|| SyncError::NoSuchItem(task_doc_id.clone()))?;
        let merged = self
            .repo
            .get::<TaskRecord>(&id)
            .await?
            .is_some_and(|t| t.status == TaskStatus::Merged);
        let status = change.status.filter(|_| !merged);
        let mut text = task_doc.body.clone();
        for (section, ordinal) in &change.ticks {
            text = tick(&text, section.heading_prefix(), *ordinal).ok_or_else(|| {
                SyncError::NoSuchItem(format!("{task_doc_id} {section:?} checkbox {ordinal}"))
            })?;
        }
        if let Some(status) = status {
            text = set_task_status(&text, status);
        }

        let mut ops = vec![DocWriteOp {
            id: task_doc_id.clone(),
            kind: DocumentKind::SpecTask,
            media_type: DocumentMediaType::Markdown,
            body: text.clone(),
            meta: task_doc.meta,
            expected: ExpectedRevision::Exact(task_doc.revision),
        }];

        let plan_doc_id = format!("specs/{}/impl.md", change.spec);
        if let (Some(status), Some(plan_doc)) = (
            status,
            store
                .get(&plan_doc_id)
                .await
                .map_err(|e| SyncError::Stale(e.to_string()))?,
        ) {
            let updated_plan = set_plan_status(&plan_doc.body, &change.task, status);
            if updated_plan != plan_doc.body {
                ops.push(DocWriteOp {
                    id: plan_doc_id,
                    kind: DocumentKind::SpecImpl,
                    media_type: DocumentMediaType::Markdown,
                    body: updated_plan,
                    meta: plan_doc.meta,
                    expected: ExpectedRevision::Exact(plan_doc.revision),
                });
            }
        }

        let existing_record = self.repo.get::<TaskRecord>(&id).await?;
        let (done, total) = checklist_counts(
            scan(&text)
                .iter()
                .filter(|l| l.section.starts_with("objectives")),
        );
        if let Some(sprint_id) = existing_record.as_ref().and_then(|r| r.sprint.as_deref()) {
            let sprint_doc_id = format!("sprints/{sprint_id}/sprint.md");
            if let Some(sprint_doc) = store
                .get(&sprint_doc_id)
                .await
                .map_err(|e| SyncError::Stale(e.to_string()))?
            {
                let all_tasks: Vec<TaskRecord> = self.repo.list().await?;
                let (mut agg_done, mut agg_total) = (0u32, 0u32);
                let mut saw_current = false;
                for t in all_tasks
                    .iter()
                    .filter(|t| t.sprint.as_deref() == Some(sprint_id))
                {
                    if t.id == id {
                        agg_done += done;
                        agg_total += total;
                        saw_current = true;
                    } else {
                        agg_done += t.objectives_done;
                        agg_total += t.objectives_total;
                    }
                }
                if !saw_current {
                    agg_done += done;
                    agg_total += total;
                }
                let progress = percent(agg_done, agg_total);
                let updated_sprint = set_sprint_progress(&sprint_doc.body, progress);
                if updated_sprint != sprint_doc.body {
                    ops.push(DocWriteOp {
                        id: sprint_doc_id,
                        kind: DocumentKind::Sprint,
                        media_type: DocumentMediaType::Markdown,
                        body: updated_sprint,
                        meta: sprint_doc.meta,
                        expected: ExpectedRevision::Exact(sprint_doc.revision),
                    });
                }
            }
        }

        drop(writes);
        let outcomes = store
            .batch(ops, actor)
            .await
            .map_err(|e| SyncError::Stale(e.to_string()))?;

        // Changed in place: a merge may have been recorded during the batch.
        if existing_record.is_some() {
            let hash = sha256_hex(text.as_bytes());
            self.repo
                .update::<TaskRecord>(&id, |record| {
                    if let Some(status) = status {
                        record.move_to(status);
                    }
                    record.content_hash = Some(hash.clone());
                    record.objectives_done = done;
                    record.objectives_total = total;
                    record.progress_pct = percent(done, total);
                })
                .await?;
        }

        Ok(outcomes[0].record.revision)
    }
}
