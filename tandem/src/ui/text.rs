use std::ops::Range;

use unicode_width::UnicodeWidthChar;

pub fn truncate_to_width(text: &str, max_cols: usize) -> &str {
    let mut cols = 0usize;
    for (idx, ch) in text.char_indices() {
        cols += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if cols > max_cols {
            return &text[..idx];
        }
    }
    text
}

/// Columns a character takes on screen; a tab is drawn as one space.
pub fn char_cols(c: char) -> usize {
    if c == '\t' { 1 } else { c.width().unwrap_or(0) }
}

/// The byte ranges of the rows one line takes at `width` columns, broken after
/// spaces where possible. Together they hold every byte of the line.
pub fn wrap_ranges(line: &str, width: usize) -> Vec<Range<usize>> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let (mut start, mut used, mut at) = (0, 0, 0);
    for word in line.split_inclusive(' ') {
        let cols: usize = word.trim_end_matches(' ').chars().map(char_cols).sum();
        if used + cols > width && at > start {
            rows.push(start..at);
            (start, used) = (at, 0);
        }
        for c in word.chars() {
            let cols = char_cols(c);
            if used + cols > width && at > start && c != ' ' {
                rows.push(start..at);
                (start, used) = (at, 0);
            }
            at += c.len_utf8();
            used += cols;
        }
    }
    rows.push(start..line.len());
    rows
}
