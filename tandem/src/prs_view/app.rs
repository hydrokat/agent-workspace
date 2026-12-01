use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::prs::{self, EMPTY_MESSAGE, GhRunner, PrItem, RepoPrs, RepoStatus, StateFilter};
use crate::ui::link::{ProcessUrlSpawner, UrlSpawner, open_pr_url};

pub(super) type CacheKey = (String, StateFilter);

pub(super) enum Entry {
    Loading,
    Loaded(RepoPrs),
}

pub struct PrsApp {
    workspace: PathBuf,
    runner: GhRunner,
    repos: Vec<String>,
    active: usize,
    filter: StateFilter,
    selected: usize,
    scroll: usize,
    cache: HashMap<CacheKey, Entry>,
    tx: Sender<(CacheKey, RepoPrs)>,
    rx: Receiver<(CacheKey, RepoPrs)>,
    quit: bool,
    status_msg: Option<String>,
    dirty: bool,
    pub(super) now: DateTime<Utc>,
    pub(super) tab_hits: Vec<(Rect, usize)>,
    pub(super) filter_hits: Vec<(Rect, StateFilter)>,
    pub(super) row_hits: Vec<(Rect, usize)>,
}

impl PrsApp {
    pub fn new(workspace: PathBuf, runner: GhRunner) -> Self {
        let repos = prs::repos::discover(&workspace)
            .into_iter()
            .map(|r| r.name)
            .collect();
        let (tx, rx) = channel();
        let mut app = Self {
            workspace,
            runner,
            repos,
            active: 0,
            filter: StateFilter::Open,
            selected: 0,
            scroll: 0,
            cache: HashMap::new(),
            tx,
            rx,
            quit: false,
            status_msg: None,
            dirty: true,
            now: Utc::now(),
            tab_hits: Vec::new(),
            filter_hits: Vec::new(),
            row_hits: Vec::new(),
        };
        app.request_active();
        app
    }

    pub fn with_now(mut self, now: DateTime<Utc>) -> Self {
        self.now = now;
        self
    }

    pub fn repo_names(&self) -> &[String] {
        &self.repos
    }

    pub fn active_repo(&self) -> usize {
        self.active
    }

    pub fn filter(&self) -> StateFilter {
        self.filter
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    pub fn status_msg(&self) -> Option<&str> {
        self.status_msg.as_deref()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    pub fn is_loading(&self) -> bool {
        self.active_key()
            .map(|k| matches!(self.cache.get(&k), Some(Entry::Loading)))
            .unwrap_or(false)
    }

    pub fn empty_message(&self) -> &'static str {
        EMPTY_MESSAGE
    }

    pub(super) fn active_key(&self) -> Option<CacheKey> {
        self.repos
            .get(self.active)
            .map(|name| (name.clone(), self.filter))
    }

    pub(super) fn active_entry(&self) -> Option<&Entry> {
        self.active_key().and_then(|k| self.cache.get(&k))
    }

    pub fn active_prs(&self) -> &[PrItem] {
        match self.active_entry() {
            Some(Entry::Loaded(repo)) if repo.status == RepoStatus::Ok => &repo.prs,
            _ => &[],
        }
    }

    fn request_active(&mut self) {
        let Some(key) = self.active_key() else {
            return;
        };
        if self.cache.contains_key(&key) {
            return;
        }
        self.fetch(key);
    }

    fn fetch(&mut self, key: CacheKey) {
        self.cache.insert(key.clone(), Entry::Loading);
        let tx = self.tx.clone();
        let runner = Arc::clone(&self.runner);
        let workspace = self.workspace.clone();
        std::thread::spawn(move || {
            let repo = match prs::list(&workspace, key.1, Some(&key.0), &runner) {
                Ok(mut result) => result.repos.pop().unwrap_or_else(|| unavailable(&key.0)),
                Err(_) => unavailable(&key.0),
            };
            let _ = tx.send((key, repo));
        });
        self.dirty = true;
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((key, repo)) = self.rx.try_recv() {
            self.cache.insert(key, Entry::Loaded(repo));
            changed = true;
        }
        if changed {
            self.clamp_selection();
            self.dirty = true;
        }
        changed
    }

    fn clamp_selection(&mut self) {
        let len = self.active_prs().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub fn select_repo(&mut self, index: usize) {
        if index >= self.repos.len() || index == self.active {
            return;
        }
        self.active = index;
        self.selected = 0;
        self.scroll = 0;
        self.status_msg = None;
        self.request_active();
        self.dirty = true;
    }

    fn step_repo(&mut self, step: isize) {
        let n = self.repos.len() as isize;
        if n == 0 {
            return;
        }
        let next = (self.active as isize + step).rem_euclid(n) as usize;
        self.select_repo(next);
    }

    pub fn set_filter(&mut self, filter: StateFilter) {
        if filter == self.filter {
            return;
        }
        self.filter = filter;
        self.selected = 0;
        self.scroll = 0;
        self.status_msg = None;
        self.request_active();
        self.dirty = true;
    }

    pub fn reload(&mut self) {
        if self.is_loading() {
            return;
        }
        if let Some(key) = self.active_key() {
            self.fetch(key);
        }
    }

    fn move_selection(&mut self, step: isize) {
        let len = self.active_prs().len();
        if len == 0 {
            return;
        }
        self.selected = (self.selected as isize + step).clamp(0, len as isize - 1) as usize;
        self.dirty = true;
    }

    pub fn open_selected(&mut self, platform: &str, spawner: &dyn UrlSpawner) {
        let Some(pr) = self.active_prs().get(self.selected) else {
            return;
        };
        let (number, url) = (pr.number, pr.url.clone());
        self.status_msg = Some(match open_pr_url(&url, platform, spawner) {
            Ok(()) => format!("Opened #{number} in browser"),
            Err(_) => "Could not open the link".to_string(),
        });
        self.dirty = true;
    }

    pub fn handle_key(&mut self, key: &KeyEvent) {
        let platform = if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        };
        self.handle_key_with(key, platform, &ProcessUrlSpawner);
    }

    pub fn handle_key_with(&mut self, key: &KeyEvent, platform: &str, spawner: &dyn UrlSpawner) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.quit = true,
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Enter => self.open_selected(platform, spawner),
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => self.step_repo(1),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => self.step_repo(-1),
            KeyCode::Char('o') => self.set_filter(StateFilter::Open),
            KeyCode::Char('c') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.set_filter(StateFilter::Closed)
            }
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char(d @ '1'..='9') => self.select_repo(d as usize - '1' as usize),
            _ => {}
        }
    }

    pub fn handle_mouse(&mut self, mouse: &MouseEvent) {
        let platform = if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        };
        self.handle_mouse_with(mouse, platform, &ProcessUrlSpawner);
    }

    pub fn handle_mouse_with(
        &mut self,
        mouse: &MouseEvent,
        platform: &str,
        spawner: &dyn UrlSpawner,
    ) {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let (x, y) = (mouse.column, mouse.row);
                let hit =
                    |r: &Rect| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
                if let Some(index) = self.tab_hits.iter().find(|(r, _)| hit(r)).map(|(_, i)| *i) {
                    self.select_repo(index);
                } else if let Some(filter) = self
                    .filter_hits
                    .iter()
                    .find(|(r, _)| hit(r))
                    .map(|(_, f)| *f)
                {
                    self.set_filter(filter);
                } else if let Some(index) =
                    self.row_hits.iter().find(|(r, _)| hit(r)).map(|(_, i)| *i)
                {
                    self.selected = index;
                    self.open_selected(platform, spawner);
                }
            }
            MouseEventKind::ScrollUp => self.move_selection(-1),
            MouseEventKind::ScrollDown => self.move_selection(1),
            _ => {}
        }
    }

    pub fn render_pending(&mut self) {
        self.dirty = true;
    }

    pub(super) fn set_scroll(&mut self, scroll: usize) {
        self.scroll = scroll;
    }
}

fn unavailable(name: &str) -> RepoPrs {
    RepoPrs {
        name: name.to_string(),
        status: RepoStatus::Unavailable,
        reason: Some("gh_failed".to_string()),
        prs: Vec::new(),
    }
}
