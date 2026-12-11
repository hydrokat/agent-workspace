use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};

use crate::factory::model::{Actor, ActorKind};
use crate::factory::sdk::chat::Chat;
use crate::factory::sdk::permission::Decision;
use crate::factory::sdk::status::AgentState;
use crate::ui::TextArea;
use crate::ui::hits::{HitMap, Resolved};

/// A new permission prompt ignores "allow" keys this long, so typing cannot approve it.
const ARM_DELAY: Duration = Duration::from_millis(500);
const PAGE: usize = 10;
const WHEEL: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Input,
    Transcript,
}

pub struct ChatApp {
    pub(super) chat: Chat,
    pub(super) title: String,
    pub(super) input: TextArea,
    pub(super) focus: Focus,
    pub(super) scroll: usize,
    pub(super) modal_scroll: usize,
    pub(super) notice: Option<String>,
    pub(super) hits: HitMap,
    pub(super) laid_out: usize,
    actor: Actor,
    arm_delay: Duration,
    prompt: Option<(String, Instant)>,
    quit_armed: bool,
    quit: bool,
    dirty: bool,
    revision: u64,
}

fn user_actor() -> Actor {
    let name: String = std::env::var("USER")
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "._@-".contains(*c))
        .take(64)
        .collect();
    Actor {
        kind: ActorKind::User,
        id: format!("tui:{}", if name.is_empty() { "user" } else { &name }),
    }
}

impl ChatApp {
    pub fn new(chat: Chat, title: String) -> Self {
        Self {
            chat,
            title,
            input: TextArea::new(),
            focus: Focus::Input,
            scroll: 0,
            modal_scroll: 0,
            notice: None,
            hits: HitMap::default(),
            laid_out: 0,
            actor: user_actor(),
            arm_delay: ARM_DELAY,
            prompt: None,
            quit_armed: false,
            quit: false,
            dirty: true,
            revision: 0,
        }
    }

    pub fn set_arm_delay(&mut self, delay: Duration) {
        self.arm_delay = delay;
    }

    pub fn chat(&self) -> &Chat {
        &self.chat
    }

    pub fn input_text(&self) -> String {
        self.input.text()
    }

    pub fn focus(&self) -> Focus {
        self.focus
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// How many transcript entries the last draw had to lay out.
    pub fn laid_out_entries(&self) -> usize {
        self.laid_out
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn poll(&mut self, wait: Duration) {
        self.chat.tick(wait);
        self.sync();
    }

    fn sync(&mut self) {
        if self.revision != self.chat.revision() {
            self.revision = self.chat.revision();
            self.dirty = true;
        }
        let pending = self.chat.pending().map(|p| p.request_id.clone());
        if pending != self.prompt.as_ref().map(|(id, _)| id.clone()) {
            self.prompt = pending.map(|id| (id, Instant::now()));
            self.modal_scroll = 0;
            self.dirty = true;
        }
    }

    pub fn handle_paste(&mut self, text: &str) {
        if self.prompt.is_some() {
            return;
        }
        for c in text.replace("\r\n", "\n").replace('\r', "\n").chars() {
            let code = match c {
                '\n' => KeyCode::Enter,
                '\t' => KeyCode::Char(' '),
                c if c.is_control() => continue,
                c => KeyCode::Char(c),
            };
            self.input
                .handle_key(&KeyEvent::new(code, KeyModifiers::NONE));
        }
        self.focus = Focus::Input;
        self.dirty = true;
    }

    pub fn handle_mouse(&mut self, mouse: &MouseEvent) {
        match self.hits.resolve(mouse, KeyCode::Up, KeyCode::Down) {
            Some(Resolved::Key(key)) if matches!(key.code, KeyCode::Up | KeyCode::Down) => {
                self.scroll_by(key.code == KeyCode::Up, WHEEL);
            }
            Some(Resolved::Key(key)) => self.handle_key(&key),
            Some(Resolved::Cmd(_)) => {
                self.focus = Focus::Input;
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn scroll_by(&mut self, back: bool, lines: usize) {
        let target = if self.prompt.is_some() {
            // The prompt reads top-down, the transcript bottom-up.
            self.modal_scroll = if back {
                self.modal_scroll.saturating_sub(lines)
            } else {
                self.modal_scroll + lines
            };
            self.dirty = true;
            return;
        } else if back {
            self.scroll.saturating_add(lines)
        } else {
            self.scroll.saturating_sub(lines)
        };
        self.scroll = target;
        self.dirty = true;
    }

    pub fn handle_key(&mut self, key: &KeyEvent) {
        self.dirty = true;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.ctrl_c();
            return;
        }
        self.quit_armed = false;
        self.notice = None;
        match key.code {
            KeyCode::PageUp => self.scroll_by(true, PAGE),
            KeyCode::PageDown => self.scroll_by(false, PAGE),
            _ if self.prompt.is_some() => self.prompt_key(key),
            KeyCode::Esc => {
                if let Err(e) = self.chat.interrupt(&self.actor) {
                    self.notice = Some(e.to_string());
                }
            }
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Input => Focus::Transcript,
                    Focus::Transcript => Focus::Input,
                }
            }
            KeyCode::Up if self.focus == Focus::Transcript => self.scroll_by(true, 1),
            KeyCode::Down if self.focus == Focus::Transcript => self.scroll_by(false, 1),
            _ if self.focus == Focus::Transcript => {}
            KeyCode::Char('j') if ctrl => {
                self.input
                    .handle_key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            }
            KeyCode::Enter => self.send(),
            KeyCode::Char(_) if ctrl => {}
            _ => {
                self.input.handle_key(key);
            }
        }
        self.sync();
    }

    fn send(&mut self) {
        let text = self.input.text();
        if text.trim().is_empty() {
            return;
        }
        match self.chat.submit(text.trim_end(), &self.actor) {
            Ok(()) => {
                self.input = TextArea::new();
                self.scroll = 0;
            }
            Err(e) => self.notice = Some(e.to_string()),
        }
    }

    fn prompt_key(&mut self, key: &KeyEvent) {
        let Some((request_id, shown)) = self.prompt.clone() else {
            return;
        };
        let decision = match key.code {
            KeyCode::Char('a') => Decision::AllowOnce,
            KeyCode::Char('A') => Decision::AllowAlways,
            KeyCode::Char('d') | KeyCode::Esc => Decision::Deny,
            _ => return,
        };
        if decision != Decision::Deny && shown.elapsed() < self.arm_delay {
            return;
        }
        if let Err(e) = self.chat.decide(&request_id, decision, &self.actor) {
            self.notice = Some(e.to_string());
        }
        self.sync();
    }

    fn ctrl_c(&mut self) {
        let busy = matches!(
            self.chat.status().state,
            AgentState::Running | AgentState::AwaitingInput
        );
        if busy {
            if let Err(e) = self.chat.interrupt(&self.actor) {
                self.notice = Some(e.to_string());
            }
        } else if self.quit_armed || self.chat.status().state.is_terminal() {
            self.chat.stop(&self.actor);
            self.quit = true;
        } else {
            self.quit_armed = true;
            self.notice = Some("press Ctrl-C again to end this session".to_string());
        }
        self.sync();
    }
}
