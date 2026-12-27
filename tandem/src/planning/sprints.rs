//! Sprint governance, RICE scoring, capacity checks, and lock/unlock rules ported from `sprints.py`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::specs::{
    check_slug, clean_line, is_phase_dir, list_phases, parse_phase, resolve_phase_dir,
};
use super::{DocOp, Documents, PlanningError, group_by_dir};
use crate::foundry::store::models::{DocumentKind, DocumentMediaType};

pub const VALID_STATUSES: &[&str] = &["open", "locked", "closed", "planned"];
pub const VALID_MOSCOW: &[&str] = &["Must Have", "Should Have", "Could Have", "Won't Have"];
pub const VALID_IMPACT: &[f64] = &[3.0, 2.0, 1.0, 0.5, 0.25];
pub const VALID_CONFIDENCE: &[f64] = &[1.0, 0.8, 0.5];
pub const DEFAULT_CAPACITY_DAYS: f64 = 10.0;
pub const MAX_MOSCOW_RANK: usize = 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhaseScope {
    pub phase: String,
    pub title: String,
    pub moscow: String,
    pub reach: f64,
    pub impact: f64,
    pub confidence: f64,
    pub effort: f64,
    pub rice_score: f64,
    pub spec_link: String,
    pub tasks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SprintModel {
    pub sprint: String,
    pub number: String,
    pub slug: String,
    pub title: String,
    pub status: String,
    pub start_date: String,
    pub end_date: String,
    pub capacity_days: f64,
    pub committed_effort: f64,
    pub phases: Vec<PhaseScope>,
    pub deliverables: Vec<String>,
    pub audit_log: Vec<String>,
    #[serde(skip)]
    pub custom_sections: BTreeMap<String, String>,
}

pub fn moscow_rank(moscow: &str) -> usize {
    VALID_MOSCOW
        .iter()
        .position(|m| *m == moscow)
        .unwrap_or(MAX_MOSCOW_RANK)
}

pub fn compute_rice(
    reach: f64,
    impact: f64,
    confidence: f64,
    effort: f64,
) -> Result<f64, PlanningError> {
    if !reach.is_finite() || reach <= 0.0 {
        return Err(PlanningError::Invalid(
            "reach must be a finite positive number".to_string(),
        ));
    }
    if !effort.is_finite() || effort <= 0.0 {
        return Err(PlanningError::Invalid(
            "effort must be a finite positive number".to_string(),
        ));
    }
    if !impact.is_finite() || !VALID_IMPACT.iter().any(|v| (*v - impact).abs() < 1e-9) {
        return Err(PlanningError::Invalid(format!(
            "impact must be one of {VALID_IMPACT:?}"
        )));
    }
    if !confidence.is_finite()
        || !VALID_CONFIDENCE
            .iter()
            .any(|v| (*v - confidence).abs() < 1e-9)
    {
        return Err(PlanningError::Invalid(format!(
            "confidence must be one of {VALID_CONFIDENCE:?}"
        )));
    }
    let raw = (reach * impact * confidence) / effort;
    Ok((raw * 100.0).round() / 100.0)
}

pub fn is_sprint_dir(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("s-") else {
        return false;
    };
    if rest.len() < 3 || !rest.bytes().take(3).all(|b| b.is_ascii_digit()) {
        return false;
    }
    if rest.len() == 3 {
        return true;
    }
    rest.as_bytes()[3] == b'-'
        && rest.len() > 4
        && rest[4..]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn sprint_number(name: &str) -> u32 {
    if is_sprint_dir(name) {
        name[2..5].parse().unwrap_or(0)
    } else {
        0
    }
}

pub fn parse_sprint_md(sprint_id: &str, content: &str, deliverables: Vec<String>) -> SprintModel {
    let mut title = sprint_id.to_string();
    let lines: Vec<&str> = content.lines().collect();
    if let Some(first) = lines.first()
        && first.starts_with("# Sprint ")
        && let Some((_, rest)) = first.split_once(':')
    {
        let trimmed = rest.trim();
        if !trimmed.is_empty() {
            title = trimmed.to_string();
        }
    }

    let number = if is_sprint_dir(sprint_id) {
        sprint_id[2..5].to_string()
    } else {
        "000".to_string()
    };
    let slug = if is_sprint_dir(sprint_id) && sprint_id.len() > 6 {
        sprint_id[6..].to_string()
    } else {
        String::new()
    };

    let mut status = "open".to_string();
    let mut start_date = String::new();
    let mut end_date = String::new();
    let mut capacity_days = DEFAULT_CAPACITY_DAYS;
    let mut declared_effort: Option<f64> = None;
    let mut audit_log = Vec::new();
    let mut phases = Vec::new();
    let mut custom_sections = BTreeMap::new();

    let mut in_audit = false;
    let mut in_scope = false;
    let mut current_custom: Option<(String, Vec<String>)> = None;

    const MANAGED: &[&str] = &[
        "metadata",
        "prioritized scope (moscow & rice)",
        "prioritized scope",
        "scope",
        "deliverables",
        "mandatory & auto-included items",
        "deferred backlog (won't have)",
        "lock & audit log",
        "audit log",
    ];

    for line in lines {
        let stripped = line.trim();
        if let Some(heading) = stripped.strip_prefix("## ") {
            if let Some((name, body)) = current_custom.take() {
                let text = body.join("\n").trim().to_string();
                if !text.is_empty() {
                    custom_sections.insert(name, text);
                }
            }
            let lower = heading.trim().to_ascii_lowercase();
            in_audit = matches!(lower.as_str(), "lock & audit log" | "audit log");
            in_scope = matches!(
                lower.as_str(),
                "prioritized scope (moscow & rice)" | "prioritized scope" | "scope"
            );
            if !MANAGED.contains(&lower.as_str()) {
                current_custom = Some((heading.trim().to_string(), Vec::new()));
            }
            continue;
        }
        if let Some((_, ref mut body)) = current_custom {
            body.push(line.to_string());
        }
        if in_audit {
            if let Some(item) = stripped.strip_prefix("- ") {
                audit_log.push(item.trim().to_string());
            }
            continue;
        }
        if in_scope {
            if stripped.starts_with('|')
                && !stripped.starts_with("|---")
                && !stripped.starts_with("| Phase")
            {
                let cols: Vec<&str> = stripped
                    .trim_matches('|')
                    .split('|')
                    .map(str::trim)
                    .collect();
                if cols.len() >= 8 {
                    let p_name = cols[0];
                    if p_name.is_empty()
                        || matches!(p_name, "None" | "-")
                        || p_name.starts_with('[')
                        || p_name.starts_with("{{")
                    {
                        continue;
                    }
                    let reach = cols[3].parse::<f64>().unwrap_or(10.0);
                    let impact = cols[4].parse::<f64>().unwrap_or(1.0);
                    let confidence = cols[5].parse::<f64>().unwrap_or(0.8);
                    let effort = cols[6].trim_end_matches('d').parse::<f64>().unwrap_or(1.0);
                    let rice_score = cols[7].parse::<f64>().unwrap_or(0.0);
                    let spec_link = cols
                        .get(8)
                        .map(|s| (*s).to_string())
                        .unwrap_or_else(|| format!("[{p_name}](../../specs/{p_name}/impl.md)"));
                    let tasks = cols
                        .get(9)
                        .map(|s| {
                            s.split(',')
                                .map(str::trim)
                                .filter(|t| !t.is_empty() && !matches!(*t, "-" | "all"))
                                .map(String::from)
                                .collect()
                        })
                        .unwrap_or_default();
                    phases.push(PhaseScope {
                        phase: p_name.to_string(),
                        title: cols[1].to_string(),
                        moscow: cols[2].to_string(),
                        reach,
                        impact,
                        confidence,
                        effort,
                        rice_score,
                        spec_link,
                        tasks,
                    });
                }
            }
            continue;
        }

        if let Some(val) = stripped.strip_prefix("- **Status**:") {
            status = val.trim().to_ascii_lowercase();
        } else if let Some(val) = stripped.strip_prefix("- **Start Date**:") {
            start_date = val.trim().to_string();
        } else if let Some(val) = stripped.strip_prefix("- **End Date**:") {
            end_date = val.trim().to_string();
        } else if let Some(val) = stripped.strip_prefix("- **AI-Assisted Capacity Limit**:") {
            let num = val
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches('d');
            capacity_days = num.parse::<f64>().unwrap_or(DEFAULT_CAPACITY_DAYS);
        } else if let Some(val) = stripped.strip_prefix("- **Committed Capacity**:") {
            let num = val
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches('d');
            declared_effort = num.parse::<f64>().ok();
        }
    }

    if let Some((name, body)) = current_custom {
        let text = body.join("\n").trim().to_string();
        if !text.is_empty() {
            custom_sections.insert(name, text);
        }
    }

    let committed_effort = if !phases.is_empty() {
        phases
            .iter()
            .filter(|p| p.moscow != "Won't Have")
            .map(|p| p.effort)
            .sum()
    } else {
        declared_effort.unwrap_or(0.0)
    };

    SprintModel {
        sprint: sprint_id.to_string(),
        number,
        slug,
        title,
        status,
        start_date,
        end_date,
        capacity_days,
        committed_effort,
        phases,
        deliverables,
        audit_log,
        custom_sections,
    }
}

pub fn render_sprint_markdown(model: &SprintModel) -> String {
    let overloaded = if model.committed_effort > model.capacity_days + 1e-9 {
        "Yes"
    } else {
        "No"
    };
    let mut out = vec![
        format!("# Sprint s-{}: {}", model.number, model.title),
        String::new(),
        "## Metadata".to_string(),
        format!("- **Sprint**: {}", model.sprint),
        format!("- **Status**: {}", model.status),
        format!("- **Start Date**: {}", model.start_date),
        format!("- **End Date**: {}", model.end_date),
        "- **Target Window**: 2 Weeks (14 Days)".to_string(),
        format!(
            "- **AI-Assisted Capacity Limit**: {:.1} Days",
            model.capacity_days
        ),
        format!(
            "- **Committed Capacity**: {:.1} Days",
            model.committed_effort
        ),
        format!("- **Total Phases**: {}", model.phases.len()),
        format!("- **Overloaded**: {overloaded}"),
        String::new(),
        "## Deliverables".to_string(),
        "- [Business Requirements Document (BRD)](./business-requirements-document.html)"
            .to_string(),
        "- [Functional Requirements Document (FRD)](./functional-requirements-document.html)"
            .to_string(),
        "- [Functional Specification Document (FSD)](./functional-specification-document.html)"
            .to_string(),
        String::new(),
    ];

    for (name, body) in &model.custom_sections {
        out.push(format!("## {name}"));
        out.push(body.clone());
        out.push(String::new());
    }

    out.push("## Prioritized Scope (MoSCoW & RICE)".to_string());
    out.push(String::new());
    out.push("| Phase | Title | MoSCoW | Reach | Impact | Confidence | Effort | RICE Score | Spec Link |".to_string());
    out.push("|---|---|---|---|---|---|---|---|---|".to_string());
    for p in &model.phases {
        out.push(format!(
            "| {} | {} | {} | {} | {} | {} | {}d | {:.2} | {} |",
            p.phase,
            p.title,
            p.moscow,
            p.reach,
            p.impact,
            p.confidence,
            p.effort,
            p.rice_score,
            p.spec_link
        ));
    }
    out.push(String::new());
    out.push("## Lock & Audit Log".to_string());
    for entry in &model.audit_log {
        out.push(format!("- {entry}"));
    }
    out.push(String::new());
    out.join("\n")
}

pub fn now_stamp() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub async fn list_sprints<D: Documents>(docs: &D) -> Result<Vec<SprintModel>, PlanningError> {
    let entries = docs.list_prefix("sprints/").await?;
    let dirs = group_by_dir(entries, "sprints");
    let mut sprints = Vec::new();
    for (dir, files) in dirs {
        if !is_sprint_dir(&dir) {
            continue;
        }
        let Some(body) = files.get("sprint.md") else {
            continue;
        };
        let deliverables: Vec<String> = files
            .keys()
            .filter(|f| f.ends_with(".html"))
            .cloned()
            .collect();
        sprints.push(parse_sprint_md(&dir, body, deliverables));
    }
    sprints.sort_by_key(|s| (sprint_number(&s.sprint), s.sprint.clone()));
    Ok(sprints)
}

pub async fn resolve_sprint<D: Documents>(
    docs: &D,
    arg: Option<&str>,
) -> Result<SprintModel, PlanningError> {
    let sprints = list_sprints(docs).await?;
    if let Some(raw) = arg {
        let trimmed = raw.trim();
        if let Some(exact) = sprints.iter().find(|s| s.sprint == trimmed) {
            return Ok(exact.clone());
        }
        let digits = trimmed.strip_prefix("s-").unwrap_or(trimmed);
        if !digits.is_empty() && digits.len() <= 3 && digits.bytes().all(|b| b.is_ascii_digit()) {
            let num: u32 = digits.parse().unwrap_or(0);
            if let Some(found) = sprints.iter().find(|s| sprint_number(&s.sprint) == num) {
                return Ok(found.clone());
            }
        }
        return Err(PlanningError::NotFound(format!("sprint not found: {raw}")));
    }
    sprints
        .into_iter()
        .find(|s| matches!(s.status.as_str(), "open" | "locked"))
        .ok_or_else(|| PlanningError::NotFound("no active open or locked sprint".to_string()))
}

pub async fn next_sprint_number<D: Documents>(docs: &D) -> Result<u32, PlanningError> {
    let sprints = list_sprints(docs).await?;
    let max_existing = sprints
        .iter()
        .map(|s| sprint_number(&s.sprint))
        .max()
        .unwrap_or(0);
    let max_deleted = docs
        .get("sprints/cleanup-log.md")
        .await?
        .map(|text| {
            text.lines()
                .filter_map(|line| {
                    let cols: Vec<&str> = line.split('|').map(str::trim).collect();
                    if cols.len() >= 4 && cols[2] == "sprint" && is_sprint_dir(cols[3]) {
                        Some(sprint_number(cols[3]))
                    } else {
                        None
                    }
                })
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0);
    Ok(max_existing.max(max_deleted) + 1)
}

pub async fn create_sprint<D: Documents>(
    docs: &D,
    slug: &str,
    title: &str,
    start_date: &str,
    end_date: &str,
    capacity_days: f64,
) -> Result<SprintModel, PlanningError> {
    create_sprint_with_status(
        docs,
        slug,
        title,
        start_date,
        end_date,
        capacity_days,
        "open",
    )
    .await
}

pub async fn create_sprint_with_status<D: Documents>(
    docs: &D,
    slug: &str,
    title: &str,
    start_date: &str,
    end_date: &str,
    capacity_days: f64,
    status: &str,
) -> Result<SprintModel, PlanningError> {
    check_slug(slug)?;
    let title = clean_line(title, "title", 120)?;
    if !VALID_STATUSES.contains(&status) {
        return Err(PlanningError::Invalid(format!(
            "invalid status {status:?}: choose one of {}",
            VALID_STATUSES.join(", ")
        )));
    }
    if !capacity_days.is_finite() || capacity_days <= 0.0 {
        return Err(PlanningError::Invalid(
            "capacity must be positive".to_string(),
        ));
    }
    let num = next_sprint_number(docs).await?;
    let sprint_id = format!("s-{num:03}-{slug}");
    let model = SprintModel {
        sprint: sprint_id.clone(),
        number: format!("{num:03}"),
        slug: slug.to_string(),
        title,
        status: status.to_string(),
        start_date: start_date.to_string(),
        end_date: end_date.to_string(),
        capacity_days,
        committed_effort: 0.0,
        phases: Vec::new(),
        deliverables: Vec::new(),
        audit_log: vec![format!(
            "{}: Sprint created with status {status}",
            now_stamp()
        )],
        custom_sections: BTreeMap::new(),
    };
    docs.apply(vec![DocOp::Put {
        id: format!("sprints/{sprint_id}/sprint.md"),
        kind: DocumentKind::Sprint,
        media_type: DocumentMediaType::Markdown,
        body: render_sprint_markdown(&model),
    }])
    .await?;
    Ok(model)
}

#[allow(clippy::too_many_arguments)]
pub async fn add_phase<D: Documents>(
    docs: &D,
    sprint_arg: Option<&str>,
    phase_arg: &str,
    moscow: &str,
    reach: f64,
    impact: f64,
    confidence: f64,
    effort: f64,
    hotfix: bool,
    reason: Option<&str>,
) -> Result<SprintModel, PlanningError> {
    if !VALID_MOSCOW.contains(&moscow) {
        return Err(PlanningError::Invalid(format!(
            "invalid MoSCoW priority {moscow:?}: choose one of {}",
            VALID_MOSCOW.join(", ")
        )));
    }
    let rice_score = compute_rice(reach, impact, confidence, effort)?;
    let mut model = resolve_sprint(docs, sprint_arg).await?;
    if model.status == "closed" {
        return Err(PlanningError::Refused(
            "cannot add phase to closed sprint".to_string(),
        ));
    }
    if model.status == "locked" && (!hotfix || reason.unwrap_or("").trim().is_empty()) {
        return Err(PlanningError::Refused(
            "sprint is locked; adding a phase requires --hotfix and non-empty --reason".to_string(),
        ));
    }
    let phase_dir = resolve_phase_dir(docs, phase_arg).await?;
    if model.phases.iter().any(|p| p.phase == phase_dir) {
        return Err(PlanningError::Invalid(format!(
            "phase {phase_dir} is already in {}",
            model.sprint
        )));
    }
    let entries = docs.list_prefix(&format!("specs/{phase_dir}/")).await?;
    let files = group_by_dir(entries, "specs")
        .remove(&phase_dir)
        .unwrap_or_default();
    let parsed = parse_phase(&phase_dir, &files);
    let title = parsed.title.unwrap_or_else(|| phase_dir.clone());
    model.phases.push(PhaseScope {
        phase: phase_dir.clone(),
        title,
        moscow: moscow.to_string(),
        reach,
        impact,
        confidence,
        effort,
        rice_score,
        spec_link: format!("[{phase_dir}](../../specs/{phase_dir}/impl.md)"),
        tasks: Vec::new(),
    });
    if moscow != "Won't Have" {
        model.committed_effort += effort;
    }
    let suffix = if hotfix {
        format!(" [HOTFIX: {}]", reason.unwrap_or("").trim())
    } else {
        String::new()
    };
    model.audit_log.push(format!(
        "{}: Added phase {phase_dir} ({moscow}, RICE: {rice_score:.2}){suffix}",
        now_stamp()
    ));
    docs.apply(vec![DocOp::Put {
        id: format!("sprints/{}/sprint.md", model.sprint),
        kind: DocumentKind::Sprint,
        media_type: DocumentMediaType::Markdown,
        body: render_sprint_markdown(&model),
    }])
    .await?;
    Ok(model)
}

pub async fn lock_sprint<D: Documents>(
    docs: &D,
    sprint_arg: Option<&str>,
    reason: Option<&str>,
) -> Result<SprintModel, PlanningError> {
    let mut model = resolve_sprint(docs, sprint_arg).await?;
    if model.status == "closed" {
        return Err(PlanningError::Refused(
            "cannot lock closed sprint".to_string(),
        ));
    }
    if model.status == "locked" {
        return Ok(model);
    }
    let reason = reason.unwrap_or("Sprint scope locked").trim();
    model.status = "locked".to_string();
    model
        .audit_log
        .push(format!("{}: Locked. Reason: {reason}", now_stamp()));
    docs.apply(vec![DocOp::Put {
        id: format!("sprints/{}/sprint.md", model.sprint),
        kind: DocumentKind::Sprint,
        media_type: DocumentMediaType::Markdown,
        body: render_sprint_markdown(&model),
    }])
    .await?;
    Ok(model)
}

pub async fn unlock_sprint<D: Documents>(
    docs: &D,
    sprint_arg: Option<&str>,
    confirm: bool,
    reason: &str,
) -> Result<SprintModel, PlanningError> {
    let mut model = resolve_sprint(docs, sprint_arg).await?;
    if model.status != "locked" {
        return Err(PlanningError::Refused(format!(
            "sprint is {}, not locked",
            model.status
        )));
    }
    if !confirm {
        return Err(PlanningError::Refused(
            "unlocking a sprint requires explicit --confirm".to_string(),
        ));
    }
    if reason.trim().is_empty() {
        return Err(PlanningError::Refused(
            "unlocking a sprint requires non-empty --reason".to_string(),
        ));
    }
    model.status = "open".to_string();
    model.audit_log.push(format!(
        "{}: Unlocked scope. Reason: {}",
        now_stamp(),
        reason.trim()
    ));
    docs.apply(vec![DocOp::Put {
        id: format!("sprints/{}/sprint.md", model.sprint),
        kind: DocumentKind::Sprint,
        media_type: DocumentMediaType::Markdown,
        body: render_sprint_markdown(&model),
    }])
    .await?;
    Ok(model)
}

pub async fn sprint_status<D: Documents>(
    docs: &D,
    sprint_arg: Option<&str>,
) -> Result<Value, PlanningError> {
    let model = resolve_sprint(docs, sprint_arg).await?;
    let mut remaining: BTreeMap<String, Vec<Value>> = VALID_MOSCOW
        .iter()
        .map(|m| ((*m).to_string(), Vec::new()))
        .collect();
    let mut total_remaining = 0usize;
    for scope in &model.phases {
        let entries = docs.list_prefix(&format!("specs/{}/", scope.phase)).await?;
        let files = group_by_dir(entries, "specs")
            .remove(&scope.phase)
            .unwrap_or_default();
        let phase = parse_phase(&scope.phase, &files);
        for task in phase.tasks {
            if task.status != "Done" {
                total_remaining += 1;
                remaining
                    .entry(scope.moscow.clone())
                    .or_default()
                    .push(json!({
                        "phase": scope.phase,
                        "task": task.id,
                        "title": task.title,
                        "moscow": scope.moscow,
                        "rice": scope.rice_score,
                        "status": task.status,
                    }));
            }
        }
    }
    Ok(json!({
        "sprint": model.sprint,
        "status": model.status,
        "remaining_by_moscow": remaining,
        "total_remaining_tasks": total_remaining,
    }))
}

pub async fn next_work<D: Documents>(
    docs: &D,
    sprint_arg: Option<&str>,
    claimed: &BTreeSet<(String, String)>,
) -> Result<Value, PlanningError> {
    let model = resolve_sprint(docs, sprint_arg).await?;
    let mut candidates = Vec::new();
    for scope in &model.phases {
        if scope.moscow == "Won't Have" {
            continue;
        }
        let entries = docs.list_prefix(&format!("specs/{}/", scope.phase)).await?;
        let files = group_by_dir(entries, "specs")
            .remove(&scope.phase)
            .unwrap_or_default();
        let phase = parse_phase(&scope.phase, &files);
        let done_ids: BTreeSet<String> = phase
            .tasks
            .iter()
            .filter(|t| t.status == "Done")
            .map(|t| t.id.clone())
            .collect();
        for task in phase.tasks {
            if task.status == "Done" || claimed.contains(&(scope.phase.clone(), task.id.clone())) {
                continue;
            }
            if task.depends_on.iter().any(|d| !done_ids.contains(d)) {
                continue;
            }
            candidates.push((
                moscow_rank(&scope.moscow),
                -scope.rice_score,
                scope.phase.clone(),
                task,
            ));
        }
    }
    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.id.cmp(&b.3.id))
    });
    if let Some((_, _, phase, task)) = candidates.first() {
        let parallel: Vec<Value> = candidates
            .iter()
            .skip(1)
            .map(|(_, _, p, t)| json!({ "phase": p, "task": t.id, "title": t.title }))
            .collect();
        return Ok(json!({
            "sprint": model.sprint,
            "next_phase": phase,
            "next_task": task.id,
            "task": task,
            "parallel_candidates": parallel,
        }));
    }
    Ok(json!({ "sprint": model.sprint, "next_phase": Value::Null, "next_task": Value::Null }))
}

pub async fn backlog<D: Documents>(docs: &D) -> Result<Value, PlanningError> {
    let sprints = list_sprints(docs).await?;
    let mut assigned = BTreeSet::new();
    for sprint in &sprints {
        for p in &sprint.phases {
            assigned.insert(p.phase.clone());
        }
    }
    let phases = list_phases(docs).await?;
    let unassigned: Vec<_> = phases
        .into_iter()
        .filter(|p| !p.archived && is_phase_dir(&p.dir) && !assigned.contains(&p.dir))
        .collect();
    Ok(json!({ "unassigned_phases": unassigned }))
}

#[derive(Debug, Default, Clone)]
pub struct SprintUpdate {
    pub title: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub capacity_days: Option<f64>,
    pub status: Option<String>,
    pub remove_phase: Option<String>,
    pub reason: Option<String>,
}

pub async fn update_sprint<D: Documents>(
    docs: &D,
    sprint_arg: Option<&str>,
    update: SprintUpdate,
) -> Result<SprintModel, PlanningError> {
    let mut model = resolve_sprint(docs, sprint_arg).await?;
    let mut changes = Vec::new();
    if let Some(title) = update.title {
        let cleaned = clean_line(&title, "title", 120)?;
        if model.title != cleaned {
            model.title = cleaned;
            changes.push("title".to_string());
        }
    }
    if let Some(start) = update.start_date {
        model.start_date = clean_line(&start, "start_date", 32)?;
        changes.push("start_date".to_string());
    }
    if let Some(end) = update.end_date {
        model.end_date = clean_line(&end, "end_date", 32)?;
        changes.push("end_date".to_string());
    }
    if let Some(cap) = update.capacity_days {
        if !cap.is_finite() || cap <= 0.0 {
            return Err(PlanningError::Invalid(
                "capacity must be positive".to_string(),
            ));
        }
        model.capacity_days = cap;
        changes.push(format!("capacity={cap:.1}"));
    }
    if let Some(status) = update.status {
        if !VALID_STATUSES.contains(&status.as_str()) {
            return Err(PlanningError::Invalid(format!(
                "invalid status {status:?}: choose one of {}",
                VALID_STATUSES.join(", ")
            )));
        }
        model.status = status.clone();
        changes.push(format!("status={status}"));
    }
    if let Some(phase_arg) = update.remove_phase {
        let phase_dir = resolve_phase_dir(docs, &phase_arg)
            .await
            .unwrap_or(phase_arg);
        let before = model.phases.len();
        model.phases.retain(|p| p.phase != phase_dir);
        if model.phases.len() == before {
            return Err(PlanningError::NotFound(format!(
                "phase {phase_dir} is not in sprint {}",
                model.sprint
            )));
        }
        model.committed_effort = model
            .phases
            .iter()
            .filter(|p| p.moscow != "Won't Have")
            .map(|p| p.effort)
            .sum();
        changes.push(format!("removed_phase={phase_dir}"));
    }
    if changes.is_empty() {
        return Ok(model);
    }
    let note = update
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    model.audit_log.push(format!(
        "{}: Updated sprint [{}]{note}",
        now_stamp(),
        changes.join(", ")
    ));
    docs.apply(vec![DocOp::Put {
        id: format!("sprints/{}/sprint.md", model.sprint),
        kind: DocumentKind::Sprint,
        media_type: DocumentMediaType::Markdown,
        body: render_sprint_markdown(&model),
    }])
    .await?;
    Ok(model)
}

pub async fn delete_sprint<D: Documents>(
    docs: &D,
    sprint_arg: &str,
) -> Result<(String, Vec<String>), PlanningError> {
    let model = resolve_sprint(docs, Some(sprint_arg)).await?;
    if model.status == "locked" {
        return Err(PlanningError::Refused(format!(
            "cannot delete locked sprint {}; unlock it first",
            model.sprint
        )));
    }
    let entries = docs
        .list_prefix(&format!("sprints/{}/", model.sprint))
        .await?;
    if entries.is_empty() {
        return Err(PlanningError::NotFound(format!(
            "sprint not found: {}",
            model.sprint
        )));
    }
    let deleted: Vec<String> = entries.iter().map(|(id, _)| id.clone()).collect();
    let ops = deleted
        .iter()
        .map(|id| DocOp::Delete { id: id.clone() })
        .collect();
    docs.apply(ops).await?;
    Ok((model.sprint, deleted))
}

pub async fn lint_sprint<D: Documents>(
    docs: &D,
    sprint_arg: Option<&str>,
) -> Result<Value, PlanningError> {
    let model = resolve_sprint(docs, sprint_arg).await?;
    let mut problems = Vec::new();
    if !VALID_STATUSES.contains(&model.status.as_str()) {
        problems.push(format!("invalid status {:?}", model.status));
    }
    if model.committed_effort > model.capacity_days + 1e-9 {
        problems.push(format!(
            "committed effort ({:.1}d) exceeds capacity ({:.1}d)",
            model.committed_effort, model.capacity_days
        ));
    }
    Ok(json!({
        "sprint": model.sprint,
        "ok": problems.is_empty(),
        "problems": problems,
    }))
}
