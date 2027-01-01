//! State and input handling for the planning browser window.

use std::path::PathBuf;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::data::{PlanningItem, PlanningSnapshot, PlanningTab, load_workspace, save_comment};
use super::delete::delete_in_workspace;
use super::texts::{SaveOutcome, open_document, save_document};

use crate::sanitize::clean;
use crate::ui::reader::{Reader, ReaderAction, ReaderDoc};

pub type Loader = Arc<dyn Fn() -> Result<PlanningSnapshot, String> + Send + Sync>;
/// Opens a document by its id.
pub type TextOpener = Arc<dyn Fn(&str) -> Result<ReaderDoc, String> + Send + Sync>;
/// Saves a document: its id, title, text, and the version that was opened.
pub type TextSaver =
    Arc<dyn Fn(&str, &str, &str, &str) -> Result<SaveOutcome, String> + Send + Sync>;
pub type Deleter = Arc<dyn Fn(&PlanningItem) -> Result<(), String> + Send + Sync>;
pub type CommentSaver = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;

pub struct PlanningApp {
    pub workspace: PathBuf,
    pub snapshot: PlanningSnapshot,
    pub tab: PlanningTab,
    pub selected: usize,
    pub list_scroll: usize,
    pub detail_scroll: usize,
    pub commenting: bool,
    pub comment_input: String,
    pub status_msg: Option<String>,
    pub dirty: bool,
    pub quit: bool,
    pub tab_hits: Vec<(Rect, PlanningTab)>,
    pub row_hits: Vec<(Rect, usize)>,
    pub btn_comment_hit: Option<Rect>,
    pub btn_reload_hit: Option<Rect>,
    pub btn_delete_hit: Option<Rect>,
    /// The item that `y` would delete.
    pub confirming: Option<PlanningItem>,
    pub deleter: Deleter,
    pub list_area: Rect,
    pub detail_area: Rect,
    loader: Loader,
    saver: CommentSaver,
    opener: TextOpener,
    text_saver: TextSaver,
    /// The open window and the id of the document in it.
    pub reader: Option<(String, Reader)>,
}

impl PlanningApp {
    pub fn new(workspace: PathBuf) -> Self {
        let ws_load = workspace.clone();
        let ws_save = workspace.clone();
        Self::with_io(
            workspace,
            Arc::new(move || load_workspace(&ws_load)),
            Arc::new(move |doc_id, text| save_comment(&ws_save, doc_id, text)),
        )
    }

    pub fn with_io(workspace: PathBuf, loader: Loader, saver: CommentSaver) -> Self {
        let (open_in, save_in, delete_in) =
            (workspace.clone(), workspace.clone(), workspace.clone());
        let mut app = Self {
            workspace,
            snapshot: PlanningSnapshot::default(),
            tab: PlanningTab::Sprints,
            selected: 0,
            list_scroll: 0,
            detail_scroll: 0,
            commenting: false,
            comment_input: String::new(),
            status_msg: None,
            dirty: true,
            quit: false,
            tab_hits: Vec::new(),
            row_hits: Vec::new(),
            btn_comment_hit: None,
            btn_reload_hit: None,
            btn_delete_hit: None,
            confirming: None,
            deleter: Arc::new(move |item| delete_in_workspace(&delete_in, item)),
            list_area: Rect::default(),
            detail_area: Rect::default(),
            loader,
            saver,
            opener: Arc::new(move |id| open_document(&open_in, id)),
            text_saver: Arc::new(move |id, title, body, version| {
                save_document(&save_in, id, title, body, version)
            }),
            reader: None,
        };
        app.reload();
        app
    }

    pub fn open_selected(&mut self) {
        self.dirty = true;
        let Some(id) = self.current_item().map(|item| item.doc_id.clone()) else {
            self.status_msg = Some("Nothing selected to open.".into());
            return;
        };
        match (self.opener)(&id) {
            Ok(doc) => self.reader = Some((id, Reader::new(doc))),
            Err(reason) => self.status_msg = Some(format!("Could not open it: {reason}")),
        }
    }

    fn reader_action(&mut self, action: ReaderAction) {
        self.dirty = true;
        let Some((id, reader)) = self.reader.as_mut() else {
            return;
        };
        match action {
            ReaderAction::None => return,
            ReaderAction::Close => {
                self.reader = None;
                return;
            }
            ReaderAction::Reload => match (self.opener)(id) {
                Ok(doc) => reader.replace(doc, "Reloaded."),
                Err(reason) => reader.failed(&reason),
            },
            ReaderAction::Comment(text) => match (self.saver)(id, &text) {
                Ok(()) => reader.commented((self.opener)(id)),
                Err(reason) => reader.failed(&reason),
            },
            ReaderAction::Save {
                title,
                body,
                version,
            } => match (self.text_saver)(id, &title, &body, &version) {
                Ok(SaveOutcome::Saved(doc)) => reader.replace(doc, "Saved."),
                Ok(SaveOutcome::Conflict(newer)) => reader.conflict(newer),
                Err(reason) => reader.failed(&format!("Not saved: {reason}")),
            },
        }
        self.reload();
    }

    /// Pasted text goes to the open window or comment, never to the shortcuts.
    pub fn handle_paste(&mut self, text: &str) {
        self.dirty = true;
        if let Some((_, reader)) = self.reader.as_mut() {
            reader.handle_paste(text);
        } else if self.commenting {
            let line = text.trim_end().replace(['\r', '\n', '\t'], " ");
            self.comment_input.push_str(&clean(&line));
        }
    }

    pub fn items(&self) -> &[PlanningItem] {
        self.snapshot.items(self.tab)
    }

    pub fn current_item(&self) -> Option<&PlanningItem> {
        self.items().get(self.selected)
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    pub fn reload(&mut self) {
        match (self.loader)() {
            Ok(snap) => {
                self.snapshot = snap;
                let len = self.items().len();
                if len == 0 {
                    self.selected = 0;
                    self.list_scroll = 0;
                } else if self.selected >= len {
                    self.selected = len - 1;
                }
            }
            Err(err) => {
                self.status_msg = Some(format!("Load failed: {err}"));
            }
        }
        self.dirty = true;
    }

    pub fn set_tab(&mut self, tab: PlanningTab) {
        if self.tab != tab {
            self.tab = tab;
            self.selected = 0;
            self.list_scroll = 0;
            self.detail_scroll = 0;
            self.status_msg = None;
            self.dirty = true;
        }
    }

    pub fn submit_comment(&mut self) {
        let Some(item) = self.current_item() else {
            self.commenting = false;
            self.comment_input.clear();
            self.status_msg = Some("Select an item before commenting.".into());
            self.dirty = true;
            return;
        };
        let doc_id = item.doc_id.clone();
        let text = self.comment_input.trim().to_string();
        if text.is_empty() {
            self.commenting = false;
            self.comment_input.clear();
            self.dirty = true;
            return;
        }
        match (self.saver)(&doc_id, &text) {
            Ok(()) => {
                self.commenting = false;
                self.comment_input.clear();
                self.status_msg = Some("Comment saved for the next agent pass.".into());
                self.reload();
            }
            Err(err) => {
                self.status_msg = Some(format!("Comment failed: {err}"));
            }
        }
        self.dirty = true;
    }

    fn ask_to_delete(&mut self) {
        if !self.tab.needs_store() {
            self.status_msg = Some("Only ideas and reports can be deleted.".into());
        } else if let Some(item) = self.current_item() {
            self.confirming = Some(item.clone());
        } else {
            self.status_msg = Some("Nothing selected to delete.".into());
        }
        self.dirty = true;
    }

    fn answer_delete(&mut self, delete: bool) {
        let Some(item) = self.confirming.take() else {
            return;
        };
        self.status_msg = Some(if !delete {
            "Kept.".into()
        } else {
            match (self.deleter)(&item) {
                Ok(()) => {
                    self.reload();
                    self.detail_scroll = 0;
                    "Deleted.".into()
                }
                Err(reason) => format!("Not deleted: {reason}"),
            }
        });
        self.dirty = true;
    }

    pub fn handle_key(&mut self, key: &KeyEvent) {
        if let Some((_, reader)) = self.reader.as_mut() {
            let action = reader.handle_key(key);
            self.reader_action(action);
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }

        if self.confirming.is_some() {
            self.answer_delete(matches!(key.code, KeyCode::Char('y' | 'Y')));
            return;
        }

        if self.commenting {
            match key.code {
                KeyCode::Esc => {
                    self.commenting = false;
                    self.comment_input.clear();
                    self.status_msg = Some("Comment cancelled.".into());
                    self.dirty = true;
                }
                KeyCode::Backspace => {
                    self.comment_input.pop();
                    self.dirty = true;
                }
                KeyCode::Enter => self.submit_comment(),
                KeyCode::Char(c) if !c.is_control() => {
                    self.comment_input.push(c);
                    self.dirty = true;
                }
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => self.set_tab(self.tab.next()),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => self.set_tab(self.tab.prev()),
            KeyCode::Char('1') => self.set_tab(PlanningTab::Sprints),
            KeyCode::Char('2') => self.set_tab(PlanningTab::Specs),
            KeyCode::Char('3') => self.set_tab(PlanningTab::Tasks),
            KeyCode::Char('4') => self.set_tab(PlanningTab::Ideas),
            KeyCode::Char('5') => self.set_tab(PlanningTab::Feasibility),
            KeyCode::Up | KeyCode::Char('k') if self.selected > 0 => {
                self.selected -= 1;
                self.detail_scroll = 0;
                self.dirty = true;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = self.items().len();
                if self.selected + 1 < len {
                    self.selected += 1;
                    self.detail_scroll = 0;
                    self.dirty = true;
                }
            }
            KeyCode::Char('J') | KeyCode::PageDown => {
                self.detail_scroll = self.detail_scroll.saturating_add(5);
                self.dirty = true;
            }
            KeyCode::Char('K') | KeyCode::PageUp => {
                self.detail_scroll = self.detail_scroll.saturating_sub(5);
                self.dirty = true;
            }
            KeyCode::Char('c') => {
                if self.current_item().is_some() {
                    self.commenting = true;
                    self.comment_input.clear();
                    self.status_msg = None;
                } else {
                    self.status_msg = Some("Nothing selected to comment on.".into());
                }
                self.dirty = true;
            }
            KeyCode::Char('d') => self.ask_to_delete(),
            KeyCode::Enter => self.open_selected(),
            KeyCode::Char('r') => {
                self.status_msg = Some("Reloaded.".into());
                self.reload();
            }
            _ => {}
        }
    }

    pub fn handle_mouse(&mut self, mouse: &MouseEvent) {
        if let Some((_, reader)) = self.reader.as_mut() {
            let action = reader.handle_mouse(mouse);
            self.reader_action(action);
            return;
        }
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.confirming.is_some() {
                    self.answer_delete(false);
                    return;
                }
                if let Some(&(_, tab)) = self.tab_hits.iter().find(|(r, _)| contains(*r, col, row))
                {
                    self.set_tab(tab);
                    return;
                }
                if self.btn_comment_hit.is_some_and(|r| contains(r, col, row)) {
                    if self.current_item().is_some() {
                        self.commenting = true;
                        self.comment_input.clear();
                    }
                    self.dirty = true;
                    return;
                }
                if self.btn_delete_hit.is_some_and(|r| contains(r, col, row)) {
                    self.ask_to_delete();
                    return;
                }
                if self.btn_reload_hit.is_some_and(|r| contains(r, col, row)) {
                    self.status_msg = Some("Reloaded.".into());
                    self.reload();
                    return;
                }
                if let Some(&(_, idx)) = self.row_hits.iter().find(|(r, _)| contains(*r, col, row))
                {
                    if self.selected == idx && !self.commenting {
                        self.open_selected();
                        return;
                    }
                    self.selected = idx;
                    self.detail_scroll = 0;
                    self.dirty = true;
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if self.confirming.is_some() => {}
            MouseEventKind::ScrollUp => {
                if contains(self.detail_area, col, row) {
                    self.detail_scroll = self.detail_scroll.saturating_sub(3);
                    self.dirty = true;
                } else if self.selected > 0 {
                    self.selected -= 1;
                    self.detail_scroll = 0;
                    self.dirty = true;
                }
            }
            MouseEventKind::ScrollDown => {
                if contains(self.detail_area, col, row) {
                    self.detail_scroll = self.detail_scroll.saturating_add(3);
                    self.dirty = true;
                } else if self.selected + 1 < self.items().len() {
                    self.selected += 1;
                    self.detail_scroll = 0;
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }
}

fn contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x && col < rect.x + rect.width && row >= rect.y && row < rect.y + rect.height
}
