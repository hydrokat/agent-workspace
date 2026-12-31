//! The screen's state, built from live database events, and the dirty-flag renderer.
//!
//! Nothing here touches the database, the file system or a process: events and
//! snapshots are handed in, so drawing a frame can never block.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Widget};

use super::actions::{Action, Reply};
use super::activities::Library;
use super::activity_panel::{ActivityPanel, PanelAct};
use super::chat_pane::{Chat, LineKind, SlashCommand, parse_command, resolve_choice};
use super::footer::{BudgetConfig, FooterLine, footer_lines, strip_with, total_tokens};
use super::force_merge_modal::{ForceMergeModal, ModalOutcome};
use super::fortress::Fortress;
use super::fortress::render::slot_label;
use super::inspect_overlay::InspectOverlay;
use super::layout::{Regions, Tab, is_wide, regions};
use super::merge_dialog::{DialogOutcome, MergeDialog};
use super::prs_panel::{PrsPanel, PrsView};
use super::settings::{SettingsOutcome, SettingsOverlay};
use crate::foundry::orchestrator::merge::{NextStep, Readiness, request_label};
use crate::foundry::orchestrator::pr_status::PrStatus;
use crate::foundry::orchestrator::preempt::ORCHESTRATOR_SLOT;
use crate::foundry::orchestrator::supervisor::slot_role;
use crate::foundry::store::Table;
use crate::foundry::store::live::FoundryEvent;
use crate::foundry::store::models::*;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap, plain, seg};

/// Bursts of live events repaint at most this often (30 a second).
pub const FRAME_FLOOR: Duration = Duration::from_millis(33);
/// Animations advance at about 12 frames a second.
pub const ANIMATION_TICK: Duration = Duration::from_millis(83);
const MAX_MESSAGES: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Connecting,
    Live,
    Resyncing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Input,
    Stream,
    Fortress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Tabs,
    Chat,
    Canvas,
    Strip,
    Footer,
}

const REGIONS: [Region; 5] = [
    Region::Tabs,
    Region::Chat,
    Region::Canvas,
    Region::Strip,
    Region::Footer,
];

#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub status: String,
    pub percent: f64,
}

/// Everything the screen shows, keyed so a live event replaces one record.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub state: FactoryState,
    pub progress: BTreeMap<(Table, String), Progress>,
    pub tasks: BTreeMap<String, TaskRecord>,
    pub questions: BTreeMap<String, QuestionRecord>,
    pub slots: BTreeMap<String, AgentSlot>,
    pub runs: BTreeMap<String, WorkerRunRecord>,
    pub prs: BTreeMap<String, PullRequestRecord>,
    pub messages: VecDeque<AgentMessageRecord>,
    pub ideas: BTreeMap<String, IdeaRecord>,
    pub repos: BTreeMap<String, RepoRecord>,
    pub tui_state: FoundryTuiState,
}

impl Snapshot {
    pub fn push_message(&mut self, message: AgentMessageRecord) {
        self.messages.push_back(message);
        while self.messages.len() > MAX_MESSAGES {
            self.messages.pop_front();
        }
    }

    fn remove(&mut self, table: Table, id: &str) {
        match table {
            Table::Task => {
                self.tasks.remove(id);
            }
            Table::Question => {
                self.questions.remove(id);
            }
            Table::AgentSlot => {
                self.slots.remove(id);
            }
            Table::WorkerRun => {
                self.runs.remove(id);
            }
            Table::PullRequest => {
                self.prs.remove(id);
            }
            Table::Spec | Table::Sprint => {
                self.progress.remove(&(table, id.to_string()));
            }
            Table::AgentMessage => self.messages.retain(|m| m.id != id),
            Table::FactoryState
            | Table::KbQueryCache
            | Table::AuditLog
            | Table::SchemaVersion
            | Table::TokenLedger
            | Table::ReviewCycle
            | Table::DeployRun
            | Table::Document
            | Table::DocumentRevision
            | Table::WorkspaceMeta
            | Table::KbChunk
            | Table::DocLink
            | Table::FoundryTuiState
            | Table::Staffing => {}
            Table::Repo => {
                self.repos.remove(id);
            }
            Table::Idea => {
                self.ideas.remove(id);
            }
        }
    }
}

/// Decides when the next frame may be painted.
#[derive(Debug, Default)]
pub struct FrameClock {
    last: Option<Instant>,
}

impl FrameClock {
    pub fn wait(&self, now: Instant) -> Duration {
        self.last.map_or(Duration::ZERO, |last| {
            FRAME_FLOOR.saturating_sub(now.saturating_duration_since(last))
        })
    }

    pub fn painted(&mut self, now: Instant) {
        self.last = Some(now);
    }
}

/// The line for a question an agent asked and the knowledgebase answered.
fn kb_hit(message: &AgentMessageRecord) -> Option<String> {
    let found = message.payload.get("kb_answer")?;
    let part = |key: &str| found[key].as_str().unwrap_or_default().to_string();
    let cited = found["cited_paths"][0].as_str().unwrap_or("knowledgebase");
    Some(format!(
        "[KB Hit] {} → {} ({cited})",
        part("question"),
        part("answer")
    ))
}

/// The line for a status note the Foundry sent the chat, such as the staging gate's.
fn status_note(message: &AgentMessageRecord) -> Option<String> {
    if message.kind != MessageKind::StatusNote || message.to_slot != ORCHESTRATOR_SLOT {
        return None;
    }
    let text = message.payload.get("text")?.as_str()?;
    if text.starts_with(CARD) {
        return None;
    }
    Some(
        text.chars()
            .filter(|c| !c.is_control())
            .take(MAX_NOTE_CHARS)
            .collect(),
    )
}

const MAX_NOTE_CHARS: usize = 500;

/// A card saying a request is ready, and the Merge button that goes under it.
/// The integrator's watch sends such a card as a status note; a finished
/// delivery sends it as a message of its own.
fn ready_card(message: &AgentMessageRecord) -> Option<(String, String)> {
    if message.to_slot != ORCHESTRATOR_SLOT {
        return None;
    }
    let text = message.payload.get("text")?.as_str()?;
    let number = match message.kind {
        MessageKind::PrReady => message.payload.get("number")?.as_u64()?,
        MessageKind::StatusNote if text.starts_with(CARD) => text
            .split_once(['#', '!'])?
            .1
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()?,
        _ => return None,
    };
    let card = text
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NOTE_CHARS);
    Some((card.collect(), format!("{BUTTON} #{number}")))
}

/// What `/status` says, from what the screen already holds.
fn status_text(snapshot: &Snapshot) -> String {
    let state = &snapshot.state;
    let mut factory = format!("Factory: {}", status_label(state.status));
    if state.paused {
        factory.push_str(" (paused)");
    }
    let mut lines = vec![factory];
    if let Some(sprint) = &state.current_sprint {
        let tasks = || {
            snapshot
                .tasks
                .values()
                .filter(|t| t.sprint.as_ref() == Some(sprint))
        };
        lines.push(format!(
            "Sprint: {sprint} · {}/{} tasks done",
            tasks().filter(|t| t.status.is_finished()).count(),
            tasks().count()
        ));
    }
    let mut slots: Vec<&AgentSlot> = snapshot.slots.values().collect();
    slots.sort_by_key(|s| s.slot_index);
    for slot in slots {
        let label = slot_label(slot, snapshot).map_or_else(String::new, |l| format!("{l} "));
        let task = slot
            .current_task
            .as_ref()
            .map(|id| snapshot.tasks.get(id).map_or(id.as_str(), |t| &t.code));
        let doing = match (slot.status, task) {
            (SlotStatus::Working, Some(task)) => format!("working on {task}"),
            (SlotStatus::Working, None) => "working".to_string(),
            (SlotStatus::BlockedUser, _) => "waiting for your answer".to_string(),
            (SlotStatus::PausedHotfix, _) => "paused for a hotfix".to_string(),
            (SlotStatus::Error, _) => "in error".to_string(),
            (SlotStatus::WakingUp, _) => "waking up".to_string(),
            (SlotStatus::IdlePub, _) => "idle".to_string(),
            (SlotStatus::TerminatedQuarters, _) => "in Quarters".to_string(),
        };
        lines.push(format!("  {label}{}: {doing}", slot.dwarf_name));
    }
    let mut open: Vec<&PullRequestRecord> = snapshot
        .prs
        .values()
        .filter(|pr| pr.state == PrState::Open)
        .collect();
    open.sort_by_key(|pr| pr.pr_number);
    lines.push(format!("Requests: {} open", open.len()));
    for pr in open {
        lines.push(format!(
            "  {} CI {}",
            request_label(pr.provider, pr.pr_number),
            pr.ci_status
        ));
    }
    lines.join("\n")
}

struct Painted {
    buffer: Buffer,
    hits: HitMap,
}

fn status_label(status: FactoryStatus) -> &'static str {
    match status {
        FactoryStatus::Idle => "IDLE",
        FactoryStatus::IdeaIntake => "IDEA_INTAKE",
        FactoryStatus::Planning => "PLANNING",
        FactoryStatus::PlanReview => "PLAN_REVIEW",
        FactoryStatus::ExecutingSprint => "EXECUTING_SPRINT",
        FactoryStatus::Verifying => "VERIFYING",
        FactoryStatus::Cleanup => "CLEANUP",
        FactoryStatus::HotfixPreempt => "HOTFIX_PREEMPT",
    }
}

fn pane(title: String, focused: bool) -> Block<'static> {
    let (title, style) = if focused {
        (
            format!("{title} [FOCUSED]"),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        (title, Style::default().fg(Color::DarkGray))
    };
    Block::bordered().border_style(style).title(title)
}

enum Panel {
    Prs(PrsPanel),
    Activity(ActivityPanel),
}

/// How many animation ticks pass between two looks at what the agents do.
const ACTIVITY_TICKS: u32 = 25;
const CARD: &str = "[READY TO MERGE]";
const BUTTON: &str = "[ Merge ]";

pub struct FoundryApp {
    snapshot: Snapshot,
    link: Link,
    focus: Focus,
    tab: Tab,
    reduced_motion: bool,
    quit: bool,
    width: u16,
    dirty: [bool; 5],
    painted: [Option<Painted>; 5],
    paints: [u64; 5],
    chat: Chat,
    modal: Option<ForceMergeModal>,
    merge_dialog: Option<MergeDialog>,
    /// Requests whose `/merge` check is running: a second one is ignored.
    merge_checking: std::collections::BTreeSet<String>,
    actions: Vec<Action>,
    fortress: Fortress,
    budget: BudgetConfig,
    /// Tokens already used when the screen opened.
    baseline: u64,
    inspect: Option<InspectOverlay>,
    panel: Option<Panel>,
    statuses: BTreeMap<String, PrStatus>,
    ascii: bool,
    /// The Merge buttons on ready cards, where they were last painted.
    card_buttons: Vec<(Rect, u64)>,
    ticks: u32,
    settings: Option<SettingsOverlay>,
    /// `/abort` was typed: the next line confirms it or cancels it.
    aborting: bool,
    /// `/cancel-sprint` asked: the next line confirms it or cancels it.
    cancelling: bool,
}

impl FoundryApp {
    pub fn new(reduced_motion: bool) -> Self {
        Self {
            snapshot: Snapshot::default(),
            link: Link::Connecting,
            focus: Focus::Input,
            tab: Tab::Chat,
            reduced_motion,
            quit: false,
            width: 0,
            dirty: [true; 5],
            painted: Default::default(),
            paints: [0; 5],
            chat: Chat::default(),
            modal: None,
            merge_dialog: None,
            merge_checking: Default::default(),
            actions: Vec::new(),
            fortress: Fortress::new(reduced_motion),
            budget: BudgetConfig::default(),
            baseline: 0,
            inspect: None,
            panel: None,
            statuses: BTreeMap::new(),
            ascii: false,
            card_buttons: Vec::new(),
            ticks: 0,
            settings: None,
            aborting: false,
            cancelling: false,
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn link(&self) -> Link {
        self.link
    }

    pub fn focus(&self) -> Focus {
        self.focus
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    pub fn reduced_motion(&self) -> bool {
        self.reduced_motion
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    pub fn needs_resync(&self) -> bool {
        self.link == Link::Resyncing
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.contains(&true)
    }

    pub fn paint_count(&self, region: Region) -> u64 {
        self.paints[region as usize]
    }

    fn touch(&mut self, regions: &[Region]) {
        for &region in regions {
            self.dirty[region as usize] = true;
        }
    }

    fn touch_all(&mut self) {
        self.dirty = [true; 5];
    }

    pub fn fortress(&self) -> &Fortress {
        &self.fortress
    }

    /// The idle activities, at start and whenever a script file changes.
    pub fn set_activities(&mut self, library: Library) {
        for warning in library.warnings() {
            self.say(LineKind::Alert, warning);
        }
        self.fortress.set_library(library);
        self.touch(&[Region::Canvas]);
    }

    /// One animation step.
    pub fn tick(&mut self) {
        if self.fortress.tick(&self.snapshot) {
            self.touch(&[Region::Canvas]);
        }
        if let Some(overlay) = &mut self.inspect
            && overlay.tick()
        {
            let slot = overlay.slot();
            self.actions.push(Action::Inspect { slot });
        }
        if self.settings.as_mut().is_some_and(SettingsOverlay::tick) {
            self.actions.push(Action::AntigravityStatus);
        }
        if matches!(self.panel, Some(Panel::Activity(_))) {
            self.ticks = (self.ticks + 1) % ACTIVITY_TICKS;
            if self.ticks == 0 {
                self.actions.push(Action::Activity);
            }
        }
    }

    fn open_prs(&mut self) {
        self.panel = Some(Panel::Prs(PrsPanel::default()));
        self.touch(&[Region::Chat]);
    }

    fn open_activity(&mut self) {
        self.panel = Some(Panel::Activity(ActivityPanel::default()));
        self.ticks = 0;
        self.actions.push(Action::Activity);
        self.touch(&[Region::Chat]);
    }

    fn panel_act(&mut self, act: PanelAct) {
        match act {
            PanelAct::Close => self.panel = None,
            PanelAct::Activity => return self.open_activity(),
            PanelAct::Merge(pr_id) => {
                if let Some(pr) = self.snapshot.prs.get(&pr_id) {
                    let (provider, number) = (pr.provider, pr.pr_number);
                    self.ask_merge(Some(provider), number, false);
                }
            }
            PanelAct::Step(pr_id, step) => {
                let label = self.label_of(&pr_id);
                self.say(LineKind::User, &format!("{}: {label}", step.label()));
                self.actions.push(Action::MergeStep { pr_id, step });
                // The outcome is said in the chat, which the panel covers.
                self.panel = None;
            }
            PanelAct::Logs(task) => {
                let slot = self
                    .snapshot
                    .slots
                    .values()
                    .find(|s| {
                        s.current_task.as_deref() == Some(task.as_str())
                            || s.last_task.as_deref() == Some(task.as_str())
                    })
                    .map(|s| s.slot_index);
                if let Some(slot) = slot {
                    self.panel = None;
                    self.open_log(slot);
                }
            }
        }
        self.touch(&[Region::Chat]);
    }

    /// Plain characters for the glyphs and sprites, for `TANDEM_ASCII=1`.
    pub fn set_ascii(&mut self, ascii: bool) {
        self.ascii = ascii;
        self.fortress.set_ascii(ascii);
        self.touch(&[Region::Canvas]);
    }

    pub fn set_budget(&mut self, budget: BudgetConfig) {
        self.budget = budget;
        self.touch(&[Region::Footer]);
    }

    pub fn inspect(&self) -> Option<&InspectOverlay> {
        self.inspect.as_ref()
    }

    fn open_log(&mut self, slot: u32) {
        let name = self
            .snapshot
            .slots
            .values()
            .find(|s| s.slot_index == slot)
            .map_or("", |s| s.dwarf_name.as_str());
        self.inspect = Some(InspectOverlay::new(slot, name));
        self.actions.push(Action::Inspect { slot });
        self.touch(&[Region::Chat]);
    }

    pub fn modal(&self) -> Option<&ForceMergeModal> {
        self.modal.as_ref()
    }

    pub fn merge_dialog(&self) -> Option<&MergeDialog> {
        self.merge_dialog.as_ref()
    }

    fn label_of(&self, pr_id: &str) -> String {
        self.snapshot.prs.get(pr_id).map_or_else(
            || pr_id.to_string(),
            |pr| request_label(pr.provider, pr.pr_number),
        )
    }

    /// The commands and answers given since this was last asked.
    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.actions)
    }

    pub fn chat_lines(&self) -> Vec<String> {
        self.chat.lines().map(|line| line.text.clone()).collect()
    }

    fn say(&mut self, kind: LineKind, text: &str) {
        self.chat.say(kind, text);
        self.touch(&[Region::Chat]);
    }

    pub fn reply(&mut self, reply: Reply) {
        match reply {
            // This screen shows the same as cards from the Foundry.
            Reply::AutoMerge { .. } => {}
            Reply::ConfirmCancel { sprint, lines } => {
                self.cancelling = true;
                self.say(LineKind::Alert, &format!("Cancel {sprint}?"));
                for line in lines {
                    self.say(LineKind::System, &line);
                }
                self.say(
                    LineKind::Alert,
                    "Type CONFIRM to cancel it; anything else keeps it.",
                );
            }
            Reply::Settings { config, confirmed } => {
                match &mut self.settings {
                    Some(overlay) => overlay.update(*config, confirmed),
                    None => self.settings = Some(SettingsOverlay::new(*config, confirmed)),
                }
                self.actions.push(Action::AntigravityStatus);
                self.touch(&[Region::Chat]);
            }
            Reply::Antigravity(status) => {
                if let Some(overlay) = &mut self.settings {
                    overlay.set_antigravity(status);
                    self.touch(&[Region::Chat]);
                }
            }
            Reply::Said(text) => self.say(LineKind::System, &text),
            Reply::Failed(text) => {
                if let Some(overlay) = &mut self.settings {
                    overlay.fail(&text);
                }
                self.say(LineKind::Alert, &text);
            }
            Reply::ConfirmApproval { label, lines, .. } => {
                self.say(LineKind::Alert, &format!("{label} was not approved."));
                for line in lines {
                    self.say(LineKind::System, &line);
                }
            }
            Reply::ConfirmForceMerge { pr_id, evidence } => {
                self.modal = Some(ForceMergeModal::new(pr_id, evidence));
                self.touch(&[Region::Chat]);
            }
            Reply::MergeChecked {
                pr_id,
                readiness,
                force,
                note,
            } => {
                self.merge_checking.remove(&pr_id);
                if let Some(note) = note {
                    self.say(LineKind::Alert, &note);
                }
                match readiness {
                    Readiness::NotReady { evidence, .. } if force => {
                        self.modal = Some(ForceMergeModal::new(pr_id, evidence));
                    }
                    readiness => {
                        let label = self.label_of(&pr_id);
                        self.merge_dialog = Some(MergeDialog::new(pr_id, label, readiness));
                    }
                }
                self.touch(&[Region::Chat]);
            }
            Reply::MergeCheckFailed { pr_id, error } => {
                self.panel = None;
                self.merge_checking.remove(&pr_id);
                let label = self.label_of(&pr_id);
                self.say(
                    LineKind::Alert,
                    &format!("Could not check {label}: {error}. Nothing was merged."),
                );
            }
            Reply::PrStatuses(statuses) => {
                if self.statuses != statuses {
                    self.statuses = statuses;
                    self.touch(&[Region::Strip, Region::Chat]);
                }
            }
            Reply::Activity { agents, host } => {
                if let Some(Panel::Activity(panel)) = &mut self.panel {
                    panel.update(agents, host);
                    self.touch(&[Region::Chat]);
                }
            }
            Reply::Log { slot, lines } => {
                if let Some(overlay) = &mut self.inspect
                    && overlay.slot() == slot
                {
                    overlay.set_lines(lines);
                    self.touch(&[Region::Chat]);
                }
            }
        }
    }

    /// A dialog about a commit that is no longer the head must not be confirmed.
    fn close_stale_modal(&mut self, pr: &PullRequestRecord) {
        let stale = self.modal.as_ref().is_some_and(|modal| {
            modal.pr_id() == pr.id
                && (modal.evidence().head_sha != pr.head_sha || pr.state != PrState::Open)
        });
        if stale {
            self.modal = None;
            self.say(
                LineKind::Alert,
                "The request has a new commit or is closed, so the force merge dialog was closed.",
            );
        }
        let stale = self.merge_dialog.as_ref().is_some_and(|dialog| {
            dialog.pr_id() == pr.id
                && match dialog.readiness() {
                    Readiness::Ready { evidence } | Readiness::NotReady { evidence, .. } => {
                        evidence.head_sha != pr.head_sha || pr.state != PrState::Open
                    }
                    Readiness::Blocked { .. } => false,
                }
        });
        if stale {
            self.merge_dialog = None;
            self.say(
                LineKind::Alert,
                "The request has a new commit or is closed, so the merge dialog was closed. \
                 Use /merge to check it again.",
            );
        }
    }

    pub fn load(&mut self, snapshot: Snapshot) {
        if self.link == Link::Connecting {
            self.baseline = total_tokens(&snapshot);
        }
        for question in snapshot.questions.keys() {
            self.chat.number(question);
        }
        self.snapshot = snapshot;
        self.link = Link::Live;
        self.touch_all();
    }

    pub fn apply(&mut self, event: FoundryEvent) {
        use Region::{Canvas, Chat, Footer, Strip, Tabs};
        let snapshot = &mut self.snapshot;
        match event {
            FoundryEvent::StateChanged(state) => {
                let interrupted = state.status == FactoryStatus::HotfixPreempt
                    && snapshot.state.status != FactoryStatus::HotfixPreempt;
                snapshot.state = state;
                self.touch(&[Canvas, Strip, Footer]);
                if interrupted {
                    self.say(LineKind::Alert, "A hotfix has interrupted the work.");
                }
            }
            FoundryEvent::TaskUpdated(task) => {
                snapshot.tasks.insert(task.id.clone(), task);
                self.touch(&[Canvas, Strip]);
            }
            FoundryEvent::LedgerUpdated(_) => self.touch(&[Footer]),
            // Shown once the dashboard draws reviews, deploys and ideas (p-045).
            FoundryEvent::ReviewCycleUpdated(_) | FoundryEvent::DeployRunUpdated(_) => {}
            FoundryEvent::RepoUpdated(repo) => {
                snapshot.repos.insert(repo.id.clone(), repo);
                self.touch(&[Canvas, Strip]);
            }
            FoundryEvent::TuiStateUpdated(tui_state) => {
                snapshot.tui_state = tui_state;
                self.touch(&[Tabs, Canvas, Strip]);
            }
            FoundryEvent::IdeaUpdated(idea) => {
                snapshot.ideas.insert(idea.id.clone(), idea);
                self.touch(&[Chat]);
            }
            FoundryEvent::ProgressUpdated {
                table,
                id,
                status,
                progress_pct,
            } => {
                let progress = Progress {
                    status,
                    percent: progress_pct,
                };
                snapshot.progress.insert((table, id), progress);
                self.touch(&[Canvas, Strip]);
            }
            FoundryEvent::QuestionPosted(question) | FoundryEvent::QuestionAnswered(question) => {
                self.chat.number(&question.id);
                snapshot.questions.insert(question.id.clone(), question);
                self.touch(&[Chat, Canvas]);
            }
            FoundryEvent::AgentMessageReceived(message) => {
                let found = kb_hit(&message);
                let note = status_note(&message);
                let ready = ready_card(&message);
                snapshot.push_message(message);
                self.touch(&[Canvas]);
                if let Some((card, button)) = ready {
                    self.say(LineKind::System, &card);
                    self.say(LineKind::System, &button);
                }
                if let Some(line) = found {
                    self.say(LineKind::Kb, &line);
                }
                if let Some(line) = note {
                    self.say(LineKind::System, &line);
                }
            }
            FoundryEvent::AgentSlotUpdated(slot) => {
                snapshot.slots.insert(slot.id.clone(), slot);
                self.touch(&[Canvas, Footer]);
            }
            FoundryEvent::WorkerRunUpdated(run) => {
                snapshot.runs.insert(run.id.clone(), run);
                self.touch(&[Footer]);
            }
            FoundryEvent::PrUpdated(pr) => {
                snapshot.prs.insert(pr.id.clone(), pr.clone());
                self.touch(&[Canvas, Strip]);
                self.close_stale_modal(&pr);
            }
            FoundryEvent::Removed { table, id } => {
                snapshot.remove(table, &id);
                self.touch_all();
            }
            FoundryEvent::ResyncRequired => {
                self.link = Link::Resyncing;
                self.touch(&[Tabs, Canvas]);
            }
        }
    }

    fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
        self.tab = match focus {
            Focus::Input | Focus::Stream => Tab::Chat,
            Focus::Fortress => Tab::Fortress,
        };
        self.touch(&[Region::Tabs, Region::Chat, Region::Canvas]);
    }

    fn show(&mut self, tab: Tab) {
        self.set_focus(match tab {
            Tab::Chat => Focus::Stream,
            Tab::Fortress => Focus::Fortress,
        });
    }

    pub fn handle_key(&mut self, key: &KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if self.modal.is_some() {
            self.modal_key(key);
            return;
        }
        if self.merge_dialog.is_some() {
            self.merge_dialog_key(key);
            return;
        }
        if let Some(overlay) = &mut self.settings {
            match overlay.handle_key(key) {
                SettingsOutcome::Pending => {}
                SettingsOutcome::Close => self.settings = None,
                SettingsOutcome::Act(action) => self.actions.push(action),
            }
            self.touch(&[Region::Chat]);
            return;
        }
        if let Some(overlay) = &mut self.inspect {
            if key.code == KeyCode::Esc {
                self.inspect = None;
            } else {
                overlay.handle_key(key.code);
            }
            self.touch(&[Region::Chat]);
            return;
        }
        if let Some(panel) = &mut self.panel {
            let act = match panel {
                Panel::Prs(panel) => panel.handle_key(key.code, &self.snapshot.prs),
                Panel::Activity(panel) => panel.handle_key(key.code),
            };
            if let Some(act) = act {
                self.panel_act(act);
            }
            self.touch(&[Region::Chat]);
            return;
        }
        if key.kind == KeyEventKind::Press && self.quick_reply(key) {
            return;
        }
        let typing = self.focus == Focus::Input;
        match key.code {
            KeyCode::Tab => self.set_focus(match self.focus {
                Focus::Input => Focus::Stream,
                Focus::Stream => Focus::Fortress,
                Focus::Fortress => Focus::Input,
            }),
            KeyCode::PageUp => {
                self.chat.page_up();
                self.touch(&[Region::Chat]);
            }
            KeyCode::PageDown => {
                self.chat.page_down();
                self.touch(&[Region::Chat]);
            }
            KeyCode::Esc if typing => self.set_focus(Focus::Stream),
            KeyCode::Enter if typing => self.submit(),
            _ if typing => self.edit(key),
            KeyCode::Up | KeyCode::Left if self.focus == Focus::Fortress => self.step(false),
            KeyCode::Down | KeyCode::Right if self.focus == Focus::Fortress => self.step(true),
            KeyCode::Enter if self.focus == Focus::Fortress => {
                if let Some(slot) = self.fortress.selected() {
                    self.open_log(slot);
                }
            }
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('p') => self.open_prs(),
            KeyCode::Char('a') => self.open_activity(),
            KeyCode::Char('1') if !is_wide(self.width) => self.show(Tab::Chat),
            KeyCode::Char('2') if !is_wide(self.width) => self.show(Tab::Fortress),
            _ => {}
        }
    }

    fn step(&mut self, forward: bool) {
        self.fortress.step_selection(forward);
        self.touch(&[Region::Canvas]);
    }

    fn edit(&mut self, key: &KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return;
        }
        if self.chat.input.handle_key(key) {
            self.touch(&[Region::Chat]);
        }
    }

    /// A digit on an empty line answers the waiting question at once.
    fn quick_reply(&mut self, key: &KeyEvent) -> bool {
        let answering = match self.focus {
            Focus::Input => self.chat.input.value.is_empty(),
            Focus::Stream => true,
            Focus::Fortress => false,
        };
        let KeyCode::Char(digit @ '1'..='9') = key.code else {
            return false;
        };
        if self.aborting || self.cancelling || !answering || !key.modifiers.is_empty() {
            return false;
        }
        let Some(question) = self.chat.active(&self.snapshot.questions) else {
            return self.quick_pick(digit);
        };
        let index = digit as usize - '1' as usize;
        let Some(answer) = question.options.get(index).cloned() else {
            return false;
        };
        let question = question.id.clone();
        self.say(LineKind::User, &answer);
        self.actions.push(Action::Answer { question, answer });
        true
    }

    /// A digit on an empty line picks that option of the waiting feasibility card.
    fn quick_pick(&mut self, digit: char) -> bool {
        let Some(idea) = self.chat.waiting_idea(&self.snapshot.ideas) else {
            return false;
        };
        let index = digit as usize - '1' as usize;
        let Some(option) = idea.options.get(index).cloned() else {
            return false;
        };
        let idea = idea.id.clone();
        self.say(LineKind::User, &option);
        self.actions.push(Action::Choose { idea, option });
        true
    }

    fn merge_dialog_key(&mut self, key: &KeyEvent) {
        let Some(dialog) = &mut self.merge_dialog else {
            return;
        };
        let outcome = dialog.handle_key(key);
        let pr_id = dialog.pr_id().to_string();
        let evidence = match dialog.readiness() {
            Readiness::Ready { evidence } | Readiness::NotReady { evidence, .. } => {
                Some(evidence.clone())
            }
            Readiness::Blocked { .. } => None,
        };
        match outcome {
            DialogOutcome::Pending => {}
            DialogOutcome::Cancel => self.merge_dialog = None,
            DialogOutcome::Merge(evidence) => {
                self.merge_dialog = None;
                self.say(LineKind::User, "Merge");
                self.actions.push(Action::Merge { pr_id, evidence });
            }
            DialogOutcome::Step(NextStep::MergeAnyway) => {
                self.merge_dialog = None;
                if let Some(evidence) = evidence {
                    self.modal = Some(ForceMergeModal::new(pr_id, evidence));
                }
            }
            DialogOutcome::Step(step) => {
                self.merge_dialog = None;
                self.say(LineKind::User, step.label());
                self.actions.push(Action::MergeStep { pr_id, step });
            }
        }
        self.touch(&[Region::Chat]);
    }

    fn modal_key(&mut self, key: &KeyEvent) {
        let Some(modal) = &mut self.modal else {
            return;
        };
        match modal.handle_key(key) {
            ModalOutcome::Pending => {}
            ModalOutcome::Cancel => self.modal = None,
            ModalOutcome::Confirm(ack) => {
                let pr_id = modal.pr_id().to_string();
                let evidence = modal.evidence().clone();
                self.modal = None;
                self.say(LineKind::User, "MERGE (risk acknowledged)");
                self.actions.push(Action::ForceMerge {
                    pr_id,
                    evidence,
                    ack,
                });
            }
        }
        self.touch(&[Region::Chat]);
    }

    fn submit(&mut self) {
        let text = self.chat.input.value.trim().to_string();
        self.chat.input.clear();
        self.touch(&[Region::Chat]);
        let aborting = std::mem::take(&mut self.aborting);
        if !text.is_empty() {
            self.say(LineKind::User, &text);
        }
        if aborting {
            if text == "yes" {
                self.actions.push(Action::Abort);
            } else {
                self.say(LineKind::System, "Abort cancelled.");
            }
            return;
        }
        if std::mem::take(&mut self.cancelling) {
            if text == "CONFIRM" {
                self.actions.push(Action::CancelSprint { confirmed: true });
            } else {
                self.say(LineKind::System, "The sprint was not cancelled.");
            }
            return;
        }
        if text.is_empty() {
            return;
        }
        if text.starts_with('/') {
            match parse_command(&text) {
                Ok(command) => self.dispatch(command),
                Err(error) => self.say(LineKind::Alert, &error),
            }
        } else if let Some(question) = self.chat.active(&self.snapshot.questions) {
            let chosen = text
                .parse::<usize>()
                .ok()
                .and_then(|n| question.options.get(n.checked_sub(1)?));
            let answer = chosen.cloned().unwrap_or(text);
            let question = question.id.clone();
            self.actions.push(Action::Answer { question, answer });
        } else if let Some(idea) = self.chat.waiting_idea(&self.snapshot.ideas) {
            let chosen = text
                .parse::<usize>()
                .ok()
                .and_then(|n| idea.options.get(n.checked_sub(1)?));
            let idea = idea.id.clone();
            self.actions.push(match chosen {
                Some(option) => Action::Choose {
                    idea,
                    option: option.clone(),
                },
                None => Action::IdeaNote { idea, note: text },
            });
        } else {
            self.actions.push(Action::Idea(text));
        }
    }

    fn dispatch(&mut self, command: SlashCommand) {
        let action = match command {
            SlashCommand::Idea(text) => Action::Idea(text),
            SlashCommand::Retry(idea) => Action::Retry(idea),
            SlashCommand::Choose { idea, option } => {
                match resolve_choice(&self.snapshot.ideas, idea.as_deref(), option) {
                    Ok((idea, option)) => Action::Choose { idea, option },
                    Err(reason) => return self.say(LineKind::Alert, &reason),
                }
            }
            SlashCommand::Revise(note) => Action::Revise(note),
            SlashCommand::Reject => Action::Reject,
            SlashCommand::Settings => Action::OpenSettings,
            SlashCommand::Plan(spec) => Action::Plan(spec),
            SlashCommand::Build(sprint) => Action::Build(sprint),
            SlashCommand::Hotfix(description) => Action::Hotfix(description),
            SlashCommand::Wake(dwarf) => Action::Wake(dwarf),
            SlashCommand::Dismiss(dwarf) => Action::Dismiss(dwarf),
            SlashCommand::Merge {
                provider,
                number,
                force,
            } => {
                return self.ask_merge(provider, number, force);
            }
            SlashCommand::Prs => return self.open_prs(),
            SlashCommand::Activity => return self.open_activity(),
            SlashCommand::Inspect(slot) => return self.open_log(slot),
            SlashCommand::InspectRole(role, number) => return self.open_role_log(role, number),
            SlashCommand::Status => {
                let status = status_text(&self.snapshot);
                return self.say(LineKind::System, &status);
            }
            SlashCommand::CancelSprint => Action::CancelSprint { confirmed: false },
            SlashCommand::Abort => {
                self.aborting = true;
                return self.say(
                    LineKind::Alert,
                    "Abort the current plan or sprint? Type yes to abort; anything else cancels.",
                );
            }
        };
        self.actions.push(action);
    }

    fn open_role_log(&mut self, role: SlotRole, number: usize) {
        let mut slots: Vec<&AgentSlot> = self
            .snapshot
            .slots
            .values()
            .filter(|s| slot_role(s) == Some(role))
            .collect();
        slots.sort_by_key(|s| s.slot_index);
        match slots.get(number - 1).map(|s| s.slot_index) {
            Some(slot) => self.open_log(slot),
            None => {
                let letter = if role == SlotRole::Planner { 'P' } else { 'R' };
                self.say(LineKind::Alert, &format!("There is no @{letter}{number}."));
            }
        }
    }

    fn ask_merge(&mut self, provider: Option<VcsProvider>, number: u64, force: bool) {
        let found: Vec<String> = self
            .snapshot
            .prs
            .values()
            .filter(|pr| {
                pr.state == PrState::Open
                    && pr.pr_number == number
                    && provider.is_none_or(|p| p == pr.provider)
            })
            .map(|pr| pr.id.clone())
            .collect();
        match found.as_slice() {
            [pr_id] if self.merge_checking.contains(pr_id) => {}
            [pr_id] => {
                self.merge_checking.insert(pr_id.clone());
                let label = self.label_of(pr_id);
                self.say(LineKind::System, &format!("Checking {label}..."));
                self.actions.push(Action::CheckMerge {
                    pr_id: pr_id.clone(),
                    force,
                });
            }
            [] => self.say(
                LineKind::Alert,
                &format!("No open request {number} is tracked."),
            ),
            _ => self.say(
                LineKind::Alert,
                &format!(
                    "Several requests are numbered {number}: use #{number} or !{number} to choose."
                ),
            ),
        }
    }

    pub fn handle_mouse(&mut self, mouse: &MouseEvent) {
        if self.modal.is_some() || self.merge_dialog.is_some() || self.settings.is_some() {
            return;
        }
        if let Some(overlay) = &mut self.inspect {
            match mouse.kind {
                MouseEventKind::ScrollUp => overlay.scroll(3),
                MouseEventKind::ScrollDown => overlay.scroll(-3),
                _ => return,
            }
            return self.touch(&[Region::Chat]);
        }
        if let Some(panel) = &mut self.panel {
            let act = match (mouse.kind, panel) {
                (MouseEventKind::Down(_), Panel::Prs(panel)) => {
                    panel.click(mouse.column, mouse.row)
                }
                (MouseEventKind::Down(_), Panel::Activity(panel)) => {
                    panel.click(mouse.column, mouse.row)
                }
                (MouseEventKind::ScrollUp, Panel::Activity(panel)) => {
                    panel.scroll(-3);
                    None
                }
                (MouseEventKind::ScrollDown, Panel::Activity(panel)) => {
                    panel.scroll(3);
                    None
                }
                _ => None,
            };
            if let Some(act) = act {
                self.panel_act(act);
            }
            self.touch(&[Region::Chat]);
            return;
        }
        let MouseEventKind::Down(_) = mouse.kind else {
            return;
        };
        let card = self
            .card_buttons
            .iter()
            .find(|(rect, _)| rect.contains((mouse.column, mouse.row).into()))
            .map(|(_, number)| *number);
        if let Some(number) = card {
            return self.ask_merge(None, number, false);
        }
        let hit = self
            .painted
            .iter()
            .flatten()
            .find_map(|painted| painted.hits.at(mouse.column, mouse.row));
        match hit {
            Some(Hit::Cmd(1)) => self.show(Tab::Chat),
            Some(Hit::Cmd(2)) => self.show(Tab::Fortress),
            Some(Hit::Cmd(3)) => self.open_prs(),
            Some(Hit::Cmd(4)) => self.open_activity(),
            Some(Hit::Row(slot)) => {
                self.fortress.select(slot as u32);
                self.set_focus(Focus::Fortress);
                self.open_log(slot as u32);
            }
            _ => {}
        }
    }

    fn header(&self) -> String {
        let state = &self.snapshot.state;
        let mut title = String::from("⚒ THE FOUNDRY");
        if let Some(sprint) = &state.current_sprint {
            title.push_str(&format!(" — {}", clean(sprint)));
        }
        title.push_str(&format!(" [{}]", status_label(state.status)));
        if state.status == FactoryStatus::HotfixPreempt {
            title.push_str(" [HOTFIX]");
        }
        if state.paused {
            title.push_str(" [PAUSED]");
        }
        title.push_str(match self.link {
            Link::Connecting => " Connecting…",
            Link::Resyncing => " Resyncing…",
            Link::Live => "",
        });
        title
    }

    fn paint_chat(&mut self, area: Rect, buffer: &mut Buffer) {
        let focused = matches!(self.focus, Focus::Input | Focus::Stream);
        let block = pane("FACTORY CHAT & INBOX".to_string(), focused);
        let inner = block.inner(area);
        block.render(area, buffer);
        let typing = self.focus == Focus::Input;
        let state = &self.snapshot.state;
        let planning = (state.status == FactoryStatus::Planning)
            .then_some(state.current_spec.as_deref())
            .flatten();
        self.chat.render(
            inner,
            buffer,
            &self.snapshot.questions,
            &self.snapshot.ideas,
            planning,
            typing,
        );
        self.card_buttons = card_buttons(buffer, inner);
    }

    fn paint(&mut self, region: Region, area: Rect) -> Painted {
        let mut buffer = Buffer::empty(area);
        let mut hits = HitMap::default();
        match region {
            Region::Tabs => hits.put_hints(
                &mut buffer,
                area,
                &[
                    seg("[1: Chat & Inbox]", Hit::Cmd(1)),
                    seg("[2: Fortress]", Hit::Cmd(2)),
                    plain(match self.link {
                        Link::Resyncing => "Resyncing…",
                        Link::Connecting => "Connecting…",
                        Link::Live => "",
                    }),
                ],
                " ",
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Region::Chat => self.paint_chat(area, &mut buffer),
            Region::Canvas => {
                let block = pane(self.header(), self.focus == Focus::Fortress);
                let inner = block.inner(area);
                block.render(area, &mut buffer);
                self.fortress
                    .render(inner, &mut buffer, &mut hits, &self.snapshot);
                for dock in ["ANVIL", "STAGING"] {
                    for y in inner.y..inner.bottom() {
                        if let Some(column) = column_of(&buffer, inner, y, dock) {
                            let width = u16::try_from(dock.len()).unwrap_or(1);
                            hits.push(Rect::new(column, y, width, 1), Hit::Cmd(4));
                        }
                    }
                }
            }
            Region::Strip => {
                self.paint_strip(area, &mut buffer);
                if let Some(column) = column_of(&buffer, area, area.y, "PRs") {
                    let width = area.right().saturating_sub(column).min(40);
                    hits.push(Rect::new(column, area.y, width, 1), Hit::Cmd(3));
                }
            }
            Region::Footer => self.paint_footer(area, &mut buffer),
        }
        Painted { buffer, hits }
    }

    fn paint_strip(&self, area: Rect, buffer: &mut Buffer) {
        let line = strip_with(&self.snapshot, area.width, &self.statuses, self.ascii);
        buffer.set_stringn(area.x, area.y, line, area.width as usize, Style::default());
    }

    /// A rule, then the two footer lines.
    fn paint_footer(&self, area: Rect, buffer: &mut Buffer) {
        let width = usize::from(area.width);
        let lines = footer_lines(&self.snapshot, &self.budget, self.baseline, area.width);
        let rule = FooterLine {
            text: "─".repeat(width),
            style: Style::default().fg(Color::DarkGray),
        };
        let rows = std::iter::once(rule).chain(lines);
        for (y, line) in (area.y..area.bottom()).zip(rows) {
            buffer.set_stringn(area.x, y, &line.text, width, line.style);
        }
    }

    /// Repaints the regions that changed or moved and copies the rest from the
    /// last frame.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.width = area.width;
        let Regions {
            tabs,
            chat,
            canvas,
            strip,
            footer,
        } = regions(area, self.tab);
        let rects = [tabs, chat, canvas, strip, Some(footer)];
        for (region, rect) in REGIONS.into_iter().zip(rects) {
            let index = region as usize;
            let Some(rect) = rect.filter(|r| !r.is_empty()) else {
                self.painted[index] = None;
                continue;
            };
            let stale = self.painted[index]
                .as_ref()
                .is_none_or(|p| p.buffer.area != rect);
            if stale || self.dirty[index] {
                self.painted[index] = Some(self.paint(region, rect));
                self.paints[index] += 1;
            }
            if let Some(painted) = &self.painted[index] {
                for y in rect.y..rect.bottom() {
                    for x in rect.x..rect.right() {
                        buf[(x, y)] = painted.buffer[(x, y)].clone();
                    }
                }
            }
        }
        let now = self
            .statuses
            .values()
            .map(|s| s.checked_at)
            .fold(crate::foundry::store::repo::system_clock(), f64::max);
        match &mut self.panel {
            Some(Panel::Prs(panel)) => {
                let view = PrsView {
                    prs: &self.snapshot.prs,
                    statuses: &self.statuses,
                    now,
                    ascii: self.ascii,
                    merging: &self.merge_checking,
                };
                panel.render(area, buf, &view);
            }
            Some(Panel::Activity(panel)) => {
                panel.render(area, buf, &self.snapshot.prs, &self.statuses);
            }
            None => {}
        }
        if let Some(overlay) = &mut self.inspect {
            overlay.render(area, buf);
        }
        if let Some(overlay) = &mut self.settings {
            overlay.render(area, buf);
        }
        if let Some(dialog) = &mut self.merge_dialog {
            dialog.render(area, buf);
        }
        if let Some(modal) = &mut self.modal {
            modal.render(area, buf);
        }
        self.dirty = [false; 5];
    }
}

/// The column where `needle`, which is ASCII, starts on row `y` of `area`.
fn column_of(buffer: &Buffer, area: Rect, y: u16, needle: &str) -> Option<u16> {
    let wanted: Vec<String> = needle.chars().map(String::from).collect();
    let width = u16::try_from(wanted.len()).ok()?;
    (area.x..area.right().saturating_sub(width - 1)).find(|x| {
        wanted
            .iter()
            .enumerate()
            .all(|(i, c)| buffer[(x + i as u16, y)].symbol() == c)
    })
}

/// Where each ready card's Merge button was painted, with its request.
fn card_buttons(buffer: &Buffer, area: Rect) -> Vec<(Rect, u64)> {
    let mut buttons = Vec::new();
    for y in area.y..area.bottom() {
        let Some(x) = column_of(buffer, area, y, BUTTON) else {
            continue;
        };
        let after: String = (x + BUTTON.len() as u16..area.right())
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        let number = after.trim().strip_prefix('#').and_then(|n| n.parse().ok());
        if let Some(number) = number {
            buttons.push((Rect::new(x, y, BUTTON.len() as u16, 1), number));
        }
    }
    buttons
}
