//! Answers an agent's question from the project knowledgebase before bothering the
//! user. A question the knowledgebase cannot settle, and anything that asks for an
//! approval, goes to the user as a card that says what was checked.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use super::preempt::ORCHESTRATOR_SLOT;
use super::scheduler::TaskScheduler;
use super::state_machine::OrchestratorError;
use crate::factory::redact::{RedactContext, redact};
use crate::foundry::config::FactoryConfig;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::sync::MarkdownSync;
use crate::foundry::store::{FoundryDb, FoundryDbError};

pub const MAX_KB_FILES: usize = 500;
pub const MAX_KB_FILE_BYTES: u64 = 2 * 1024 * 1024;
const KB_ROOTS: [&str; 2] = ["docs", "knowledgebase"];
const MAX_ANSWER_CHARS: usize = 600;
const MAX_CHECKED_PATHS: usize = 10;
const MIN_COVERAGE: f64 = 0.6;
const USER_ONLY_REASON: &str =
    "user-only gate: the knowledgebase cannot authorise an approval, so the user decides";
const CI_RUNNER_REASON: &str = "CI runner issue: infrastructure problems always go to the user";

/// Wording that asks for an approval only the user can give.
const USER_ONLY_PHRASES: [&str; 11] = [
    "/plan",
    "/build",
    "/hotfix",
    "force merge",
    "force-merge",
    "approve",
    "approval",
    "authorize",
    "authorise",
    "waive",
    "override",
];
const STOPWORDS: [&str; 40] = [
    "the", "and", "for", "what", "should", "how", "does", "can", "are", "this", "that", "with",
    "from", "use", "which", "when", "where", "why", "who", "our", "you", "have", "has", "not",
    "but", "was", "were", "will", "would", "could", "into", "than", "then", "they", "them", "any",
    "all", "its", "may", "need",
];
const NEGATIVE: [&str; 7] = [
    "never",
    "must not",
    "do not",
    "don't",
    "avoid",
    "forbidden",
    "not allowed",
];
const POSITIVE: [&str; 9] = [
    "must", "always", "should", "required", "prefer", "use", "shall", "may", "allowed",
];

fn storage(error: FoundryDbError) -> OrchestratorError {
    OrchestratorError::Storage(error.to_string())
}

#[derive(Debug, Clone)]
pub struct KbQuestion {
    pub kind: QuestionKind,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KbOutcome {
    AnsweredFromKb {
        answer: String,
        cited_paths: Vec<String>,
        cache_hit: bool,
    },
    EscalateToUser {
        kb_checked_paths: Vec<String>,
        vagueness_reason: String,
        cache_hit: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Routed {
    Answered {
        answer: String,
        cited_paths: Vec<String>,
    },
    Escalated {
        question_id: String,
    },
}

/// Where a decision an agent raised went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// The knowledgebase answered it, and the task is queued again.
    Answered { answer: String },
    /// It waits for the user.
    ToUser,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Findings {
    pub resolution: KbResolution,
    pub answer: Option<String>,
    /// For an answer, where it came from; otherwise the files that were closest.
    pub cited_paths: Vec<String>,
    pub checked_paths: Vec<String>,
    pub reason: Option<String>,
    pub files_scanned: usize,
}

struct Unit {
    path: String,
    line: usize,
    heading: Option<String>,
    text: String,
    words: BTreeSet<String>,
}

fn stem(word: &str) -> String {
    if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") {
        word[..word.len() - 1].to_string()
    } else {
        word.to_string()
    }
}

fn words(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3 && !STOPWORDS.contains(w))
        .map(stem)
        .collect()
}

fn normalize(prompt: &str) -> String {
    prompt
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether `marker` appears in `text` as whole words.
fn has_marker(text: &str, marker: &str) -> bool {
    text.contains(&format!(" {marker} "))
}

fn polarity(text: &str) -> Option<bool> {
    let spaced: String = text
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '\'' {
                c
            } else {
                ' '
            }
        })
        .collect();
    let padded = format!(
        " {} ",
        spaced.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    if NEGATIVE.iter().any(|m| has_marker(&padded, m)) {
        Some(false)
    } else if POSITIVE.iter().any(|m| has_marker(&padded, m)) {
        Some(true)
    } else {
        None
    }
}

fn clean_line(line: &str) -> &str {
    line.trim()
        .trim_start_matches(['-', '*', '+', '>'])
        .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
        .trim()
}

fn shorten(text: &str) -> String {
    text.chars().take(MAX_ANSWER_CHARS).collect()
}

pub struct KbResolver<D: FoundryDb> {
    repo: Repo<D>,
    sync: Arc<MarkdownSync<D>>,
    workspace: PathBuf,
    redaction: RedactContext,
    scans: AtomicUsize,
}

impl<D: FoundryDb> KbResolver<D> {
    pub fn new(repo: Repo<D>, sync: Arc<MarkdownSync<D>>, workspace: PathBuf) -> Self {
        Self {
            repo,
            sync,
            workspace,
            redaction: RedactContext::from_env(),
            scans: AtomicUsize::new(0),
        }
    }

    /// How many times the knowledgebase files were read, as opposed to the cache.
    pub fn scans(&self) -> usize {
        self.scans.load(Ordering::SeqCst)
    }

    pub async fn resolve(&self, question: &KbQuestion) -> Result<KbOutcome, OrchestratorError> {
        if self
            .sync
            .is_store_authority()
            .await
            .map_err(|e| OrchestratorError::Storage(e.to_string()))?
        {
            return self.resolve_with_store(question).await;
        }
        let escalate = |reason: &str| KbOutcome::EscalateToUser {
            kb_checked_paths: Vec::new(),
            vagueness_reason: reason.to_string(),
            cache_hit: false,
        };
        let lower = question.prompt.to_lowercase();
        if USER_ONLY_PHRASES.iter().any(|p| lower.contains(p)) {
            return Ok(escalate(USER_ONLY_REASON));
        }
        if question.kind == QuestionKind::CiRunnerIssue {
            return Ok(escalate(CI_RUNNER_REASON));
        }

        let key = redact(&normalize(&question.prompt), &self.redaction).into_string();
        let fingerprint = self
            .sync
            .context_fingerprint()
            .map_err(|e| OrchestratorError::Sync(e.to_string()))?;
        if let Some(entry) = self
            .repo
            .kb_lookup(&key, &fingerprint)
            .await
            .map_err(storage)?
        {
            return Ok(match entry.resolution {
                KbResolution::Resolved => KbOutcome::AnsweredFromKb {
                    answer: entry.answer.unwrap_or_default(),
                    cited_paths: entry.cited_paths,
                    cache_hit: true,
                },
                KbResolution::Vague | KbResolution::NotFound => KbOutcome::EscalateToUser {
                    kb_checked_paths: entry.cited_paths,
                    vagueness_reason: entry.answer.unwrap_or_default(),
                    cache_hit: true,
                },
            });
        }

        let found = self.scan(&key)?;
        let stored_answer = match found.resolution {
            KbResolution::Resolved => found.answer.clone(),
            _ => found.reason.clone(),
        };
        let stored_paths = match found.resolution {
            KbResolution::Resolved => found.cited_paths.clone(),
            _ => found.checked_paths.clone(),
        };
        self.repo
            .kb_put(
                &key,
                &fingerprint,
                found.resolution,
                stored_answer,
                stored_paths,
            )
            .await
            .map_err(storage)?;
        Ok(match found.resolution {
            KbResolution::Resolved => KbOutcome::AnsweredFromKb {
                answer: found.answer.unwrap_or_default(),
                cited_paths: found.cited_paths,
                cache_hit: false,
            },
            _ => KbOutcome::EscalateToUser {
                kb_checked_paths: found.checked_paths,
                vagueness_reason: found.reason.unwrap_or_default(),
                cache_hit: false,
            },
        })
    }

    /// Settles a decision an agent raised, whose task already waits with its slot
    /// free. A `DESTRUCTIVE` or `CRITICAL` decision always goes to the user, and
    /// the knowledgebase is not read for it. Any other is looked up first: an
    /// answer is recorded as the system's and queues the task again, with the
    /// answer in its next prompt; otherwise the question records what was checked.
    pub async fn settle(&self, question_id: &str) -> Result<Settled, OrchestratorError> {
        let question = match self
            .repo
            .get::<QuestionRecord>(question_id)
            .await
            .map_err(storage)?
        {
            Some(question) if question.status == QuestionStatus::Pending => question,
            _ => {
                return Err(OrchestratorError::NotReady(format!(
                    "{question_id} is not a pending question"
                )));
            }
        };
        let system = Actor {
            kind: ActorKind::System,
            id: "kb_resolver".to_string(),
        };
        if matches!(
            question.severity,
            Some(QuestionSeverity::Destructive | QuestionSeverity::Critical)
        ) {
            self.repo
                .audit(
                    system,
                    "question.to_user",
                    question_id,
                    json!({ "reason": "severity", "severity": question.severity, "task": question.task }),
                )
                .await
                .map_err(storage)?;
            return Ok(Settled::ToUser);
        }
        let outcome = self
            .resolve(&KbQuestion {
                kind: question.kind,
                prompt: question.prompt.clone(),
            })
            .await?;
        match outcome {
            KbOutcome::AnsweredFromKb {
                answer,
                cited_paths,
                cache_hit,
            } => {
                let cited = cited_paths.clone();
                self.repo
                    .update::<QuestionRecord>(question_id, |q| q.kb_checked_paths = cited)
                    .await
                    .map_err(storage)?;
                TaskScheduler::new(self.repo.clone(), &FactoryConfig::default())
                    .answer_question(question_id, &answer, &system)
                    .await?;
                self.repo
                    .audit(
                        system,
                        "question.kb_answered",
                        question_id,
                        json!({ "cited_paths": cited_paths, "cache_hit": cache_hit, "task": question.task }),
                    )
                    .await
                    .map_err(storage)?;
                Ok(Settled::Answered { answer })
            }
            KbOutcome::EscalateToUser {
                kb_checked_paths,
                vagueness_reason,
                ..
            } => {
                let reason = vagueness_reason.clone();
                self.repo
                    .update::<QuestionRecord>(question_id, |q| {
                        q.kb_checked_paths = kb_checked_paths;
                        q.kb_vagueness_reason = Some(reason);
                    })
                    .await
                    .map_err(storage)?;
                self.repo
                    .audit(
                        system,
                        "question.to_user",
                        question_id,
                        json!({ "reason": vagueness_reason, "task": question.task }),
                    )
                    .await
                    .map_err(storage)?;
                Ok(Settled::ToUser)
            }
        }
    }

    /// Resolves the question of a running task. An answer goes to the agent's
    /// inbox; otherwise only that task waits for the user and its slot is freed.
    pub async fn route(
        &self,
        scheduler: &TaskScheduler<D>,
        task_id: &str,
        kind: QuestionKind,
        prompt: &str,
        options: Vec<String>,
    ) -> Result<Routed, OrchestratorError> {
        let task = scheduler.running_task(task_id).await?;
        let outcome = self
            .resolve(&KbQuestion {
                kind,
                prompt: prompt.to_string(),
            })
            .await?;
        match outcome {
            KbOutcome::AnsweredFromKb {
                answer,
                cited_paths,
                ..
            } => {
                let slots: Vec<AgentSlot> = self.repo.list().await.map_err(storage)?;
                let slot = slots
                    .iter()
                    .find(|slot| slot.current_task.as_deref() == Some(task_id))
                    .ok_or_else(|| {
                        OrchestratorError::NotReady(format!("no worker is running {task_id}"))
                    })?;
                self.repo
                    .send_message(AgentMessageRecord {
                        id: String::new(),
                        from_slot: Some(ORCHESTRATOR_SLOT),
                        to_slot: slot.slot_index,
                        sprint: task.sprint,
                        task: Some(task_id.to_string()),
                        kind: MessageKind::StatusNote,
                        payload: json!({ "kb_answer": {
                            "question": prompt,
                            "answer": answer,
                            "cited_paths": cited_paths,
                        }}),
                        status: MessageStatus::Unread,
                        created_at: self.repo.now(),
                    })
                    .await
                    .map_err(storage)?;
                Ok(Routed::Answered {
                    answer,
                    cited_paths,
                })
            }
            KbOutcome::EscalateToUser {
                kb_checked_paths,
                vagueness_reason,
                ..
            } => {
                let question_id = scheduler
                    .escalate_checked(
                        task_id,
                        kind,
                        prompt,
                        options,
                        kb_checked_paths,
                        Some(vagueness_reason),
                    )
                    .await?;
                Ok(Routed::Escalated { question_id })
            }
        }
    }

    /// Reads the knowledgebase for the best passage on `prompt`. Read-only; symlinks,
    /// files over 2 MiB and files past the 500th are left out.
    pub fn scan(&self, prompt: &str) -> Result<Findings, OrchestratorError> {
        let wanted = words(prompt);
        let mut found = Findings {
            resolution: KbResolution::NotFound,
            answer: None,
            cited_paths: Vec::new(),
            checked_paths: Vec::new(),
            reason: None,
            files_scanned: 0,
        };
        if wanted.is_empty() {
            found.reason = Some("the question has no searchable terms".to_string());
            return Ok(found);
        }
        self.scans.fetch_add(1, Ordering::SeqCst);

        let (units, files, roots) = self.read_units()?;
        Ok(evaluate_units(&wanted, &units, files, roots))
    }

    pub async fn resolve_with_store(
        &self,
        question: &KbQuestion,
    ) -> Result<KbOutcome, OrchestratorError> {
        let escalate = |reason: &str| KbOutcome::EscalateToUser {
            kb_checked_paths: Vec::new(),
            vagueness_reason: reason.to_string(),
            cache_hit: false,
        };
        let lower = question.prompt.to_lowercase();
        if USER_ONLY_PHRASES.iter().any(|p| lower.contains(p)) {
            return Ok(escalate(USER_ONLY_REASON));
        }
        if question.kind == QuestionKind::CiRunnerIssue {
            return Ok(escalate(CI_RUNNER_REASON));
        }

        let key = redact(&normalize(&question.prompt), &self.redaction).into_string();
        let fingerprint = match self.store_fingerprint().await {
            Ok(fp) => fp,
            Err(_) => {
                return Ok(escalate(
                    "knowledgebase search is unavailable, so the user decides",
                ));
            }
        };
        if let Some(entry) = self
            .repo
            .kb_lookup(&key, &fingerprint)
            .await
            .map_err(storage)?
        {
            return Ok(match entry.resolution {
                KbResolution::Resolved => KbOutcome::AnsweredFromKb {
                    answer: entry.answer.unwrap_or_default(),
                    cited_paths: entry.cited_paths,
                    cache_hit: true,
                },
                KbResolution::Vague | KbResolution::NotFound => KbOutcome::EscalateToUser {
                    kb_checked_paths: entry.cited_paths,
                    vagueness_reason: entry.answer.unwrap_or_default(),
                    cache_hit: true,
                },
            });
        }

        let found = match self.scan_with_store(&key).await {
            Ok(found) => found,
            Err(_) => {
                return Ok(escalate(
                    "knowledgebase search is unavailable, so the user decides",
                ));
            }
        };
        let stored_answer = match found.resolution {
            KbResolution::Resolved => found.answer.clone(),
            _ => found.reason.clone(),
        };
        let stored_paths = match found.resolution {
            KbResolution::Resolved => found.cited_paths.clone(),
            _ => found.checked_paths.clone(),
        };
        self.repo
            .kb_put(
                &key,
                &fingerprint,
                found.resolution,
                stored_answer,
                stored_paths,
            )
            .await
            .map_err(storage)?;
        Ok(match found.resolution {
            KbResolution::Resolved => KbOutcome::AnsweredFromKb {
                answer: found.answer.unwrap_or_default(),
                cited_paths: found.cited_paths,
                cache_hit: false,
            },
            _ => KbOutcome::EscalateToUser {
                kb_checked_paths: found.checked_paths,
                vagueness_reason: found.reason.unwrap_or_default(),
                cache_hit: false,
            },
        })
    }

    pub async fn scan_with_store(&self, prompt: &str) -> Result<Findings, OrchestratorError> {
        let wanted = words(prompt);
        if wanted.is_empty() {
            return Ok(Findings {
                resolution: KbResolution::NotFound,
                answer: None,
                cited_paths: Vec::new(),
                checked_paths: Vec::new(),
                reason: Some("the question has no searchable terms".to_string()),
                files_scanned: 0,
            });
        }
        self.scans.fetch_add(1, Ordering::SeqCst);

        let hits = crate::knowledge::search::search_kb(
            self.repo.db().as_ref(),
            prompt,
            vec!["kb_note".to_string()],
            None,
            25,
        )
        .await
        .map_err(storage)?;

        let mut units = Vec::new();
        let mut seen_docs = BTreeSet::new();
        let mut doc_bodies: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        let mut roots = vec!["knowledgebase (store)".to_string()];
        for hit in &hits {
            seen_docs.insert(hit.document.clone());
            let body = match doc_bodies.entry(hit.document.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.get().clone(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let loaded = self
                        .repo
                        .get::<DocumentRecord>(&hit.document)
                        .await
                        .ok()
                        .flatten()
                        .filter(|d| !d.deleted)
                        .map(|d| d.body);
                    entry.insert(loaded).clone()
                }
            };
            let heading = (!hit.heading_path.trim().is_empty()).then(|| hit.heading_path.clone());
            let start = hit.start_line.max(1);
            let slice = body.as_deref().map(|full| {
                let end = hit.end_line.max(start);
                full.lines()
                    .skip(start - 1)
                    .take(end - start + 1)
                    .collect::<Vec<_>>()
                    .join("\n")
            });
            let text = slice
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&hit.snippet);
            parse_markdown_units(&hit.document, text, start, heading.as_deref(), &mut units);
        }
        let mut files = seen_docs.len();
        if let Ok((doc_units, doc_files, doc_roots)) = self.read_root_units(&["docs"]) {
            units.extend(doc_units);
            files += doc_files;
            roots.extend(doc_roots);
        }
        Ok(evaluate_units(&wanted, &units, files, roots))
    }

    async fn store_fingerprint(&self) -> Result<String, FoundryDbError> {
        use sha2::{Digest, Sha256};

        let docs = self.repo.list::<DocumentRecord>().await?;
        let mut pairs: Vec<(String, u64)> = docs
            .into_iter()
            .filter(|d| !d.deleted && d.kind == DocumentKind::KbNote)
            .map(|d| (d.id, d.revision))
            .collect();
        pairs.sort();
        let mut hasher = Sha256::new();
        hasher.update(b"kb-store-v1\n");
        for (id, rev) in pairs {
            hasher.update(id.as_bytes());
            hasher.update(b":");
            hasher.update(rev.to_string().as_bytes());
            hasher.update(b"\n");
        }
        if let Ok(fp) = self.sync.context_fingerprint() {
            hasher.update(b"disk:");
            hasher.update(fp.as_bytes());
        }
        Ok(format!("{:x}", hasher.finalize()))
    }

    /// The passages of every readable file, the number of files read, and the roots
    /// that exist.
    fn read_units(&self) -> Result<(Vec<Unit>, usize, Vec<String>), OrchestratorError> {
        self.read_root_units(&KB_ROOTS)
    }

    fn read_root_units(
        &self,
        root_names: &[&str],
    ) -> Result<(Vec<Unit>, usize, Vec<String>), OrchestratorError> {
        let workspace = fs::canonicalize(&self.workspace)
            .map_err(|e| OrchestratorError::Unsafe(format!("{}: {e}", self.workspace.display())))?;
        let mut units = Vec::new();
        let mut files = 0;
        let mut roots = Vec::new();
        for name in root_names {
            let root = workspace.join(name);
            let Ok(meta) = fs::symlink_metadata(&root) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            roots.push(name.to_string());
            let mut paths = Vec::new();
            collect_markdown(&root, 0, &mut paths, MAX_KB_FILES - files);
            for path in paths {
                files += 1;
                read_file(&workspace, &path, &mut units);
            }
        }
        Ok((units, files, roots))
    }
}

fn evaluate_units(
    wanted: &BTreeSet<String>,
    units: &[Unit],
    files_scanned: usize,
    roots: Vec<String>,
) -> Findings {
    let mut found = Findings {
        resolution: KbResolution::NotFound,
        answer: None,
        cited_paths: Vec::new(),
        checked_paths: Vec::new(),
        reason: None,
        files_scanned,
    };
    let scored: Vec<(usize, &Unit)> = units
        .iter()
        .map(|unit| (unit.words.intersection(wanted).count(), unit))
        .collect();
    let best = scored.iter().map(|(score, _)| *score).max().unwrap_or(0);
    let needed = wanted.len().min(2);
    if best < needed {
        found.reason = Some("no guidance found in the knowledgebase".to_string());
        found.checked_paths = roots;
        return found;
    }

    let top: Vec<&Unit> = scored
        .iter()
        .filter(|(score, _)| *score == best)
        .map(|(_, unit)| *unit)
        .collect();
    found.checked_paths = top
        .iter()
        .map(|u| format_citation(u))
        .take(MAX_CHECKED_PATHS)
        .collect();
    found.resolution = KbResolution::Vague;
    let coverage = best as f64 / wanted.len() as f64;
    if coverage < MIN_COVERAGE {
        found.reason = Some(format!(
            "weak match: the closest passage covers {best} of {} terms",
            wanted.len()
        ));
        return found;
    }
    let distinct: BTreeSet<&str> = top.iter().map(|u| u.text.as_str()).collect();
    if distinct.len() > 1 {
        let polarities: BTreeSet<Option<bool>> = top.iter().map(|u| polarity(&u.text)).collect();
        found.reason = Some(
            if polarities.contains(&Some(true)) && polarities.contains(&Some(false)) {
                "conflicting guidance in the knowledgebase".to_string()
            } else {
                "more than one passage matches and they differ".to_string()
            },
        );
        return found;
    }
    let unit = top[0];
    if polarity(&unit.text).is_none() {
        found.reason = Some("the matching passage states no rule".to_string());
        return found;
    }
    found.resolution = KbResolution::Resolved;
    found.answer = Some(shorten(&unit.text));
    found.cited_paths = vec![format_citation(unit)];
    found
}

fn format_citation(unit: &Unit) -> String {
    match &unit.heading {
        Some(h) if !h.is_empty() => format!("{}:{} ({h})", unit.path, unit.line),
        _ => format!("{}:{}", unit.path, unit.line),
    }
}

const MAX_DEPTH: usize = 16;

/// Markdown files under `dir` in name order, up to `room` of them, never following
/// a symlink.
fn collect_markdown(dir: &Path, depth: usize, out: &mut Vec<PathBuf>, room: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(listing) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = listing.filter_map(|e| e.ok().map(|e| e.path())).collect();
    children.sort();
    for path in children {
        if out.len() >= room {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_markdown(&path, depth + 1, out, room);
        } else if meta.is_file()
            && meta.len() <= MAX_KB_FILE_BYTES
            && path.extension().is_some_and(|e| e == "md")
        {
            out.push(path);
        }
    }
}

fn read_file(workspace: &Path, path: &Path, units: &mut Vec<Unit>) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let relative = path
        .strip_prefix(workspace)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string();
    parse_markdown_units(&relative, &text, 1, None, units);
}

fn parse_markdown_units(
    relative: &str,
    text: &str,
    start_line: usize,
    heading: Option<&str>,
    units: &mut Vec<Unit>,
) {
    let mut paragraph: Vec<(usize, &str)> = Vec::new();
    let mut flush = |paragraph: &mut Vec<(usize, &str)>| {
        if let Some(&(line, _)) = paragraph.first() {
            let joined: String = paragraph
                .iter()
                .map(|(_, l)| clean_line(l))
                .collect::<Vec<_>>()
                .join(" ");
            push_unit(units, relative, line, heading, joined);
        }
        paragraph.clear();
    };
    for (n, line) in text.lines().enumerate() {
        let number = start_line + n;
        let trimmed = line.trim();
        let bullet = trimmed.starts_with(['-', '*', '+'])
            || trimmed.chars().next().is_some_and(|c| c.is_ascii_digit());
        if trimmed.is_empty() || trimmed.starts_with('#') {
            flush(&mut paragraph);
        } else if bullet {
            flush(&mut paragraph);
            paragraph.push((number, line));
            flush(&mut paragraph);
        } else {
            paragraph.push((number, line));
        }
    }
    flush(&mut paragraph);
}

fn push_unit(units: &mut Vec<Unit>, path: &str, line: usize, heading: Option<&str>, text: String) {
    let words = words(&text);
    if !words.is_empty() {
        units.push(Unit {
            path: path.to_string(),
            line,
            heading: heading.map(String::from),
            text,
            words,
        });
    }
}
