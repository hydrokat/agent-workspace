//! The recorded Antigravity runs are committed, so they must hold nothing private.

use std::fs;
use std::path::Path;

const KEY_PREFIXES: [&str; 10] = [
    "AIza",
    "AQ.",
    "ya29.",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "glpat-",
    "sk-",
    "eyJhbGci",
];

/// Why `text` may not be committed, or `None`.
fn private(text: &str) -> Option<String> {
    let token_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    for prefix in KEY_PREFIXES {
        for (at, _) in text.match_indices(prefix) {
            let inside_word = text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
            let rest = text[at + prefix.len()..]
                .chars()
                .take_while(|c| token_char(*c))
                .count();
            if !inside_word && rest >= 10 {
                return Some(format!("a key starting with {prefix}"));
            }
        }
    }
    for home in ["/Users/", "/private/tmp/", "/var/folders/"] {
        if text.contains(home) {
            return Some(format!("a path under {home}"));
        }
    }
    for (at, _) in text.match_indices("/home/") {
        if !text[at + 6..].starts_with("user") {
            return Some("a path under /home/".to_string());
        }
    }
    for (at, _) in text.match_indices('@') {
        let name = text[..at].chars().next_back();
        let domain: String = text[at + 1..]
            .chars()
            .take_while(|c| token_char(*c))
            .collect();
        if name.is_some_and(|c| c.is_ascii_alphanumeric())
            && domain.trim_end_matches('.').contains('.')
        {
            return Some(format!("an email address at {domain}"));
        }
    }
    None
}

fn scan(dir: &Path, seen: &mut usize) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan(&path, seen);
            continue;
        }
        *seen += 1;
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(private(&text), None, "{}", path.display());
    }
}

#[test]
fn recordings_hold_no_keys_emails_or_home_paths() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/antigravity");
    let mut seen = 0;
    scan(&dir, &mut seen);
    assert!(seen > 0, "no recordings in {}", dir.display());
}

#[test]
fn the_scan_finds_what_it_looks_for() {
    for leak in [
        concat!("key=AI", "zaSyA1234567890abcdef"),
        concat!("ya", "29.a0AfH6SMB1234567890"),
        concat!("token gh", "p_abcdefghij0123456789"),
        "/Users/someone/project",
        "/home/someone/project",
        "/private/tmp/x",
        "write to someone@example.com",
    ] {
        assert!(private(leak).is_some(), "missed {leak}");
    }
    for clean in ["/home/user/project", "task-list", "@reviewer", "a @ b.c"] {
        assert_eq!(private(clean), None, "{clean}");
    }
}
