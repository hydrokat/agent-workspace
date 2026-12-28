//! Read-only scan of `specs/`, `sprints/`, and `knowledgebase/` across every
//! local and remote-tracking branch and worktree without checking out, fetching,
//! stashing, or touching `codebase-symlinks/`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::factory::redact::RedactContext;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::MAX_DOCUMENT_BYTES;
use crate::foundry::store::documents::{
    DocWriteOp, DocumentStore, ExpectedRevision, scan_secrets, validate_doc_id,
};
use crate::foundry::store::models::{
    Actor, DocumentKind, DocumentMediaType, DocumentRecord, DocumentRevisionRecord,
};
use crate::foundry::store::repo::{Repo, sha256_hex};

pub const MAX_BRANCHES: usize = 100;
pub const MAX_FILES_PER_BRANCH: usize = 5000;
const STORE_DIRS: &[&str] = &["specs", "sprints", "knowledgebase"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchItemStatus {
    InStore,
    OlderCopy,
    Missing,
    Conflict,
    OtherProject,
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchFinding {
    pub branch: String,
    pub path: String,
    pub status: BranchItemStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchSecretHint {
    pub branch: String,
    pub path: String,
    pub line: usize,
    pub count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchCheckReport {
    pub branches_checked: usize,
    pub truncated: bool,
    pub in_store: usize,
    pub older_copies: usize,
    pub missing: Vec<BranchFinding>,
    pub conflicts: Vec<BranchFinding>,
    pub other_project_branches: BTreeMap<String, usize>,
    pub refused: Vec<BranchFinding>,
    pub secret_hints: Vec<BranchSecretHint>,
}

impl BranchCheckReport {
    pub fn is_clean(&self) -> bool {
        !self.truncated
            && self.missing.is_empty()
            && self.conflicts.is_empty()
            && self.other_project_branches.is_empty()
            && self.refused.is_empty()
    }
}

fn git_bytes(repo: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn git_text(repo: &Path, args: &[&str]) -> Option<String> {
    let bytes = git_bytes(repo, args)?;
    String::from_utf8(bytes).ok()
}

fn valid_ref(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
}

pub fn list_branches(repo: &Path) -> Vec<(String, String)> {
    let Some(out) = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            "refs/heads",
            "refs/remotes",
        ],
    ) else {
        return Vec::new();
    };
    let mut branches = Vec::new();
    for line in out.lines() {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(commit)) = (parts.next(), parts.next()) else {
            continue;
        };
        if name.ends_with("/HEAD") || !valid_ref(name) {
            continue;
        }
        branches.push((name.to_string(), commit.to_string()));
    }
    branches
}

pub async fn check_all_branches<D: FoundryDb>(
    workspace: &Path,
    repo: &Repo<D>,
) -> Result<BranchCheckReport, crate::foundry::store::FoundryDbError> {
    let docs = repo.list::<DocumentRecord>().await?;
    let mut current_hashes: BTreeMap<String, String> = BTreeMap::new();
    let mut deleted_ids: BTreeSet<String> = BTreeSet::new();
    let mut history_hashes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for doc in docs {
        if doc.deleted {
            deleted_ids.insert(doc.id);
            continue;
        }
        current_hashes.insert(doc.id.clone(), sha256_hex(doc.body.as_bytes()));
    }
    for rev in repo.list::<DocumentRevisionRecord>().await? {
        if current_hashes.contains_key(&rev.document) {
            history_hashes
                .entry(rev.document)
                .or_default()
                .insert(rev.content_hash);
        }
    }
    let mut blobs: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    let mut report = BranchCheckReport::default();
    let branches = list_branches(workspace);
    if branches.len() > MAX_BRANCHES {
        report.truncated = true;
    }

    for (branch, commit) in branches.into_iter().take(MAX_BRANCHES) {
        report.branches_checked += 1;
        let Some(tree) = git_bytes(
            workspace,
            &[
                "ls-tree",
                "-r",
                "-z",
                &commit,
                "--",
                STORE_DIRS[0],
                STORE_DIRS[1],
                STORE_DIRS[2],
            ],
        ) else {
            continue;
        };

        let mut matched_any = false;
        let mut candidates: Vec<BranchFinding> = Vec::new();
        let mut file_count = 0usize;

        for raw_entry in tree.split(|b| *b == 0) {
            if raw_entry.is_empty() {
                continue;
            }
            file_count += 1;
            if file_count > MAX_FILES_PER_BRANCH {
                report.truncated = true;
                break;
            }
            let entry = String::from_utf8_lossy(raw_entry);
            let Some((meta, path)) = entry.split_once('\t') else {
                continue;
            };
            let mut cols = meta.split_whitespace();
            let (Some(mode), Some(obj_type), Some(blob)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            if mode == "120000" || mode == "160000" || obj_type != "blob" {
                report.refused.push(BranchFinding {
                    branch: branch.clone(),
                    path: path.to_string(),
                    status: BranchItemStatus::Refused,
                    reason: Some("symlink or submodule entry refused".to_string()),
                    commit: Some(commit.clone()),
                    blob: Some(blob.to_string()),
                });
                continue;
            }
            if validate_doc_id(path).is_err() {
                report.refused.push(BranchFinding {
                    branch: branch.clone(),
                    path: path.to_string(),
                    status: BranchItemStatus::Refused,
                    reason: Some("unsafe relative path".to_string()),
                    commit: Some(commit.clone()),
                    blob: Some(blob.to_string()),
                });
                continue;
            }
            if !blobs.contains_key(blob) {
                let Some(bytes) = git_bytes(workspace, &["cat-file", "blob", blob]) else {
                    continue;
                };
                blobs.insert(blob.to_string(), bytes);
            }
            let blob_bytes = &blobs[blob];
            if blob_bytes.len() > MAX_DOCUMENT_BYTES {
                report.refused.push(BranchFinding {
                    branch: branch.clone(),
                    path: path.to_string(),
                    status: BranchItemStatus::Refused,
                    reason: Some("blob exceeds max document size".to_string()),
                    commit: Some(commit.clone()),
                    blob: Some(blob.to_string()),
                });
                continue;
            }
            if let Ok(text) = std::str::from_utf8(blob_bytes) {
                for finding in scan_secrets(text, &RedactContext::default()) {
                    report.secret_hints.push(BranchSecretHint {
                        branch: branch.clone(),
                        path: path.to_string(),
                        line: finding.line,
                        count: finding.count,
                    });
                }
            }
            let hash = sha256_hex(blob_bytes);
            if let Some(current) = current_hashes.get(path) {
                matched_any = true;
                if current == &hash {
                    report.in_store += 1;
                } else if history_hashes
                    .get(path)
                    .is_some_and(|set| set.contains(&hash))
                {
                    report.older_copies += 1;
                } else {
                    candidates.push(BranchFinding {
                        branch: branch.clone(),
                        path: path.to_string(),
                        status: BranchItemStatus::Conflict,
                        reason: Some("differs from current store document".to_string()),
                        commit: Some(commit.clone()),
                        blob: Some(blob.to_string()),
                    });
                }
            } else if deleted_ids.contains(path) {
                matched_any = true;
                report.older_copies += 1;
            } else {
                candidates.push(BranchFinding {
                    branch: branch.clone(),
                    path: path.to_string(),
                    status: BranchItemStatus::Missing,
                    reason: None,
                    commit: Some(commit.clone()),
                    blob: Some(blob.to_string()),
                });
            }
        }

        if !current_hashes.is_empty() && !matched_any && !candidates.is_empty() {
            report
                .other_project_branches
                .insert(branch, candidates.len());
            continue;
        }
        for item in candidates {
            match item.status {
                BranchItemStatus::Missing => report.missing.push(item),
                BranchItemStatus::Conflict => report.conflicts.push(item),
                _ => {}
            }
        }
    }

    Ok(report)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchImportReport {
    pub imported: usize,
    pub skipped_existing: usize,
    pub skipped_deleted: usize,
    pub skipped_invalid: usize,
    pub skipped_secrets: usize,
    pub conflicts: usize,
    pub refused: usize,
    pub truncated: bool,
    pub verified: bool,
    pub imported_docs: Vec<BranchFinding>,
}

fn infer_doc_kind(path: &str) -> DocumentKind {
    if path.starts_with("specs/") {
        if path.ends_with("/impl.md") {
            DocumentKind::SpecImpl
        } else if path.rsplit('/').next().is_some_and(|f| {
            f.strip_prefix("t-")
                .and_then(|s| s.strip_suffix(".md"))
                .is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()))
        }) {
            DocumentKind::SpecTask
        } else {
            DocumentKind::Other
        }
    } else if path.starts_with("sprints/") {
        if path.ends_with("/sprint.md") {
            DocumentKind::Sprint
        } else {
            DocumentKind::SprintDoc
        }
    } else if path.starts_with("knowledgebase/") {
        if path.ends_with("/README.md") || path == "knowledgebase/README.md" {
            DocumentKind::KbIndex
        } else {
            DocumentKind::KbNote
        }
    } else {
        DocumentKind::Other
    }
}

fn infer_media_type(path: &str) -> DocumentMediaType {
    if path.ends_with(".json") {
        DocumentMediaType::Json
    } else if path.ends_with(".html") || path.ends_with(".htm") {
        DocumentMediaType::Html
    } else {
        DocumentMediaType::Markdown
    }
}

/// Imports documents present on git branches that the store never held, without overwriting newer text, reviving tombstones, importing secrets, or silently resolving cross-branch collisions.
pub async fn import_all_branches<D: FoundryDb>(
    workspace: &Path,
    store: &DocumentStore<D>,
    actor: Actor,
    dry_run: bool,
) -> Result<BranchImportReport, crate::foundry::store::FoundryDbError> {
    use crate::foundry::store::documents::DocumentError;

    let check = check_all_branches(workspace, store.repo()).await?;
    let secret_paths: BTreeSet<(String, String)> = check
        .secret_hints
        .iter()
        .map(|h| (h.branch.clone(), h.path.clone()))
        .collect();
    let all_docs = store.repo().list::<DocumentRecord>().await?;
    let mut live_ids = BTreeSet::new();
    let mut deleted_ids = BTreeSet::new();
    for doc in all_docs {
        if doc.deleted {
            deleted_ids.insert(doc.id);
        } else {
            live_ids.insert(doc.id);
        }
    }

    let mut by_path: BTreeMap<String, Vec<BranchFinding>> = BTreeMap::new();
    for finding in check.missing {
        by_path
            .entry(finding.path.clone())
            .or_default()
            .push(finding);
    }

    let mut report = BranchImportReport {
        conflicts: check.conflicts.len(),
        refused: check.refused.len(),
        truncated: check.truncated,
        ..BranchImportReport::default()
    };

    for (path, findings) in by_path {
        if deleted_ids.contains(&path) {
            report.skipped_deleted += 1;
            continue;
        }
        if live_ids.contains(&path) {
            report.skipped_existing += 1;
            continue;
        }
        let distinct_blobs: BTreeSet<&str> =
            findings.iter().filter_map(|f| f.blob.as_deref()).collect();
        if distinct_blobs.len() > 1 {
            report.conflicts += 1;
            continue;
        }
        let finding = findings.into_iter().next().unwrap();
        if secret_paths.contains(&(finding.branch.clone(), finding.path.clone())) {
            report.skipped_secrets += 1;
            continue;
        }
        if validate_doc_id(&finding.path).is_err() {
            report.skipped_invalid += 1;
            continue;
        }
        let Some(blob) = finding.blob.as_deref() else {
            report.skipped_invalid += 1;
            continue;
        };
        let Some(bytes) = git_bytes(workspace, &["cat-file", "blob", blob]) else {
            report.skipped_invalid += 1;
            continue;
        };
        if bytes.len() > MAX_DOCUMENT_BYTES {
            report.skipped_invalid += 1;
            continue;
        }
        let Ok(body) = String::from_utf8(bytes) else {
            report.skipped_invalid += 1;
            continue;
        };
        if !dry_run {
            let meta = serde_json::json!({
                "imported_from_branch": finding.branch,
                "imported_from_commit": finding.commit,
            });
            let op = DocWriteOp {
                id: finding.path.clone(),
                kind: infer_doc_kind(&finding.path),
                media_type: infer_media_type(&finding.path),
                body,
                meta,
                expected: ExpectedRevision::CreateOnly,
            };
            match store.put(op, actor.clone()).await {
                Ok(_) => {}
                Err(DocumentError::Conflict {
                    current: Some(_), ..
                }) => {
                    match store.get(&finding.path).await {
                        Ok(Some(_)) => report.skipped_existing += 1,
                        Ok(None) => report.skipped_deleted += 1,
                        Err(DocumentError::Db(err)) => return Err(err),
                        Err(err) => {
                            return Err(crate::foundry::store::FoundryDbError::Backend(
                                err.to_string(),
                            ));
                        }
                    }
                    continue;
                }
                Err(DocumentError::Db(err)) => return Err(err),
                Err(err) => {
                    return Err(crate::foundry::store::FoundryDbError::Backend(
                        err.to_string(),
                    ));
                }
            }
        }
        report.imported += 1;
        report.imported_docs.push(finding);
    }

    if !dry_run && report.imported > 0 {
        let _ = store
            .repo()
            .audit(
                actor,
                "store.import_branches",
                "store",
                serde_json::json!({
                    "imported": report.imported,
                    "skipped_deleted": report.skipped_deleted,
                    "skipped_existing": report.skipped_existing,
                    "skipped_secrets": report.skipped_secrets,
                    "conflicts": report.conflicts,
                }),
            )
            .await;
    }

    let verify = crate::foundry::store::backup::verify_store(store.repo()).await;
    report.verified =
        !report.truncated && report.refused == 0 && verify.is_ok_and(|v| v.problems.is_empty());
    Ok(report)
}
