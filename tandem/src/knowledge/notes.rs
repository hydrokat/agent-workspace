//! Knowledgebase note creation templates, duplicate hints, append, move, lint, and README index.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::links::{extract_links, find_broken_links, rewrite_links_on_move};
use super::search::{index_document, remove_document_chunks, search_kb};
use crate::planning::markdown::heading_lines;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::documents::{
    DocWriteOp, DocumentError, DocumentStore, ExpectedRevision, validate_doc_id,
};
use crate::foundry::store::models::{Actor, DocumentKind, DocumentMediaType, DocumentRecord};
use crate::foundry::store::repo::Repo;
use crate::planning::templates::find_template_fields;

pub const CATEGORIES: &[&str] = &[
    "architecture-decisions",
    "best-practices",
    "business-flows",
    "context-history",
    "guidelines",
    "security",
    "troubleshooting",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbLintProblem {
    pub id: String,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddNoteResult {
    pub id: String,
    pub revision: u64,
    pub similar: Vec<String>,
}

pub fn normalize_kb_id(raw: &str) -> Result<String, DocumentError> {
    let trimmed = raw.trim();
    let full = if trimmed.starts_with("knowledgebase/") {
        trimmed.to_string()
    } else {
        format!("knowledgebase/{trimmed}")
    };
    validate_doc_id(&full)?;
    Ok(full)
}

pub fn note_template(category: &str, title: &str) -> String {
    match category {
        "architecture-decisions" => format!(
            "# {title}\n\n## Status\nAccepted\n\n## Context\n\n## Decision\n\n## Consequences\n"
        ),
        "best-practices" => format!("# {title}\n\n## Pattern\n\n## Rules\n\n## Related\n"),
        "guidelines" => format!("# {title}\n\n## Purpose\n\n## Guidelines\n"),
        "context-history" => format!("# {title}\n\n## Entries\n"),
        _ => format!("# {title}\n\n## Summary\n\n## Details\n"),
    }
}

pub async fn add_note<D: FoundryDb>(
    store: &DocumentStore<D>,
    repo: &Repo<D>,
    category: &str,
    slug: &str,
    title: &str,
    custom_body: Option<&str>,
    actor: Actor,
) -> Result<AddNoteResult, DocumentError> {
    let id = normalize_kb_id(&format!(
        "{category}/{}.md",
        slug.trim().trim_end_matches(".md")
    ))?;
    let similar = search_kb(
        repo.db().as_ref(),
        title,
        vec!["kb_note".to_string()],
        Some("knowledgebase/".to_string()),
        5,
    )
    .await?
    .into_iter()
    .map(|h| h.document)
    .filter(|d| d != &id)
    .collect::<Vec<_>>();

    let body = custom_body
        .map(String::from)
        .unwrap_or_else(|| note_template(category, title));
    let outcome = store
        .put(
            DocWriteOp {
                id: id.clone(),
                kind: DocumentKind::KbNote,
                media_type: DocumentMediaType::Markdown,
                body: body.clone(),
                meta: json!({ "category": category, "title": title }),
                expected: ExpectedRevision::New,
            },
            actor,
        )
        .await?;
    index_document(repo, &id, "kb_note", &body).await?;
    Ok(AddNoteResult {
        id,
        revision: outcome.record.revision,
        similar,
    })
}

pub async fn append_note<D: FoundryDb>(
    store: &DocumentStore<D>,
    repo: &Repo<D>,
    raw_id: &str,
    entry: &str,
    actor: Actor,
) -> Result<DocumentRecord, DocumentError> {
    let id = normalize_kb_id(raw_id)?;
    let existing = store
        .get(&id)
        .await?
        .ok_or_else(|| DocumentError::NotFound(id.clone()))?;
    let sep = if existing.body.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let body = format!("{}{sep}{}\n", existing.body, entry.trim_end());
    let outcome = store
        .put(
            DocWriteOp {
                id: id.clone(),
                kind: existing.kind,
                media_type: existing.media_type,
                body: body.clone(),
                meta: existing.meta,
                expected: ExpectedRevision::Exact(existing.revision),
            },
            actor,
        )
        .await?;
    let kind_str = if existing.kind == DocumentKind::KbIndex {
        "kb_index"
    } else {
        "kb_note"
    };
    index_document(repo, &id, kind_str, &body).await?;
    Ok(outcome.record)
}

pub fn remove_section(body: &str, heading: &str) -> Option<String> {
    let target = heading.trim().to_ascii_lowercase();
    if target.is_empty() {
        return None;
    }
    let lines: Vec<&str> = body.split('\n').collect();
    let headings = heading_lines(&lines);
    let pos = headings
        .iter()
        .position(|(_, name)| *name == target || name.starts_with(&target))?;
    let start = headings[pos].0;
    let end = headings.get(pos + 1).map_or(lines.len(), |(next, _)| *next);
    let mut out = Vec::with_capacity(lines.len());
    out.extend_from_slice(&lines[..start]);
    while out.last().is_some_and(|l| l.trim().is_empty()) && end < lines.len() {
        out.pop();
    }
    if !out.is_empty() && end < lines.len() {
        out.push("");
    }
    out.extend_from_slice(&lines[end..]);
    let mut result = out.join("\n");
    if body.ends_with('\n') && !result.ends_with('\n') && !result.is_empty() {
        result.push('\n');
    }
    Some(result)
}

pub async fn delete_note<D: FoundryDb>(
    store: &DocumentStore<D>,
    repo: &Repo<D>,
    raw_id: &str,
    expected: ExpectedRevision,
    reason: Option<&str>,
    actor: Actor,
) -> Result<DocumentRecord, DocumentError> {
    let id = normalize_kb_id(raw_id)?;
    let tomb = store.delete(&id, expected, actor.clone()).await?;
    remove_document_chunks(repo, &id).await?;
    repo.audit(
        actor,
        "kb.delete",
        &id,
        json!({ "reason": reason, "revision": tomb.revision }),
    )
    .await?;
    Ok(tomb)
}

pub async fn forget_section<D: FoundryDb>(
    store: &DocumentStore<D>,
    repo: &Repo<D>,
    raw_id: &str,
    heading: &str,
    expected: ExpectedRevision,
    reason: Option<&str>,
    actor: Actor,
) -> Result<(DocumentRecord, bool), DocumentError> {
    let id = normalize_kb_id(raw_id)?;
    let existing = store
        .get(&id)
        .await?
        .ok_or_else(|| DocumentError::NotFound(id.clone()))?;
    if let ExpectedRevision::Exact(rev) = expected
        && existing.revision != rev
    {
        return Err(DocumentError::Conflict {
            id,
            expected: ExpectedRevision::Exact(rev),
            current: Some(existing.revision),
        });
    }
    let Some(next_body) = remove_section(&existing.body, heading) else {
        return Ok((existing, false));
    };
    let outcome = store
        .put(
            DocWriteOp {
                id: id.clone(),
                kind: existing.kind,
                media_type: existing.media_type,
                body: next_body.clone(),
                meta: existing.meta,
                expected: ExpectedRevision::Exact(existing.revision),
            },
            actor.clone(),
        )
        .await?;
    let kind_str = super::search::kind_name(&outcome.record);
    index_document(repo, &id, &kind_str, &next_body).await?;
    repo.audit(
        actor,
        "kb.forget_section",
        &id,
        json!({ "section": heading, "reason": reason, "revision": outcome.record.revision }),
    )
    .await?;
    Ok((outcome.record, true))
}

pub async fn move_note<D: FoundryDb>(
    store: &DocumentStore<D>,
    repo: &Repo<D>,
    raw_from: &str,
    raw_to: &str,
    actor: Actor,
) -> Result<(DocumentRecord, Vec<String>), DocumentError> {
    let from = normalize_kb_id(raw_from)?;
    let to = normalize_kb_id(raw_to)?;
    let src = store
        .get(&from)
        .await?
        .ok_or_else(|| DocumentError::NotFound(from.clone()))?;
    let outcome = store
        .move_doc(
            &from,
            &to,
            ExpectedRevision::Exact(src.revision),
            ExpectedRevision::New,
            actor.clone(),
        )
        .await?;

    let mut updated_referrers = Vec::new();
    for doc in store.list_prefix("", false).await? {
        if doc.id == to {
            continue;
        }
        let rewritten = rewrite_links_on_move(&doc.body, &from, &to);
        if rewritten != doc.body {
            let kind_str = super::search::kind_name(&doc);
            let doc_id = doc.id.clone();
            store
                .put(
                    DocWriteOp {
                        id: doc_id.clone(),
                        kind: doc.kind,
                        media_type: doc.media_type,
                        body: rewritten.clone(),
                        meta: doc.meta,
                        expected: ExpectedRevision::Exact(doc.revision),
                    },
                    actor.clone(),
                )
                .await?;
            index_document(repo, &doc_id, &kind_str, &rewritten).await?;
            updated_referrers.push(doc_id);
        }
    }
    index_document(repo, &to, "kb_note", &outcome.record.body).await?;
    Ok((outcome.record, updated_referrers))
}

pub async fn lint_kb<D: FoundryDb>(
    store: &DocumentStore<D>,
) -> Result<Vec<KbLintProblem>, DocumentError> {
    let all_docs = store.list_prefix("", false).await?;
    let known: BTreeSet<String> = all_docs.iter().map(|d| d.id.clone()).collect();
    let mut problems = Vec::new();

    for doc in &all_docs {
        if !doc.id.starts_with("knowledgebase/") {
            continue;
        }
        let rel = doc.id.strip_prefix("knowledgebase/").unwrap_or(&doc.id);
        if !rel.contains('/') && rel != "README.md" {
            problems.push(KbLintProblem {
                id: doc.id.clone(),
                code: "missing-category".to_string(),
                message: "note lives at knowledgebase root without a category folder".to_string(),
            });
        }
        let fields = find_template_fields(&doc.body);
        if !fields.is_empty() {
            problems.push(KbLintProblem {
                id: doc.id.clone(),
                code: "unrendered-field".to_string(),
                message: format!("leftover template fields: {}", fields.join(", ")),
            });
        }
        let links = extract_links(&doc.id, &doc.body);
        for broken in find_broken_links(&known, &links) {
            problems.push(KbLintProblem {
                id: doc.id.clone(),
                code: "broken-link".to_string(),
                message: format!("broken link to {}", broken.to_doc),
            });
        }
    }
    Ok(problems)
}

pub async fn render_readme<D: FoundryDb>(
    store: &DocumentStore<D>,
) -> Result<String, DocumentError> {
    let notes = store.list_prefix("knowledgebase/", false).await?;
    let mut by_cat: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for doc in notes {
        let rel = doc.id.strip_prefix("knowledgebase/").unwrap_or(&doc.id);
        if rel == "README.md" || rel.ends_with("/README.md") {
            continue;
        }
        let category = rel
            .split_once('/')
            .map_or("uncategorized", |(c, _)| c)
            .to_string();
        let title = doc
            .body
            .lines()
            .find_map(|l| l.strip_prefix("# ").map(str::trim))
            .unwrap_or(rel)
            .to_string();
        by_cat
            .entry(category)
            .or_default()
            .push((rel.to_string(), title));
    }

    let mut out = vec!["# Knowledgebase".to_string(), String::new()];
    for (cat, items) in by_cat {
        out.push(format!("## {cat}"));
        out.push("| Note | Title |".to_string());
        out.push("|---|---|".to_string());
        for (rel, title) in items {
            out.push(format!("| [{rel}](./{rel}) | {title} |"));
        }
        out.push(String::new());
    }
    Ok(out.join("\n"))
}
