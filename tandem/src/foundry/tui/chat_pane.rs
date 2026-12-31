//! The chat and inbox pane: what was said, the questions waiting for the user,
//! and the line they type on.

use std::collections::{BTreeMap, VecDeque};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthChar;

use crate::factory::redact::{RedactContext, redact};
use crate::foundry::orchestrator::intake::label;
use crate::foundry::store::models::{
    IdeaRecord, IdeaStatus, QuestionKind, QuestionRecord, QuestionSeverity, QuestionStatus,
    SlotRole, VcsProvider,
};
use crate::sanitize::clean;
use crate::ui::input::TextInput;

const MAX_LINES: usize = 500;
const PROMPT: &str = "> ";
const PLACEHOLDER: &str = "Type an idea or /command";

const HELP: [&str; 20] = [
    "/idea <text>   add an idea",
    "/retry <I#n>   assess an idea again",
    "/choose [I#n] <number>   pick its direction",
    "/plan [spec]   review a plan",
    "/revise <note>   send the plan back",
    "/reject   drop the plan",
    "/build [sprint]   approve it",
    "/hotfix <what>   interrupt for a fix",
    "/merge <#pr|!mr>   check a request, then merge it",
    "/force-merge <#pr|!mr>   /merge, straight to the risks",
    "/status   factory, sprint, slots and requests",
    "/prs   requests and their Merge buttons (p)",
    "/activity   what agents and CI are doing (a)",
    "/logs <slot|@A1>   read a worker's log",
    "/inspect <slot>   the same as /logs",
    "/abort   drop the plan or pause the sprint",
    "/cancel-sprint   end a running or stuck sprint",
    "/settings   sign-in, models, budget and caps",
    "/wake <dwarf>   call a dwarf back",
    "/dismiss <dwarf>   send one to Quarters",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Idea(String),
    Retry(String),
    /// `/choose [I#n] <number>`: the user's pick of an assessed idea's direction.
    Choose {
        idea: Option<String>,
        option: usize,
    },
    Revise(String),
    Reject,
    Plan(Option<String>),
    Build(Option<String>),
    Hotfix(String),
    /// `/merge`, or `/force-merge` (`force`), which goes straight to the risk
    /// step when the request is not ready.
    Merge {
        provider: Option<VcsProvider>,
        number: u64,
        force: bool,
    },
    Inspect(u32),
    /// `/logs @P1` or `@R1`: the nth planner or reviewer.
    InspectRole(SlotRole, usize),
    Status,
    Prs,
    Activity,
    Abort,
    CancelSprint,
    Settings,
    Wake(String),
    Dismiss(String),
}

/// The slot number in `3`, `A3` or `@A3`.
pub fn slot_number(text: &str) -> Option<u32> {
    let text = text.strip_prefix('@').unwrap_or(text);
    let digits = text.strip_prefix(['A', 'a']).unwrap_or(text);
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

fn role_label(text: &str) -> Option<SlashCommand> {
    let text = text.strip_prefix('@').unwrap_or(text);
    let mut rest = text.chars();
    let role = match rest.next()? {
        'P' | 'p' => SlotRole::Planner,
        'R' | 'r' => SlotRole::Reviewer,
        _ => return None,
    };
    let number = rest.as_str().parse().ok().filter(|&n| n > 0)?;
    Some(SlashCommand::InspectRole(role, number))
}

fn request_number(text: &str) -> Option<(Option<VcsProvider>, u64)> {
    let (provider, digits) = if let Some(rest) = text.strip_prefix('#') {
        (Some(VcsProvider::Github), rest)
    } else if let Some(rest) = text.strip_prefix('!') {
        (Some(VcsProvider::Gitlab), rest)
    } else {
        (None, text)
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number = digits.parse().ok().filter(|&n| n > 0)?;
    Some((provider, number))
}

pub fn parse_command(text: &str) -> Result<SlashCommand, String> {
    let text = text.trim();
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let rest = rest.trim();
    let optional = || (!rest.is_empty()).then(|| rest.to_string());
    let required = |usage: &str| optional().ok_or_else(|| format!("Usage: {usage}"));
    match name {
        "/idea" => required("/idea <text>").map(SlashCommand::Idea),
        "/retry" => required("/retry <I#n>").map(SlashCommand::Retry),
        "/choose" => choice(rest).ok_or_else(|| "Usage: /choose [I#n] <option number>".to_string()),
        "/revise" => required("/revise <what to change>").map(SlashCommand::Revise),
        "/reject" => Ok(SlashCommand::Reject),
        "/plan" => Ok(SlashCommand::Plan(optional())),
        "/build" => Ok(SlashCommand::Build(optional())),
        "/hotfix" => required("/hotfix <what is broken>").map(SlashCommand::Hotfix),
        "/merge" | "/force-merge" => request_number(rest)
            .map(|(provider, number)| SlashCommand::Merge {
                provider,
                number,
                force: name == "/force-merge",
            })
            .ok_or_else(|| format!("Usage: {name} <#pr|!mr>")),
        "/inspect" | "/logs" => slot_number(rest)
            .map(SlashCommand::Inspect)
            .or_else(|| role_label(rest))
            .ok_or_else(|| format!("Usage: {name} <slot number or @A1>")),
        "/status" => Ok(SlashCommand::Status),
        "/prs" => Ok(SlashCommand::Prs),
        "/activity" => Ok(SlashCommand::Activity),
        "/abort" => Ok(SlashCommand::Abort),
        "/cancel-sprint" => Ok(SlashCommand::CancelSprint),
        "/settings" => Ok(SlashCommand::Settings),
        "/wake" => required("/wake <dwarf>").map(SlashCommand::Wake),
        "/dismiss" => required("/dismiss <dwarf>").map(SlashCommand::Dismiss),
        number if rest.is_empty() && option_number(number).is_some() => {
            choice(number).ok_or_else(|| "There is no such option.".to_string())
        }
        _ => Err(format!(
            "Unknown command. Try /idea, /retry, /choose, /plan, /revise, /reject, /build, /hotfix, /merge, /force-merge, /status, /prs, /activity, /logs, /inspect, /abort, /cancel-sprint, /wake or /dismiss (not {name})."
        )),
    }
}

fn option_number(text: &str) -> Option<usize> {
    text.parse().ok().filter(|n| (1..=99).contains(n))
}

fn choice(text: &str) -> Option<SlashCommand> {
    let mut words = text.split_whitespace();
    let (first, second) = (words.next()?, words.next());
    if words.next().is_some() {
        return None;
    }
    let (idea, number) = match second {
        Some(number) => (Some(first.to_string()), number),
        None => (None, first),
    };
    Some(SlashCommand::Choose {
        idea,
        option: option_number(number)?,
    })
}

/// The idea and the option text `/choose` means. Without an idea, exactly one
/// must be waiting for a direction.
pub fn resolve_choice(
    ideas: &BTreeMap<String, IdeaRecord>,
    idea: Option<&str>,
    option: usize,
) -> Result<(String, String), String> {
    let waiting = ideas_in(ideas, IdeaStatus::Assessed);
    let found = match (idea, waiting.as_slice()) {
        (Some(wanted), _) => waiting
            .iter()
            .find(|i| {
                i.id.eq_ignore_ascii_case(wanted) || label(&i.id).eq_ignore_ascii_case(wanted)
            })
            .ok_or_else(|| format!("{wanted} is not waiting for a direction."))?,
        (None, [only]) => only,
        (None, []) => return Err("No idea is waiting for a direction.".to_string()),
        (None, many) => {
            let labels: Vec<String> = many.iter().map(|i| label(&i.id)).collect();
            return Err(format!(
                "{} are waiting for a direction. Say which: /choose {} {option}",
                labels.join(", "),
                labels[0]
            ));
        }
    };
    match option.checked_sub(1).and_then(|at| found.options.get(at)) {
        Some(text) => Ok((found.id.clone(), text.clone())),
        None => Err(format!(
            "{} has {} options, so there is no option {option}.",
            label(&found.id),
            found.options.len()
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    User,
    System,
    Alert,
    Kb,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    pub kind: LineKind,
    pub text: String,
}

fn style_of(kind: LineKind) -> Style {
    match kind {
        LineKind::User => Style::default().add_modifier(Modifier::BOLD),
        LineKind::System => Style::default(),
        LineKind::Alert => Style::default().fg(Color::Yellow),
        LineKind::Kb => Style::default().fg(Color::DarkGray),
    }
}

/// Splits `text` into rows no wider than `width`, at spaces where it can.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for word in line.split_inclusive(' ') {
            let size: usize = word.chars().filter_map(|c| c.width()).sum();
            if used + size > width && used > 0 {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            for c in word.chars() {
                let size = c.width().unwrap_or(0);
                if used + size > width {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                }
                row.push(c);
                used += size;
            }
        }
        rows.push(row);
    }
    rows
}

fn card_title(kind: QuestionKind) -> &'static str {
    match kind {
        QuestionKind::Decision => "[DECISION]",
        QuestionKind::ReviewAmbiguity => "[REVIEW AMBIGUITY]",
        QuestionKind::CiRunnerIssue => "[CI RUNNER ISSUE]",
    }
}

const BANNER_PROMPT_ROWS: usize = 2;

fn severity_word(severity: QuestionSeverity) -> &'static str {
    match severity {
        QuestionSeverity::Destructive => "DESTRUCTIVE",
        QuestionSeverity::Critical => "CRITICAL",
        QuestionSeverity::Escalated => "ESCALATED",
    }
}

pub struct Chat {
    lines: VecDeque<ChatLine>,
    pub input: TextInput,
    /// Rows scrolled up from the newest.
    scroll: usize,
    page: usize,
    /// The `Q#` each question was given when it first appeared.
    numbers: BTreeMap<String, u32>,
    redaction: RedactContext,
}

impl Default for Chat {
    fn default() -> Self {
        Self {
            lines: VecDeque::new(),
            input: TextInput::new(),
            scroll: 0,
            page: 10,
            numbers: BTreeMap::new(),
            redaction: RedactContext::from_env(),
        }
    }
}

impl Chat {
    /// Text from outside as it may be shown: no escapes, no secrets.
    pub fn tidy(&self, text: &str) -> String {
        redact(&clean(text), &self.redaction)
            .into_string()
            .replace('\t', " ")
    }

    pub fn say(&mut self, kind: LineKind, text: &str) {
        let text = self.tidy(text);
        self.lines.push_back(ChatLine { kind, text });
        while self.lines.len() > MAX_LINES {
            self.lines.pop_front();
        }
        self.scroll = 0;
    }

    pub fn lines(&self) -> impl Iterator<Item = &ChatLine> {
        self.lines.iter()
    }

    pub fn number(&mut self, question: &str) {
        let next = self.numbers.len() as u32 + 1;
        self.numbers.entry(question.to_string()).or_insert(next);
    }

    fn number_of(&self, question: &str) -> u32 {
        self.numbers.get(question).copied().unwrap_or(0)
    }

    fn waiting<'a>(
        &self,
        questions: &'a BTreeMap<String, QuestionRecord>,
    ) -> Vec<&'a QuestionRecord> {
        let mut waiting: Vec<&QuestionRecord> = questions
            .values()
            .filter(|q| q.status == QuestionStatus::Pending)
            .collect();
        waiting.sort_by_key(|q| self.number_of(&q.id));
        waiting
    }

    /// The question a reply would answer: the one that has waited longest.
    pub fn active<'a>(
        &self,
        questions: &'a BTreeMap<String, QuestionRecord>,
    ) -> Option<&'a QuestionRecord> {
        self.waiting(questions).first().copied()
    }

    pub fn page_up(&mut self) {
        self.scroll = self.scroll.saturating_add(self.page);
    }

    pub fn page_down(&mut self) {
        self.scroll = self.scroll.saturating_sub(self.page);
    }

    fn card(&self, question: &QuestionRecord) -> Vec<(String, Style)> {
        let head = Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
        let dim = Style::default().fg(Color::DarkGray);
        let mut card = vec![(
            format!(
                "{} Q#{} {}",
                card_title(question.kind),
                self.number_of(&question.id),
                self.tidy(&question.actor.id)
            ),
            head,
        )];
        card.push((self.tidy(&question.prompt), Style::default()));
        if let Some(reason) = &question.kb_vagueness_reason {
            card.push((
                format!(
                    "Knowledgebase unclear ({} docs): {}",
                    question.kb_checked_paths.len(),
                    self.tidy(reason)
                ),
                dim,
            ));
        }
        for (index, option) in question.options.iter().take(9).enumerate() {
            card.push((
                format!("  [{}] {}", index + 1, self.tidy(option)),
                Style::default(),
            ));
        }
        card
    }

    /// The feasibility card a digit picks from when no question waits: the oldest.
    pub fn waiting_idea<'a>(
        &self,
        ideas: &'a BTreeMap<String, IdeaRecord>,
    ) -> Option<&'a IdeaRecord> {
        ideas_in(ideas, IdeaStatus::Assessed).into_iter().next()
    }

    /// The risks get the rows the rest leaves free, so the title, the verdict and
    /// every option stay on screen.
    fn idea_card(&self, idea: &IdeaRecord, width: usize, height: usize) -> Vec<(String, Style)> {
        let head = Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD);
        let mut card = vec![(
            format!(
                "[FEASIBILITY] {} {}",
                label(&idea.id),
                self.tidy(&idea.title)
            ),
            head,
        )];
        let mut verdict = format!(
            "Verdict: {}",
            self.tidy(idea.verdict.as_deref().unwrap_or("not given"))
        );
        if let Some(effort) = &idea.effort {
            verdict.push_str(&format!(" · effort {}", self.tidy(effort)));
        }
        card.push((verdict, Style::default()));
        let options: Vec<(String, Style)> = idea
            .options
            .iter()
            .take(9)
            .enumerate()
            .map(|(index, option)| {
                let row = format!("  [{}] {}", index + 1, self.tidy(option));
                (row, Style::default())
            })
            .collect();
        if !idea.risks.is_empty() {
            let used: usize = card
                .iter()
                .chain(&options)
                .map(|(text, _)| wrap(text, width).len())
                .sum();
            let room = height.saturating_sub(used).max(2);
            let risks: Vec<String> = idea.risks.iter().map(|r| self.tidy(r)).collect();
            let mut risks = wrap(&format!("Risks: {}", risks.join("; ")), width);
            if risks.len() > room {
                risks.truncate(room - 1);
                risks.push("… more in the report".to_string());
            }
            card.extend(risks.into_iter().map(|row| (row, Style::default())));
        }
        card.extend(options);
        card
    }

    fn rows(
        &self,
        questions: &BTreeMap<String, QuestionRecord>,
        ideas: &BTreeMap<String, IdeaRecord>,
        planning: Option<&str>,
        width: usize,
        height: usize,
    ) -> Vec<(String, Style)> {
        let waiting = self.waiting(questions);
        let mut working: Vec<(&str, &IdeaRecord)> = ideas_in(ideas, IdeaStatus::Assessing)
            .into_iter()
            .map(|idea| ("Assessing", idea))
            .collect();
        working.extend(
            ideas_in(ideas, IdeaStatus::Chosen)
                .into_iter()
                .filter(|idea| planning.is_some() && idea.spec.as_deref() == planning)
                .map(|idea| ("Planning", idea)),
        );
        let assessed = ideas_in(ideas, IdeaStatus::Assessed);
        let mut source: Vec<(String, Style)> = self
            .lines
            .iter()
            .map(|line| (line.text.clone(), style_of(line.kind)))
            .collect();
        if source.is_empty() && waiting.is_empty() && working.is_empty() && assessed.is_empty() {
            source.push(("Welcome to the Foundry.".to_string(), Style::default()));
            source.extend(HELP.iter().map(|h| (h.to_string(), Style::default())));
        }
        let dim = Style::default().fg(Color::DarkGray);
        for (doing, idea) in working {
            source.push((
                format!(
                    "{doing} {} \"{}\" (planner @P1)",
                    label(&idea.id),
                    self.tidy(&idea.title)
                ),
                dim,
            ));
        }
        // Oldest last: the card a digit answers sits just above the input line.
        for idea in assessed.into_iter().rev() {
            source.extend(self.idea_card(idea, width, height));
        }
        for question in waiting.into_iter().rev() {
            source.extend(self.card(question));
        }
        source
            .into_iter()
            .flat_map(|(text, style)| wrap(&text, width).into_iter().map(move |row| (row, style)))
            .collect()
    }

    fn render_input(&self, area: Rect, buf: &mut Buffer, focused: bool) {
        let room = (area.width as usize).saturating_sub(PROMPT.len());
        if self.input.value.is_empty() && !focused {
            let hint = format!("{PROMPT}{PLACEHOLDER}");
            let dim = Style::default().fg(Color::DarkGray);
            buf.set_stringn(area.x, area.y, hint, area.width as usize, dim);
            return;
        }
        let start = self.input.cursor.saturating_sub(room.saturating_sub(1));
        let shown: String = self.input.value.chars().skip(start).collect();
        buf.set_stringn(
            area.x,
            area.y,
            format!("{PROMPT}{shown}"),
            area.width as usize,
            Style::default(),
        );
        let cursor = PROMPT.len() + self.input.cursor - start;
        if focused && cursor < area.width as usize {
            let cell = &mut buf[(area.x + cursor as u16, area.y)];
            cell.set_style(Style::default().add_modifier(Modifier::REVERSED));
        }
    }

    /// The oldest waiting question, pinned above the log: the one a digit
    /// answers.
    fn banner(
        &self,
        questions: &BTreeMap<String, QuestionRecord>,
        width: usize,
    ) -> Vec<(String, Style)> {
        let waiting = self.waiting(questions);
        let Some(question) = waiting.first() else {
            return Vec::new();
        };
        let head = Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
        let task = question
            .task
            .as_deref()
            .map(|task| task.rsplit('/').next().unwrap_or(task));
        let mut title = format!("▶ Q#{}", self.number_of(&question.id));
        if let Some(task) = task {
            title.push_str(&format!(" {}", self.tidy(task)));
        }
        if let Some(severity) = question.severity {
            title.push_str(&format!(" [{}]", severity_word(severity)));
        }
        if waiting.len() > 1 {
            title.push_str(&format!(" +{} more", waiting.len() - 1));
        }
        let mut rows = vec![(title, head)];
        rows.extend(
            wrap(&self.tidy(&question.prompt), width)
                .into_iter()
                .take(BANNER_PROMPT_ROWS)
                .map(|row| (row, Style::default())),
        );
        for (index, option) in question.options.iter().take(9).enumerate() {
            rows.push((
                format!("  [{}] {}", index + 1, self.tidy(option)),
                Style::default(),
            ));
        }
        rows
    }

    /// Draws the banner, then the newest rows that fit above the input line.
    /// `planning` is the phase the planner is working on now.
    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        questions: &BTreeMap<String, QuestionRecord>,
        ideas: &BTreeMap<String, IdeaRecord>,
        planning: Option<&str>,
        typing: bool,
    ) {
        if area.is_empty() {
            return;
        }
        let input = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        let mut banner = self.banner(questions, area.width as usize);
        banner.truncate(usize::from(area.height / 2));
        let mut area = area;
        if !banner.is_empty() {
            for (row, style) in &banner {
                buf.set_stringn(area.x, area.y, row, area.width as usize, *style);
                area.y += 1;
                area.height -= 1;
            }
            buf.set_string(
                area.x,
                area.y,
                "─".repeat(area.width as usize),
                Style::default().fg(Color::DarkGray),
            );
            area.y += 1;
            area.height = area.height.saturating_sub(1);
        }
        let height = area.height.saturating_sub(2) as usize;
        let rows = self.rows(questions, ideas, planning, area.width as usize, height);
        self.page = height.max(1);
        self.scroll = self.scroll.min(rows.len().saturating_sub(height));
        let end = rows.len() - self.scroll;
        let start = end.saturating_sub(height);
        for (offset, (row, style)) in rows[start..end].iter().enumerate() {
            buf.set_stringn(
                area.x,
                area.y + offset as u16,
                row,
                area.width as usize,
                *style,
            );
        }
        if area.height >= 2 {
            buf.set_string(
                area.x,
                area.bottom() - 2,
                "─".repeat(area.width as usize),
                Style::default().fg(Color::DarkGray),
            );
        }
        self.render_input(input, buf, typing);
    }
}

/// The ideas in `status`, oldest first.
fn ideas_in(ideas: &BTreeMap<String, IdeaRecord>, status: IdeaStatus) -> Vec<&IdeaRecord> {
    let mut found: Vec<&IdeaRecord> = ideas.values().filter(|i| i.status == status).collect();
    found.sort_by_key(|i| {
        i.id.strip_prefix("idea-")
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    });
    found
}
