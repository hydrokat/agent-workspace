//! Parsing and line edits for spec and sprint Markdown. Mirrors the rules of
//! `specs.py`: headings and checkboxes inside code fences are ignored.

use super::models::TaskStatus;

pub(super) struct Line<'a> {
    pub index: usize,
    pub text: &'a str,
    /// Lowercase title of the enclosing `##` heading.
    pub section: String,
}

/// The lines that are outside code fences.
pub(super) fn scan(text: &str) -> Vec<Line<'_>> {
    let mut fence: Option<(char, usize)> = None;
    let mut section = String::new();
    let mut lines = Vec::new();
    for (index, line) in text.split('\n').enumerate() {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = marker.map_or(0, |m| trimmed.chars().take_while(|c| *c == m).count());
        if let Some(m) = marker.filter(|_| run >= 3) {
            match fence {
                None => fence = Some((m, run)),
                Some((open, length)) if open == m && run >= length => fence = None,
                Some(_) => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if let Some(title) = line.strip_prefix("## ") {
            section = title.trim().to_lowercase();
        }
        lines.push(Line {
            index,
            text: line.trim_end_matches('\r'),
            section: section.clone(),
        });
    }
    lines
}

/// `(checked, label)` for a `- [ ]` line.
pub(super) fn checkbox(line: &str) -> Option<(bool, &str)> {
    let rest = line.trim_start().strip_prefix("- [")?;
    let mut chars = rest.chars();
    let mark = chars.next()?;
    if !matches!(mark, ' ' | 'x' | 'X') {
        return None;
    }
    let label = chars.as_str().strip_prefix(']')?;
    Some((mark != ' ', label.trim()))
}

/// The value of a `- **Name**: value` line.
pub(super) fn bold_field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.trim_start()
        .strip_prefix("- **")?
        .strip_prefix(name)?
        .strip_prefix("**:")
        .map(str::trim)
}

pub(super) fn code_spans(text: &str) -> Vec<&str> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .filter(|span| !span.is_empty())
        .collect()
}

/// Top-level list items of the sections whose title starts with `prefix`.
pub(super) fn list_items(lines: &[Line<'_>], prefix: &str) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for line in lines.iter().filter(|l| l.section.starts_with(prefix)) {
        let text = line.text;
        let item = text
            .strip_prefix("- ")
            .or_else(|| text.strip_prefix("* "))
            .or_else(|| {
                let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
                (rest.len() < text.len())
                    .then(|| rest.strip_prefix(". "))
                    .flatten()
            });
        match (item, items.last_mut()) {
            (Some(item), _) => items.push(item.trim().to_string()),
            (None, Some(last)) if text.starts_with([' ', '\t']) && !text.trim().is_empty() => {
                last.push(' ');
                last.push_str(text.trim());
            }
            _ => {}
        }
    }
    items
}

pub(super) fn paths_in(item: &str) -> Vec<String> {
    let spans = code_spans(item);
    if !spans.is_empty() {
        return spans.into_iter().map(str::to_string).collect();
    }
    if item.is_empty() || item.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    vec![item.to_string()]
}

/// `t-###` references in a dependency item. Items naming another phase or a pull
/// request are external gates, not edges of this DAG.
pub(super) fn task_refs(item: &str) -> Vec<String> {
    let words: Vec<&str> = item
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '#'))
        .collect();
    let external = words
        .iter()
        .any(|w| is_numbered(w, "p-") || is_numbered(w, "phase-"))
        || item.contains("PR #");
    if external {
        return Vec::new();
    }
    words
        .into_iter()
        .filter(|w| is_task_code(w))
        .map(str::to_string)
        .collect()
}

fn is_numbered(word: &str, prefix: &str) -> bool {
    word.strip_prefix(prefix)
        .is_some_and(|rest| rest.len() >= 3 && rest.bytes().take(3).all(|b| b.is_ascii_digit()))
}

pub(super) fn is_task_code(word: &str) -> bool {
    word.strip_prefix("t-")
        .is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn parse_status(label: &str) -> Option<TaskStatus> {
    let label = label.trim_matches(['*', '_', ' ']).to_ascii_lowercase();
    [
        ("pending", TaskStatus::Queued),
        ("in progress", TaskStatus::Coding),
        ("blocked", TaskStatus::BlockedUser),
        // Done by hand means delivered outside the Foundry.
        ("done", TaskStatus::Merged),
    ]
    .into_iter()
    .find(|(name, _)| label.starts_with(name))
    .map(|(_, status)| status)
}

pub(super) fn status_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "Pending",
        TaskStatus::Coding | TaskStatus::Remediating => "In Progress",
        TaskStatus::BlockedUser | TaskStatus::Failed => "Blocked",
        TaskStatus::PrOpen
        | TaskStatus::InReview
        | TaskStatus::WaitingCi
        | TaskStatus::MergeReady
        | TaskStatus::Merged => "Done",
    }
}

fn status_box(status: TaskStatus) -> String {
    let label = status_label(status);
    let mark = if label == "Done" { 'x' } else { ' ' };
    format!("- [{mark}] {label}")
}

/// Ticks the `ordinal`th checkbox (from 0) of the section starting with `prefix`.
pub(super) fn tick(text: &str, prefix: &str, ordinal: usize) -> Option<String> {
    let index = scan(text)
        .iter()
        .filter(|l| l.section.starts_with(prefix) && checkbox(l.text).is_some())
        .nth(ordinal)?
        .index;
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    lines[index] = lines[index].replacen("- [ ]", "- [x]", 1);
    Some(lines.join("\n"))
}

pub(super) fn set_task_status(text: &str, status: TaskStatus) -> String {
    let scanned = scan(text);
    let in_status = |l: &&Line<'_>| l.section.starts_with("status");
    let existing = scanned
        .iter()
        .filter(in_status)
        .find(|l| checkbox(l.text).is_some());
    let heading = scanned.iter().find(in_status);
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    match (existing, heading) {
        (Some(line), _) => lines[line.index] = status_box(status),
        (None, Some(heading)) => lines.insert(heading.index + 1, status_box(status)),
        (None, None) => {
            return format!(
                "{}\n\n## Status\n{}\n",
                text.trim_end_matches('\n'),
                status_box(status)
            );
        }
    }
    lines.join("\n")
}

/// Updates the task's timeline entry and checklist line in `impl.md`.
pub(super) fn set_plan_status(text: &str, code: &str, status: TaskStatus) -> String {
    let label = status_label(status);
    let timeline = format!("- **{code}**:");
    let entry = format!("{code}:");
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    for line in scan(text) {
        if line.text.starts_with(&timeline) {
            let body = line.text.trim_end();
            let body = match (body.ends_with(')'), body.rfind(" (")) {
                (true, Some(at)) => &body[..at],
                _ => body,
            };
            lines[line.index] = format!("{body} ({label})");
        } else if let Some((_, rest)) = checkbox(line.text)
            && rest.starts_with(&entry)
        {
            let mark = if label == "Done" { 'x' } else { ' ' };
            lines[line.index] = format!("- [{mark}] {rest}");
        }
    }
    lines.join("\n")
}

/// Sets the `- **Progress**:` line that follows the sprint's status line.
pub(super) fn set_sprint_progress(text: &str, percent: f64) -> String {
    let scanned = scan(text);
    let progress = format!("- **Progress**: {percent:.0}%");
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    if let Some(line) = scanned
        .iter()
        .find(|l| bold_field(l.text, "Progress").is_some())
    {
        lines[line.index] = progress;
    } else if let Some(line) = scanned
        .iter()
        .find(|l| bold_field(l.text, "Status").is_some())
    {
        lines.insert(line.index + 1, progress);
    }
    lines.join("\n")
}
