//! Fence-aware Markdown parsing and surgical line edits matching `specs.py`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const STATUSES: &[&str] = &["Pending", "In Progress", "Blocked", "In Review", "Done"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checklist {
    pub checked: usize,
    pub total: usize,
}

fn fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let ch = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let count = trimmed.chars().take_while(|c| *c == ch).count();
    (count >= 3).then_some((ch, count))
}

pub fn split_sections(text: &str) -> (Option<String>, BTreeMap<String, Vec<String>>) {
    let mut title: Option<String> = None;
    let mut sections: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut fence: Option<(char, usize)> = None;

    for raw in text.split('\n') {
        let line = raw.trim_end_matches('\r');
        let marker = fence_marker(line);
        if let Some((m, len)) = marker {
            match fence {
                None => fence = Some((m, len)),
                Some((open, open_len)) if open == m && len >= open_len => fence = None,
                Some(_) => {}
            }
            if let Some(ref key) = current {
                sections
                    .entry(key.clone())
                    .or_default()
                    .push(line.to_string());
            }
            continue;
        }
        if fence.is_none() {
            if let Some(h1) = line.strip_prefix("# ")
                && title.is_none()
            {
                title = Some(h1.trim().to_string());
                continue;
            }
            if let Some(h2) = line.strip_prefix("## ") {
                let key = h2.trim().to_lowercase();
                sections.entry(key.clone()).or_default();
                current = Some(key);
                continue;
            }
        }
        if let Some(ref key) = current {
            sections
                .entry(key.clone())
                .or_default()
                .push(line.to_string());
        }
    }
    (title, sections)
}

pub fn section<'a>(
    sections: &'a BTreeMap<String, Vec<String>>,
    prefixes: &[&str],
) -> Option<&'a [String]> {
    for (name, lines) in sections {
        if prefixes.iter().any(|p| name.starts_with(p)) {
            return Some(lines.as_slice());
        }
    }
    None
}

pub fn has_section(sections: &BTreeMap<String, Vec<String>>, names: &[&str]) -> bool {
    section(sections, names).is_some()
}

pub fn checkbox(line: &str) -> Option<(bool, &str)> {
    let rest = line.trim_start().strip_prefix("- [")?;
    let mut chars = rest.chars();
    let mark = chars.next()?;
    if !matches!(mark, ' ' | 'x' | 'X') {
        return None;
    }
    let label = chars.as_str().strip_prefix(']')?;
    Some((mark != ' ', label.trim()))
}

pub fn checklist(lines: Option<&[String]>) -> Option<Checklist> {
    let lines = lines?;
    let mut total = 0usize;
    let mut checked = 0usize;
    for line in lines {
        if let Some((done, _)) = checkbox(line) {
            total += 1;
            if done {
                checked += 1;
            }
        }
    }
    (total > 0).then_some(Checklist { checked, total })
}

pub fn bullet_field(lines: Option<&[String]>, name: &str) -> Option<String> {
    let lines = lines?;
    let prefix = format!("- **{name}**:");
    for line in lines {
        if let Some(rest) = line.trim_start().strip_prefix(&prefix) {
            let value = rest.trim();
            if let Some(stripped) = value.strip_prefix('`')
                && let Some(end) = stripped.find('`')
            {
                return Some(stripped[..end].to_string());
            }
            return Some(value.to_string());
        }
    }
    None
}

pub fn list_items(lines: Option<&[String]>) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for line in lines.unwrap_or(&[]) {
        let stripped = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| {
                let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
                (digits.len() < line.len())
                    .then(|| digits.strip_prefix(". "))
                    .flatten()
            });
        match (stripped, items.last_mut()) {
            (Some(item), _) => items.push(item.trim().to_string()),
            (None, Some(last)) if line.starts_with([' ', '\t']) && !line.trim().is_empty() => {
                last.push(' ');
                last.push_str(line.trim());
            }
            _ => {}
        }
    }
    items
}

pub fn code_spans(text: &str) -> Vec<&str> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .filter(|span| !span.is_empty())
        .collect()
}

pub fn excerpt(lines: Option<&[String]>, limit: usize) -> Option<String> {
    let text = lines?.join("\n");
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= limit {
        return Some(trimmed.to_string());
    }
    let truncated: String = trimmed.chars().take(limit).collect();
    Some(format!("{}…", truncated.trim_end()))
}

pub fn clean_excerpt(lines: Option<&[String]>, limit: usize) -> Option<String> {
    let lines = lines?;
    let cleaned: Vec<String> = lines
        .iter()
        .map(|l| {
            l.chars()
                .filter(|&c| {
                    let code = c as u32;
                    !(code <= 0x08
                        || (0x0b..=0x1f).contains(&code)
                        || (0x7f..=0x9f).contains(&code))
                })
                .collect()
        })
        .collect();
    excerpt(Some(&cleaned), limit)
}

pub fn parse_status_label(label: &str) -> Option<&'static str> {
    let cleaned = label.trim_matches(['*', '_', ' ']).to_ascii_lowercase();
    for status in STATUSES {
        let lowered = status.to_ascii_lowercase();
        if cleaned == lowered
            || cleaned
                .strip_prefix(&lowered)
                .is_some_and(|rest| rest.starts_with(|c: char| !c.is_alphanumeric()))
        {
            return Some(status);
        }
    }
    None
}

pub fn resolve_status(
    status_lines: Option<&[String]>,
    timeline: Option<&str>,
    text: &str,
    objectives: Option<&Checklist>,
) -> (&'static str, &'static str) {
    for line in status_lines.unwrap_or(&[]) {
        if let Some((_, label)) = checkbox(line) {
            if let Some(status) = parse_status_label(label) {
                return (status, "status-section");
            }
            break;
        }
    }
    if let Some(tl) = timeline
        && let Some(status) = STATUSES.iter().find(|s| **s == tl)
    {
        return (status, "timeline");
    }
    for line in status_lines.unwrap_or(&[]) {
        if let Some((done, _)) = checkbox(line)
            && done
        {
            return ("Done", "criteria");
        }
    }
    for line in text.lines() {
        let trimmed = line.trim_start().to_ascii_lowercase();
        if let Some(rest) = trimmed.strip_prefix("status:") {
            let val = rest.trim();
            if val.starts_with("done") || val.starts_with("complete") || val.starts_with('✅') {
                return ("Done", "criteria");
            }
        }
    }
    if let Some(obj) = objectives
        && obj.total > 0
        && obj.checked == obj.total
    {
        return ("Done", "criteria");
    }
    ("Pending", "default")
}

pub fn parse_paths(lines: Option<&[String]>) -> Option<Vec<String>> {
    let lines = lines?;
    let mut paths = Vec::new();
    for item in list_items(Some(lines)) {
        let spans = code_spans(&item);
        if !spans.is_empty() {
            paths.extend(spans.into_iter().map(String::from));
        } else if !item.eq_ignore_ascii_case("none") && !item.is_empty() {
            paths.push(item);
        }
    }
    Some(paths)
}

pub fn is_task_id(s: &str) -> bool {
    let rest = s.strip_prefix("t-").or_else(|| s.strip_prefix("task-"));
    rest.is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()))
}

pub fn is_phase_ref(word: &str) -> bool {
    let rest = word
        .strip_prefix("p-")
        .or_else(|| word.strip_prefix("phase-"));
    rest.is_some_and(|n| n.len() >= 3 && n.bytes().take(3).all(|b| b.is_ascii_digit()))
}

pub fn parse_depends(lines: Option<&[String]>) -> (Vec<String>, Vec<String>) {
    let mut depends = Vec::new();
    let mut gates = Vec::new();
    for item in list_items(lines) {
        let words: Vec<&str> = item
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '#'))
            .collect();
        let external = words.iter().any(|w| is_phase_ref(w)) || item.contains("PR #");
        if external {
            gates.push(item);
            continue;
        }
        for word in words {
            if is_task_id(word) && !depends.iter().any(|d| d == word) {
                depends.push(word.to_string());
            }
        }
    }
    (depends, gates)
}

pub fn heading_lines(lines: &[&str]) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    for (idx, line) in lines.iter().enumerate() {
        if let Some((m, len)) = fence_marker(line) {
            match fence {
                None => fence = Some((m, len)),
                Some((open, open_len)) if open == m && len >= open_len => fence = None,
                Some(_) => {}
            }
        } else if fence.is_none()
            && let Some(title) = line.strip_prefix("## ")
        {
            found.push((idx, title.trim().to_lowercase()));
        }
    }
    found
}

pub fn status_line(status: &str) -> String {
    let mark = if status == "Done" { 'x' } else { ' ' };
    format!("- [{mark}] {status}")
}

pub fn replace_status_section(text: &str, status: &str) -> String {
    let raw_lines: Vec<&str> = text.split('\n').collect();
    let headings = heading_lines(&raw_lines);
    let mut lines: Vec<String> = raw_lines.into_iter().map(String::from).collect();
    for (pos, (idx, name)) in headings.iter().enumerate() {
        if !name.starts_with("status") {
            continue;
        }
        let end = headings.get(pos + 1).map_or(lines.len(), |(next, _)| *next);
        for line in &mut lines[idx + 1..end] {
            if checkbox(line).is_some() {
                *line = status_line(status);
                return lines.join("\n");
            }
        }
        lines.insert(idx + 1, status_line(status));
        return lines.join("\n");
    }
    format!(
        "{}\n\n## Status\n{}\n",
        text.trim_end_matches('\n'),
        status_line(status)
    )
}

pub fn update_impl_status(impl_text: &str, task_id: &str, status: &str) -> Option<String> {
    let timeline_prefix = format!("- **{task_id}**:");
    let task_prefix = format!("{task_id}:");
    let mut lines: Vec<String> = impl_text.split('\n').map(String::from).collect();
    let mut found_timeline = false;
    let mut found_task = false;
    for line in &mut lines {
        if !found_timeline && line.starts_with(&timeline_prefix) {
            let trimmed = line.trim_end();
            let base = match (trimmed.ends_with(')'), trimmed.rfind(" (")) {
                (true, Some(at)) => &trimmed[..at],
                _ => trimmed,
            };
            *line = format!("{base} ({status})");
            found_timeline = true;
        } else if !found_task
            && let Some((_, rest)) = checkbox(line)
            && rest.starts_with(&task_prefix)
        {
            let mark = if status == "Done" { 'x' } else { ' ' };
            *line = format!("- [{mark}] {rest}");
            found_task = true;
        }
    }
    (found_timeline && found_task).then(|| lines.join("\n"))
}
