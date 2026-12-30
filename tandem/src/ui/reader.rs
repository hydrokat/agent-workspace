//! A window that shows one text: it scrolls, takes comments, and edits. It does
//! no loading or saving itself; its owner carries out the actions it returns.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};

use super::hits::{Hit, HitMap, Resolved, plain, seg};
use super::scroll::ScrollView;
use super::text::{truncate_to_width, wrap_ranges};
use super::textarea::TextArea;
use crate::sanitize::clean;

const COMMENT_ROWS: u16 = 6;
const WHEEL_ROWS: isize = 3;
const FULL_SCREEN_BELOW: (u16, u16) = (72, 20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Editable {
    Body,
    Title,
    TitleAndBody,
    /// Not editable, and why.
    No(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderDoc {
    /// Shown in the window's border, such as `TASK t-003 · Pending · rev 4`.
    pub heading: String,
    /// Empty when the text holds its own title.
    pub title: String,
    pub body: String,
    pub comments: Vec<String>,
    pub editable: Editable,
    /// Why the text takes no comments, when it does not.
    pub no_comments: Option<String>,
    /// What the user must agree to before an edit or a comment is saved.
    pub save_warning: Option<String>,
    /// Names the version that was read. It is handed back with a save.
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderAction {
    None,
    Close,
    Reload,
    Comment(String),
    Save {
        title: String,
        body: String,
        version: String,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct ReaderTheme {
    pub text: Style,
    pub dim: Style,
    pub accent: Style,
    pub heading: Style,
    pub alert: Style,
}

impl Default for ReaderTheme {
    fn default() -> Self {
        let base = Style::default();
        Self {
            text: base,
            dim: base.fg(Color::DarkGray),
            accent: base.fg(Color::Cyan),
            heading: base.fg(Color::Green).add_modifier(Modifier::BOLD),
            alert: base.fg(Color::Yellow).add_modifier(Modifier::BOLD),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    View,
    Comment,
    Edit,
    /// The newer version, looked at while a draft is kept.
    Newer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Question {
    Discard,
    Save,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Text,
    Title,
    Heading,
    Comment,
    Rule,
}

#[derive(Debug, Default)]
struct Layout {
    width: usize,
    rows: Vec<(String, RowKind)>,
}

impl Layout {
    fn fit(&mut self, doc: &ReaderDoc, width: usize) {
        if self.width == width {
            return;
        }
        self.width = width;
        self.rows.clear();
        if !doc.title.is_empty() {
            self.push(&doc.title, RowKind::Title, "");
            self.rows.push((String::new(), RowKind::Rule));
        }
        for line in clean(&doc.body).lines() {
            let kind = if line.starts_with('#') {
                RowKind::Heading
            } else {
                RowKind::Text
            };
            self.push_line(line, kind, "");
        }
        if !doc.comments.is_empty() {
            self.rows.push((String::new(), RowKind::Rule));
            let count = format!("Comments ({})", doc.comments.len());
            self.push_line(&count, RowKind::Heading, "");
            for comment in &doc.comments {
                self.push(comment, RowKind::Comment, "  ");
            }
        }
    }

    fn push(&mut self, text: &str, kind: RowKind, indent: &str) {
        for line in clean(text).split('\n') {
            self.push_line(line, kind, indent);
        }
    }

    fn push_line(&mut self, line: &str, kind: RowKind, indent: &str) {
        let line = line.replace('\t', "    ");
        for range in wrap_ranges(&line, self.width.saturating_sub(indent.len())) {
            self.rows.push((format!("{indent}{}", &line[range]), kind));
        }
    }
}

pub struct Reader {
    doc: ReaderDoc,
    newer: Option<ReaderDoc>,
    mode: Mode,
    question: Option<Question>,
    layout: Layout,
    newer_layout: Layout,
    scroll: ScrollView,
    newer_scroll: ScrollView,
    title: TextArea,
    body: TextArea,
    comment: TextArea,
    on_title: bool,
    notice: Option<String>,
    page: usize,
    title_area: Rect,
    input_area: Rect,
    hits: HitMap,
}

impl Reader {
    pub fn new(doc: ReaderDoc) -> Self {
        Self {
            doc,
            newer: None,
            mode: Mode::View,
            question: None,
            layout: Layout::default(),
            newer_layout: Layout::default(),
            scroll: ScrollView::new(),
            newer_scroll: ScrollView::new(),
            title: TextArea::new(),
            body: TextArea::new(),
            comment: TextArea::new(),
            on_title: false,
            notice: None,
            page: 10,
            title_area: Rect::default(),
            input_area: Rect::default(),
            hits: HitMap::default(),
        }
    }

    pub fn doc(&self) -> &ReaderDoc {
        &self.doc
    }

    /// Whether the user is typing, so that a refresh must not replace the text.
    pub fn is_busy(&self) -> bool {
        self.mode != Mode::View
    }

    /// Shows `doc` after a save or a reload, at the same scroll position.
    pub fn replace(&mut self, doc: ReaderDoc, notice: &str) {
        self.doc = doc;
        self.newer = None;
        self.layout = Layout::default();
        self.newer_layout = Layout::default();
        self.mode = Mode::View;
        self.question = None;
        self.notice = Some(notice.to_string());
    }

    /// Leaves the comment, which was kept, and shows the text with it: `text` is
    /// that text, or why it could not be read again.
    pub fn commented(&mut self, text: Result<ReaderDoc, String>) {
        match text {
            Ok(doc) => self.replace(doc, "Comment saved."),
            Err(reason) => {
                let notice = format!("Comment saved, but the text was not read again: {reason}");
                self.replace(self.doc.clone(), &notice);
            }
        }
    }

    /// Reports a failed action. What the user typed is kept.
    pub fn failed(&mut self, reason: &str) {
        self.notice = Some(reason.to_string());
    }

    /// Reports that the text was changed by someone else since it was opened.
    pub fn conflict(&mut self, newer: ReaderDoc) {
        self.newer = Some(newer);
        self.newer_layout = Layout::default();
        self.newer_scroll = ScrollView::new();
        self.notice = Some(
            "Not saved: the text changed since you opened it. Your draft is kept; Ctrl+R shows the newer text."
                .to_string(),
        );
    }

    pub fn handle_paste(&mut self, text: &str) {
        if self.question.is_some() {
            return;
        }
        match self.mode {
            Mode::Comment => self.comment.insert_str(text),
            Mode::Edit if self.on_title => {
                self.title.insert_str(&text.replace(['\r', '\n'], " "));
            }
            Mode::Edit => self.body.insert_str(text),
            Mode::View | Mode::Newer => {}
        }
    }

    pub fn handle_key(&mut self, key: &KeyEvent) -> ReaderAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(question) = self.question {
            return self.answer(question, key.code);
        }
        let leave = key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c'));
        match self.mode {
            Mode::View if leave => ReaderAction::Close,
            Mode::View if ctrl => ReaderAction::None,
            Mode::View => self.view_key(key.code),
            Mode::Newer if leave || (ctrl && key.code == KeyCode::Char('r')) => {
                self.mode = Mode::Edit;
                ReaderAction::None
            }
            Mode::Newer => {
                let total = self.newer_layout.rows.len();
                self.newer_scroll.handle_key(key.code, total, self.page);
                ReaderAction::None
            }
            Mode::Comment | Mode::Edit if leave => {
                if self.has_changes() {
                    self.question = Some(Question::Discard);
                } else {
                    self.discard();
                }
                ReaderAction::None
            }
            Mode::Comment | Mode::Edit if ctrl => match key.code {
                KeyCode::Char('s') => self.submit(),
                KeyCode::Char('r') if self.mode == Mode::Edit && self.newer.is_some() => {
                    self.mode = Mode::Newer;
                    ReaderAction::None
                }
                _ => ReaderAction::None,
            },
            Mode::Comment | Mode::Edit => {
                self.type_key(key);
                ReaderAction::None
            }
        }
    }

    fn view_key(&mut self, code: KeyCode) -> ReaderAction {
        self.notice = None;
        match code {
            KeyCode::Char('q') => return ReaderAction::Close,
            KeyCode::Char('r') => return ReaderAction::Reload,
            KeyCode::Char('c') => {
                if let Some(reason) = &self.doc.no_comments {
                    self.notice = Some(reason.clone());
                } else {
                    self.comment = TextArea::new();
                    self.mode = Mode::Comment;
                }
            }
            KeyCode::Char('e') => self.start_edit(),
            _ => {
                let code = match code {
                    KeyCode::Char('j') => KeyCode::Down,
                    KeyCode::Char('k') => KeyCode::Up,
                    KeyCode::Char(' ') => KeyCode::PageDown,
                    other => other,
                };
                self.scroll
                    .handle_key(code, self.layout.rows.len(), self.page);
            }
        }
        ReaderAction::None
    }

    fn start_edit(&mut self) {
        if let Editable::No(reason) = &self.doc.editable {
            self.notice = Some(format!("This text can't be edited here. {reason}"));
            return;
        }
        self.title.set_text(&clean(&self.doc.title));
        self.body.set_document(&clean(&self.doc.body));
        self.on_title = self.doc.editable == Editable::Title;
        self.mode = Mode::Edit;
    }

    fn type_key(&mut self, key: &KeyEvent) {
        let on_title = self.mode == Mode::Edit && self.on_title;
        if key.code == KeyCode::Tab {
            if self.mode == Mode::Edit && self.doc.editable == Editable::TitleAndBody {
                self.on_title = !self.on_title;
            }
            return;
        }
        if on_title && key.code == KeyCode::Enter {
            return;
        }
        let page = self.page as isize;
        let area = match self.mode {
            Mode::Comment => &mut self.comment,
            _ if on_title => &mut self.title,
            _ => &mut self.body,
        };
        match key.code {
            KeyCode::Up => area.move_rows(-1),
            KeyCode::Down => area.move_rows(1),
            KeyCode::PageUp => area.move_rows(-page),
            KeyCode::PageDown => area.move_rows(page),
            _ => {
                area.handle_key(key);
            }
        }
    }

    fn has_changes(&self) -> bool {
        match self.mode {
            Mode::Comment => !self.comment.text().trim().is_empty(),
            Mode::Edit => {
                self.title.text() != clean(&self.doc.title)
                    || self.body.text() != clean(&self.doc.body)
            }
            Mode::View | Mode::Newer => false,
        }
    }

    fn submit(&mut self) -> ReaderAction {
        if !self.has_changes() {
            self.notice = Some("Nothing to save.".to_string());
            return ReaderAction::None;
        }
        let replaces = self.mode == Mode::Edit && self.newer.is_some();
        if replaces || self.doc.save_warning.is_some() {
            self.question = Some(Question::Save);
            return ReaderAction::None;
        }
        self.save()
    }

    fn save(&self) -> ReaderAction {
        if self.mode == Mode::Comment {
            return ReaderAction::Comment(self.comment.text().trim().to_string());
        }
        ReaderAction::Save {
            title: self.title.text(),
            body: self.body.text(),
            version: self.newer.as_ref().unwrap_or(&self.doc).version.clone(),
        }
    }

    fn answer(&mut self, question: Question, code: KeyCode) -> ReaderAction {
        match code {
            KeyCode::Char('y' | 'Y') => {
                self.question = None;
                if question == Question::Save {
                    return self.save();
                }
                self.discard();
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => self.question = None,
            _ => {}
        }
        ReaderAction::None
    }

    fn discard(&mut self) {
        self.mode = Mode::View;
        self.notice = None;
        if let Some(newer) = self.newer.take() {
            self.doc = newer;
            self.layout = Layout::default();
        }
    }

    pub fn handle_mouse(&mut self, mouse: &MouseEvent) -> ReaderAction {
        let wheel = match mouse.kind {
            MouseEventKind::ScrollUp => -WHEEL_ROWS,
            MouseEventKind::ScrollDown => WHEEL_ROWS,
            MouseEventKind::Down(MouseButton::Left) => return self.click(mouse),
            _ => return ReaderAction::None,
        };
        match self.mode {
            Mode::View => {
                let total = self.layout.rows.len();
                self.scroll.handle_mouse(mouse.kind, total, self.page);
            }
            Mode::Newer => {
                let total = self.newer_layout.rows.len();
                self.newer_scroll.handle_mouse(mouse.kind, total, self.page);
            }
            Mode::Comment => self.comment.scroll_rows(wheel),
            Mode::Edit => self.body.scroll_rows(wheel),
        }
        ReaderAction::None
    }

    fn click(&mut self, mouse: &MouseEvent) -> ReaderAction {
        if let Some(Resolved::Key(key)) = self.hits.resolve(mouse, KeyCode::Up, KeyCode::Down) {
            return self.handle_key(&key);
        }
        let at = (mouse.column, mouse.row).into();
        let typing = self.question.is_none() && matches!(self.mode, Mode::Comment | Mode::Edit);
        if typing && self.input_area.contains(at) {
            let (col, row) = (at.x - self.input_area.x, at.y - self.input_area.y);
            if self.mode == Mode::Comment {
                self.comment.click_wrapped(col, row);
            } else if self.doc.editable != Editable::Title {
                self.on_title = false;
                self.body.click_wrapped(col, row);
            }
        } else if typing
            && self.title_area.contains(at)
            && self.doc.editable == Editable::TitleAndBody
        {
            self.on_title = true;
            self.title.click_wrapped(at.x - self.title_area.x, 0);
        }
        ReaderAction::None
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &ReaderTheme) {
        self.hits.clear();
        self.title_area = Rect::default();
        self.input_area = Rect::default();
        if area.width < 4 || area.height < 4 {
            return;
        }
        let window = if area.width < FULL_SCREEN_BELOW.0 || area.height < FULL_SCREEN_BELOW.1 {
            area
        } else {
            let (dx, dy) = (area.width / 16, area.height / 16);
            Rect::new(
                area.x + dx,
                area.y + dy,
                area.width - 2 * dx,
                area.height - 2 * dy,
            )
        };
        Clear.render(window, buf);
        buf.set_style(window, theme.text);
        let heading = match self.mode {
            Mode::Newer => format!(" NEWER TEXT · {} ", clean(&self.doc.heading)),
            Mode::Edit => format!(" EDIT · {} ", clean(&self.doc.heading)),
            _ => format!(" {} ", clean(&self.doc.heading)),
        };
        let room = usize::from(window.width) - 2;
        Block::default()
            .borders(Borders::ALL)
            .border_style(theme.accent)
            .title(truncate_to_width(&heading, room))
            .render(window, buf);

        let content = Rect::new(
            window.x + 2,
            window.y + 1,
            window.width.saturating_sub(4),
            window.height - 2,
        );
        let content = self.render_message(content, buf, theme);
        self.page = usize::from(content.height).max(1);
        match self.mode {
            Mode::View => {
                render_rows(
                    &mut self.layout,
                    &mut self.scroll,
                    &self.doc,
                    content,
                    buf,
                    theme,
                );
            }
            Mode::Newer => {
                if let Some(newer) = &self.newer {
                    let layout = &mut self.newer_layout;
                    render_rows(layout, &mut self.newer_scroll, newer, content, buf, theme);
                }
            }
            Mode::Comment => self.render_comment(content, buf, theme),
            Mode::Edit => self.render_edit(content, buf, theme),
        }
        self.render_footer(window, buf, theme);
    }

    /// Draws the open question or the last notice at the bottom of `area` and
    /// returns what is left of it.
    fn render_message(&mut self, area: Rect, buf: &mut Buffer, theme: &ReaderTheme) -> Rect {
        let message = match self.question {
            Some(Question::Discard) => "Discard your unsaved changes?".to_string(),
            Some(Question::Save) => {
                let mut text = String::new();
                if self.newer.is_some() {
                    text.push_str("This replaces the newer text with your draft. ");
                }
                text.push_str(self.doc.save_warning.as_deref().unwrap_or_default());
                format!("{} Save anyway?", text.trim_end())
            }
            None => match &self.notice {
                Some(notice) => clean(notice).replace('\n', " "),
                None => return area,
            },
        };
        let rows = wrap_ranges(&message, usize::from(area.width));
        let shown = (rows.len() as u16).min(area.height / 2);
        let top = area.bottom() - shown;
        for (i, range) in rows.into_iter().take(usize::from(shown)).enumerate() {
            let y = top + i as u16;
            buf.set_stringn(
                area.x,
                y,
                &message[range],
                usize::from(area.width),
                theme.alert,
            );
        }
        Rect::new(area.x, area.y, area.width, area.height - shown)
    }

    fn render_comment(&mut self, area: Rect, buf: &mut Buffer, theme: &ReaderTheme) {
        let input = COMMENT_ROWS.min(area.height.saturating_sub(1));
        let text_rows = area.height.saturating_sub(input + 1);
        let above = Rect::new(area.x, area.y, area.width, text_rows);
        render_rows(
            &mut self.layout,
            &mut self.scroll,
            &self.doc,
            above,
            buf,
            theme,
        );
        if area.height == 0 {
            return;
        }
        let label = "Your comment";
        buf.set_stringn(
            area.x,
            above.bottom(),
            label,
            usize::from(area.width),
            theme.heading,
        );
        self.input_area = Rect::new(area.x, above.bottom() + 1, area.width, input);
        self.comment.focused = true;
        self.comment
            .render_wrapped(self.input_area, buf, theme.text);
    }

    fn render_edit(&mut self, area: Rect, buf: &mut Buffer, theme: &ReaderTheme) {
        let mut body = area;
        if matches!(self.doc.editable, Editable::Title | Editable::TitleAndBody) && area.height > 1
        {
            let label = "Title: ";
            buf.set_stringn(
                area.x,
                area.y,
                label,
                usize::from(area.width),
                theme.heading,
            );
            let used = (label.len() as u16).min(area.width);
            self.title_area = Rect::new(area.x + used, area.y, area.width - used, 1);
            self.title.focused = self.on_title;
            self.title.render_wrapped(self.title_area, buf, theme.text);
            body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        }
        self.input_area = body;
        self.body.focused = !self.on_title;
        let style = if self.doc.editable == Editable::Title {
            theme.dim
        } else {
            theme.text
        };
        self.body.render_wrapped(body, buf, style);
        let (first, total) = self.body.scroll_state();
        render_scroll_bar(body, first, total, buf, theme);
    }

    fn render_footer(&mut self, window: Rect, buf: &mut Buffer, theme: &ReaderTheme) {
        let hints = if self.question.is_some() {
            vec![seg("y yes", Hit::ch('y')), seg("n no", Hit::ch('n'))]
        } else {
            match self.mode {
                Mode::View => vec![
                    seg("Esc close", Hit::key(KeyCode::Esc)),
                    seg("c comment", Hit::ch('c')),
                    seg("e edit", Hit::ch('e')),
                    seg("r reload", Hit::ch('r')),
                    plain("↑↓ PgUp/PgDn wheel scroll"),
                ],
                Mode::Newer => vec![seg("Esc back to your draft", Hit::key(KeyCode::Esc))],
                Mode::Comment | Mode::Edit => {
                    let mut hints = vec![
                        seg("Ctrl+S save", Hit::ctrl('s')),
                        seg("Esc cancel", Hit::key(KeyCode::Esc)),
                    ];
                    if self.mode == Mode::Edit {
                        if self.doc.editable == Editable::TitleAndBody {
                            hints.push(seg("Tab title/text", Hit::key(KeyCode::Tab)));
                        }
                        if self.newer.is_some() {
                            hints.push(seg("Ctrl+R newer text", Hit::ctrl('r')));
                        }
                    }
                    hints
                }
            }
        };
        let line = Rect::new(
            window.x + 2,
            window.bottom() - 1,
            window.width.saturating_sub(4),
            1,
        );
        self.hits.put_hints(buf, line, &hints, " · ", theme.accent);
    }
}

fn render_rows(
    layout: &mut Layout,
    scroll: &mut ScrollView,
    doc: &ReaderDoc,
    area: Rect,
    buf: &mut Buffer,
    theme: &ReaderTheme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    layout.fit(doc, usize::from(area.width).saturating_sub(1).max(1));
    scroll.clamp(layout.rows.len(), usize::from(area.height));
    let visible = layout.rows.iter().skip(scroll.offset);
    for (i, (text, kind)) in visible.take(usize::from(area.height)).enumerate() {
        let y = area.y + i as u16;
        let style = match kind {
            RowKind::Text => theme.text,
            RowKind::Title => theme.text.add_modifier(Modifier::BOLD),
            RowKind::Heading => theme.heading,
            RowKind::Comment => theme.alert,
            RowKind::Rule => theme.dim,
        };
        if *kind == RowKind::Rule {
            buf.set_string(area.x, y, "─".repeat(layout.width), style);
        } else {
            buf.set_stringn(area.x, y, text, usize::from(area.width), style);
        }
    }
    render_scroll_bar(area, scroll.offset, layout.rows.len(), buf, theme);
}

/// Draws a scroll bar on the window border, two columns right of `area`'s text.
fn render_scroll_bar(
    area: Rect,
    first: usize,
    total: usize,
    buf: &mut Buffer,
    theme: &ReaderTheme,
) {
    let height = usize::from(area.height);
    if height == 0 || total <= height {
        return;
    }
    let thumb = (height * height / total).max(1);
    let top = first * (height - thumb) / (total - height);
    let x = area.right() + 1;
    for i in top..top + thumb {
        buf.set_string(x, area.y + i as u16, "█", theme.accent);
    }
}
