//! `/settings`: the sign-in, each role's model, Antigravity and the limits, one change
//! at a time. A setting with a risk needs the word typed before it has any effect.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Clear, Widget};

use super::actions::{Action, Confirmed};
use super::chat_pane::wrap;
use crate::foundry::config::{DEFAULT_MODEL_CHOICE, FactoryConfig, MODEL_ROLES, MODELS};
use crate::foundry::runner::agy::AgyPermissions;
use crate::foundry::runner::antigravity_status::AntigravityStatus;
use crate::foundry::runner::env::SignIn;
use crate::foundry::runner::gemini_key::{GeminiKey, KeySource};
use crate::foundry::runner::settings::Confirmation;

const CONFIRM_WORD: &str = "CONFIRM";
const WIDTH: u16 = 64;
/// The narrowest window a warning can be read in.
const MIN_WARNING_WIDTH: u16 = 36;
const MAX_KEY_INPUT: usize = 512;
/// How many animation steps pass before a running install is asked about again.
const INSTALL_TICKS: u32 = 5;
const SIGN_INS: [SignIn; 4] = [
    SignIn::ApiKey,
    SignIn::Bedrock,
    SignIn::Vertex,
    SignIn::Subscription,
];
const PERMISSIONS: [AgyPermissions; 3] = [
    AgyPermissions::Sandboxed,
    AgyPermissions::Auto,
    AgyPermissions::Skip,
];
const NUMBERS: [&str; 4] = [
    "max_workers",
    "token_budget",
    "review_cycle_cap",
    "ci_fix_cap",
];
const ROWS: usize = 5 + MODEL_ROLES.len() + NUMBERS.len();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    SignIn,
    Model(usize),
    GeminiKey,
    Antigravity,
    AgyPermissions,
    AutoMerge,
    Number(usize),
}

impl Row {
    fn at(index: usize) -> Self {
        const AFTER_MODELS: usize = 1 + MODEL_ROLES.len();
        match index {
            0 => Self::SignIn,
            i if i < AFTER_MODELS => Self::Model(i - 1),
            i => match i - AFTER_MODELS {
                0 => Self::GeminiKey,
                1 => Self::Antigravity,
                2 => Self::AgyPermissions,
                3 => Self::AutoMerge,
                i => Self::Number(i - 4),
            },
        }
    }
}

/// What the user accepts by typing the word.
fn warning(setting: Confirmation) -> &'static str {
    match setting {
        Confirmation::SignIn(_) => "⚠ Claude's terms do not allow claude.ai login for agents.",
        Confirmation::AgyPermissions(AgyPermissions::Skip) => {
            "⚠ agy asks nothing and has no sandbox: it can write any file you can, change \
             .git and .factory, and push or call gh through a shell. Leave auto-merge off \
             with it."
        }
        Confirmation::AgyPermissions(_) => {
            "⚠ agy decides for itself what to do. In tests it created and overwrote files \
             outside its worktree."
        }
        Confirmation::AutoMerge => {
            "⚠ The Foundry will merge its own pull requests without asking, once every \
             review has passed and every CI check is green on the reviewed commit. This \
             includes any that are ready now. A request with no CI checks, a conflict or a \
             missing approval still waits for you."
        }
    }
}

/// One line of the overlay. `held` lines belong to the selected row and stay in view.
struct Line {
    text: String,
    style: Style,
    held: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SettingsOutcome {
    Pending,
    Close,
    Act(Action),
}

pub struct SettingsOverlay {
    config: FactoryConfig,
    confirmed: Confirmed,
    antigravity: Option<AntigravityStatus>,
    ticks: u32,
    row: usize,
    input: String,
    error: Option<String>,
    /// Whether the last frame showed the whole warning being confirmed.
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
    pub fn new(config: FactoryConfig, confirmed: Confirmed) -> Self {
        Self {
            config,
            confirmed,
            antigravity: None,
            ticks: 0,
            row: 0,
            input: String::new(),
            error: None,
            warned: false,
        }
    }

    pub fn update(&mut self, config: FactoryConfig, confirmed: Confirmed) {
        self.config = config;
        self.confirmed = confirmed;
        self.input.clear();
        self.error = None;
    }

    pub fn set_antigravity(&mut self, status: AntigravityStatus) {
        self.antigravity = Some(status);
    }

    /// One animation step. Says whether to ask about a running install again.
    pub fn tick(&mut self) -> bool {
        if !self.antigravity.as_ref().is_some_and(|a| a.installing) {
            return false;
        }
        self.ticks = (self.ticks + 1) % INSTALL_TICKS;
        self.ticks == 0
    }

    pub fn fail(&mut self, why: &str) {
        self.error = Some(why.to_string());
    }

    fn row(&self) -> Row {
        Row::at(self.row)
    }

    /// The setting in `row` that has no effect until the user confirms it.
    fn asking(&self, row: Row) -> Option<Confirmation> {
        let (setting, confirmed) = match row {
            Row::SignIn => (
                Confirmation::SignIn(self.config.sign_in),
                self.confirmed.sign_in,
            ),
            Row::AgyPermissions => (
                Confirmation::AgyPermissions(self.config.agy_permissions),
                self.confirmed.agy_permissions,
            ),
            Row::AutoMerge if self.config.auto_merge => {
                (Confirmation::AutoMerge, self.confirmed.auto_merge)
            }
            _ => return None,
        };
        (setting.needed() && !confirmed).then_some(setting)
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
        match self.row() {
            Row::SignIn => {
                let at = SIGN_INS.iter().position(|s| *s == self.config.sign_in);
                set("sign_in", cycled(&SIGN_INS, at, step).name())
            }
            Row::Model(role) => {
                let mut choices = vec![DEFAULT_MODEL_CHOICE];
                choices.extend(MODELS);
                let current = self.model(role).unwrap_or(DEFAULT_MODEL_CHOICE);
                let at = choices.iter().position(|c| *c == current);
                let key = format!("models.{}", MODEL_ROLES[role]);
                set(&key, cycled(&choices, at, step))
            }
            Row::AgyPermissions => {
                let current = self.config.agy_permissions;
                let at = PERMISSIONS.iter().position(|p| *p == current);
                set("agy_permissions", cycled(&PERMISSIONS, at, step).name())
            }
            Row::AutoMerge => {
                let next = if self.config.auto_merge { "off" } else { "on" };
                set("auto_merge", next)
            }
            Row::GeminiKey | Row::Antigravity | Row::Number(_) => SettingsOutcome::Pending,
        }
    }

    fn enter(&mut self) -> SettingsOutcome {
        if let Some(setting) = self.asking(self.row()) {
            if !self.warned {
                self.error = Some("Enlarge the window to read the warning first.".into());
            } else if self.input == CONFIRM_WORD {
                return SettingsOutcome::Act(Action::Confirm(setting));
            } else {
                self.error = Some(format!("Type {CONFIRM_WORD} in capitals to accept."));
            }
            return SettingsOutcome::Pending;
        }
        match self.row() {
            Row::GeminiKey => match GeminiKey::parse(&std::mem::take(&mut self.input)) {
                Ok(key) => SettingsOutcome::Act(Action::SaveGeminiKey(key)),
                Err(why) => {
                    self.error = Some(why);
                    SettingsOutcome::Pending
                }
            },
            Row::Antigravity => SettingsOutcome::Act(Action::InstallAntigravity),
            Row::Number(index) if !self.input.is_empty() => set(NUMBERS[index], &self.input),
            _ => SettingsOutcome::Pending,
        }
    }

    /// Whether the selected row takes `c`.
    fn takes(&self, c: char) -> bool {
        match self.row() {
            Row::GeminiKey => self.input.len() < MAX_KEY_INPUT,
            Row::Number(_) => self.input.len() < 12 && c.is_ascii_digit(),
            row => self.input.len() < 12 && self.asking(row).is_some(),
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
            KeyCode::Delete if self.row() == Row::GeminiKey => {
                return SettingsOutcome::Act(Action::RemoveGeminiKey);
            }
            KeyCode::Backspace => {
                self.input.pop();
                self.error = None;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && self.takes(c) =>
            {
                self.input.push(c);
                self.error = None;
            }
            _ => {}
        }
        SettingsOutcome::Pending
    }

    fn row_text(&self, row: Row) -> String {
        let labelled = |label: &str, value: &str| format!("{label:<16}  {value}");
        match row {
            Row::SignIn => labelled("Claude sign-in", sign_in_text(self.config.sign_in)),
            Row::Model(i) => labelled(
                MODEL_ROLES[i],
                self.model(i).unwrap_or(DEFAULT_MODEL_CHOICE),
            ),
            Row::GeminiKey => {
                let typed = self.input.chars().count();
                let value = match self.antigravity.as_ref().map(|a| a.key) {
                    _ if row == self.row() && typed > 0 => format!("{typed} characters typed_"),
                    None => "checking".to_string(),
                    Some(KeySource::Saved) => "set".to_string(),
                    Some(KeySource::Environment) => "set by GEMINI_API_KEY".to_string(),
                    Some(KeySource::NotSet) => "not set".to_string(),
                };
                labelled("Gemini API key", &value)
            }
            Row::Antigravity => {
                let status = self.antigravity.as_ref();
                labelled("Antigravity", status.map_or("checking", |a| &a.text))
            }
            Row::AgyPermissions => {
                let mut value = match self.config.agy_permissions {
                    AgyPermissions::Skip => "skip permissions",
                    mode => mode.name(),
                }
                .to_string();
                if self.asking(row).is_some() {
                    value.push_str(" (not confirmed, so sandboxed)");
                }
                labelled("agy permissions", &value)
            }
            Row::AutoMerge => {
                let value = match (self.config.auto_merge, self.asking(row)) {
                    (false, _) => "off",
                    (true, None) => "on",
                    (true, Some(_)) => "on (not confirmed, so off)",
                };
                labelled("Auto-merge", value)
            }
            Row::Number(i) if row == self.row() && !self.input.is_empty() => {
                labelled(NUMBERS[i], &format!("{}_", self.input))
            }
            Row::Number(i) => labelled(NUMBERS[i], &self.number(i).to_string()),
        }
    }

    fn body(&self) -> Vec<Line> {
        let plain = Style::default();
        let warn = plain.fg(Color::Yellow).add_modifier(Modifier::BOLD);
        let mut body = Vec::new();
        for index in 0..ROWS {
            let row = Row::at(index);
            let held = index == self.row;
            let mut add = |text: String, style: Style, held: bool| {
                body.push(Line { text, style, held });
            };
            match row {
                Row::Model(0) => add("Models".into(), plain, false),
                Row::GeminiKey => add("Gemini roles".into(), plain, false),
                Row::AutoMerge => add("Merging".into(), plain, false),
                Row::Number(0) => add("Limits".into(), plain, false),
                _ => {}
            }
            let (mark, style) = if held {
                ("▶", plain.add_modifier(Modifier::REVERSED))
            } else {
                (" ", plain)
            };
            add(format!("{mark} {}", self.row_text(row)), style, held);
            if row == Row::GeminiKey && held {
                add(
                    "Typing is hidden. Enter saves it in the system keychain, Delete removes \
                     it. Private code needs a paid Gemini API tier."
                        .into(),
                    plain,
                    true,
                );
            }
            // The sign-in always shows its warning: without it no Claude agent starts.
            if let Some(setting) = self.asking(row)
                && (held || row == Row::SignIn)
            {
                add(warning(setting).into(), warn, held);
                let typed = if held { self.input.as_str() } else { "" };
                add(
                    format!("Type {CONFIRM_WORD} to accept: [{typed}_]"),
                    warn,
                    held,
                );
            }
            if held && let Some(error) = &self.error {
                add(error.clone(), warn, true);
            }
        }
        for text in [
            "Limits apply when the Foundry is next opened.",
            "↑↓ row  ←→ change  type+Enter set  Esc close",
        ] {
            body.push(Line {
                text: text.into(),
                style: plain,
                held: false,
            });
        }
        body
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let width = WIDTH.min(area.width);
        let inner = width.saturating_sub(2) as usize;
        let mut rows = Vec::new();
        let mut held = 0..0;
        for line in self.body() {
            let start = rows.len();
            let wrapped = wrap(&line.text, inner);
            rows.extend(wrapped.into_iter().map(|row| (row, line.style)));
            if line.held {
                held = if held.is_empty() { start } else { held.start }..rows.len();
            }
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
        self.warned = width >= MIN_WARNING_WIDTH && held.len() <= visible;
        let skip = held.end.saturating_sub(visible);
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
