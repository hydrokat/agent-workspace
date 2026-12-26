//! Sprint HTML document rendering, XSS escaping/linting, closing, and backup-gated cleanup.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::sprints::{SprintModel, now_stamp, render_sprint_markdown, resolve_sprint};
use super::{DocOp, Documents, PlanningError};
use crate::foundry::store::backup::load_and_verify_bundle;
use crate::foundry::store::models::{DocumentKind, DocumentMediaType};

pub const BRD_TEMPLATE: &str = include_str!(
    "../../../templates/skills/pm-new-sprint/assets/business-requirements-document.html"
);
pub const FRD_TEMPLATE: &str = include_str!(
    "../../../templates/skills/pm-new-sprint/assets/functional-requirements-document.html"
);
pub const FSD_TEMPLATE: &str = include_str!(
    "../../../templates/skills/pm-new-sprint/assets/functional-specification-document.html"
);
pub const MINUTES_TEMPLATE: &str =
    include_str!("../../../templates/skills/pm-new-sprint/assets/minutes-of-the-meeting.html");
pub const RETRO_TEMPLATE: &str =
    include_str!("../../../templates/skills/pm-new-sprint/assets/sprint-retrospective.html");

pub const ALL_HTML_DOCS: &[(&str, &str)] = &[
    ("business-requirements-document.html", BRD_TEMPLATE),
    ("functional-requirements-document.html", FRD_TEMPLATE),
    ("functional-specification-document.html", FSD_TEMPLATE),
    ("minutes-of-the-meeting.html", MINUTES_TEMPLATE),
    ("sprint-retrospective.html", RETRO_TEMPLATE),
];

pub fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn render_sprint_html(
    doc_name: &str,
    model: &SprintModel,
    extra: &BTreeMap<&str, &str>,
) -> Result<String, PlanningError> {
    let template = ALL_HTML_DOCS
        .iter()
        .find(|(name, _)| *name == doc_name)
        .map(|(_, tpl)| *tpl)
        .ok_or_else(|| PlanningError::Invalid(format!("unknown sprint HTML doc {doc_name:?}")))?;

    let mut html = template.to_string();
    let title = escape_html(&model.title);
    let sprint_id = escape_html(&model.sprint);
    let status = escape_html(&model.status);
    let start = escape_html(&model.start_date);
    let end = escape_html(&model.end_date);

    let pairs = [
        ("{{title}}", title.as_str()),
        ("{{sprint_id}}", sprint_id.as_str()),
        ("{{sprint}}", sprint_id.as_str()),
        ("{{status}}", status.as_str()),
        ("{{start_date}}", start.as_str()),
        ("{{end_date}}", end.as_str()),
    ];
    for (token, val) in pairs {
        html = html.replace(token, val);
    }
    for (key, val) in extra {
        html = html.replace(&format!("{{{{{key}}}}}"), &escape_html(val));
    }
    Ok(html)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlProblem {
    pub file: String,
    pub code: String,
    pub message: String,
}

pub fn html_problems(name: &str, text: &str) -> Vec<HtmlProblem> {
    let lower = text.to_ascii_lowercase();
    let mut problems = Vec::new();
    let mut push = |code: &str, message: &str| {
        problems.push(HtmlProblem {
            file: name.to_string(),
            code: code.to_string(),
            message: message.to_string(),
        });
    };
    if lower.contains("<script") {
        push("script-tag", "contains <script> tag");
    }
    if lower.contains("javascript:") {
        push("javascript-url", "contains javascript: URL");
    }
    for needle in [
        "onerror=",
        "onload=",
        "onclick=",
        "onmouseover=",
        "onfocus=",
    ] {
        if lower.contains(needle) {
            push("event-handler", "contains inline event handler attribute");
            break;
        }
    }
    if (lower.contains("href=\"http://")
        || lower.contains("href=\"https://")
        || lower.contains("src=\"http://")
        || lower.contains("src=\"https://"))
        && (lower.contains("<link") || lower.contains("<script"))
    {
        push("external-resource", "references external HTTP(S) resource");
    }
    problems
}

pub async fn close_sprint<D: Documents>(
    docs: &D,
    sprint_arg: Option<&str>,
    carry_over: bool,
) -> Result<Value, PlanningError> {
    let mut model = resolve_sprint(docs, sprint_arg).await?;
    if model.status == "closed" {
        return Err(PlanningError::Refused(format!(
            "sprint {} is already closed",
            model.sprint
        )));
    }
    let note = if carry_over {
        "Closed sprint (with carry-over)"
    } else {
        "Closed sprint"
    };
    model.status = "closed".to_string();
    model.audit_log.push(format!("{}: {note}", now_stamp()));
    docs.apply(vec![DocOp::Put {
        id: format!("sprints/{}/sprint.md", model.sprint),
        kind: DocumentKind::Sprint,
        media_type: DocumentMediaType::Markdown,
        body: render_sprint_markdown(&model),
    }])
    .await?;
    Ok(json!({
        "sprint": model.sprint,
        "status": model.status,
        "carry_over": carry_over,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupPlan {
    pub sprint: String,
    pub documents: Vec<String>,
    pub phases: Vec<String>,
}

pub async fn plan_sprint_cleanup<D: Documents>(
    docs: &D,
    sprint_arg: &str,
) -> Result<CleanupPlan, PlanningError> {
    let model = resolve_sprint(docs, Some(sprint_arg)).await?;
    if model.status != "closed" {
        return Err(PlanningError::Refused(format!(
            "cannot clean up {} while status is {:?}; close it first",
            model.sprint, model.status
        )));
    }
    let sprint_entries = docs
        .list_prefix(&format!("sprints/{}/", model.sprint))
        .await?;
    let mut documents: Vec<String> = sprint_entries.into_iter().map(|(id, _)| id).collect();
    let mut phases = Vec::new();
    for p in &model.phases {
        let phase_entries = docs.list_prefix(&format!("specs/{}/", p.phase)).await?;
        if !phase_entries.is_empty() {
            phases.push(p.phase.clone());
            documents.extend(phase_entries.into_iter().map(|(id, _)| id));
        }
    }
    Ok(CleanupPlan {
        sprint: model.sprint,
        documents,
        phases,
    })
}

pub async fn apply_sprint_cleanup<D: Documents>(
    docs: &D,
    plan: &CleanupPlan,
    backup_path: &Path,
) -> Result<Value, PlanningError> {
    let bundle = load_and_verify_bundle(backup_path)
        .map_err(|e| PlanningError::Refused(format!("cleanup requires a verified backup: {e}")))?;

    let mut ops: Vec<DocOp> = plan
        .documents
        .iter()
        .map(|id| DocOp::Delete { id: id.clone() })
        .collect();

    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let existing_log = docs
        .get("sprints/cleanup-log.md")
        .await?
        .unwrap_or_else(|| {
            "# Cleanup Log\n\n| Date | Kind | Name | Backup |\n|---|---|---|---|\n".to_string()
        });
    let mut log = existing_log.trim_end().to_string();
    log.push('\n');
    let backup_name = backup_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("backup.json");
    log.push_str(&format!(
        "| {date} | sprint | {} | {backup_name} ({}) |\n",
        plan.sprint,
        &bundle.payload_sha256[..12]
    ));
    for phase in &plan.phases {
        log.push_str(&format!(
            "| {date} | phase | {phase} | {backup_name} ({}) |\n",
            &bundle.payload_sha256[..12]
        ));
    }
    ops.push(DocOp::Put {
        id: "sprints/cleanup-log.md".to_string(),
        kind: DocumentKind::Other,
        media_type: DocumentMediaType::Markdown,
        body: log,
    });
    docs.apply(ops).await?;

    Ok(json!({
        "sprint": plan.sprint,
        "deleted_documents": plan.documents.len(),
        "deleted_phases": plan.phases,
        "backup": backup_path.display().to_string(),
    }))
}
