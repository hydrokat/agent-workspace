//! The window that shows one text, and the text box it edits with.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::ui::reader::{Editable, Reader, ReaderAction, ReaderDoc, ReaderTheme};
use tandem::ui::text::wrap_ranges;
use tandem::ui::textarea::TextArea;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn wheel(kind: MouseEventKind) -> MouseEvent {
    MouseEvent {
        kind,
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    }
}

fn doc(body: &str) -> ReaderDoc {
    ReaderDoc {
        heading: "TASK t-003 · Pending · rev 4".into(),
        title: "Wrap long messages".into(),
        body: body.into(),
        comments: vec!["please check".into()],
        editable: Editable::Body,
        no_comments: None,
        save_warning: None,
        version: "4".into(),
    }
}

fn draw(reader: &mut Reader, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    reader.render(area, &mut buf, &ReaderTheme::default());
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn type_text(reader: &mut Reader, text: &str) {
    for c in text.chars() {
        reader.handle_key(&key(KeyCode::Char(c)));
    }
}

#[test]
fn wrapped_ranges_keep_every_character_and_fit_the_width() {
    for (text, width) in [
        ("one two three four", 7),
        ("averyveryverylongword x", 5),
        ("日本語のテキスト", 5),
        ("", 4),
        ("a\tb", 1),
        ("日本", 1),
    ] {
        let ranges = wrap_ranges(text, width);
        let joined: String = ranges.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(joined, text);
        for r in &ranges {
            let part = &text[r.clone()];
            let cols = unicode_width::UnicodeWidthStr::width(part.trim_end());
            assert!(cols <= width || part.chars().count() == 1, "{part:?}");
        }
    }
}

#[test]
fn long_text_wraps_and_scrolls_to_its_end() {
    let body = format!("{} LASTWORD", "word ".repeat(400));
    let mut reader = Reader::new(doc(&body));
    let first = draw(&mut reader, 60, 20);
    assert!(first.contains("TASK t-003"));
    assert!(first.contains("Wrap long messages"));
    assert!(!first.contains("LASTWORD"));
    assert!(first.contains('█'));

    reader.handle_key(&key(KeyCode::End));
    let last = draw(&mut reader, 60, 20);
    assert!(last.contains("LASTWORD"));
    assert!(last.contains("Comments (1)"));
    assert!(last.contains("please check"));

    reader.handle_key(&key(KeyCode::Home));
    assert_eq!(draw(&mut reader, 60, 20), first);
    reader.handle_mouse(&wheel(MouseEventKind::ScrollDown));
    assert_ne!(draw(&mut reader, 60, 20), first);
    reader.handle_mouse(&wheel(MouseEventKind::ScrollUp));
    assert_eq!(draw(&mut reader, 60, 20), first);
}

#[test]
fn comments_take_several_lines_and_paste() {
    let mut reader = Reader::new(doc("body"));
    draw(&mut reader, 80, 24);
    reader.handle_key(&key(KeyCode::Char('c')));
    type_text(&mut reader, "one");
    reader.handle_key(&key(KeyCode::Enter));
    reader.handle_paste("two\rthree\x1b[31m");
    assert!(draw(&mut reader, 80, 24).contains("three"));
    assert_eq!(
        reader.handle_key(&ctrl('s')),
        ReaderAction::Comment("one\ntwo\nthree".into())
    );
    reader.failed("store is down");
    let shown = draw(&mut reader, 80, 24);
    assert!(shown.contains("store is down") && shown.contains("three"));
    reader.replace(doc("body"), "Comment saved.");
    assert!(draw(&mut reader, 80, 24).contains("Comment saved."));
    assert_eq!(reader.handle_key(&key(KeyCode::Esc)), ReaderAction::Close);
}

#[test]
fn an_empty_comment_is_not_sent() {
    let mut reader = Reader::new(doc("body"));
    reader.handle_key(&key(KeyCode::Char('c')));
    type_text(&mut reader, "  ");
    assert_eq!(reader.handle_key(&ctrl('s')), ReaderAction::None);
}

#[test]
fn an_edit_keeps_the_rest_of_the_text_exactly() {
    let body = "# Head\n\n\ttabbed\nlast\n\n";
    let mut reader = Reader::new(doc(body));
    draw(&mut reader, 80, 24);
    reader.handle_key(&key(KeyCode::Char('e')));
    type_text(&mut reader, "X");
    assert_eq!(
        reader.handle_key(&ctrl('s')),
        ReaderAction::Save {
            title: "Wrap long messages".into(),
            body: format!("X{body}"),
            version: "4".into(),
        }
    );
}

#[test]
fn unsaved_changes_are_never_dropped_without_asking() {
    let mut reader = Reader::new(doc("body"));
    reader.handle_key(&key(KeyCode::Char('e')));
    type_text(&mut reader, "X");
    for leave in [key(KeyCode::Esc), ctrl('c')] {
        assert_eq!(reader.handle_key(&leave), ReaderAction::None);
        assert!(draw(&mut reader, 80, 24).contains("Discard"));
        reader.handle_key(&key(KeyCode::Char('n')));
        assert!(draw(&mut reader, 80, 24).contains("Xbody"));
    }
    reader.handle_key(&key(KeyCode::Esc));
    reader.handle_key(&key(KeyCode::Char('y')));
    assert!(!draw(&mut reader, 80, 24).contains("Xbody"));
    assert_eq!(reader.handle_key(&key(KeyCode::Esc)), ReaderAction::Close);
}

#[test]
fn leaving_an_unchanged_edit_does_not_ask() {
    let mut reader = Reader::new(doc("body"));
    reader.handle_key(&key(KeyCode::Char('e')));
    reader.handle_key(&key(KeyCode::Esc));
    assert_eq!(reader.handle_key(&key(KeyCode::Esc)), ReaderAction::Close);
}

#[test]
fn a_conflict_keeps_the_draft_and_overwrites_only_after_a_yes() {
    let mut reader = Reader::new(doc("body"));
    reader.handle_key(&key(KeyCode::Char('e')));
    type_text(&mut reader, "mine ");
    let mut newer = doc("theirs");
    newer.version = "5".into();
    reader.conflict(newer);
    let shown = draw(&mut reader, 100, 24);
    assert!(shown.contains("mine body"));

    reader.handle_key(&ctrl('r'));
    let peek = draw(&mut reader, 100, 24);
    assert!(peek.contains("theirs") && !peek.contains("mine body"));
    reader.handle_key(&key(KeyCode::Esc));
    assert!(draw(&mut reader, 100, 24).contains("mine body"));

    assert_eq!(reader.handle_key(&ctrl('s')), ReaderAction::None);
    assert_eq!(
        reader.handle_key(&key(KeyCode::Char('y'))),
        ReaderAction::Save {
            title: "Wrap long messages".into(),
            body: "mine body".into(),
            version: "5".into(),
        }
    );
}

#[test]
fn discarding_after_a_conflict_shows_the_newer_text() {
    let mut reader = Reader::new(doc("body"));
    reader.handle_key(&key(KeyCode::Char('e')));
    type_text(&mut reader, "mine ");
    reader.conflict(doc("theirs"));
    reader.handle_key(&key(KeyCode::Esc));
    reader.handle_key(&key(KeyCode::Char('y')));
    assert!(draw(&mut reader, 100, 24).contains("theirs"));
}

#[test]
fn a_warning_is_confirmed_before_saving() {
    let mut warned = doc("body");
    warned.save_warning = Some("This plan is approved.".into());
    let mut reader = Reader::new(warned);
    reader.handle_key(&key(KeyCode::Char('e')));
    type_text(&mut reader, "X");
    assert_eq!(reader.handle_key(&ctrl('s')), ReaderAction::None);
    assert!(draw(&mut reader, 100, 24).contains("This plan is approved."));
    assert!(matches!(
        reader.handle_key(&key(KeyCode::Char('y'))),
        ReaderAction::Save { .. }
    ));
}

#[test]
fn a_warning_is_confirmed_before_a_comment_too() {
    let mut warned = doc("body");
    warned.save_warning = Some("This plan is approved.".into());
    let mut reader = Reader::new(warned);
    reader.handle_key(&key(KeyCode::Char('c')));
    type_text(&mut reader, "hi");
    assert_eq!(reader.handle_key(&ctrl('s')), ReaderAction::None);
    assert_eq!(
        reader.handle_key(&key(KeyCode::Char('y'))),
        ReaderAction::Comment("hi".into())
    );
}

#[test]
fn a_kept_comment_is_not_offered_again_when_the_text_cannot_be_read() {
    let mut reader = Reader::new(doc("body"));
    reader.handle_key(&key(KeyCode::Char('c')));
    type_text(&mut reader, "hi");
    reader.handle_key(&ctrl('s'));
    reader.commented(Err("gone".into()));
    assert!(!reader.is_busy());
    let shown = draw(&mut reader, 100, 24);
    assert!(shown.contains("Comment saved, but") && shown.contains("gone"));
}

#[test]
fn a_read_only_text_says_why_and_still_takes_comments() {
    let mut locked = doc("body");
    locked.editable = Editable::No("It contains hidden secrets.".into());
    let mut reader = Reader::new(locked);
    reader.handle_key(&key(KeyCode::Char('e')));
    assert!(draw(&mut reader, 100, 24).contains("It contains hidden secrets."));
    assert_eq!(reader.handle_key(&ctrl('s')), ReaderAction::None);
    reader.handle_key(&key(KeyCode::Char('c')));
    type_text(&mut reader, "ok");
    assert_eq!(
        reader.handle_key(&ctrl('s')),
        ReaderAction::Comment("ok".into())
    );
}

#[test]
fn a_text_without_comments_says_why() {
    let mut task = doc("body");
    task.no_comments = Some("Nowhere to keep one.".into());
    let mut reader = Reader::new(task);
    reader.handle_key(&key(KeyCode::Char('c')));
    assert!(draw(&mut reader, 80, 24).contains("Nowhere to keep one."));
    assert!(!reader.is_busy());
}

#[test]
fn a_title_is_edited_next_to_the_text_or_alone() {
    let mut idea = doc("body");
    idea.editable = Editable::TitleAndBody;
    let mut reader = Reader::new(idea);
    reader.handle_key(&key(KeyCode::Char('e')));
    type_text(&mut reader, "B");
    reader.handle_key(&key(KeyCode::Tab));
    type_text(&mut reader, "!");
    reader.handle_key(&key(KeyCode::Enter));
    assert!(matches!(
        reader.handle_key(&ctrl('s')),
        ReaderAction::Save { title, body, .. }
            if title == "Wrap long messages!" && body == "Bbody"
    ));

    let mut task = doc("No document.");
    task.editable = Editable::Title;
    let mut reader = Reader::new(task);
    reader.handle_key(&key(KeyCode::Char('e')));
    type_text(&mut reader, "?");
    assert!(matches!(
        reader.handle_key(&ctrl('s')),
        ReaderAction::Save { title, body, .. }
            if title == "Wrap long messages?" && body == "No document."
    ));
}

#[test]
fn escapes_are_not_drawn() {
    let mut nasty = doc("safe\x1b]0;owned\x07 \x1b[2Jtext");
    nasty.title = "ti\x1b[31mtle".into();
    nasty.comments = vec!["co\x1b[2Jmment".into()];
    let shown = draw(&mut Reader::new(nasty), 80, 24);
    assert!(shown.contains("safe text") && shown.contains("title") && shown.contains("comment"));
    assert!(!shown.contains('\x1b') && !shown.contains("owned"));
}

#[test]
fn every_size_is_drawn_without_a_panic() {
    let body = "日本語 text\twith tabs\n".repeat(30);
    for width in 0..45 {
        for height in 0..14 {
            let mut idea = doc(&body);
            idea.editable = Editable::TitleAndBody;
            let mut reader = Reader::new(idea);
            draw(&mut reader, width, height);
            reader.handle_key(&key(KeyCode::Char('c')));
            draw(&mut reader, width, height);
            reader.handle_key(&key(KeyCode::Esc));
            reader.handle_key(&key(KeyCode::Char('e')));
            reader.handle_key(&key(KeyCode::Down));
            draw(&mut reader, width, height);
            reader.handle_key(&key(KeyCode::Char('x')));
            reader.handle_key(&key(KeyCode::Esc));
            draw(&mut reader, width, height);
        }
    }
}

#[test]
fn a_two_megabyte_text_scrolls_and_edits() {
    let body = "a long line of words that wraps in the window\n".repeat(45_000);
    let mut reader = Reader::new(doc(&body));
    draw(&mut reader, 40, 24);
    let started = std::time::Instant::now();
    for _ in 0..200 {
        reader.handle_key(&key(KeyCode::PageDown));
        draw(&mut reader, 40, 24);
    }
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    reader.handle_key(&key(KeyCode::Char('e')));
    type_text(&mut reader, "X");
    assert!(draw(&mut reader, 40, 24).contains("Xa long line"));
}

#[test]
fn footer_buttons_work_with_the_mouse() {
    let mut reader = Reader::new(doc("body"));
    let shown = draw(&mut reader, 80, 24);
    let (row, line) = shown
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("c comment"))
        .unwrap();
    let column = line.split("c comment").next().unwrap().chars().count();
    reader.handle_mouse(&MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    });
    type_text(&mut reader, "hi");
    assert_eq!(
        reader.handle_key(&ctrl('s')),
        ReaderAction::Comment("hi".into())
    );
}

#[test]
fn the_text_box_scrolls_to_the_cursor_and_moves_by_screen_row() {
    let mut area = TextArea::new();
    area.set_document("aaa bbb ccc\nend");
    let rect = Rect::new(0, 0, 5, 2);
    let mut buf = Buffer::empty(rect);
    area.focused = true;
    area.render_wrapped(rect, &mut buf, ratatui::style::Style::default());
    area.move_rows(1);
    assert_eq!((area.cursor_row, area.cursor_col), (0, 4));
    area.move_rows(2);
    assert_eq!((area.cursor_row, area.cursor_col), (1, 0));
    let mut buf = Buffer::empty(rect);
    area.render_wrapped(rect, &mut buf, ratatui::style::Style::default());
    assert_eq!(buf[(0, 1)].symbol(), "e");
}

#[test]
fn the_text_box_puts_the_cursor_after_the_last_wide_character() {
    let mut area = TextArea::new();
    area.set_text("日本");
    assert_eq!(area.cursor_col, 2);
    area.handle_key(&key(KeyCode::Backspace));
    assert_eq!(area.text(), "日");
}
