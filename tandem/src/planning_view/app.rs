//! State and input handling for the Specs, Tasks, and Sprints browser window.

use std::path::PathBuf;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::data::{PlanningItem, PlanningSnapshot, PlanningTab, load_workspace, save_comment};

pub type Loader = Arc<dyn Fn() -> Result<PlanningSnapshot, String> + Send + Sync>;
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
    pub list_area: Rect,
    pub detail_area: Rect,
    loader: Loader,
    saver: CommentSaver,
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
            list_area: Rect::default(),
            detail_area: Rect::default(),
            loader,
            saver,
        };
        app.reload();
        app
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

    pub fn handle_key(&mut self, key: &KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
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
            KeyCode::Up | KeyCode::Char('k') => {
                if self.selected > 0 {
                    self.selected -= 1;
                    self.detail_scroll = 0;
                    self.dirty = true;
                }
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
            KeyCode::Char('r') => {
                self.status_msg = Some("Reloaded.".into());
                self.reload();
            }
            _ => {}
        }
    }

    pub fn handle_mouse(&mut self, mouse: &MouseEvent) {
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(&(_, tab)) = self
                    .tab_hits
                    .iter()
                    .find(|(r, _)| contains(*r, col, row))
                {
                    self.set_tab(tab);
                    return;
                }
                if self
                    .btn_comment_hit
                    .is_some_and(|r| contains(r, col, row))
                {
                    if self.current_item().is_some() {
                        self.commenting = true;
                        self.comment_input.clear();
                    }
                    self.dirty = true;
                    return;
                }
                if self.btn_reload_hit.is_some_and(|r| contains(r, col, row)) {
                    self.status_msg = Some("Reloaded.".into());
                    self.reload();
                    return;
                }
                if let Some(&(_, idx)) = self
                    .row_hits
                    .iter()
                    .find(|(r, _)| contains(*r, col, row))
                {
                    self.selected = idx;
                    self.detail_scroll = 0;
                    self.dirty = true;
                }
            }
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
