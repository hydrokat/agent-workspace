//! Spec phase & task rules ported from `templates/skills/spec-planner/scripts/specs.py`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::markdown::{
    Checklist, STATUSES, bullet_field, checkbox, checklist, clean_excerpt, excerpt, has_section,
    list_items, parse_depends, parse_paths, parse_status_label, replace_status_section,
    resolve_status, section, split_sections, update_impl_status,
};
use super::templates::{
    DELIVERY_TASK_TEMPLATE, FRESH_START_TASK_TEMPLATE, IMPL_TEMPLATE, TASK_TEMPLATE,
    asset_placeholders, fill, find_template_fields, metadata_blocks, strip_code,
};
use super::{DocOp, Documents, PlanningError, group_by_dir};
use crate::foundry::store::models::{DocumentKind, DocumentMediaType};

pub const MAX_TITLE: usize = 120;
pub const MAX_PATH_TEXT: usize = 300;
pub const MAX_PATHS: usize = 50;
pub const DELIVERY: &str = "Delivery";
pub const DELIVERY_TITLE: &str = "Delivery: Commit, PR, Review, CI, Merge";
pub const FRESH_START: &str = "Fresh Start";
pub const FRESH_START_TITLE: &str = "Fresh Start: Clean, Rebuild, Test";
pub const TYPES: &[&str] = &["New Feature", "Enhancement", "Bug Fix"];

const IMPL_SECTIONS: &[&str] = &[
    "branch strategy",
    "repository scope",
    "code structure diagram",
    "timeline",
    "tasks",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: Option<String>,
    #[serde(rename = "type")]
    pub task_type: Option<String>,
    pub status: String,
    pub status_source: String,
    pub in_impl_checked: Option<bool>,
    pub timeline_status: Option<String>,
    pub description: Option<String>,
    pub rationale: Option<String>,
    pub objectives: Option<Checklist>,
    pub testing: Option<Checklist>,
    pub security: Option<Checklist>,
    pub affected_paths: Option<Vec<String>>,
    pub depends_on: Vec<String>,
    pub external_gates: Vec<String>,
    pub file: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phase {
    pub dir: String,
    pub path: String,
    pub legacy: bool,
    pub number: u32,
    pub title: Option<String>,
    pub scope_type: Option<String>,
    pub primary_repo: Option<String>,
    pub branches: Option<BTreeMap<String, Option<String>>>,
    pub objectives: Option<Vec<String>>,
    pub architecture: Option<String>,
    pub threat_model: Option<String>,
    pub counts: BTreeMap<String, usize>,
    pub tasks: Vec<Task>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseSummary {
    pub dir: String,
    pub path: String,
    pub legacy: bool,
    pub number: u32,
    pub title: Option<String>,
    pub scope_type: Option<String>,
    pub counts: BTreeMap<String, usize>,
    pub total: usize,
    pub next_task: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintProblem {
    pub file: String,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintReport {
    pub phase: String,
    pub ok: bool,
    pub problems: Vec<LintProblem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedPhase {
    pub dir: String,
    pub number: u32,
    pub title: String,
    pub tasks: Vec<(String, String)>,
}

pub fn check_slug(slug: &str) -> Result<(), PlanningError> {
    let ok = !slug.is_empty()
        && slug.len() <= 48
        && (slug.as_bytes()[0].is_ascii_lowercase() || slug.as_bytes()[0].is_ascii_digit())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        return Ok(());
    }
    Err(PlanningError::Invalid(format!(
        "invalid repo slug {slug:?}: lowercase letters, digits, and '-' only"
    )))
}

pub fn check_branch(value: &str, label: &str) -> Result<String, PlanningError> {
    let trimmed = value.trim();
    let ok = !trimmed.is_empty()
        && trimmed.len() <= 100
        && !trimmed.contains("..")
        && (trimmed.as_bytes()[0].is_ascii_alphanumeric() || trimmed.as_bytes()[0] == b'_')
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'));
    if ok {
        return Ok(trimmed.to_string());
    }
    Err(PlanningError::Invalid(format!(
        "invalid {label}: {value:?}"
    )))
}

pub fn clean_line(value: &str, label: &str, limit: usize) -> Result<String, PlanningError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > limit {
        return Err(PlanningError::Invalid(format!(
            "{label} must be 1 to {limit} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(PlanningError::Invalid(format!(
            "{label} must not contain control characters or newlines"
        )));
    }
    Ok(trimmed.to_string())
}

pub fn is_legacy_phase_dir(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("phase-") else {
        return false;
    };
    if rest.len() < 3 || !rest.bytes().take(3).all(|b| b.is_ascii_digit()) {
        return false;
    }
    let tail = &rest[3..];
    tail.is_empty()
        || (tail.starts_with('-')
            && tail[1..]
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

pub fn is_phase_dir(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("p-") else {
        return false;
    };
    if rest.len() < 5 || !rest.bytes().take(3).all(|b| b.is_ascii_digit()) {
        return false;
    }
    rest.as_bytes()[3] == b'-'
        && rest[4..]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn phase_number(name: &str) -> u32 {
    if is_phase_dir(name) {
        return name[2..5].parse().unwrap_or(0);
    }
    if is_legacy_phase_dir(name) {
        return name[6..9].parse().unwrap_or(0);
    }
    0
}

fn task_file_id(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".md")?;
    let rest = stem
        .strip_prefix("t-")
        .or_else(|| stem.strip_prefix("task-"))?;
    if rest.len() == 3 && rest.bytes().all(|b| b.is_ascii_digit()) {
        Some(stem.to_string())
    } else {
        None
    }
}

fn normalize_title(value: Option<&str>) -> String {
    let mut s = value.unwrap_or("").trim().to_ascii_lowercase();
    s = s.replace(['—', '–'], "-");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_impl_lists(lines: Option<&[String]>) -> BTreeMap<String, (bool, String, Option<String>)> {
    let mut entries = BTreeMap::new();
    for line in lines.unwrap_or(&[]) {
        let Some((checked, rest)) = checkbox(line) else {
            continue;
        };
        let Some((id_raw, title_raw)) = rest.split_once(':') else {
            continue;
        };
        let id = id_raw.trim();
        let valid_id = id
            .strip_prefix("t-")
            .or_else(|| id.strip_prefix("task-"))
            .is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()));
        if !valid_id {
            continue;
        }
        let title_trimmed = title_raw.trim();
        let (task_type, title) = if let Some(after) = title_trimmed.strip_prefix('[')
            && let Some((tag, rest_title)) = after.split_once(']')
        {
            let matched = TYPES
                .iter()
                .find(|t| tag.trim().eq_ignore_ascii_case(t))
                .map(|t| (*t).to_string());
            (matched, rest_title.trim().to_string())
        } else {
            (None, title_trimmed.to_string())
        };
        let task_type = if title.to_ascii_lowercase().starts_with("delivery") {
            Some(DELIVERY.to_string())
        } else {
            task_type
        };
        entries.insert(id.to_string(), (checked, title, task_type));
    }
    entries
}

fn parse_timeline(lines: Option<&[String]>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in lines.unwrap_or(&[]) {
        let Some(rest) = line.trim_start().strip_prefix("- **") else {
            continue;
        };
        let Some((id, body)) = rest.split_once("**:") else {
            continue;
        };
        let trimmed = body.trim();
        if let Some(open) = trimmed.rfind('(')
            && trimmed.ends_with(')')
        {
            let label = &trimmed[open + 1..trimmed.len() - 1];
            if let Some(status) = parse_status_label(label) {
                out.insert(id.trim().to_string(), status.to_string());
            }
        }
    }
    out
}

pub fn parse_task(
    task_id: &str,
    file_name: Option<&str>,
    phase_dir: &str,
    text: Option<&str>,
    impl_entry: Option<&(bool, String, Option<String>)>,
    timeline: Option<&str>,
) -> Task {
    let mut warnings = Vec::new();
    if text.is_none() {
        warnings.push(format!("{task_id}: listed in impl.md but has no task file"));
    }
    let mut title = impl_entry.map(|(_, t, _)| t.clone());
    let sections = if let Some(text) = text {
        let (file_title, sections) = split_sections(text);
        if let Some(ft) = file_title
            && let Some((_, rest)) = ft.split_once(':')
        {
            let prefix = ft[..ft.len() - rest.len() - 1].trim().to_ascii_lowercase();
            if prefix == task_id.to_ascii_lowercase() {
                title = Some(rest.trim().to_string());
            }
        }
        sections
    } else {
        BTreeMap::new()
    };

    let classification = section(&sections, &["requirement classification"]);
    let raw_type = bullet_field(classification, "Type");
    let mut task_type = TYPES
        .iter()
        .find(|t| {
            raw_type
                .as_deref()
                .is_some_and(|rt| rt.to_ascii_lowercase().contains(&t.to_ascii_lowercase()))
        })
        .map(|t| (*t).to_string());
    if title
        .as_deref()
        .is_some_and(|t| t.to_ascii_lowercase().starts_with("delivery"))
    {
        task_type = Some(DELIVERY.to_string());
    } else if title
        .as_deref()
        .is_some_and(|t| t.to_ascii_lowercase().starts_with("fresh start:"))
    {
        task_type = Some(FRESH_START.to_string());
    } else if task_type.is_none()
        && let Some((_, _, Some(entry_type))) = impl_entry
    {
        task_type = Some(entry_type.clone());
    }
    if task_type.is_none() && text.is_some() {
        warnings.push("no Requirement Classification type".to_string());
    }

    let objectives = checklist(section(&sections, &["objectives"]));
    let testing = checklist(section(&sections, &["testing", "test results", "tests"]));
    let security = checklist(section(&sections, &["security"]));
    if text.is_some() {
        if objectives.is_none() {
            warnings.push("no Objectives checklist".to_string());
        }
        if testing.is_none() && task_type.as_deref() != Some(DELIVERY) {
            warnings.push("no Testing checklist".to_string());
        }
        if security.is_none() && task_type.as_deref() != Some(DELIVERY) {
            warnings.push("no Security checklist".to_string());
        }
    }

    let (status, source) = resolve_status(
        section(&sections, &["status"]),
        timeline,
        text.unwrap_or(""),
        objectives.as_ref(),
    );
    let affected_paths = parse_paths(section(&sections, &["affected paths"]));
    let (depends_on, external_gates) = parse_depends(section(&sections, &["depends on"]));

    Task {
        id: task_id.to_string(),
        title,
        task_type,
        status: status.to_string(),
        status_source: source.to_string(),
        in_impl_checked: impl_entry.map(|(checked, _, _)| *checked),
        timeline_status: timeline.map(String::from),
        description: excerpt(section(&sections, &["description"]), 800),
        rationale: bullet_field(classification, "Rationale"),
        objectives,
        testing,
        security,
        affected_paths,
        depends_on,
        external_gates,
        file: file_name.map(|f| format!("specs/{phase_dir}/{f}")),
        warnings,
    }
}

pub fn parse_phase(dir: &str, files: &BTreeMap<String, String>) -> Phase {
    let mut warnings = Vec::new();
    let legacy = is_legacy_phase_dir(dir);
    let number = phase_number(dir);
    let impl_text = files.get("impl.md").map(String::as_str);
    if impl_text.is_none() {
        warnings.push("impl.md missing".to_string());
    }
    let (title, sections) = if let Some(text) = impl_text {
        let (raw_title, sections) = split_sections(text);
        let title = raw_title
            .map(|t| {
                t.strip_prefix("Implementation Plan:")
                    .unwrap_or(&t)
                    .trim()
                    .to_string()
            })
            .filter(|t| !t.is_empty());
        if title.is_none() {
            warnings.push("impl.md: missing '# Implementation Plan: <name>' heading".to_string());
        }
        (title, sections)
    } else {
        (None, BTreeMap::new())
    };

    let entries = parse_impl_lists(section(&sections, &["tasks"]));
    let timeline = parse_timeline(section(&sections, &["timeline"]));
    let mut task_files: BTreeMap<String, (&str, &str)> = BTreeMap::new();
    for (fname, content) in files {
        if let Some(tid) = task_file_id(fname) {
            task_files.insert(tid, (fname.as_str(), content.as_str()));
        }
    }
    for tid in task_files.keys() {
        if !entries.is_empty() && !entries.contains_key(tid) {
            warnings.push(format!("{tid}: task file not listed in impl.md Tasks"));
        }
    }
    let mut all_ids: BTreeSet<String> = entries.keys().cloned().collect();
    all_ids.extend(task_files.keys().cloned());

    let tasks: Vec<Task> = all_ids
        .into_iter()
        .map(|tid| {
            let file_pair = task_files.get(&tid).copied();
            parse_task(
                &tid,
                file_pair.map(|(f, _)| f),
                dir,
                file_pair.map(|(_, c)| c),
                entries.get(&tid),
                timeline.get(&tid).map(String::as_str),
            )
        })
        .collect();
    if tasks.is_empty() {
        warnings.push("phase has no tasks".to_string());
    }

    let mut counts: BTreeMap<String, usize> =
        STATUSES.iter().map(|s| ((*s).to_string(), 0)).collect();
    for task in &tasks {
        *counts.entry(task.status.clone()).or_default() += 1;
    }

    let branch_lines = section(&sections, &["branch strategy"]);
    let branches = branch_lines.map(|lines| {
        let mut map = BTreeMap::new();
        map.insert(
            "working".to_string(),
            bullet_field(Some(lines), "Working Branch"),
        );
        map.insert(
            "target".to_string(),
            bullet_field(Some(lines), "Merge Target"),
        );
        map.insert(
            "pattern".to_string(),
            bullet_field(Some(lines), "Observed Branch Pattern"),
        );
        map.insert(
            "source".to_string(),
            bullet_field(Some(lines), "Branch Pattern Source"),
        );
        map
    });
    if branches.is_none() && impl_text.is_some() {
        warnings.push("impl.md: no Branch Strategy section".to_string());
    }
    let scope = section(&sections, &["repository scope"]);
    if scope.is_none() && impl_text.is_some() {
        warnings.push("impl.md: no Repository Scope section".to_string());
    }
    let objective_lines = section(&sections, &["phase objectives", "objectives"]);
    let items = list_items(objective_lines);
    let objectives = if !items.is_empty() {
        Some(items)
    } else {
        excerpt(objective_lines, 600).map(|s| vec![s])
    };

    Phase {
        dir: dir.to_string(),
        path: format!("specs/{dir}"),
        legacy,
        number,
        title,
        scope_type: bullet_field(scope, "Scope Type"),
        primary_repo: bullet_field(scope, "Primary Repository"),
        branches,
        objectives,
        architecture: excerpt(section(&sections, &["architecture"]), 1200),
        threat_model: clean_excerpt(section(&sections, &["threat model", "stride"]), 1200),
        counts,
        tasks,
        warnings,
    }
}

pub fn summarize(phase: &Phase) -> PhaseSummary {
    let next_task = phase
        .tasks
        .iter()
        .find(|t| t.status != "Done")
        .map(|t| t.id.clone());
    PhaseSummary {
        dir: phase.dir.clone(),
        path: phase.path.clone(),
        legacy: phase.legacy,
        number: phase.number,
        title: phase.title.clone(),
        scope_type: phase.scope_type.clone(),
        counts: phase.counts.clone(),
        total: phase.tasks.len(),
        next_task,
        archived: false,
    }
}

pub fn parse_archive(completed_md: &str) -> Vec<ArchivedPhase> {
    let mut archived = Vec::new();
    let mut current: Option<ArchivedPhase> = None;
    for line in completed_md.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            if let Some(prev) = current.take() {
                archived.push(prev);
            }
            let heading = heading.trim();
            let dir = heading
                .split_whitespace()
                .find(|w| is_phase_dir(w) || is_legacy_phase_dir(w))
                .unwrap_or("")
                .trim_matches(['`', '(', ')', ':']);
            if !dir.is_empty() {
                let title = heading
                    .replace(dir, "")
                    .trim_matches([' ', '-', '—', ':', '(', ')'])
                    .to_string();
                current = Some(ArchivedPhase {
                    dir: dir.to_string(),
                    number: phase_number(dir),
                    title,
                    tasks: Vec::new(),
                });
            }
        } else if let Some(ref mut phase) = current
            && let Some(row) = line.strip_prefix("| ")
        {
            let cols: Vec<&str> = row.split('|').map(str::trim).collect();
            if cols.len() >= 2 && (cols[0].starts_with("t-") || cols[0].starts_with("task-")) {
                phase.tasks.push((cols[0].to_string(), cols[1].to_string()));
            }
        }
    }
    if let Some(last) = current {
        archived.push(last);
    }
    archived
}

pub fn deleted_phase_numbers(cleanup_log: &str) -> Vec<u32> {
    let mut nums = Vec::new();
    for line in cleanup_log.lines() {
        if !line.starts_with("| ") {
            continue;
        }
        let cols: Vec<&str> = line.split('|').map(str::trim).collect();
        if cols.len() >= 4 && cols[2] == "phase" && is_phase_dir(cols[3]) {
            let n = phase_number(cols[3]);
            if n > 0 {
                nums.push(n);
            }
        }
    }
    nums
}

pub fn lint_phase(
    dir: &str,
    files: &BTreeMap<String, String>,
) -> Result<LintReport, PlanningError> {
    if is_legacy_phase_dir(dir) {
        return Err(PlanningError::Invalid(
            "lint supports p-### phases only; legacy phases are read-only".to_string(),
        ));
    }
    let phase = parse_phase(dir, files);
    let mut problems = Vec::new();
    let mut push = |file: &str, code: &str, message: String| {
        problems.push(LintProblem {
            file: file.to_string(),
            code: code.to_string(),
            message,
        });
    };

    let impl_text = files.get("impl.md");
    let listed = if let Some(text) = impl_text {
        let (_, sections) = split_sections(text);
        for name in IMPL_SECTIONS {
            if !has_section(&sections, &[name]) {
                push(
                    "impl.md",
                    "missing-section",
                    format!("missing section: {name}"),
                );
            }
        }
        parse_impl_lists(section(&sections, &["tasks"]))
    } else {
        push(
            "impl.md",
            "missing-section",
            "impl.md is missing".to_string(),
        );
        BTreeMap::new()
    };

    let by_id: BTreeMap<&str, &Task> = phase.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    for task in &phase.tasks {
        let fname = format!("{}.md", task.id);
        if task.file.is_none() {
            push(
                "impl.md",
                "task-file-missing",
                format!(
                    "{} is listed in impl.md but {fname} does not exist",
                    task.id
                ),
            );
            continue;
        }
        if task.in_impl_checked.is_none() && !listed.is_empty() {
            push(
                &fname,
                "task-not-in-impl",
                format!("{fname} is not listed in impl.md Tasks"),
            );
        }
        let body = files.get(&fname).map(String::as_str).unwrap_or("");
        let (_, sections) = split_sections(body);
        let required: &[&[&str]] = match task.task_type.as_deref() {
            Some(DELIVERY) => &[&["objectives"], &["status"]],
            Some(FRESH_START) => &[
                &["objectives"],
                &["fresh start result"],
                &["testing"],
                &["security"],
                &["status"],
            ],
            _ => &[
                &["description"],
                &["requirement classification"],
                &["objectives"],
                &["affected paths"],
                &["depends on"],
                &["testing", "test results", "tests"],
                &["security"],
                &["status"],
            ],
        };
        for names in required {
            if !has_section(&sections, names) {
                push(
                    &fname,
                    "missing-section",
                    format!("missing section: {}", names[0]),
                );
            }
        }
        if let Some(checked) = task.in_impl_checked
            && checked != (task.status == "Done")
        {
            push(
                &fname,
                "status-mismatch",
                format!(
                    "impl.md Tasks marks {} {}, task status is {}",
                    task.id,
                    if checked { "done" } else { "not done" },
                    task.status
                ),
            );
        }
        if task.status_source == "status-section"
            && let Some(ref tl) = task.timeline_status
            && tl != &task.status
        {
            push(
                &fname,
                "status-mismatch",
                format!("impl.md Timeline says {tl}, task status is {}", task.status),
            );
        }
    }

    for (tid, (_, listed_title, _)) in &listed {
        if let Some(task) = by_id.get(tid.as_str())
            && task.title.is_some()
            && normalize_title(Some(listed_title)) != normalize_title(task.title.as_deref())
        {
            push(
                &format!("{tid}.md"),
                "title-mismatch",
                format!(
                    "impl.md lists '{listed_title}', the file says '{}'",
                    task.title.as_deref().unwrap_or("")
                ),
            );
        }
    }

    let fresh: Vec<&str> = phase
        .tasks
        .iter()
        .filter(|t| t.task_type.as_deref() == Some(FRESH_START))
        .map(|t| t.id.as_str())
        .collect();
    if fresh.is_empty() && impl_text.is_some_and(|text| names_fresh_start_task(text)) {
        push(
            "impl.md",
            "fresh-start-missing",
            "impl.md names a fresh start task, but the phase has none".to_string(),
        );
    } else if fresh.len() > 1 || fresh.first().is_some_and(|id| phase.tasks[0].id != *id) {
        push(
            &format!("{}.md", fresh[fresh.len() - 1]),
            "fresh-start-not-first",
            "a phase has one fresh start task, and it comes first".to_string(),
        );
    }

    let deliveries: Vec<&Task> = phase
        .tasks
        .iter()
        .filter(|t| t.task_type.as_deref() == Some(DELIVERY))
        .collect();
    if deliveries.is_empty() {
        push(
            "impl.md",
            "delivery-missing",
            "the phase has no delivery task".to_string(),
        );
    } else if deliveries.len() > 1 {
        let ids: Vec<&str> = deliveries.iter().map(|t| t.id.as_str()).collect();
        push(
            "impl.md",
            "multiple-deliveries",
            format!("delivery tasks: {}", ids.join(", ")),
        );
    } else if phase
        .tasks
        .last()
        .is_some_and(|last| last.id != deliveries[0].id)
    {
        push(
            &format!("{}.md", deliveries[0].id),
            "delivery-not-last",
            format!(
                "{} is the delivery task but {} comes after it",
                deliveries[0].id,
                phase.tasks.last().unwrap().id
            ),
        );
    }

    let placeholders = asset_placeholders();
    for (name, text) in files {
        if !name.ends_with(".md") {
            continue;
        }
        let visible = strip_code(text);
        let fields = find_template_fields(&visible);
        if !fields.is_empty() {
            push(
                name,
                "unrendered-field",
                format!("unrendered template fields: {}", fields.join(", ")),
            );
        }
        let left: Vec<&String> = placeholders
            .iter()
            .filter(|p| visible.contains(p.as_str()))
            .collect();
        if !left.is_empty() {
            let preview: Vec<&str> = left.iter().take(6).map(|s| s.as_str()).collect();
            push(
                name,
                "placeholder",
                format!("unfilled placeholders: {}", preview.join(", ")),
            );
        }
    }

    Ok(LintReport {
        phase: dir.to_string(),
        ok: problems.is_empty(),
        problems,
    })
}

fn names_fresh_start_task(impl_text: &str) -> bool {
    let (_, sections) = split_sections(impl_text);
    section(&sections, &["fresh start"])
        .unwrap_or_default()
        .iter()
        .filter_map(|line| line.strip_prefix("- **Task**:"))
        .any(|rest| {
            let id = rest.trim_start().trim_start_matches('`');
            id.strip_prefix("t-")
                .is_some_and(|n| n.len() >= 3 && n.as_bytes()[..3].iter().all(u8::is_ascii_digit))
        })
}

/// Whether the fresh start task `text` records a result for every repository,
/// and each one is `Passed`.
pub fn fresh_start_passed(text: &str) -> bool {
    let (_, sections) = split_sections(text);
    let mut results = section(&sections, &["fresh start result"])
        .unwrap_or_default()
        .iter()
        .filter_map(|line| line.strip_prefix("- **Result**"))
        .map(|rest| {
            let outcome = rest.split_once(':').map_or("", |(_, after)| after);
            outcome
                .trim_start()
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or("")
        })
        .peekable();
    results.peek().is_some() && results.all(|outcome| outcome == "Passed")
}

pub fn done_gaps(task: &Task) -> Vec<&'static str> {
    let mut gaps = Vec::new();
    let complete = |c: Option<&Checklist>| c.is_some_and(|x| x.total > 0 && x.checked == x.total);
    if !complete(task.objectives.as_ref()) {
        gaps.push("objectives");
    }
    if task.task_type.as_deref() != Some(DELIVERY) {
        if !complete(task.testing.as_ref()) {
            gaps.push("testing");
        }
        if !complete(task.security.as_ref()) {
            gaps.push("security");
        }
    }
    gaps
}

pub fn insert_task_lines(
    impl_text: &str,
    delivery_id: Option<&str>,
    new_id: &str,
    new_delivery_id: Option<&str>,
    title: &str,
    type_name: &str,
) -> Option<String> {
    let timeline_new = format!("- **{new_id}**: {title} (Pending)");
    let tasks_new = format!("- [ ] {new_id}: [{type_name}] {title}");
    let mut out = Vec::new();
    let mut done_timeline = false;
    let mut done_tasks = false;
    let mut last_timeline: Option<usize> = None;
    let mut last_tasks: Option<usize> = None;

    for line in impl_text.split('\n') {
        if let Some(did) = delivery_id {
            let tl_prefix = format!("- **{did}**:");
            let tk_prefix = format!("{did}:");
            if !done_timeline && line.starts_with(&tl_prefix) {
                out.push(timeline_new.clone());
                let renamed = new_delivery_id
                    .map(|nd| line.replacen(did, nd, 1))
                    .unwrap_or_else(|| line.to_string());
                out.push(renamed);
                done_timeline = true;
                continue;
            }
            if !done_tasks
                && let Some((_, rest)) = checkbox(line)
                && rest.starts_with(&tk_prefix)
            {
                out.push(tasks_new.clone());
                let renamed = new_delivery_id
                    .map(|nd| line.replacen(did, nd, 1))
                    .unwrap_or_else(|| line.to_string());
                out.push(renamed);
                done_tasks = true;
                continue;
            }
        }
        if line.starts_with("- **t-") || line.starts_with("- **task-") {
            last_timeline = Some(out.len());
        } else if let Some((_, rest)) = checkbox(line)
            && (rest.starts_with("t-") || rest.starts_with("task-"))
        {
            last_tasks = Some(out.len());
        }
        out.push(line.to_string());
    }

    if delivery_id.is_none()
        && let (Some(tl_idx), Some(tk_idx)) = (last_timeline, last_tasks)
    {
        out.insert(tk_idx + 1, tasks_new);
        out.insert(tl_idx + 1, timeline_new);
        return Some(out.join("\n"));
    }
    if delivery_id.is_some() && done_timeline && done_tasks {
        return Some(out.join("\n"));
    }
    None
}

pub async fn list_phases<D: Documents>(docs: &D) -> Result<Vec<PhaseSummary>, PlanningError> {
    let entries = docs.list_prefix("specs/").await?;
    let dirs = group_by_dir(entries, "specs");
    let mut phases = Vec::new();
    let mut existing = BTreeSet::new();
    for (dir, files) in &dirs {
        if is_phase_dir(dir) || is_legacy_phase_dir(dir) {
            existing.insert(dir.clone());
            phases.push(summarize(&parse_phase(dir, files)));
        }
    }
    if let Some(archive_md) = docs.get("specs/compiled/completed.md").await? {
        for arch in parse_archive(&archive_md) {
            if existing.contains(&arch.dir) {
                continue;
            }
            let mut counts = BTreeMap::new();
            counts.insert("Done".to_string(), arch.tasks.len());
            phases.push(PhaseSummary {
                dir: arch.dir,
                path: "specs/compiled/completed.md".to_string(),
                legacy: false,
                number: arch.number,
                title: Some(arch.title),
                scope_type: Some("Single Repo".to_string()),
                counts,
                total: arch.tasks.len(),
                next_task: None,
                archived: true,
            });
        }
    }
    phases.sort_by(|a, b| a.number.cmp(&b.number).then_with(|| a.dir.cmp(&b.dir)));
    Ok(phases)
}

pub async fn resolve_phase_dir<D: Documents>(docs: &D, arg: &str) -> Result<String, PlanningError> {
    let trimmed = arg.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return Err(PlanningError::Invalid(format!(
            "invalid phase argument: {arg:?}"
        )));
    }
    let entries = docs.list_prefix("specs/").await?;
    let dirs: Vec<String> = group_by_dir(entries, "specs")
        .into_keys()
        .filter(|d| is_phase_dir(d) || is_legacy_phase_dir(d))
        .collect();
    if let Some(exact) = dirs.iter().find(|d| *d == trimmed) {
        return Ok(exact.clone());
    }
    let digits = trimmed
        .strip_prefix("p-")
        .or_else(|| trimmed.strip_prefix("phase-"))
        .unwrap_or(trimmed);
    if !digits.is_empty() && digits.len() <= 3 && digits.bytes().all(|b| b.is_ascii_digit()) {
        let wanted: u32 = digits.parse().unwrap_or(0);
        let matches: Vec<&String> = dirs.iter().filter(|d| phase_number(d) == wanted).collect();
        if matches.len() == 1 {
            return Ok(matches[0].clone());
        }
    }
    Err(PlanningError::NotFound(format!("phase not found: {arg}")))
}

pub async fn next_phase_number<D: Documents>(docs: &D) -> Result<u32, PlanningError> {
    let entries = docs.list_prefix("specs/").await?;
    let dirs = group_by_dir(entries, "specs");
    let max_dir = dirs
        .keys()
        .filter(|d| is_phase_dir(d) || is_legacy_phase_dir(d))
        .map(|d| phase_number(d))
        .max()
        .unwrap_or(0);
    let max_deleted = docs
        .get("sprints/cleanup-log.md")
        .await?
        .map(|text| deleted_phase_numbers(&text).into_iter().max().unwrap_or(0))
        .unwrap_or(0);
    Ok(max_dir.max(max_deleted) + 1)
}

#[allow(clippy::too_many_arguments)]
pub async fn new_phase<D: Documents>(
    docs: &D,
    slug: &str,
    multi: bool,
    title: &str,
    branch: &str,
    target: &str,
    pattern: Option<&str>,
    pattern_source: Option<&str>,
    no_fresh_start: Option<&str>,
) -> Result<(String, Vec<String>), PlanningError> {
    check_slug(slug)?;
    let title = clean_line(title, "title", MAX_TITLE)?;
    let branch = check_branch(branch, "branch")?;
    let target = check_branch(target, "target")?;
    let pattern = clean_line(pattern.unwrap_or("N/A"), "pattern", MAX_TITLE)?;
    let pattern_source = clean_line(pattern_source.unwrap_or("N/A"), "pattern source", MAX_TITLE)?;
    let num = next_phase_number(docs).await?;
    let dir = format!("p-{num:03}-{slug}");
    let (starts, fresh_note) = match no_fresh_start {
        None => (
            vec![("t-001", FRESH_START_TITLE), ("t-002", DELIVERY_TITLE)],
            "- **Task**: `t-001` cleans, rebuilds and tests every repository before any other task starts"
                .to_string(),
        ),
        Some(reason) => (
            vec![("t-001", DELIVERY_TITLE)],
            format!("- **Task**: None — {}", clean_line(reason, "reason", MAX_TITLE)?),
        ),
    };

    let mut impl_fields = BTreeMap::new();
    impl_fields.insert("title", title);
    impl_fields.insert("branch", branch.clone());
    impl_fields.insert("target", target.clone());
    impl_fields.insert("pattern", pattern);
    impl_fields.insert("pattern_source", pattern_source);
    impl_fields.insert("phase_dir", dir.clone());
    impl_fields.insert(
        "scope_type",
        if multi { "Multi Repo" } else { "Single Repo" }.to_string(),
    );
    impl_fields.insert("primary_repo", slug.to_string());
    impl_fields.insert("fresh_start", fresh_note);
    let listed = |line: &dyn Fn(&str, &str) -> String| {
        let lines: Vec<String> = starts.iter().map(|(id, title)| line(id, title)).collect();
        lines.join("\n")
    };
    impl_fields.insert(
        "timeline",
        listed(&|id, title| format!("- **{id}**: {title} (Pending)")),
    );
    impl_fields.insert("tasks", listed(&|id, title| format!("- [ ] {id}: {title}")));
    let impl_body = fill(IMPL_TEMPLATE, &impl_fields, "impl.md")?;

    let mut files = vec!["impl.md".to_string()];
    let mut ops = Vec::new();
    for (id, task_title) in &starts {
        let mut fields = BTreeMap::new();
        fields.insert("task_id", id.to_string());
        fields.insert("branch", branch.clone());
        fields.insert("target", target.clone());
        let (template, name) = if *task_title == DELIVERY_TITLE {
            (DELIVERY_TASK_TEMPLATE, "delivery-task.md")
        } else {
            (FRESH_START_TASK_TEMPLATE, "fresh-start-task.md")
        };
        ops.push(DocOp::Put {
            id: format!("specs/{dir}/{id}.md"),
            kind: DocumentKind::SpecTask,
            media_type: DocumentMediaType::Markdown,
            body: fill(template, &fields, name)?,
        });
        files.push(format!("{id}.md"));
    }
    ops.push(DocOp::Put {
        id: format!("specs/{dir}/impl.md"),
        kind: DocumentKind::SpecImpl,
        media_type: DocumentMediaType::Markdown,
        body: impl_body,
    });
    docs.apply(ops).await?;

    Ok((dir, files))
}

pub async fn new_task<D: Documents>(
    docs: &D,
    phase_arg: &str,
    title: &str,
    type_name: &str,
    depends: &[String],
    paths: &[String],
) -> Result<(String, String, Option<String>), PlanningError> {
    let dir = resolve_phase_dir(docs, phase_arg).await?;
    if is_legacy_phase_dir(&dir) {
        return Err(PlanningError::Invalid(
            "legacy phases are read-only".to_string(),
        ));
    }
    let title = clean_line(title, "title", MAX_TITLE)?;
    if !TYPES.contains(&type_name) {
        return Err(PlanningError::Invalid(format!(
            "invalid type {type_name:?}: choose one of {}",
            TYPES.join(", ")
        )));
    }
    if paths.len() > MAX_PATHS
        || paths.iter().any(|p| {
            p.trim().is_empty() || p.len() > MAX_PATH_TEXT || p.chars().any(char::is_control)
        })
    {
        return Err(PlanningError::Invalid(format!(
            "invalid paths: at most {MAX_PATHS} entries of 1..{MAX_PATH_TEXT} characters"
        )));
    }

    let entries = docs.list_prefix(&format!("specs/{dir}/")).await?;
    let files = group_by_dir(entries, "specs")
        .remove(&dir)
        .unwrap_or_default();
    let phase = parse_phase(&dir, &files);
    let deliveries: Vec<&Task> = phase
        .tasks
        .iter()
        .filter(|t| t.task_type.as_deref() == Some(DELIVERY))
        .collect();
    let known: BTreeSet<&str> = phase.tasks.iter().map(|t| t.id.as_str()).collect();
    for dep in depends {
        if !known.contains(dep.as_str()) || deliveries.iter().any(|d| d.id == *dep) {
            return Err(PlanningError::Invalid(format!(
                "invalid dependency: {dep:?} is not an implementation task of {dir}"
            )));
        }
    }
    let branches = phase
        .branches
        .as_ref()
        .ok_or_else(|| PlanningError::Refused("impl.md has no Branch Strategy".to_string()))?;
    let working = branches
        .get("working")
        .and_then(|v| v.as_deref())
        .ok_or_else(|| PlanningError::Refused("impl.md has no Working Branch".to_string()))?;
    let target = branches
        .get("target")
        .and_then(|v| v.as_deref())
        .ok_or_else(|| PlanningError::Refused("impl.md has no Merge Target".to_string()))?;

    let mut ops = Vec::new();
    let (new_id, delivery_old_id, delivery_new_id) = if !deliveries.is_empty() {
        let last = phase.tasks.last().unwrap();
        if deliveries.len() != 1 || deliveries[0].id != last.id {
            return Err(PlanningError::Refused(
                "delivery task is duplicated or not last; run lint first".to_string(),
            ));
        }
        let num: u32 = last.id[2..].parse().unwrap_or(1);
        let new_del = format!("t-{:03}", num + 1);
        let del_file = format!("{}.md", last.id);
        let del_text = files
            .get(&del_file)
            .ok_or_else(|| PlanningError::Refused(format!("{del_file} missing")))?;
        let heading = format!("# {}:", last.id);
        let renamed_del = format!(
            "# {new_del}:{}",
            del_text.strip_prefix(&heading).unwrap_or(del_text)
        );
        ops.push(DocOp::Put {
            id: format!("specs/{dir}/{new_del}.md"),
            kind: DocumentKind::SpecTask,
            media_type: DocumentMediaType::Markdown,
            body: renamed_del,
        });
        (format!("t-{num:03}"), Some(last.id.clone()), Some(new_del))
    } else {
        let max_n = phase
            .tasks
            .iter()
            .filter_map(|t| t.id.split('-').nth(1)?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        (format!("t-{:03}", max_n + 1), None, None)
    };

    let impl_text = files
        .get("impl.md")
        .ok_or_else(|| PlanningError::Refused("impl.md missing".to_string()))?;
    let new_impl = insert_task_lines(
        impl_text,
        delivery_old_id.as_deref(),
        &new_id,
        delivery_new_id.as_deref(),
        &title,
        type_name,
    )
    .ok_or_else(|| {
        PlanningError::Refused("impl.md Timeline or Tasks has no insertion point".to_string())
    })?;

    let mut fields = BTreeMap::new();
    fields.insert("task_id", new_id.clone());
    fields.insert("title", title);
    fields.insert("type", type_name.to_string());
    fields.insert(
        "paths",
        if paths.is_empty() {
            "- [Files or directories this task will change; used to detect conflicts between tasks]"
                .to_string()
        } else {
            paths
                .iter()
                .map(|p| format!("- `{p}`"))
                .collect::<Vec<_>>()
                .join("\n")
        },
    );
    fields.insert(
        "depends",
        if depends.is_empty() {
            "- None".to_string()
        } else {
            depends
                .iter()
                .map(|d| format!("- {d}"))
                .collect::<Vec<_>>()
                .join("\n")
        },
    );
    fields.insert("branch", working.to_string());
    fields.insert("target", target.to_string());
    let task_body = fill(TASK_TEMPLATE, &fields, "task.md")?;

    ops.push(DocOp::Put {
        id: format!("specs/{dir}/{new_id}.md"),
        kind: DocumentKind::SpecTask,
        media_type: DocumentMediaType::Markdown,
        body: task_body,
    });
    ops.push(DocOp::Put {
        id: format!("specs/{dir}/impl.md"),
        kind: DocumentKind::SpecImpl,
        media_type: DocumentMediaType::Markdown,
        body: new_impl,
    });
    docs.apply(ops).await?;
    Ok((dir, new_id, delivery_new_id))
}

pub async fn set_task_status<D: Documents>(
    docs: &D,
    phase_arg: &str,
    task_id: &str,
    status: &str,
) -> Result<(String, String, Vec<String>), PlanningError> {
    if !STATUSES.contains(&status) {
        return Err(PlanningError::Invalid(format!(
            "invalid status {status:?}: choose one of {}",
            STATUSES.join(", ")
        )));
    }
    let dir = resolve_phase_dir(docs, phase_arg).await?;
    if is_legacy_phase_dir(&dir) {
        return Err(PlanningError::Invalid(
            "legacy phases are read-only".to_string(),
        ));
    }
    let entries = docs.list_prefix(&format!("specs/{dir}/")).await?;
    let files = group_by_dir(entries, "specs")
        .remove(&dir)
        .unwrap_or_default();
    let phase = parse_phase(&dir, &files);
    let task = phase
        .tasks
        .iter()
        .find(|t| t.id == task_id)
        .ok_or_else(|| PlanningError::NotFound(format!("task not found: {task_id}")))?;
    let unfinished = phase
        .tasks
        .iter()
        .find(|t| t.task_type.as_deref() == Some(FRESH_START) && t.status != "Done");
    if let Some(fresh) = unfinished
        && fresh.id != task_id
        && !matches!(status, "Pending" | "Blocked")
    {
        return Err(PlanningError::Refused(format!(
            "{} (fresh start) must be Done before {task_id} can start",
            fresh.id
        )));
    }
    if status == "Done" {
        let mut gaps = done_gaps(task);
        if task.task_type.as_deref() == Some(FRESH_START)
            && !files
                .get(&format!("{task_id}.md"))
                .is_some_and(|text| fresh_start_passed(text))
        {
            gaps.push("a passing fresh start result");
        }
        if !gaps.is_empty() {
            return Err(PlanningError::Refused(format!(
                "{task_id} cannot be Done: finish {} first",
                gaps.join(", ")
            )));
        }
    }
    let task_file = format!("{task_id}.md");
    let task_text = files
        .get(&task_file)
        .ok_or_else(|| PlanningError::NotFound(format!("{task_file} missing")))?;
    let impl_text = files
        .get("impl.md")
        .ok_or_else(|| PlanningError::NotFound("impl.md missing".to_string()))?;
    let new_task = replace_status_section(task_text, status);
    let new_impl = update_impl_status(impl_text, task_id, status).ok_or_else(|| {
        PlanningError::Refused(format!(
            "impl.md has no Timeline or Tasks entry for {task_id}"
        ))
    })?;

    let mut ops = Vec::new();
    let mut changed = Vec::new();
    if new_task != *task_text {
        ops.push(DocOp::Put {
            id: format!("specs/{dir}/{task_file}"),
            kind: DocumentKind::SpecTask,
            media_type: DocumentMediaType::Markdown,
            body: new_task,
        });
        changed.push(task_file);
    }
    if new_impl != *impl_text {
        ops.push(DocOp::Put {
            id: format!("specs/{dir}/impl.md"),
            kind: DocumentKind::SpecImpl,
            media_type: DocumentMediaType::Markdown,
            body: new_impl,
        });
        changed.push("impl.md".to_string());
    }
    if !ops.is_empty() {
        docs.apply(ops).await?;
    }
    Ok((task.status.clone(), status.to_string(), changed))
}

pub fn remove_impl_task_lines(impl_text: &str, task_id: &str) -> String {
    let timeline_prefix = format!("- **{task_id}**:");
    let task_done_prefix = format!("- [x] {task_id}:");
    let task_done_upper_prefix = format!("- [X] {task_id}:");
    let task_todo_prefix = format!("- [ ] {task_id}:");
    let mut lines: Vec<&str> = impl_text
        .split('\n')
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with(&timeline_prefix)
                && !trimmed.starts_with(&task_todo_prefix)
                && !trimmed.starts_with(&task_done_prefix)
                && !trimmed.starts_with(&task_done_upper_prefix)
        })
        .collect();
    if impl_text.ends_with('\n') && lines.last() != Some(&"") {
        lines.push("");
    }
    lines.join("\n")
}

pub async fn delete_task<D: Documents>(
    docs: &D,
    phase_arg: &str,
    task_id: &str,
) -> Result<(String, Vec<String>), PlanningError> {
    let dir = resolve_phase_dir(docs, phase_arg).await?;
    if is_legacy_phase_dir(&dir) {
        return Err(PlanningError::Invalid(
            "legacy phases are read-only".to_string(),
        ));
    }
    let entries = docs.list_prefix(&format!("specs/{dir}/")).await?;
    let files = group_by_dir(entries, "specs")
        .remove(&dir)
        .unwrap_or_default();
    let phase = parse_phase(&dir, &files);
    let task = phase
        .tasks
        .iter()
        .find(|t| t.id == task_id)
        .ok_or_else(|| PlanningError::NotFound(format!("task not found: {task_id}")))?;
    if task.task_type.as_deref() == Some(DELIVERY) {
        return Err(PlanningError::Refused(
            "cannot delete the delivery task".to_string(),
        ));
    }
    let task_doc_id = format!("specs/{dir}/{task_id}.md");
    let mut ops = vec![DocOp::Delete {
        id: task_doc_id.clone(),
    }];
    let mut changed = vec![task_doc_id];
    if let Some(impl_text) = files.get("impl.md") {
        let updated = remove_impl_task_lines(impl_text, task_id);
        if updated != *impl_text {
            let impl_id = format!("specs/{dir}/impl.md");
            ops.push(DocOp::Put {
                id: impl_id.clone(),
                kind: DocumentKind::SpecImpl,
                media_type: DocumentMediaType::Markdown,
                body: updated,
            });
            changed.push(impl_id);
        }
    }
    docs.apply(ops).await?;
    Ok((dir, changed))
}

pub async fn delete_phase<D: Documents>(
    docs: &D,
    phase_arg: &str,
) -> Result<(String, Vec<String>), PlanningError> {
    let dir = resolve_phase_dir(docs, phase_arg).await?;
    if is_legacy_phase_dir(&dir) {
        return Err(PlanningError::Invalid(
            "legacy phases are read-only".to_string(),
        ));
    }
    let sprints = super::sprints::list_sprints(docs).await?;
    for sprint in sprints {
        if sprint.status == "locked" && sprint.phases.iter().any(|p| p.phase == dir) {
            return Err(PlanningError::Refused(format!(
                "cannot delete phase {dir}: it belongs to locked sprint {}",
                sprint.sprint
            )));
        }
    }
    let entries = docs.list_prefix(&format!("specs/{dir}/")).await?;
    if entries.is_empty() {
        return Err(PlanningError::NotFound(format!("phase not found: {dir}")));
    }
    let deleted: Vec<String> = entries.iter().map(|(id, _)| id.clone()).collect();
    let ops = deleted
        .iter()
        .map(|id| DocOp::Delete { id: id.clone() })
        .collect();
    docs.apply(ops).await?;
    Ok((dir, deleted))
}

pub async fn normalize_task<D: Documents>(
    docs: &D,
    phase_arg: &str,
    task_id: &str,
) -> Result<(String, Vec<String>), PlanningError> {
    let dir = resolve_phase_dir(docs, phase_arg).await?;
    if is_legacy_phase_dir(&dir) {
        return Err(PlanningError::Invalid(
            "legacy phases are read-only".to_string(),
        ));
    }
    let id = format!("specs/{dir}/{task_id}.md");
    let text = docs
        .get(&id)
        .await?
        .ok_or_else(|| PlanningError::NotFound(format!("task file missing: {id}")))?;
    let (_, sections) = split_sections(&text);
    let mut added = Vec::new();
    let mut blocks = Vec::new();
    for (title, block) in metadata_blocks() {
        let lower = title.to_ascii_lowercase();
        if !has_section(&sections, &[lower.as_str()]) {
            added.push(title);
            blocks.push(block);
        }
    }
    if !blocks.is_empty() {
        let raw_lines: Vec<&str> = text.split('\n').collect();
        let status_at = super::markdown::heading_lines(&raw_lines)
            .into_iter()
            .find(|(_, name)| name.starts_with("status"))
            .map(|(idx, _)| idx);
        let addition = blocks.join("\n");
        let new_text = if let Some(at) = status_at {
            let before = raw_lines[..at].join("\n");
            let after = raw_lines[at..].join("\n");
            format!("{before}{addition}\n{after}")
        } else {
            format!("{}\n\n{addition}", text.trim_end_matches('\n'))
        };
        docs.apply(vec![DocOp::Put {
            id,
            kind: DocumentKind::SpecTask,
            media_type: DocumentMediaType::Markdown,
            body: new_text,
        }])
        .await?;
    }
    Ok((dir, added))
}
