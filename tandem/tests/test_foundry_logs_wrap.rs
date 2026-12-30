//! Long messages in the agent log wrap, and the log scrolls by row.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::tui::logs_panel::{LogLevel, LogRing, render_logs};
use tandem::foundry::tui::theme::Palette;
use tandem::ui::hits::HitMap;

/// The rows under the header, without the spaces at their end.
fn rows(ring: &mut LogRing, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height + 1);
    let mut buf = Buffer::empty(area);
    let mut hits = HitMap::default();
    render_logs(
        area,
        &mut buf,
        ring,
        "ALL",
        &Palette::default(),
        true,
        &mut hits,
    );
    (1..area.height)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < width {
                let symbol = buf[(x, y)].symbol();
                row.push_str(symbol);
                x += (unicode_width::UnicodeWidthStr::width(symbol) as u16).max(1);
            }
            row.trim_end().to_string()
        })
        .collect()
}

fn ring(messages: &[&str]) -> LogRing {
    let mut ring = LogRing::default();
    for message in messages {
        ring.push("T", LogLevel::Info, "web", message);
    }
    ring
}

/// ` [T] [INFO   ] [web] `
const INDENT: usize = 21;

#[test]
fn a_long_message_continues_under_its_own_start() {
    let mut ring = ring(&["alpha bravo charlie delta echo foxtrot"]);
    assert_eq!(
        rows(&mut ring, 42, 4),
        [
            " [T] [INFO   ] [web] alpha bravo charlie".to_string(),
            format!("{}delta echo foxtrot", " ".repeat(INDENT)),
            String::new(),
            String::new(),
        ]
    );
}

#[test]
fn a_word_longer_than_the_row_and_wide_characters_are_shown_whole() {
    let word = "x".repeat(50);
    let shown: String = rows(&mut ring(&[&word]), 42, 5).concat();
    assert_eq!(shown.matches('x').count(), 50);

    let wide = "漢字".repeat(15);
    let shown: String = rows(&mut ring(&[&wide]), 42, 5).concat();
    assert_eq!(shown.matches('漢').count(), 15);
    assert_eq!(shown.matches('字').count(), 15);
}

#[test]
fn a_message_with_line_breaks_keeps_them() {
    let shown = rows(&mut ring(&["first\nsecond"]), 60, 2);
    assert!(shown[0].ends_with("] first"), "{shown:?}");
    assert_eq!(shown[1], format!("{}second", " ".repeat(INDENT)));
}

#[test]
fn a_narrow_pane_puts_the_message_under_the_labels() {
    let shown = rows(&mut ring(&["alpha bravo charlie delta"]), 26, 4);
    assert_eq!(
        shown,
        [
            " [T] [INFO   ] [web]",
            "   alpha bravo charlie",
            "   delta",
            "",
        ]
    );
}

#[test]
fn an_entry_taller_than_the_pane_can_be_read_to_its_start() {
    let message = (0..12)
        .map(|n| format!("line{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut ring = ring(&["before", &message]);
    let shown = rows(&mut ring, 60, 3);
    assert!(shown[2].ends_with("line11"), "{shown:?}");

    ring.scroll(1);
    assert!(rows(&mut ring, 60, 3)[2].ends_with("line10"));

    ring.scroll(1_000);
    let shown = rows(&mut ring, 60, 3);
    assert!(shown[0].ends_with("before"), "{shown:?}");
    assert!(shown[1].ends_with("line0"), "{shown:?}");

    ring.scroll(-1);
    assert!(
        rows(&mut ring, 60, 3)[0].ends_with("line0"),
        "scrolling past the start must not have to be undone"
    );
}

#[test]
fn new_entries_do_not_move_a_log_that_is_scrolled_back() {
    let mut ring = ring(&["one", "two", "three", "four"]);
    ring.scroll(1);
    let before = rows(&mut ring, 42, 2);
    assert!(before[1].ends_with("three"), "{before:?}");

    ring.push(
        "T",
        LogLevel::Info,
        "web",
        "alpha bravo charlie delta echo foxtrot",
    );
    assert_eq!(rows(&mut ring, 42, 2), before);

    ring.toggle_auto_scroll();
    assert!(rows(&mut ring, 42, 2)[1].ends_with("foxtrot"));
}

#[test]
fn hidden_entries_do_not_move_a_log_that_is_scrolled_back() {
    let mut ring = ring(&["one", "two", "three", "four"]);
    ring.set_filter(Some(LogLevel::Info));
    ring.scroll(1);
    let before = rows(&mut ring, 42, 2);
    ring.push("T", LogLevel::Error, "web", "filtered out");
    assert_eq!(rows(&mut ring, 42, 2), before);
}

#[test]
fn a_token_that_would_wrap_stays_hidden() {
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let shown = rows(
        &mut ring(&[&format!("the token is {token} and more")]),
        42,
        5,
    )
    .concat();
    assert!(!shown.contains("ghp_a1B2"), "{shown}");
    let words: Vec<&str> = shown.split_whitespace().collect();
    assert!(words.ends_with(&["and", "more"]), "{shown}");
}

#[test]
fn a_very_long_entry_and_a_tiny_pane_render() {
    let long = "word ".repeat(20_000);
    let mut ring = ring(&[&long]);
    ring.scroll(5_000);
    for (width, height) in [(1, 1), (2, 3), (9, 2), (80, 10)] {
        rows(&mut ring, width, height);
    }
}
