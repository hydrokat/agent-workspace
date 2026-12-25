//! `/settings`: the sign-in, each role's model and the limits, one change at a
//! time. A sign-in the provider's terms make risky needs the word typed.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Clear, Widget};

use super::actions::Action;
use super::chat_pane::wrap;
use crate::foundry::config::{DEFAULT_MODEL_CHOICE, FactoryConfig, MODEL_ROLES, MODELS};
use crate::foundry::runner::env::SignIn;
use crate::foundry::runner::settings::needs_confirmation;

const CONFIRM_WORD: &str = "CONFIRM";
const WIDTH: u16 = 64;
const SIGN_INS: [SignIn; 4] = [
    SignIn::ApiKey,
    SignIn::Bedrock,
    SignIn::Vertex,
    SignIn::Subscription,
];
const NUMBERS: [&str; 4] = [
    "max_workers",
    "token_budget",
    "review_cycle_cap",
    "ci_fix_cap",
];
const ROWS: usize = 1 + MODEL_ROLES.len() + NUMBERS.len();

#[derive(Debug, Clone, PartialEq)]
pub enum SettingsOutcome {
    Pending,
    Close,
    Act(Action),
}

pub struct SettingsOverlay {
    config: FactoryConfig,
    confirmed: bool,
    row: usize,
    input: String,
    error: Option<String>,
    /// Whether the last frame showed the warning being confirmed.
    warned: bool,
}

fn sign_in_text(sign_in: SignIn) -> &'static str {
    match sign_in {
        SignIn::ApiKey => "API key from ANTHROPIC_API_KEY",
        SignIn::Bedrock => "Amazon Bedrock",
        SignIn::Vertex => "Google Vertex",
        SignIn::Subscription => "Claude login",
    }
}

/// The entry `step` places from `at`, wrapping round.
fn cycled<T: Copy>(choices: &[T], at: Option<usize>, step: isize) -> T {
    let len = choices.len() as isize;
    let next = match at {
        Some(at) => (at as isize + step).rem_euclid(len),
        None if step > 0 => 0,
        None => len - 1,
    };
    choices[next as usize]
}

fn set(key: &str, value: &str) -> SettingsOutcome {
    SettingsOutcome::Act(Action::SetSetting {
        key: key.to_string(),
        value: value.to_string(),
    })
}

impl SettingsOverlay {
    pub fn new(config: FactoryConfig, confirmed: bool) -> Self {
        Self {
            config,
            confirmed,
            row: 0,
            input: String::new(),
            error: None,
            warned: false,
        }
    }

    pub fn update(&mut self, config: FactoryConfig, confirmed: bool) {
        self.config = config;
        self.confirmed = confirmed;
        self.input.clear();
        self.error = None;
    }

    pub fn fail(&mut self, why: &str) {
        self.error = Some(why.to_string());
    }

    fn asking(&self) -> bool {
        !self.confirmed && needs_confirmation(self.config.sign_in)
    }

    fn model(&self, role: usize) -> Option<&str> {
        let models = &self.config.models;
        [
            &models.planner,
            &models.coder,
            &models.reviewer,
            &models.integrator,
            &models.hotfixer,
        ][role]
            .as_deref()
    }

    fn number(&self, index: usize) -> u64 {
        let config = &self.config;
        [
            u64::from(config.max_workers),
            config.token_budget,
            u64::from(config.review_cycle_cap),
            u64::from(config.ci_fix_cap),
        ][index]
    }

    fn cycle(&self, step: isize) -> SettingsOutcome {
        if self.row == 0 {
            let at = SIGN_INS.iter().position(|s| *s == self.config.sign_in);
            return set("sign_in", cycled(&SIGN_INS, at, step).name());
        }
        let Some(role) = MODEL_ROLES.get(self.row - 1) else {
            return SettingsOutcome::Pending;
        };
        let mut choices = vec![DEFAULT_MODEL_CHOICE];
        choices.extend(MODELS);
        let current = self.model(self.row - 1).unwrap_or(DEFAULT_MODEL_CHOICE);
        let at = choices.iter().position(|c| *c == current);
        set(&format!("models.{role}"), cycled(&choices, at, step))
    }

    fn enter(&mut self) -> SettingsOutcome {
        if self.row == 0 && self.asking() {
            if !self.warned {
                self.error = Some("Enlarge the window to read the warning first.".into());
            } else if self.input == CONFIRM_WORD {
                return SettingsOutcome::Act(Action::ConfirmSignIn);
            } else {
                self.error = Some(format!("Type {CONFIRM_WORD} in capitals to accept."));
            }
            return SettingsOutcome::Pending;
        }
        match self.row.checked_sub(1 + MODEL_ROLES.len()) {
            Some(index) if !self.input.is_empty() => set(NUMBERS[index], &self.input),
            _ => SettingsOutcome::Pending,
        }
    }

    pub fn handle_key(&mut self, key: &KeyEvent) -> SettingsOutcome {
        match key.code {
            KeyCode::Esc => return SettingsOutcome::Close,
            KeyCode::Up | KeyCode::Down => {
                let step = if key.code == KeyCode::Up { ROWS - 1 } else { 1 };
                self.row = (self.row + step) % ROWS;
                self.input.clear();
                self.error = None;
            }
            KeyCode::Left => return self.cycle(-1),
            KeyCode::Right => return self.cycle(1),
            KeyCode::Enter => return self.enter(),
            KeyCode::Backspace => {
                self.input.pop();
                self.error = None;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && self.input.len() < 12
                    && ((self.row == 0 && self.asking())
                        || (self.row > MODEL_ROLES.len() && c.is_ascii_digit())) =>
            {
                self.input.push(c);
                self.error = None;
            }
            _ => {}
        }
        SettingsOutcome::Pending
    }

    /// The lines to draw, and which of them holds the selected row.
    fn body(&self) -> (Vec<(String, Style)>, usize) {
        let plain = Style::default();
        let warn = Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
        let mut body = Vec::new();
        let mut selected = 0;
        let mut row = |body: &mut Vec<(String, Style)>, index: usize, text: String| {
            let chosen = index == self.row;
            if chosen {
                selected = body.len();
            }
            let mark = if chosen { "▶ " } else { "  " };
            let style = if chosen {
                plain.add_modifier(Modifier::REVERSED)
            } else {
                plain
            };
            body.push((format!("{mark}{text}"), style));
        };
        row(
            &mut body,
            0,
            format!("Claude sign-in    {}", sign_in_text(self.config.sign_in)),
        );
        if self.asking() {
            body.push((
                "⚠ Claude's terms do not allow claude.ai login for agents.".into(),
                warn,
            ));
            body.push((
                format!("Type {CONFIRM_WORD} to accept: [{}_]", self.input),
                warn,
            ));
        }
        body.push(("Models".into(), plain));
        for (i, role) in MODEL_ROLES.iter().enumerate() {
            let model = self.model(i).unwrap_or(DEFAULT_MODEL_CHOICE);
            row(&mut body, i + 1, format!("{role:<16}  {model}"));
        }
        body.push(("Limits".into(), plain));
        for (i, name) in NUMBERS.iter().enumerate() {
            let index = 1 + MODEL_ROLES.len() + i;
            let mut text = format!("{name:<16}  {}", self.number(i));
            if index == self.row && !self.input.is_empty() {
                text = format!("{name:<16}  {}_", self.input);
            }
            row(&mut body, index, text);
        }
        if let Some(error) = &self.error {
            body.push((error.clone(), warn));
        }
        body.push((
            "Limits apply when the Foundry is next opened.".into(),
            plain,
        ));
        body.push((
            "↑↓ row  ←→ change  digits+Enter set  Esc close".into(),
            plain,
        ));
        (body, selected)
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let width = WIDTH.min(area.width);
        let inner = width.saturating_sub(2) as usize;
        let (body, selected) = self.body();
        let mut rows = Vec::new();
        let mut selected_at = 0;
        for (i, (text, style)) in body.into_iter().enumerate() {
            if i == selected {
                selected_at = rows.len();
            }
            rows.extend(wrap(&text, inner).into_iter().map(|row| (row, style)));
        }
        let height = (rows.len() as u16 + 2).min(area.height);
        let modal = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        Clear.render(modal, buf);
        let block = Block::bordered().title("SETTINGS · Esc closes");
        let content = block.inner(modal);
        block.render(modal, buf);
        let visible = content.height as usize;
        self.warned = width >= 36 && visible >= 4 && selected_at < 2;
        let skip = (selected_at + 3).saturating_sub(visible);
        for (offset, (row, style)) in rows.iter().skip(skip).take(visible).enumerate() {
            buf.set_stringn(
                content.x,
                content.y + offset as u16,
                row,
                content.width as usize,
                *style,
            );
        }
    }
}
