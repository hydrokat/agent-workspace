//! Splits Markdown notes into heading-scoped passages while keeping code fences
//! and pipe tables intact.

use crate::foundry::store::repo::sha256_hex;

pub const DEFAULT_MAX_CHUNK_CHARS: usize = 2_000;
pub const MAX_CHUNKS_PER_DOC: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub id: String,
    pub document: String,
    pub title: String,
    pub heading_path: String,
    pub body: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text_hash: String,
}

fn parse_heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_end_matches('\r');
    let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed.get(hashes..)?.strip_prefix(' ')?;
    Some((hashes, rest.trim()))
}

fn is_fence(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let ch = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let count = trimmed.chars().take_while(|c| *c == ch).count();
    (count >= 3).then_some((ch, count))
}

fn is_table_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.len() > 1
}

struct Block {
    start_line: usize,
    end_line: usize,
    lines: Vec<String>,
}

fn group_blocks(lines: &[(usize, String)]) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (ln, ref text) = lines[i];
        if text.trim().is_empty() {
            i += 1;
            continue;
        }
        if let Some((ch, len)) = is_fence(text) {
            let start = ln;
            let mut buf = vec![text.clone()];
            i += 1;
            while i < lines.len() {
                let (_, ref t) = lines[i];
                buf.push(t.clone());
                i += 1;
                if let Some((c2, l2)) = is_fence(t)
                    && c2 == ch
                    && l2 >= len
                {
                    break;
                }
            }
            let end = lines[i - 1].0;
            blocks.push(Block {
                start_line: start,
                end_line: end,
                lines: buf,
            });
            continue;
        }
        if is_table_line(text) {
            let start = ln;
            let mut buf = vec![text.clone()];
            i += 1;
            while i < lines.len() && is_table_line(&lines[i].1) {
                buf.push(lines[i].1.clone());
                i += 1;
            }
            let end = lines[i - 1].0;
            blocks.push(Block {
                start_line: start,
                end_line: end,
                lines: buf,
            });
            continue;
        }
        let start = ln;
        let mut buf = vec![text.clone()];
        i += 1;
        while i < lines.len()
            && !lines[i].1.trim().is_empty()
            && is_fence(&lines[i].1).is_none()
            && !is_table_line(&lines[i].1)
        {
            buf.push(lines[i].1.clone());
            i += 1;
        }
        let end = lines[i - 1].0;
        blocks.push(Block {
            start_line: start,
            end_line: end,
            lines: buf,
        });
    }
    blocks
}

fn push_chunk(
    out: &mut Vec<Chunk>,
    doc_id: &str,
    title: &str,
    heading_path: &str,
    body: String,
    start_line: usize,
    end_line: usize,
) {
    if out.len() >= MAX_CHUNKS_PER_DOC {
        return;
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return;
    }
    let ordinal = out.len();
    let text_hash = sha256_hex(trimmed.as_bytes());
    let id = sha256_hex(format!("{doc_id}#{ordinal}").as_bytes());
    out.push(Chunk {
        id,
        document: doc_id.to_string(),
        title: title.to_string(),
        heading_path: heading_path.to_string(),
        body: trimmed.to_string(),
        start_line,
        end_line,
        text_hash,
    });
}

pub fn split_chunks(doc_id: &str, body: &str, max_chars: usize) -> Vec<Chunk> {
    let mut sections: Vec<(String, Vec<(usize, String)>)> = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut title = doc_id
        .rsplit('/')
        .next()
        .unwrap_or(doc_id)
        .trim_end_matches(".md")
        .to_string();
    let mut current_lines: Vec<(usize, String)> = Vec::new();
    let mut current_path = String::new();
    let mut fence: Option<(char, usize)> = None;

    for (idx, raw) in body.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw.trim_end_matches('\r');
        if let Some((ch, len)) = is_fence(line) {
            match fence {
                None => fence = Some((ch, len)),
                Some((open, open_len)) if open == ch && len >= open_len => fence = None,
                Some(_) => {}
            }
            current_lines.push((line_no, line.to_string()));
            continue;
        }
        if fence.is_none()
            && let Some((level, text)) = parse_heading(line)
        {
            if !current_lines.is_empty() {
                sections.push((current_path.clone(), std::mem::take(&mut current_lines)));
            }
            if level == 1 && !text.is_empty() {
                title = text.to_string();
            }
            while stack.last().is_some_and(|(l, _)| *l >= level) {
                stack.pop();
            }
            stack.push((level, text.to_string()));
            current_path = stack
                .iter()
                .map(|(_, h)| h.as_str())
                .collect::<Vec<_>>()
                .join(" > ");
            current_lines.push((line_no, line.to_string()));
            continue;
        }
        current_lines.push((line_no, line.to_string()));
    }
    if !current_lines.is_empty() {
        sections.push((current_path, current_lines));
    }

    let mut out = Vec::new();
    for (heading_path, lines) in sections {
        if out.len() >= MAX_CHUNKS_PER_DOC {
            break;
        }
        let blocks = group_blocks(&lines);
        if blocks.is_empty() {
            continue;
        }
        let mut buf = String::new();
        let mut buf_start = blocks[0].start_line;
        let mut buf_end = blocks[0].end_line;
        for block in blocks {
            let block_text = block.lines.join("\n");
            if !buf.is_empty() && buf.len() + block_text.len() + 2 > max_chars {
                push_chunk(
                    &mut out,
                    doc_id,
                    &title,
                    &heading_path,
                    buf,
                    buf_start,
                    buf_end,
                );
                buf = block_text;
                buf_start = block.start_line;
                buf_end = block.end_line;
            } else {
                if !buf.is_empty() {
                    buf.push_str("\n\n");
                }
                buf.push_str(&block_text);
                buf_end = block.end_line;
            }
        }
        push_chunk(
            &mut out,
            doc_id,
            &title,
            &heading_path,
            buf,
            buf_start,
            buf_end,
        );
    }
    out
}
