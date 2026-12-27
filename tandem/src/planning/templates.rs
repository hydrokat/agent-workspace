//! Embedded skill templates (single source of truth in `templates/skills/`).

use std::collections::{BTreeMap, BTreeSet};

use super::PlanningError;

pub const IMPL_TEMPLATE: &str =
    include_str!("../../../templates/skills/spec-planner/assets/impl.md");
pub const TASK_TEMPLATE: &str =
    include_str!("../../../templates/skills/spec-planner/assets/task.md");
pub const DELIVERY_TASK_TEMPLATE: &str =
    include_str!("../../../templates/skills/spec-planner/assets/delivery-task.md");
pub const FRESH_START_TASK_TEMPLATE: &str =
    include_str!("../../../templates/skills/spec-planner/assets/fresh-start-task.md");
pub const TASK_METADATA_TEMPLATE: &str =
    include_str!("../../../templates/skills/spec-implement/assets/task-metadata.md");

pub fn template_by_name(name: &str) -> Option<&'static str> {
    match name {
        "impl.md" => Some(IMPL_TEMPLATE),
        "task.md" => Some(TASK_TEMPLATE),
        "delivery-task.md" => Some(DELIVERY_TASK_TEMPLATE),
        "fresh-start-task.md" => Some(FRESH_START_TASK_TEMPLATE),
        "task-metadata.md" => Some(TASK_METADATA_TEMPLATE),
        _ => None,
    }
}

pub fn find_template_fields(text: &str) -> Vec<String> {
    let mut found = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 4 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_lowercase() || bytes[end] == b'_') {
                end += 1;
            }
            if end > start && end + 1 < bytes.len() && bytes[end] == b'}' && bytes[end + 1] == b'}'
            {
                found.insert(text[start..end].to_string());
                i = end + 2;
                continue;
            }
        }
        i += 1;
    }
    found.into_iter().collect()
}

pub fn fill(
    template: &str,
    fields: &BTreeMap<&str, String>,
    name: &str,
) -> Result<String, PlanningError> {
    let mut out = template.to_string();
    for (key, value) in fields {
        let token = format!("{{{{{key}}}}}");
        out = out.replace(&token, value);
    }
    let leftover = find_template_fields(&out);
    if !leftover.is_empty() {
        return Err(PlanningError::Invalid(format!(
            "unrendered fields in {name}: {}",
            leftover.join(", ")
        )));
    }
    Ok(out)
}

pub fn strip_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    for line in text.split('\n') {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = marker.map_or(0, |m| trimmed.chars().take_while(|c| *c == m).count());
        if let Some(m) = marker.filter(|_| run >= 3) {
            match fence {
                None => fence = Some((m, run)),
                Some((open, len)) if open == m && run >= len => fence = None,
                Some(_) => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let mut in_tick = false;
        for ch in line.chars() {
            if ch == '`' {
                in_tick = !in_tick;
            } else if !in_tick {
                out.push(ch);
            }
        }
        out.push('\n');
    }
    out
}

pub fn asset_placeholders() -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for template in [
        IMPL_TEMPLATE,
        TASK_TEMPLATE,
        DELIVERY_TASK_TEMPLATE,
        FRESH_START_TASK_TEMPLATE,
    ] {
        let visible = strip_code(template);
        let bytes = visible.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'[' {
                let start = i;
                let mut end = i + 1;
                while end < bytes.len() && bytes[end] != b']' && bytes[end] != b'\n' {
                    end += 1;
                }
                if end < bytes.len() && bytes[end] == b']' && end - start >= 4 {
                    let candidate = &visible[start..=end];
                    if !matches!(candidate, "[x]" | "[X]" | "[ ]")
                        && !candidate.starts_with("[New Feature")
                    {
                        set.insert(candidate.to_string());
                    }
                    i = end + 1;
                    continue;
                }
            }
            i += 1;
        }
    }
    set
}

pub fn metadata_blocks() -> Vec<(String, String)> {
    let mut blocks = Vec::new();
    let mut current_title: Option<String> = None;
    let mut current_lines: Vec<&str> = Vec::new();
    for line in TASK_METADATA_TEMPLATE.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            if let Some(prev) = current_title.take() {
                blocks.push((prev, format!("{}\n", current_lines.join("\n").trim_end())));
                current_lines.clear();
            }
            current_title = Some(title.trim().to_string());
            current_lines.push(line);
        } else if current_title.is_some() {
            current_lines.push(line);
        }
    }
    if let Some(prev) = current_title {
        blocks.push((prev, format!("{}\n", current_lines.join("\n").trim_end())));
    }
    blocks
}
