//! Extracts Markdown links and `[[wikilinks]]`, detects broken links, and rewrites
//! inbound links when a note moves.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedLink {
    pub from_doc: String,
    pub to_doc: String,
    pub link_text: String,
    pub kind: String,
}

fn normalize_relative(from_doc: &str, target: &str) -> Option<String> {
    let target = target.split('#').next().unwrap_or(target).trim();
    if target.is_empty()
        || target.starts_with("http://")
        || target.starts_with("https://")
        || target.starts_with("mailto:")
        || target.starts_with("file://")
        || target.starts_with('/')
    {
        return None;
    }
    let mut parts: Vec<&str> = from_doc.rsplit_once('/').map_or(Vec::new(), |(dir, _)| {
        dir.split('/').filter(|s| !s.is_empty()).collect()
    });
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

pub fn extract_links(from_doc: &str, body: &str) -> Vec<ExtractedLink> {
    let mut links = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'[' && bytes[i + 1] == b'[' {
            let start = i + 2;
            if let Some(rel_end) = body[start..].find("]]") {
                let inner = &body[start..start + rel_end];
                if !inner.contains('\n') && !inner.is_empty() {
                    let (raw_target, alias) = inner.split_once('|').unwrap_or((inner, inner));
                    let target = raw_target.split('#').next().unwrap_or(raw_target).trim();
                    if !target.is_empty() {
                        let resolved = if target.ends_with(".md") {
                            target.to_string()
                        } else {
                            format!("{target}.md")
                        };
                        let to_doc =
                            normalize_relative(from_doc, &resolved).unwrap_or_else(|| resolved);
                        links.push(ExtractedLink {
                            from_doc: from_doc.to_string(),
                            to_doc,
                            link_text: alias.trim().to_string(),
                            kind: "wikilink".to_string(),
                        });
                    }
                    i = start + rel_end + 2;
                    continue;
                }
            }
        }

        if bytes[i] == b'['
            && let Some(close_bracket) = body[i + 1..].find(']')
        {
            let text_end = i + 1 + close_bracket;
            if text_end + 1 < bytes.len()
                && bytes[text_end + 1] == b'('
                && let Some(close_paren) = body[text_end + 2..].find(')')
            {
                let link_text = &body[i + 1..text_end];
                let raw_target = &body[text_end + 2..text_end + 2 + close_paren];
                if !link_text.contains('\n')
                    && !raw_target.contains('\n')
                    && let Some(to_doc) = normalize_relative(from_doc, raw_target)
                {
                    links.push(ExtractedLink {
                        from_doc: from_doc.to_string(),
                        to_doc,
                        link_text: link_text.to_string(),
                        kind: "markdown".to_string(),
                    });
                }
                i = text_end + 2 + close_paren + 1;
                continue;
            }
        }

        i += 1;
    }

    links
}

pub fn find_broken_links<'a>(
    known_docs: &BTreeSet<String>,
    links: &'a [ExtractedLink],
) -> Vec<&'a ExtractedLink> {
    links
        .iter()
        .filter(|link| !known_docs.contains(&link.to_doc))
        .collect()
}

pub fn rewrite_links_on_move(body: &str, old_id: &str, new_id: &str) -> String {
    let old_file = old_id.rsplit('/').next().unwrap_or(old_id);
    let new_file = new_id.rsplit('/').next().unwrap_or(new_id);
    let old_stem = old_file.trim_end_matches(".md");
    let new_stem = new_file.trim_end_matches(".md");

    body.replace(&format!("]({old_id})"), &format!("]({new_id})"))
        .replace(&format!("](./{old_file})"), &format!("](./{new_file})"))
        .replace(&format!("]({old_file})"), &format!("]({new_file})"))
        .replace(&format!("[[{old_id}]]"), &format!("[[{new_id}]]"))
        .replace(&format!("[[{old_stem}]]"), &format!("[[{new_stem}]]"))
}
