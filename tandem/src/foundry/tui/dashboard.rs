//! Redesigned Foundry TUI shell: Topbar + Center (70% Viewport / 30% Logs) + Right column
//! (Telemetry, Repositories, Active Agents, Contextual Inspector).
//!
//! Seamless 3-way sync:
//! - Chat MCP updates arrive as `FoundryEvent::TuiStateUpdated` / `RepoUpdated` / entity events.
//! - Mouse clicks resolve against the frame's `HitMap`.
//! - Keyboard-only navigation (`1`–`6`, `,`, `Space`, `r`, `Tab`/`Shift+Tab`, arrows/`j`/`k`,
//!   `Enter`, `Esc`) mirrors every mouse action without colliding with text inputs or `Ctrl+g`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::actions::Reply;
use super::app::Snapshot;
use super::command_pane::{CommandPane, CommandSubmit, HIT_COMMAND_PANE, render_command_pane};
use super::confirm_dialog::{ConfirmDialog, DialogAction};
use super::footer::{BudgetConfig, quota_breakdown};
use super::fortress::floor6::{
    Floor6Animator, Floor6State, FoundryRoom, HIT_FLOOR_AGENT_BASE, HIT_ROOM_BASE, render_floor6,
};
use super::inspector::{HIT_INSP_PRIMARY, HIT_INSP_SECONDARY, render_inspector};
use super::logs_panel::{LogLevel, LogRing, render_logs};
use super::menu_modal::{MenuAction, MenuModal};
use super::quota_modal::{QuotaModal, QuotaModalAction};
use super::right_column::{
    HIT_AGENT_BASE, HIT_REPO_BASE, HIT_TELEM_SPEC, HIT_TELEM_SPRINT, HIT_TELEM_TASK, HIT_TELEM_TOK,
    InspectorTarget, RightColumnState, render_overview,
};
use super::telemetry::HostMetrics;
use super::theme::ThemeName;
use super::topbar::{
    FoundryTab, HIT_MENU_BUTTON, HIT_REPO_SCOPE, HIT_RUN_PAUSE, HIT_SETTINGS, HIT_TAB_BASE,
    TOPBAR_ROWS, TopbarState, render_topbar,
};
use super::views::inbox::{
    HIT_INBOX_COMMENT, HIT_INBOX_DELETE, HIT_INBOX_EDIT, HIT_INBOX_NEW, HIT_INBOX_RETRY,
    IdeaFilter, InboxInputMode, InboxViewState, filtered_ideas, idea_to_choose, inbox_badge_count,
    render_inbox,
};
use super::views::prs::{HIT_PR_LINK_BASE, PrsState, filtered_prs, render_prs};
use super::views::queries::{
    QueriesViewState, QueryFilter, awaits_answer, filtered_queries, render_queries,
};
use super::views::settings_tab::{SETTINGS_ROWS, SettingsTabState, render_settings_tab};
use super::views::specs::{filtered_specs, render_specs};
use super::views::sprints::{listed_sprints, render_sprints};
use super::views::tasks::{TasksViewState, filtered_tasks, render_tasks};
use super::views::{
    HIT_VIEW_ACT_BASE, HIT_VIEW_ACT2_BASE, HIT_VIEW_FILTER_BASE, HIT_VIEW_OPTION_BASE,
    HIT_VIEW_ROW_BASE,
};
use crate::factory::redact::{RedactContext, redact};
use crate::foundry::config::FactoryConfig;
use crate::foundry::orchestrator::intake::label;
use crate::foundry::orchestrator::pr_status::PrStatus;
use crate::foundry::store::Table;
use crate::foundry::store::live::FoundryEvent;
use crate::foundry::store::models::{
    FoundryTuiState, IdeaStatus, QuestionStatus, TaskRecord, TaskStatus,
};
use crate::foundry::store::repo::system_clock;
use crate::planning_view::texts::{SaveOutcome, TextTarget};
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};
use crate::ui::reader::{Reader, ReaderAction, ReaderDoc, ReaderTheme};

pub const DASHBOARD_RIGHT_SHARE: u16 = 28;
pub const DASHBOARD_MIN_RIGHT_COLS: u16 = 28;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusZone {
    Topbar,
    Viewport,
    Logs,
    Command,
    Right,
}

impl FocusZone {
    pub const RING: [FocusZone; 5] = [
        Self::Topbar,
        Self::Viewport,
        Self::Logs,
        Self::Command,
        Self::Right,
    ];

    pub fn next(self) -> Self {
        let idx = Self::RING.iter().position(|z| *z == self).unwrap_or(0);
        Self::RING[(idx + 1) % Self::RING.len()]
    }

    pub fn prev(self) -> Self {
        let idx = Self::RING.iter().position(|z| *z == self).unwrap_or(0);
        Self::RING[(idx + Self::RING.len() - 1) % Self::RING.len()]
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum DashboardEffect {
    None,
    Quit,
    ToggleRunning(bool),
    PersistTuiState(FoundryTuiState),
    SetConfig {
        key: String,
        value: String,
    },
    ConfirmSetting {
        target: &'static str,
    },
    AnswerQuery {
        query_id: String,
        answer: String,
    },
    CreateTask {
        title: String,
        repo_id: Option<String>,
        room_id: Option<String>,
    },
    CycleTaskStatus {
        task_id: String,
        next: TaskStatus,
    },
    OpenPrUrl {
        pr_id: String,
    },
    ApprovePr {
        pr_id: String,
    },
    MergePr {
        pr_id: String,
    },
    /// The user confirmed an approval over the reviewer's open findings.
    ConfirmApprove {
        pr_id: String,
        head_sha: String,
        findings: u32,
    },
    /// The user typed CONFIRM in the `/cancel-sprint` dialog.
    ConfirmCancel,
    MergeSet {
        group: String,
    },
    LinkRepo {
        path: String,
    },
    SaveGeminiKey(String),
    ClearGeminiKey,
    ToggleAgyProvider(bool),
    SaveSession,
    UpdateFoundry,
    ResetFactory,
    RunCommand(String),
    CreateIdea {
        title: String,
        text: String,
    },
    UpdateIdea {
        id: String,
        title: String,
        text: String,
    },
    CommentIdea {
        id: String,
        text: String,
    },
    /// The user's confirmed pick of an idea's direction.
    ChooseIdea {
        id: String,
        option: String,
    },
    RetryIdea {
        id: String,
    },
    DeleteIdea {
        id: String,
    },
    OpenText(TextTarget),
    CommentText {
        target: TextTarget,
        text: String,
    },
    SaveText {
        target: TextTarget,
        title: String,
        body: String,
        version: String,
    },
}

impl std::fmt::Debug for DashboardEffect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SaveGeminiKey(_) => f.write_str("SaveGeminiKey(<redacted>)"),
            Self::None => f.write_str("None"),
            Self::Quit => f.write_str("Quit"),
            Self::ToggleRunning(v) => f.debug_tuple("ToggleRunning").field(v).finish(),
            Self::PersistTuiState(v) => f.debug_tuple("PersistTuiState").field(v).finish(),
            Self::SetConfig { key, value } => f
                .debug_struct("SetConfig")
                .field("key", key)
                .field("value", value)
                .finish(),
            Self::ConfirmSetting { target } => f
                .debug_struct("ConfirmSetting")
                .field("target", target)
                .finish(),
            Self::AnswerQuery { query_id, answer } => f
                .debug_struct("AnswerQuery")
                .field("query_id", query_id)
                .field("answer", answer)
                .finish(),
            Self::CreateTask {
                title,
                repo_id,
                room_id,
            } => f
                .debug_struct("CreateTask")
                .field("title", title)
                .field("repo_id", repo_id)
                .field("room_id", room_id)
                .finish(),
            Self::CycleTaskStatus { task_id, next } => f
                .debug_struct("CycleTaskStatus")
                .field("task_id", task_id)
                .field("next", next)
                .finish(),
            Self::OpenPrUrl { pr_id } => f.debug_struct("OpenPrUrl").field("pr_id", pr_id).finish(),
            Self::ConfirmCancel => f.write_str("ConfirmCancel"),
            Self::ApprovePr { pr_id } => f.debug_struct("ApprovePr").field("pr_id", pr_id).finish(),
            Self::MergePr { pr_id } => f.debug_struct("MergePr").field("pr_id", pr_id).finish(),
            Self::MergeSet { group } => f.debug_struct("MergeSet").field("group", group).finish(),
            Self::ConfirmApprove {
                pr_id,
                head_sha,
                findings,
            } => f
                .debug_struct("ConfirmApprove")
                .field("pr_id", pr_id)
                .field("head_sha", head_sha)
                .field("findings", findings)
                .finish(),
            Self::LinkRepo { path } => f.debug_struct("LinkRepo").field("path", path).finish(),
            Self::ClearGeminiKey => f.write_str("ClearGeminiKey"),
            Self::ToggleAgyProvider(v) => f.debug_tuple("ToggleAgyProvider").field(v).finish(),
            Self::SaveSession => f.write_str("SaveSession"),
            Self::UpdateFoundry => f.write_str("UpdateFoundry"),
            Self::ResetFactory => f.write_str("ResetFactory"),
            Self::RunCommand(_) => f.write_str("RunCommand(<redacted>)"),
            Self::CreateIdea { .. } => f.write_str("CreateIdea(<redacted>)"),
            Self::UpdateIdea { id, .. } => f.debug_struct("UpdateIdea").field("id", id).finish(),
            Self::CommentIdea { id, .. } => f.debug_struct("CommentIdea").field("id", id).finish(),
            Self::ChooseIdea { id, .. } => f
                .debug_struct("ChooseIdea")
                .field("id", id)
                .finish_non_exhaustive(),
            Self::RetryIdea { id } => f.debug_struct("RetryIdea").field("id", id).finish(),
            Self::DeleteIdea { id } => f.debug_struct("DeleteIdea").field("id", id).finish(),
            Self::OpenText(target) => f.debug_tuple("OpenText").field(target).finish(),
            Self::CommentText { target, .. } => f
                .debug_struct("CommentText")
                .field("target", target)
                .finish_non_exhaustive(),
            Self::SaveText { target, .. } => f
                .debug_struct("SaveText")
                .field("target", target)
                .finish_non_exhaustive(),
        }
    }
}

pub struct FoundryDashboard {
    pub snapshot: Snapshot,
    pub config: FactoryConfig,
    pub budget: BudgetConfig,
    pub metrics: HostMetrics,
    pub active_tab: FoundryTab,
    pub prev_tab: FoundryTab,
    pub focus: FocusZone,
    pub repo_scope: String,
    pub theme: ThemeName,
    pub show_bubbles: bool,
    pub show_trails: bool,
    pub show_packets: bool,
    pub auto_assign: bool,
    pub running: bool,
    pub selected: InspectorTarget,
    pub list_index: usize,
    pub query_filter: QueryFilter,
    pub spec_filter: Option<String>,
    pub room_filter: Option<String>,
    pub status_filter: Option<TaskStatus>,
    pub logs: LogRing,
    pub command_pane: CommandPane,
    pub idea_filter: IdeaFilter,
    pub inbox_input_mode: Option<InboxInputMode>,
    pub inbox_title_input: String,
    pub inbox_text_input: String,
    /// The picked direction waiting for Enter: the idea's id and the option's text.
    pub pending_choice: Option<(String, String)>,
    pub typing_reply: bool,
    /// The question being replied to, which may move in the list meanwhile.
    pub reply_target: Option<String>,
    pub reply_input: String,
    pub creating_task: bool,
    pub new_task_title: String,
    pub adding_repo: bool,
    pub repo_input: String,
    pub typing_gemini_key: bool,
    pub gemini_key_input: String,
    pub gemini_key_status: String,
    pub agy_status: String,
    pub confirm_pending: Option<&'static str>,
    pub confirm_target_id: Option<String>,
    pub confirm_input: String,
    pub notice: Option<String>,
    /// What the forge last said about each request.
    pub statuses: BTreeMap<String, PrStatus>,
    /// Auto-merge is on without the user's confirmation, so nothing merges.
    pub auto_merge_unconfirmed: bool,
    pub pr_diff_preview: Option<String>,
    pub menu_modal: Option<MenuModal>,
    pub quota_modal: Option<QuotaModal>,
    pub dialog: Option<ConfirmDialog>,
    pub reader: Option<(TextTarget, Reader)>,
    pub floor_animator: Floor6Animator,
    pub tick: u64,
    pub should_quit: bool,
    pub hits: HitMap,
}

impl FoundryDashboard {
    pub fn new(config: FactoryConfig, reduced_motion: bool) -> Self {
        let theme = ThemeName::from_name(&config.theme).unwrap_or(ThemeName::Foundry);
        Self {
            snapshot: Snapshot::default(),
            show_bubbles: config.show_bubbles,
            show_trails: config.show_trails,
            show_packets: config.show_packets,
            auto_assign: config.auto_assign,
            config,
            budget: BudgetConfig::default(),
            metrics: HostMetrics::default(),
            active_tab: FoundryTab::Fortress,
            prev_tab: FoundryTab::Fortress,
            focus: FocusZone::Viewport,
            repo_scope: "ALL".to_string(),
            theme,
            running: true,
            selected: InspectorTarget::Room("FORGE".to_string()),
            list_index: 0,
            query_filter: QueryFilter::All,
            spec_filter: None,
            room_filter: None,
            status_filter: None,
            logs: LogRing::default(),
            command_pane: CommandPane::default(),
            idea_filter: IdeaFilter::All,
            inbox_input_mode: None,
            inbox_title_input: String::new(),
            inbox_text_input: String::new(),
            pending_choice: None,
            typing_reply: false,
            reply_target: None,
            reply_input: String::new(),
            creating_task: false,
            new_task_title: String::new(),
            adding_repo: false,
            repo_input: String::new(),
            typing_gemini_key: false,
            gemini_key_input: String::new(),
            gemini_key_status: "no key".into(),
            agy_status: "not signed in".into(),
            confirm_pending: None,
            confirm_target_id: None,
            confirm_input: String::new(),
            notice: None,
            statuses: BTreeMap::new(),
            auto_merge_unconfirmed: false,
            pr_diff_preview: None,
            menu_modal: None,
            quota_modal: None,
            dialog: None,
            reader: None,
            floor_animator: Floor6Animator::new(reduced_motion),
            tick: 0,
            should_quit: false,
            hits: HitMap::default(),
        }
    }

    pub fn load(&mut self, snapshot: Snapshot) {
        self.apply_tui_state(&snapshot.tui_state.clone());
        self.running = !snapshot.state.paused;
        self.snapshot = snapshot;
        self.floor_animator.sync_snapshot(&self.snapshot);
        self.logs.push(
            "00:00:00",
            LogLevel::Info,
            "x-repo",
            "Foundry dashboard online.",
        );
        let waiting: Vec<String> = self
            .snapshot
            .ideas
            .values()
            .filter(|idea| idea.status == IdeaStatus::Assessed)
            .map(|idea| label(&idea.id))
            .collect();
        if !waiting.is_empty() {
            self.ask_direction(&waiting.join(", "));
        }
    }

    fn ask_direction(&mut self, ideas: &str) {
        self.say(LogLevel::Warn, format!(
            "{ideas}: choose a direction. Press i, select the idea, then press an option's number."
        ));
    }

    /// A line about the user's own command, shown whatever the repo scope.
    pub fn log_command(&mut self, level: LogLevel, message: &str) {
        self.logs.push("CMD", level, "x-repo", message);
    }

    pub fn apply_event(&mut self, event: FoundryEvent) {
        match event {
            FoundryEvent::StateChanged(state) => {
                self.running = !state.paused;
                self.snapshot.state = state;
            }
            FoundryEvent::TaskUpdated(task) => {
                self.logs.push(
                    "LIVE",
                    LogLevel::Info,
                    task.repo_id.as_deref().unwrap_or("x-repo"),
                    &format!("{} -> {:?}", task.code, task.status),
                );
                self.snapshot.tasks.insert(task.id.clone(), task);
            }
            FoundryEvent::QuestionPosted(q) => {
                self.logs.push(
                    "LIVE",
                    LogLevel::Query,
                    q.repo_id.as_deref().unwrap_or("x-repo"),
                    &format!("Question posted: {}. Press 2 to answer it.", q.id),
                );
                self.snapshot.questions.insert(q.id.clone(), q);
            }
            FoundryEvent::QuestionAnswered(q) => {
                self.logs.push(
                    "LIVE",
                    LogLevel::Query,
                    q.repo_id.as_deref().unwrap_or("x-repo"),
                    &format!("Question {}: {:?}", q.id, q.status),
                );
                self.snapshot.questions.insert(q.id.clone(), q);
            }
            FoundryEvent::AgentSlotUpdated(slot) => {
                self.snapshot.slots.insert(slot.id.clone(), slot);
            }
            FoundryEvent::PrUpdated(pr) => {
                self.logs.push(
                    "LIVE",
                    LogLevel::Handoff,
                    "x-repo",
                    &format!(
                        "PR #{} CI={} REVIEW={}",
                        pr.pr_number, pr.ci_status, pr.review_status
                    ),
                );
                self.snapshot.prs.insert(pr.id.clone(), pr);
            }
            FoundryEvent::IdeaUpdated(idea) => {
                let assessed = idea.status == IdeaStatus::Assessed;
                let name = label(&idea.id);
                let before = self.snapshot.ideas.insert(idea.id.clone(), idea);
                if assessed && before.is_none_or(|i| i.status != IdeaStatus::Assessed) {
                    self.ask_direction(&name);
                }
            }
            FoundryEvent::WorkerRunUpdated(run) => {
                self.snapshot.runs.insert(run.id.clone(), run);
            }
            FoundryEvent::AgentMessageReceived(msg) => {
                self.snapshot.push_message(msg);
            }
            FoundryEvent::ProgressUpdated {
                table,
                id,
                status,
                progress_pct,
            } => {
                self.snapshot.progress.insert(
                    (table, id),
                    super::app::Progress {
                        status,
                        percent: progress_pct,
                    },
                );
            }
            FoundryEvent::RepoUpdated(repo) => {
                self.logs
                    .push("LIVE", LogLevel::Info, &repo.id, "Repository updated.");
                self.snapshot.repos.insert(repo.id.clone(), repo);
            }
            FoundryEvent::TuiStateUpdated(tui_state) => {
                self.apply_tui_state(&tui_state);
                self.snapshot.tui_state = tui_state;
            }
            FoundryEvent::Removed { table, id } => match table {
                Table::Task => {
                    self.snapshot.tasks.remove(&id);
                }
                Table::Question => {
                    self.snapshot.questions.remove(&id);
                }
                Table::AgentSlot => {
                    self.snapshot.slots.remove(&id);
                }
                Table::PullRequest => {
                    self.snapshot.prs.remove(&id);
                }
                Table::Repo => {
                    self.snapshot.repos.remove(&id);
                }
                Table::Idea => {
                    self.snapshot.ideas.remove(&id);
                }
                _ => {}
            },
            FoundryEvent::LedgerUpdated(_)
            | FoundryEvent::ReviewCycleUpdated(_)
            | FoundryEvent::DeployRunUpdated(_)
            | FoundryEvent::ResyncRequired => {}
        }
    }

    pub fn apply_tui_state(&mut self, ts: &FoundryTuiState) {
        if let Some(tab) = FoundryTab::from_name(&ts.active_tab) {
            self.active_tab = tab;
        }
        if !ts.repo_scope.is_empty() {
            self.repo_scope = ts.repo_scope.clone();
        }
        if let Some(theme) = ThemeName::from_name(&ts.theme) {
            self.theme = theme;
        }
        self.show_bubbles = ts.show_bubbles;
        self.show_trails = ts.show_trails;
        self.show_packets = ts.show_packets;
        self.auto_assign = ts.auto_assign;
        if let Some(ref sel_type) = ts.selected_kind
            && let Some(ref sel_id) = ts.selected_id
        {
            self.selected = match sel_type.as_str() {
                "room" => InspectorTarget::Room(sel_id.clone()),
                "repo" => InspectorTarget::Repo(sel_id.clone()),
                "sprint" => InspectorTarget::Sprint(sel_id.clone()),
                "spec" => InspectorTarget::Spec(sel_id.clone()),
                "task" => InspectorTarget::Task(sel_id.clone()),
                "idea" => InspectorTarget::Idea(sel_id.clone()),
                "query" => InspectorTarget::Query(sel_id.clone()),
                "pr" => InspectorTarget::Pr(sel_id.clone()),
                "agent" => sel_id.parse::<u32>().ok().map_or_else(
                    || InspectorTarget::Room("FORGE".into()),
                    InspectorTarget::Agent,
                ),
                _ => self.selected.clone(),
            };
        }
    }

    pub fn current_tui_state(&self) -> FoundryTuiState {
        let (sel_type, sel_id) = match &self.selected {
            InspectorTarget::Room(id) => (Some("room".to_string()), Some(id.clone())),
            InspectorTarget::Agent(idx) => (Some("agent".to_string()), Some(idx.to_string())),
            InspectorTarget::Repo(id) => (Some("repo".to_string()), Some(id.clone())),
            InspectorTarget::Sprint(id) => (Some("sprint".to_string()), Some(id.clone())),
            InspectorTarget::Spec(id) => (Some("spec".to_string()), Some(id.clone())),
            InspectorTarget::Task(id) => (Some("task".to_string()), Some(id.clone())),
            InspectorTarget::Idea(id) => (Some("idea".to_string()), Some(id.clone())),
            InspectorTarget::Query(id) => (Some("query".to_string()), Some(id.clone())),
            InspectorTarget::Pr(id) => (Some("pr".to_string()), Some(id.clone())),
            InspectorTarget::Settings => (None, None),
        };
        FoundryTuiState {
            id: self.snapshot.tui_state.id.clone(),
            active_tab: self.active_tab.as_str().to_string(),
            repo_scope: self.repo_scope.clone(),
            selected_kind: sel_type,
            selected_id: sel_id,
            running: self.running,
            theme: self.theme.as_str().to_string(),
            show_bubbles: self.show_bubbles,
            show_trails: self.show_trails,
            show_packets: self.show_packets,
            auto_assign: self.auto_assign,
            focus_sprint: self.snapshot.tui_state.focus_sprint.clone(),
            focus_spec: self.snapshot.tui_state.focus_spec.clone(),
            focus_task: self.snapshot.tui_state.focus_task.clone(),
            last_room_event: self.snapshot.tui_state.last_room_event.clone(),
        }
    }

    pub fn is_text_input_active(&self) -> bool {
        self.focus == FocusZone::Command
            || self.inbox_input_mode.is_some()
            || self.pending_choice.is_some()
            || self.typing_reply
            || self.creating_task
            || self.adding_repo
            || self.typing_gemini_key
            || self.confirm_pending.is_some()
            || self.dialog.is_some()
            || self.reader.as_ref().is_some_and(|(_, r)| r.is_busy())
    }

    /// Shows a text that was read for `OpenText`, or why it could not be read.
    pub fn text_opened(&mut self, target: TextTarget, result: Result<ReaderDoc, String>) {
        match (result, self.reader.as_mut()) {
            (Ok(doc), Some((open, reader))) if *open == target => reader.replace(doc, "Reloaded."),
            (Err(reason), Some((_, reader))) => reader.failed(&reason),
            (Ok(doc), _) => self.reader = Some((target, Reader::new(doc))),
            (Err(reason), None) => self.say(LogLevel::Warn, format!("Could not open it: {reason}")),
        }
    }

    pub fn text_saved(&mut self, result: Result<SaveOutcome, String>) {
        let Some((_, reader)) = self.reader.as_mut() else {
            return;
        };
        match result {
            Ok(SaveOutcome::Saved(doc)) => reader.replace(doc, "Saved."),
            Ok(SaveOutcome::Conflict(newer)) => reader.conflict(newer),
            Err(reason) => reader.failed(&format!("Not saved: {reason}")),
        }
    }

    /// Takes the text read after its comment was kept, or why it was not kept.
    pub fn text_commented(&mut self, result: Result<Result<ReaderDoc, String>, String>) {
        let Some((_, reader)) = self.reader.as_mut() else {
            return;
        };
        match result {
            Ok(text) => reader.commented(text),
            Err(reason) => reader.failed(&reason),
        }
    }

    /// Keeps a message in Logs, which every tab shows, and as the notice the
    /// Settings tab shows.
    pub fn say(&mut self, level: LogLevel, message: impl Into<String>) {
        let context = RedactContext::from_env();
        let safe = redact(&clean(&message.into()), &context).into_string();
        self.log_command(level, &safe);
        self.notice = Some(safe);
    }

    /// Takes what the loop that follows the requests found.
    pub fn follow(&mut self, reply: Reply) {
        match reply {
            Reply::PrStatuses(statuses) => self.statuses = statuses,
            Reply::AutoMerge { unconfirmed, held } => {
                if unconfirmed && !self.auto_merge_unconfirmed {
                    self.say(
                        LogLevel::Warn,
                        "Auto-merge is on but not confirmed, so nothing merges. \
                         Confirm it in Settings.",
                    );
                }
                self.auto_merge_unconfirmed = unconfirmed;
                for line in held {
                    self.say(LogLevel::Warn, line);
                }
            }
            _ => {}
        }
    }

    /// The value the auto-merge row changes to. Turning on what is already on but
    /// unconfirmed confirms it.
    pub fn auto_merge_next(&self) -> &'static str {
        if self.config.auto_merge && !self.auto_merge_unconfirmed {
            "off"
        } else {
            "on"
        }
    }

    /// Says how a button or form turned out.
    pub fn report(&mut self, outcome: Result<String, String>) {
        match outcome {
            Ok(message) => self.say(LogLevel::Info, message),
            Err(message) => self.say(LogLevel::Error, message),
        }
    }

    fn reader_action(&mut self, action: ReaderAction) -> DashboardEffect {
        let Some((target, _)) = &self.reader else {
            return DashboardEffect::None;
        };
        let target = target.clone();
        match action {
            ReaderAction::None => DashboardEffect::None,
            ReaderAction::Close => {
                self.reader = None;
                DashboardEffect::None
            }
            ReaderAction::Reload => DashboardEffect::OpenText(target),
            ReaderAction::Comment(text) => DashboardEffect::CommentText { target, text },
            ReaderAction::Save {
                title,
                body,
                version,
            } => DashboardEffect::SaveText {
                target,
                title,
                body,
                version,
            },
        }
    }

    /// Pasted text goes to whatever takes typing. It never acts as a shortcut.
    pub fn handle_paste(&mut self, text: &str) {
        if self.dialog.is_none()
            && let Some((_, reader)) = self.reader.as_mut()
        {
            reader.handle_paste(text);
            return;
        }
        if self.dialog.is_some() {
            return;
        }
        let line = clean(&text.trim_end().replace(['\r', '\n', '\t'], " "));
        for c in line.chars() {
            let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
            if self.handle_text_input_key(key).is_none() {
                return;
            }
        }
    }

    /// What `Enter` opens in the current tab.
    fn selected_text(&self) -> Option<TextTarget> {
        let at = self.list_index;
        match self.active_tab {
            FoundryTab::Inbox => filtered_ideas(&self.snapshot, self.idea_filter)
                .get(at)
                .map(|idea| TextTarget::Idea(idea.id.clone())),
            FoundryTab::Sprints => listed_sprints(&self.snapshot)
                .get(at)
                .map(|(id, _)| TextTarget::Sprint(id.to_string())),
            FoundryTab::Specs => filtered_specs(&self.snapshot, &self.repo_scope)
                .get(at)
                .map(|(id, _)| TextTarget::Spec(id.to_string())),
            FoundryTab::Tasks => self
                .listed_tasks()
                .get(at)
                .map(|task| TextTarget::Task(task.id.clone())),
            _ => None,
        }
    }

    fn listed_tasks(&self) -> Vec<&TaskRecord> {
        filtered_tasks(
            &self.snapshot,
            &self.repo_scope,
            self.spec_filter.as_deref(),
            self.room_filter.as_deref(),
            self.status_filter,
        )
    }

    pub fn tick(&mut self) {
        if self.running {
            self.tick = self.tick.wrapping_add(1);
        }
    }

    /// Sends agents where they now belong, and moves those walking on by the time
    /// since the last frame.
    pub fn animate(&mut self, elapsed: Duration) {
        self.floor_animator.sync_snapshot(&self.snapshot);
        self.floor_animator.advance(elapsed);
    }

    pub fn set_tab(&mut self, tab: FoundryTab) -> DashboardEffect {
        if tab == FoundryTab::Settings && self.active_tab != FoundryTab::Settings {
            self.prev_tab = self.active_tab;
        }
        self.active_tab = tab;
        self.list_index = 0;
        self.inbox_input_mode = None;
        self.inbox_title_input.clear();
        self.inbox_text_input.clear();
        self.pending_choice = None;
        self.typing_reply = false;
        self.creating_task = false;
        self.adding_repo = false;
        self.typing_gemini_key = false;
        self.gemini_key_input.clear();
        if tab == FoundryTab::Settings {
            self.selected = InspectorTarget::Settings;
        } else {
            self.sync_selection_from_index();
        }
        self.confirm_target_id = None;
        DashboardEffect::PersistTuiState(self.current_tui_state())
    }

    pub fn cycle_repo_scope(&mut self) -> DashboardEffect {
        let mut names = vec!["ALL".to_string()];
        let mut repo_ids: Vec<_> = self.snapshot.repos.keys().cloned().collect();
        repo_ids.sort();
        names.extend(repo_ids);
        let idx = names
            .iter()
            .position(|n| n == &self.repo_scope)
            .unwrap_or(0);
        self.repo_scope = names[(idx + 1) % names.len()].clone();
        DashboardEffect::PersistTuiState(self.current_tui_state())
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DashboardEffect {
        if key.kind == KeyEventKind::Release {
            return DashboardEffect::None;
        }
        // A dialog is drawn over the reader, so it takes the input.
        if self.dialog.is_none()
            && let Some((_, reader)) = self.reader.as_mut()
        {
            let action = reader.handle_key(&key);
            return self.reader_action(action);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return DashboardEffect::Quit;
        }
        // Leave Ctrl+g to tmux pane focus switching.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
            return DashboardEffect::None;
        }

        if let Some(dialog) = self.dialog.as_mut() {
            return match dialog.handle_key(key) {
                DialogAction::None => DashboardEffect::None,
                DialogAction::Close => {
                    self.dialog = None;
                    self.say(LogLevel::Info, "Cancelled.");
                    DashboardEffect::None
                }
                DialogAction::Confirm => self
                    .dialog
                    .take()
                    .map_or(DashboardEffect::None, |dialog| dialog.confirm),
            };
        }

        if let Some(effect) = self.handle_text_input_key(key) {
            return effect;
        }

        if let Some(modal) = self.quota_modal.as_mut() {
            return match modal.handle_key(key) {
                QuotaModalAction::None => DashboardEffect::None,
                QuotaModalAction::Close => {
                    self.quota_modal = None;
                    DashboardEffect::None
                }
            };
        }

        if let Some(modal) = self.menu_modal.as_mut() {
            return match modal.handle_key(key) {
                MenuAction::None => DashboardEffect::None,
                MenuAction::Close => {
                    self.menu_modal = None;
                    DashboardEffect::None
                }
                MenuAction::Select(tab) => {
                    self.menu_modal = None;
                    self.set_tab(tab)
                }
            };
        }

        match key.code {
            KeyCode::Char('m') | KeyCode::Char('M') => {
                self.toggle_menu_modal();
                DashboardEffect::None
            }
            KeyCode::Char('/') => {
                self.focus = FocusZone::Command;
                self.command_pane.seed('/');
                DashboardEffect::None
            }
            KeyCode::Char('i') | KeyCode::Char('I') => {
                let eff = self.set_tab(FoundryTab::Inbox);
                self.sync_selection_from_index();
                eff
            }
            KeyCode::Char('t') | KeyCode::Char('T') => {
                self.toggle_quota_modal();
                DashboardEffect::None
            }
            KeyCode::Char('q') => {
                self.should_quit = true;
                DashboardEffect::Quit
            }
            KeyCode::Tab => {
                self.focus = self.focus.next();
                DashboardEffect::None
            }
            KeyCode::BackTab => {
                self.focus = self.focus.prev();
                DashboardEffect::None
            }
            KeyCode::Char(',') => self.set_tab(FoundryTab::Settings),
            KeyCode::Esc => {
                if self.active_tab == FoundryTab::Settings {
                    self.set_tab(self.prev_tab)
                } else {
                    self.focus = FocusZone::Viewport;
                    DashboardEffect::None
                }
            }
            KeyCode::Char(' ') => {
                if self.active_tab == FoundryTab::Settings {
                    self.activate_settings_row()
                } else {
                    self.running = !self.running;
                    DashboardEffect::ToggleRunning(self.running)
                }
            }
            KeyCode::Char('r') => {
                if self.active_tab == FoundryTab::Queries {
                    self.start_reply()
                } else if self.active_tab == FoundryTab::Inbox {
                    self.retry_selected_idea()
                } else {
                    self.cycle_repo_scope()
                }
            }
            KeyCode::Char(d @ '1'..='9') => {
                if let Some(effect) = self.pick_option(usize::from(d as u8 - b'1')) {
                    return effect;
                }
                if let Some(tab) = FoundryTab::from_digit(d) {
                    let eff = self.set_tab(tab);
                    self.sync_selection_from_index();
                    eff
                } else {
                    DashboardEffect::None
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.focus == FocusZone::Logs {
                    self.logs.scroll(1);
                } else {
                    self.list_index = self.list_index.saturating_sub(1);
                    self.sync_selection_from_index();
                }
                DashboardEffect::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.focus == FocusZone::Logs {
                    self.logs.scroll(-1);
                } else {
                    self.list_index = self.list_index.saturating_add(1);
                    self.sync_selection_from_index();
                }
                DashboardEffect::None
            }
            KeyCode::Char('f') if self.active_tab == FoundryTab::Queries => {
                let idx = QueryFilter::ALL
                    .iter()
                    .position(|f| *f == self.query_filter)
                    .unwrap_or(0);
                self.query_filter = QueryFilter::ALL[(idx + 1) % QueryFilter::ALL.len()];
                self.list_index = 0;
                DashboardEffect::None
            }
            KeyCode::Char('f') if self.active_tab == FoundryTab::Inbox => {
                self.idea_filter = self.idea_filter.next();
                self.list_index = 0;
                self.sync_selection_from_index();
                DashboardEffect::None
            }
            KeyCode::Char('n') if self.active_tab == FoundryTab::Inbox => {
                self.start_new_idea();
                DashboardEffect::None
            }
            KeyCode::Char('e') if self.active_tab == FoundryTab::Inbox => {
                self.start_edit_idea();
                DashboardEffect::None
            }
            KeyCode::Char('c') if self.active_tab == FoundryTab::Inbox => {
                self.start_comment_idea();
                DashboardEffect::None
            }
            KeyCode::Char('d') if self.active_tab == FoundryTab::Inbox => {
                self.request_delete_idea();
                DashboardEffect::None
            }
            KeyCode::Char('n') if self.active_tab == FoundryTab::Tasks => {
                self.creating_task = true;
                self.new_task_title.clear();
                DashboardEffect::None
            }
            KeyCode::Char('c') if self.active_tab == FoundryTab::Tasks => {
                self.cycle_selected_task()
            }
            KeyCode::Char('o') if self.active_tab == FoundryTab::Prs => {
                if let Some(pr) =
                    filtered_prs(&self.snapshot, &self.repo_scope).get(self.list_index)
                {
                    DashboardEffect::OpenPrUrl {
                        pr_id: pr.id.clone(),
                    }
                } else {
                    DashboardEffect::None
                }
            }
            KeyCode::Char('a') if self.active_tab == FoundryTab::Prs => {
                if let Some(pr) =
                    filtered_prs(&self.snapshot, &self.repo_scope).get(self.list_index)
                {
                    DashboardEffect::ApprovePr {
                        pr_id: pr.id.clone(),
                    }
                } else {
                    DashboardEffect::None
                }
            }
            KeyCode::Char('x') if self.active_tab == FoundryTab::Tasks => {
                self.spec_filter = None;
                self.room_filter = None;
                self.status_filter = None;
                DashboardEffect::None
            }
            KeyCode::Delete
                if self.active_tab == FoundryTab::Settings
                    && self.list_index == 10
                    && !self.typing_gemini_key =>
            {
                DashboardEffect::ClearGeminiKey
            }
            KeyCode::Enter => self.activate_selected(),
            _ => DashboardEffect::None,
        }
    }

    /// Takes option `at` of the selected idea or question. `None` when the
    /// selection has no options, so that the number switches tabs.
    fn pick_option(&mut self, at: usize) -> Option<DashboardEffect> {
        match self.active_tab {
            FoundryTab::Inbox => {
                let idea = idea_to_choose(&self.snapshot, self.idea_filter, self.list_index)?;
                match idea.options.get(at) {
                    Some(option) => {
                        self.pending_choice = Some((idea.id.clone(), option.clone()));
                        self.focus = FocusZone::Viewport;
                    }
                    None => {
                        let last = idea.options.len();
                        self.say(LogLevel::Warn, format!("Pick an option from 1 to {last}."));
                    }
                }
                Some(DashboardEffect::None)
            }
            FoundryTab::Queries => {
                let items = filtered_queries(&self.snapshot, &self.repo_scope, self.query_filter);
                let question = items.get(self.list_index)?;
                if !awaits_answer(question) {
                    return None;
                }
                question
                    .options
                    .get(at)
                    .map(|option| DashboardEffect::AnswerQuery {
                        query_id: question.id.clone(),
                        answer: option.clone(),
                    })
            }
            _ => None,
        }
    }

    fn start_reply(&mut self) -> DashboardEffect {
        self.reply_target = filtered_queries(&self.snapshot, &self.repo_scope, self.query_filter)
            .get(self.list_index)
            .filter(|question| awaits_answer(question))
            .map(|question| question.id.clone());
        self.typing_reply = self.reply_target.is_some();
        self.reply_input.clear();
        DashboardEffect::None
    }

    fn handle_text_input_key(&mut self, key: KeyEvent) -> Option<DashboardEffect> {
        // The question is only on screen in the Inbox, so it cannot be confirmed elsewhere.
        if self.active_tab != FoundryTab::Inbox {
            self.pending_choice = None;
        }
        if let Some((id, option)) = self.pending_choice.clone() {
            return Some(match key.code {
                KeyCode::Enter => {
                    self.pending_choice = None;
                    DashboardEffect::ChooseIdea { id, option }
                }
                KeyCode::Esc => {
                    self.pending_choice = None;
                    self.say(LogLevel::Info, "Cancelled.");
                    DashboardEffect::None
                }
                _ => DashboardEffect::None,
            });
        }
        if self.focus == FocusZone::Command && self.confirm_pending.is_none() {
            return Some(match key.code {
                KeyCode::Esc => {
                    self.focus = FocusZone::Viewport;
                    DashboardEffect::None
                }
                KeyCode::Tab => {
                    self.focus = self.focus.next();
                    DashboardEffect::None
                }
                KeyCode::BackTab => {
                    self.focus = self.focus.prev();
                    DashboardEffect::None
                }
                KeyCode::Up => {
                    self.command_pane.history_prev();
                    DashboardEffect::None
                }
                KeyCode::Down => {
                    self.command_pane.history_next();
                    DashboardEffect::None
                }
                KeyCode::Backspace => {
                    self.command_pane.pop_char();
                    DashboardEffect::None
                }
                KeyCode::Enter => {
                    let redaction = RedactContext::from_env();
                    match self.command_pane.submit(&redaction) {
                        CommandSubmit::Empty => DashboardEffect::None,
                        CommandSubmit::Help => DashboardEffect::RunCommand("/help".to_string()),
                        CommandSubmit::Parsed { raw, .. } => DashboardEffect::RunCommand(raw),
                        CommandSubmit::Error { raw, message } => {
                            self.log_command(LogLevel::Warn, &format!("{raw} -> {message}"));
                            self.notice = Some(message);
                            DashboardEffect::None
                        }
                    }
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.command_pane.push_char(c);
                    DashboardEffect::None
                }
                _ => DashboardEffect::None,
            });
        }
        if let Some(mode) = self.inbox_input_mode.clone() {
            return Some(match key.code {
                KeyCode::Esc => {
                    self.inbox_input_mode = None;
                    self.inbox_title_input.clear();
                    self.inbox_text_input.clear();
                    self.say(LogLevel::Info, "Cancelled.");
                    DashboardEffect::None
                }
                KeyCode::Backspace => {
                    match mode {
                        InboxInputMode::NewTitle | InboxInputMode::EditTitle(_) => {
                            self.inbox_title_input.pop();
                        }
                        InboxInputMode::NewText
                        | InboxInputMode::EditText(_)
                        | InboxInputMode::Comment(_) => {
                            self.inbox_text_input.pop();
                        }
                    }
                    DashboardEffect::None
                }
                KeyCode::Enter => match mode {
                    InboxInputMode::NewTitle => {
                        if self.inbox_title_input.trim().is_empty() {
                            self.say(LogLevel::Warn, "Idea title cannot be empty.");
                        } else {
                            self.inbox_input_mode = Some(InboxInputMode::NewText);
                        }
                        DashboardEffect::None
                    }
                    InboxInputMode::NewText => {
                        let title = clean(&self.inbox_title_input).trim().to_string();
                        let text = clean(&self.inbox_text_input).trim().to_string();
                        self.inbox_input_mode = None;
                        self.inbox_title_input.clear();
                        self.inbox_text_input.clear();
                        if title.is_empty() {
                            self.say(LogLevel::Warn, "Idea title cannot be empty.");
                            DashboardEffect::None
                        } else {
                            let body = if text.is_empty() { title.clone() } else { text };
                            DashboardEffect::CreateIdea { title, text: body }
                        }
                    }
                    InboxInputMode::EditTitle(id) => {
                        if self.inbox_title_input.trim().is_empty() {
                            self.say(LogLevel::Warn, "Idea title cannot be empty.");
                        } else {
                            self.inbox_input_mode = Some(InboxInputMode::EditText(id));
                        }
                        DashboardEffect::None
                    }
                    InboxInputMode::EditText(id) => {
                        let title = clean(&self.inbox_title_input).trim().to_string();
                        let text = clean(&self.inbox_text_input).trim().to_string();
                        self.inbox_input_mode = None;
                        self.inbox_title_input.clear();
                        self.inbox_text_input.clear();
                        if let Some(idea) = self.snapshot.ideas.get(&id)
                            && !title.is_empty()
                        {
                            DashboardEffect::UpdateIdea {
                                id,
                                title,
                                text: if text.is_empty() {
                                    idea.text.clone()
                                } else {
                                    text
                                },
                            }
                        } else {
                            self.say(LogLevel::Warn, format!("Idea {id} is no longer available."));
                            DashboardEffect::None
                        }
                    }
                    InboxInputMode::Comment(id) => {
                        let text = clean(&self.inbox_text_input).trim().to_string();
                        self.inbox_input_mode = None;
                        self.inbox_text_input.clear();
                        if text.is_empty() {
                            self.say(LogLevel::Warn, "Comment cannot be empty.");
                            DashboardEffect::None
                        } else if self.snapshot.ideas.contains_key(&id) {
                            DashboardEffect::CommentIdea { id, text }
                        } else {
                            self.say(LogLevel::Warn, format!("Idea {id} is no longer available."));
                            DashboardEffect::None
                        }
                    }
                },
                KeyCode::Char(c)
                    if !c.is_control()
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    match mode {
                        InboxInputMode::NewTitle | InboxInputMode::EditTitle(_) => {
                            if self.inbox_title_input.chars().count()
                                < crate::foundry::store::models::MAX_IDEA_TITLE
                            {
                                self.inbox_title_input.push(c);
                            }
                        }
                        InboxInputMode::NewText | InboxInputMode::EditText(_) => {
                            if self.inbox_text_input.chars().count()
                                < crate::foundry::store::models::MAX_IDEA_TEXT
                            {
                                self.inbox_text_input.push(c);
                            }
                        }
                        InboxInputMode::Comment(_) => {
                            if self.inbox_text_input.chars().count()
                                < crate::foundry::store::models::MAX_COMMENT_TEXT
                            {
                                self.inbox_text_input.push(c);
                            }
                        }
                    }
                    DashboardEffect::None
                }
                _ => DashboardEffect::None,
            });
        }
        if self.typing_gemini_key {
            match key.code {
                KeyCode::Esc => {
                    self.typing_gemini_key = false;
                    self.gemini_key_input.clear();
                    self.say(LogLevel::Info, "Cancelled.");
                    return Some(DashboardEffect::None);
                }
                KeyCode::Backspace => {
                    self.gemini_key_input.pop();
                    return Some(DashboardEffect::None);
                }
                KeyCode::Enter => {
                    let key_val = std::mem::take(&mut self.gemini_key_input);
                    self.typing_gemini_key = false;
                    let trimmed = key_val.trim().to_string();
                    if trimmed.is_empty() {
                        return Some(DashboardEffect::None);
                    }
                    return Some(DashboardEffect::SaveGeminiKey(trimmed));
                }
                KeyCode::Char(c) => {
                    self.gemini_key_input.push(c);
                    return Some(DashboardEffect::None);
                }
                _ => return Some(DashboardEffect::None),
            }
        }
        if let Some(target) = self.confirm_pending {
            match key.code {
                KeyCode::Esc => {
                    self.confirm_pending = None;
                    self.confirm_target_id = None;
                    self.confirm_input.clear();
                    self.say(LogLevel::Info, "Cancelled.");
                    return Some(DashboardEffect::None);
                }
                KeyCode::Backspace => {
                    self.confirm_input.pop();
                    return Some(DashboardEffect::None);
                }
                KeyCode::Enter => {
                    if self.confirm_input.trim() == "CONFIRM" {
                        self.confirm_pending = None;
                        let target_id = self.confirm_target_id.take();
                        self.confirm_input.clear();
                        if target == "reset_factory" {
                            self.logs.clear();
                            return Some(DashboardEffect::ResetFactory);
                        }
                        if target == "update_foundry" {
                            return Some(DashboardEffect::UpdateFoundry);
                        }
                        if target == "delete_idea" {
                            if let Some(id) = target_id
                                && self.snapshot.ideas.contains_key(&id)
                            {
                                return Some(DashboardEffect::DeleteIdea { id });
                            }
                            self.say(LogLevel::Warn, "Idea is no longer available.");
                            return Some(DashboardEffect::None);
                        }
                        return Some(DashboardEffect::ConfirmSetting { target });
                    }
                    self.say(LogLevel::Warn, "Type CONFIRM exactly to proceed.");
                    return Some(DashboardEffect::None);
                }
                KeyCode::Char(c) => {
                    self.confirm_input.push(c);
                    return Some(DashboardEffect::None);
                }
                _ => return Some(DashboardEffect::None),
            }
        }
        if self.typing_reply {
            match key.code {
                KeyCode::Esc => {
                    self.typing_reply = false;
                    self.reply_input.clear();
                    return Some(DashboardEffect::None);
                }
                KeyCode::Backspace => {
                    self.reply_input.pop();
                    return Some(DashboardEffect::None);
                }
                KeyCode::Enter => {
                    let answer = self.reply_input.trim().to_string();
                    self.typing_reply = false;
                    self.reply_input.clear();
                    let target = self.reply_target.take();
                    if !answer.is_empty()
                        && let Some(q) = target.and_then(|id| self.snapshot.questions.get(&id))
                    {
                        let numbered = answer
                            .parse::<usize>()
                            .ok()
                            .and_then(|n| q.options.get(n.checked_sub(1)?));
                        return Some(DashboardEffect::AnswerQuery {
                            query_id: q.id.clone(),
                            answer: numbered.cloned().unwrap_or(answer),
                        });
                    }
                    return Some(DashboardEffect::None);
                }
                KeyCode::Char(c) => {
                    self.reply_input.push(c);
                    return Some(DashboardEffect::None);
                }
                _ => return Some(DashboardEffect::None),
            }
        }
        if self.creating_task {
            match key.code {
                KeyCode::Esc => {
                    self.creating_task = false;
                    self.new_task_title.clear();
                    return Some(DashboardEffect::None);
                }
                KeyCode::Backspace => {
                    self.new_task_title.pop();
                    return Some(DashboardEffect::None);
                }
                KeyCode::Enter => {
                    let title = self.new_task_title.trim().to_string();
                    self.creating_task = false;
                    self.new_task_title.clear();
                    if !title.is_empty() {
                        let repo_id = (self.repo_scope != "ALL").then(|| self.repo_scope.clone());
                        return Some(DashboardEffect::CreateTask {
                            title,
                            repo_id,
                            room_id: Some("FORGE".into()),
                        });
                    }
                    return Some(DashboardEffect::None);
                }
                KeyCode::Char(c) => {
                    self.new_task_title.push(c);
                    return Some(DashboardEffect::None);
                }
                _ => return Some(DashboardEffect::None),
            }
        }
        if self.adding_repo {
            match key.code {
                KeyCode::Esc => {
                    self.adding_repo = false;
                    self.repo_input.clear();
                    return Some(DashboardEffect::None);
                }
                KeyCode::Backspace => {
                    self.repo_input.pop();
                    return Some(DashboardEffect::None);
                }
                KeyCode::Enter => {
                    let path = self.repo_input.trim().to_string();
                    self.adding_repo = false;
                    self.repo_input.clear();
                    if !path.is_empty() {
                        return Some(DashboardEffect::LinkRepo { path });
                    }
                    return Some(DashboardEffect::None);
                }
                KeyCode::Char(c) => {
                    self.repo_input.push(c);
                    return Some(DashboardEffect::None);
                }
                _ => return Some(DashboardEffect::None),
            }
        }
        None
    }

    pub fn toggle_menu_modal(&mut self) {
        if self.menu_modal.is_some() {
            self.menu_modal = None;
            return;
        }
        let pending_queries = self
            .snapshot
            .questions
            .values()
            .filter(|q| q.status == QuestionStatus::Pending)
            .count();
        let processing_queries = self
            .snapshot
            .questions
            .values()
            .filter(|q| q.status == QuestionStatus::Processing)
            .count();
        let open_prs = self
            .snapshot
            .prs
            .values()
            .filter(|pr| pr.state == crate::foundry::store::models::PrState::Open)
            .count();
        self.menu_modal = Some(MenuModal::with_inbox(
            self.active_tab,
            inbox_badge_count(&self.snapshot),
            pending_queries,
            processing_queries,
            open_prs,
        ));
    }

    pub fn toggle_quota_modal(&mut self) {
        if self.quota_modal.is_some() {
            self.quota_modal = None;
        } else {
            self.quota_modal = Some(QuotaModal::new());
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> DashboardEffect {
        if self.dialog.is_none()
            && let Some((_, reader)) = self.reader.as_mut()
        {
            let action = reader.handle_mouse(&mouse);
            return self.reader_action(action);
        }
        if self.dialog.is_some() {
            return DashboardEffect::None;
        }
        if let Some(modal) = self.quota_modal.as_mut() {
            return match modal.handle_mouse(mouse, &self.hits) {
                QuotaModalAction::None => DashboardEffect::None,
                QuotaModalAction::Close => {
                    self.quota_modal = None;
                    DashboardEffect::None
                }
            };
        }
        if let Some(modal) = self.menu_modal.as_mut() {
            return match modal.handle_mouse(mouse, &self.hits) {
                MenuAction::None => DashboardEffect::None,
                MenuAction::Close => {
                    self.menu_modal = None;
                    DashboardEffect::None
                }
                MenuAction::Select(tab) => {
                    self.menu_modal = None;
                    self.set_tab(tab)
                }
            };
        }
        if self.confirm_pending.is_some() {
            return DashboardEffect::None;
        }
        let MouseEventKind::Down(MouseButton::Left) = mouse.kind else {
            return DashboardEffect::None;
        };
        self.pending_choice = None;
        let Some(Hit::Row(id)) = self.hits.at(mouse.column, mouse.row) else {
            return DashboardEffect::None;
        };
        match id {
            HIT_MENU_BUTTON => {
                self.toggle_menu_modal();
                DashboardEffect::None
            }
            HIT_REPO_SCOPE => self.cycle_repo_scope(),
            HIT_RUN_PAUSE => {
                self.running = !self.running;
                DashboardEffect::ToggleRunning(self.running)
            }
            HIT_SETTINGS => self.set_tab(FoundryTab::Settings),
            HIT_TELEM_TOK => {
                self.toggle_quota_modal();
                DashboardEffect::None
            }
            HIT_TELEM_SPRINT => self.set_tab(FoundryTab::Sprints),
            HIT_TELEM_SPEC => self.set_tab(FoundryTab::Specs),
            HIT_TELEM_TASK => self.set_tab(FoundryTab::Tasks),
            HIT_COMMAND_PANE => {
                self.focus = FocusZone::Command;
                DashboardEffect::None
            }
            HIT_INBOX_NEW => {
                self.start_new_idea();
                DashboardEffect::None
            }
            HIT_INBOX_EDIT => {
                self.start_edit_idea();
                DashboardEffect::None
            }
            HIT_INBOX_COMMENT => {
                self.start_comment_idea();
                DashboardEffect::None
            }
            HIT_INBOX_RETRY => self.retry_selected_idea(),
            x if (HIT_VIEW_OPTION_BASE..HIT_VIEW_OPTION_BASE + 9).contains(&x) => self
                .pick_option(x - HIT_VIEW_OPTION_BASE)
                .unwrap_or(DashboardEffect::None),
            HIT_INBOX_DELETE => {
                self.request_delete_idea();
                DashboardEffect::None
            }
            10_000..=10_005 => {
                self.logs.set_filter(LogLevel::FILTERS[id - 10_000]);
                DashboardEffect::None
            }
            10_099 => {
                self.logs.toggle_auto_scroll();
                DashboardEffect::None
            }
            x if (HIT_TAB_BASE..HIT_TAB_BASE + FoundryTab::NAV.len()).contains(&x) => {
                self.set_tab(FoundryTab::NAV[x - HIT_TAB_BASE])
            }
            x if (HIT_ROOM_BASE..HIT_ROOM_BASE + FoundryRoom::ALL.len()).contains(&x) => {
                let room = FoundryRoom::ALL[x - HIT_ROOM_BASE];
                self.selected = InspectorTarget::Room(room.id().to_string());
                DashboardEffect::PersistTuiState(self.current_tui_state())
            }
            x if (HIT_FLOOR_AGENT_BASE..HIT_FLOOR_AGENT_BASE + 100).contains(&x) => {
                self.selected = InspectorTarget::Agent((x - HIT_FLOOR_AGENT_BASE) as u32);
                DashboardEffect::PersistTuiState(self.current_tui_state())
            }
            x if (HIT_REPO_BASE..HIT_REPO_BASE + 100).contains(&x) => {
                let mut repos: Vec<_> = self.snapshot.repos.keys().cloned().collect();
                repos.sort();
                if let Some(repo_id) = repos.get(x - HIT_REPO_BASE) {
                    self.selected = InspectorTarget::Repo(repo_id.clone());
                }
                DashboardEffect::PersistTuiState(self.current_tui_state())
            }
            x if (HIT_AGENT_BASE..HIT_AGENT_BASE + 100).contains(&x) => {
                self.selected = InspectorTarget::Agent((x - HIT_AGENT_BASE) as u32);
                DashboardEffect::PersistTuiState(self.current_tui_state())
            }
            HIT_INSP_PRIMARY => self.inspector_primary(),
            HIT_INSP_SECONDARY => self.inspector_secondary(),
            x if (HIT_VIEW_FILTER_BASE..HIT_VIEW_FILTER_BASE + 100).contains(&x) => {
                self.handle_view_filter_click(x - HIT_VIEW_FILTER_BASE)
            }
            x if (HIT_VIEW_ROW_BASE..HIT_VIEW_ACT_BASE).contains(&x) => {
                let again = self.list_index == x - HIT_VIEW_ROW_BASE;
                self.list_index = x - HIT_VIEW_ROW_BASE;
                if again && let Some(target) = self.selected_text() {
                    return DashboardEffect::OpenText(target);
                }
                if self.active_tab == FoundryTab::Settings {
                    self.activate_settings_row()
                } else {
                    self.sync_selection_from_index();
                    DashboardEffect::PersistTuiState(self.current_tui_state())
                }
            }
            x if (HIT_VIEW_ACT_BASE..HIT_VIEW_ACT2_BASE).contains(&x) => {
                self.handle_view_act_click(x - HIT_VIEW_ACT_BASE, false)
            }
            x if x >= HIT_VIEW_ACT2_BASE => {
                self.handle_view_act_click(x - HIT_VIEW_ACT2_BASE, true)
            }
            x if (HIT_PR_LINK_BASE..HIT_PR_LINK_BASE + 200).contains(&x) => {
                let idx = x - HIT_PR_LINK_BASE;
                if let Some(pr) = filtered_prs(&self.snapshot, &self.repo_scope).get(idx) {
                    self.list_index = idx;
                    self.selected = InspectorTarget::Pr(pr.id.clone());
                    DashboardEffect::OpenPrUrl {
                        pr_id: pr.id.clone(),
                    }
                } else {
                    DashboardEffect::None
                }
            }
            _ => DashboardEffect::None,
        }
    }

    fn handle_view_filter_click(&mut self, idx: usize) -> DashboardEffect {
        match self.active_tab {
            FoundryTab::Inbox => {
                if let Some(&f) = IdeaFilter::ALL.get(idx) {
                    self.idea_filter = f;
                    self.list_index = 0;
                    self.sync_selection_from_index();
                }
                DashboardEffect::None
            }
            FoundryTab::Queries => {
                if let Some(&f) = QueryFilter::ALL.get(idx) {
                    self.query_filter = f;
                    self.list_index = 0;
                }
                DashboardEffect::None
            }
            FoundryTab::Tasks => {
                self.creating_task = true;
                self.new_task_title.clear();
                DashboardEffect::None
            }
            FoundryTab::Prs => {
                let items = filtered_prs(&self.snapshot, &self.repo_scope);
                let groups: Vec<_> = items
                    .iter()
                    .filter(|pr| pr.state == crate::foundry::store::models::PrState::Open)
                    .filter_map(|pr| pr.merge_set.as_deref())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if let Some(&group) = groups.get(idx) {
                    return DashboardEffect::MergeSet {
                        group: group.to_string(),
                    };
                }
                DashboardEffect::None
            }
            _ => DashboardEffect::None,
        }
    }

    fn handle_view_act_click(&mut self, idx: usize, secondary: bool) -> DashboardEffect {
        match self.active_tab {
            FoundryTab::Specs => {
                let specs = filtered_specs(&self.snapshot, &self.repo_scope);
                if let Some((spec, _)) = specs.get(idx) {
                    self.spec_filter = Some(spec.to_string());
                    return self.set_tab(FoundryTab::Tasks);
                }
                DashboardEffect::None
            }
            FoundryTab::Tasks => {
                self.list_index = idx;
                self.cycle_selected_task()
            }
            FoundryTab::Prs => {
                if let Some(pr) = filtered_prs(&self.snapshot, &self.repo_scope).get(idx) {
                    return if secondary {
                        DashboardEffect::MergePr {
                            pr_id: pr.id.clone(),
                        }
                    } else {
                        DashboardEffect::ApprovePr {
                            pr_id: pr.id.clone(),
                        }
                    };
                }
                DashboardEffect::None
            }
            _ => DashboardEffect::None,
        }
    }

    fn inspector_primary(&mut self) -> DashboardEffect {
        match &self.selected {
            InspectorTarget::Repo(id) => {
                self.repo_scope = id.clone();
                DashboardEffect::PersistTuiState(self.current_tui_state())
            }
            InspectorTarget::Sprint(_) => self.set_tab(FoundryTab::Sprints),
            InspectorTarget::Spec(id) => {
                self.spec_filter = Some(id.clone());
                self.set_tab(FoundryTab::Tasks)
            }
            InspectorTarget::Task(id) => {
                if let Some(task) = self.snapshot.tasks.get(id) {
                    let next = next_task_status(task.status);
                    return DashboardEffect::CycleTaskStatus {
                        task_id: task.id.clone(),
                        next,
                    };
                }
                DashboardEffect::None
            }
            InspectorTarget::Idea(id) => DashboardEffect::RetryIdea { id: id.clone() },
            InspectorTarget::Pr(id) => DashboardEffect::ApprovePr { pr_id: id.clone() },
            _ => DashboardEffect::None,
        }
    }

    fn inspector_secondary(&mut self) -> DashboardEffect {
        match &self.selected {
            InspectorTarget::Repo(_) => {
                self.repo_scope = "ALL".to_string();
                DashboardEffect::PersistTuiState(self.current_tui_state())
            }
            InspectorTarget::Pr(id) => DashboardEffect::MergePr { pr_id: id.clone() },
            _ => DashboardEffect::None,
        }
    }

    fn cycle_selected_task(&mut self) -> DashboardEffect {
        if let Some(task) = self.listed_tasks().get(self.list_index) {
            return DashboardEffect::CycleTaskStatus {
                task_id: task.id.clone(),
                next: next_task_status(task.status),
            };
        }
        DashboardEffect::None
    }

    fn sync_selection_from_index(&mut self) {
        match self.active_tab {
            FoundryTab::Fortress => {
                let room = FoundryRoom::ALL[self.list_index % FoundryRoom::ALL.len()];
                self.selected = InspectorTarget::Room(room.id().to_string());
            }
            FoundryTab::Inbox => {
                let items = filtered_ideas(&self.snapshot, self.idea_filter);
                if items.is_empty() {
                    self.list_index = 0;
                    if matches!(self.selected, InspectorTarget::Idea(_)) {
                        self.selected = InspectorTarget::Room("ARCHIVES".to_string());
                    }
                } else {
                    self.list_index = self.list_index.min(items.len() - 1);
                    self.selected = InspectorTarget::Idea(items[self.list_index].id.clone());
                }
            }
            FoundryTab::Queries => {
                let queries = filtered_queries(&self.snapshot, &self.repo_scope, self.query_filter);
                let at = self.list_index.min(queries.len().saturating_sub(1));
                let selected = queries
                    .get(at)
                    .map(|q| InspectorTarget::Query(q.id.clone()));
                self.select(at, selected);
            }
            FoundryTab::Tasks => {
                let tasks = self.listed_tasks();
                let at = self.list_index.min(tasks.len().saturating_sub(1));
                let selected = tasks.get(at).map(|t| InspectorTarget::Task(t.id.clone()));
                self.select(at, selected);
            }
            FoundryTab::Sprints => {
                let sprints = listed_sprints(&self.snapshot);
                let at = self.list_index.min(sprints.len().saturating_sub(1));
                let selected = sprints
                    .get(at)
                    .map(|(id, _)| InspectorTarget::Sprint(id.to_string()));
                self.select(at, selected);
            }
            FoundryTab::Specs => {
                let specs = filtered_specs(&self.snapshot, &self.repo_scope);
                let at = self.list_index.min(specs.len().saturating_sub(1));
                let selected = specs
                    .get(at)
                    .map(|(id, _)| InspectorTarget::Spec(id.to_string()));
                self.select(at, selected);
            }
            FoundryTab::Prs => {
                if let Some(pr) =
                    filtered_prs(&self.snapshot, &self.repo_scope).get(self.list_index)
                {
                    self.selected = InspectorTarget::Pr(pr.id.clone());
                }
            }
            FoundryTab::Settings => {
                self.list_index = self.list_index.min(SETTINGS_ROWS - 1);
            }
        }
    }

    fn select(&mut self, at: usize, target: Option<InspectorTarget>) {
        self.list_index = at;
        if let Some(target) = target {
            self.selected = target;
        }
    }

    fn start_new_idea(&mut self) {
        self.inbox_input_mode = Some(InboxInputMode::NewTitle);
        self.inbox_title_input.clear();
        self.inbox_text_input.clear();
    }

    fn start_edit_idea(&mut self) {
        if let Some(idea) = filtered_ideas(&self.snapshot, self.idea_filter).get(self.list_index) {
            self.inbox_title_input = clean(&idea.title);
            self.inbox_text_input = clean(&idea.text);
            self.inbox_input_mode = Some(InboxInputMode::EditTitle(idea.id.clone()));
        } else {
            self.say(LogLevel::Warn, "Select an idea to edit.");
        }
    }

    fn start_comment_idea(&mut self) {
        if let Some(idea) = filtered_ideas(&self.snapshot, self.idea_filter).get(self.list_index) {
            self.inbox_text_input.clear();
            self.inbox_input_mode = Some(InboxInputMode::Comment(idea.id.clone()));
        } else {
            self.say(LogLevel::Warn, "Select an idea to comment on.");
        }
    }

    fn retry_selected_idea(&mut self) -> DashboardEffect {
        if let Some(idea) = filtered_ideas(&self.snapshot, self.idea_filter).get(self.list_index) {
            DashboardEffect::RetryIdea {
                id: idea.id.clone(),
            }
        } else {
            self.say(LogLevel::Warn, "Select an idea to retry.");
            DashboardEffect::None
        }
    }

    fn request_delete_idea(&mut self) {
        if let Some(idea) = filtered_ideas(&self.snapshot, self.idea_filter).get(self.list_index) {
            self.confirm_pending = Some("delete_idea");
            self.confirm_target_id = Some(idea.id.clone());
            self.confirm_input.clear();
        } else {
            self.say(LogLevel::Warn, "Select an idea to delete.");
        }
    }

    fn activate_selected(&mut self) -> DashboardEffect {
        match self.active_tab {
            FoundryTab::Settings => self.activate_settings_row(),
            FoundryTab::Queries => self.start_reply(),
            FoundryTab::Inbox | FoundryTab::Sprints | FoundryTab::Specs | FoundryTab::Tasks => self
                .selected_text()
                .map_or(DashboardEffect::None, DashboardEffect::OpenText),
            _ => {
                self.sync_selection_from_index();
                DashboardEffect::PersistTuiState(self.current_tui_state())
            }
        }
    }

    fn activate_settings_row(&mut self) -> DashboardEffect {
        match self.list_index.min(SETTINGS_ROWS - 1) {
            0 => {
                let idx = ThemeName::ALL
                    .iter()
                    .position(|t| *t == self.theme)
                    .unwrap_or(0);
                self.theme = ThemeName::ALL[(idx + 1) % ThemeName::ALL.len()];
                DashboardEffect::SetConfig {
                    key: "theme".into(),
                    value: self.theme.as_str().into(),
                }
            }
            1 => {
                self.show_bubbles = !self.show_bubbles;
                DashboardEffect::SetConfig {
                    key: "show_bubbles".into(),
                    value: if self.show_bubbles { "on" } else { "off" }.into(),
                }
            }
            2 => {
                self.show_trails = !self.show_trails;
                DashboardEffect::SetConfig {
                    key: "show_trails".into(),
                    value: if self.show_trails { "on" } else { "off" }.into(),
                }
            }
            3 => {
                self.show_packets = !self.show_packets;
                DashboardEffect::SetConfig {
                    key: "show_packets".into(),
                    value: if self.show_packets { "on" } else { "off" }.into(),
                }
            }
            4 => {
                self.auto_assign = !self.auto_assign;
                DashboardEffect::SetConfig {
                    key: "auto_assign".into(),
                    value: if self.auto_assign { "on" } else { "off" }.into(),
                }
            }
            5 => {
                self.confirm_pending = Some("auto_merge");
                self.confirm_input.clear();
                DashboardEffect::None
            }
            6 => {
                self.logs.clear();
                self.say(LogLevel::Info, "Logs cleared.");
                DashboardEffect::None
            }
            7 => {
                self.confirm_pending = Some("reset_factory");
                self.confirm_input.clear();
                DashboardEffect::None
            }
            8 => {
                self.adding_repo = true;
                self.repo_input.clear();
                DashboardEffect::None
            }
            9 => DashboardEffect::None,
            10 => {
                self.typing_gemini_key = true;
                self.gemini_key_input.clear();
                DashboardEffect::None
            }
            11 => {
                let next = !self.config.agy_enabled;
                self.config.agy_enabled = next;
                DashboardEffect::ToggleAgyProvider(next)
            }
            12 => {
                let next = match self.config.agy_permissions.name() {
                    "sandboxed" => "agy_permissions_auto",
                    "auto" => "agy_permissions_skip",
                    _ => {
                        return DashboardEffect::SetConfig {
                            key: "agy_permissions".into(),
                            value: "sandboxed".into(),
                        };
                    }
                };
                self.confirm_pending = Some(next);
                self.confirm_input.clear();
                DashboardEffect::None
            }
            13 => DashboardEffect::SaveSession,
            14 => {
                self.confirm_pending = Some("update_foundry");
                self.confirm_input.clear();
                DashboardEffect::None
            }
            15 => {
                self.should_quit = true;
                DashboardEffect::Quit
            }
            _ => DashboardEffect::None,
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.hits = HitMap::default();
        if area.width == 0 || area.height == 0 {
            return;
        }
        let palette = self.theme.palette();

        let top_h = TOPBAR_ROWS.min(area.height);
        let top_area = Rect::new(area.x, area.y, area.width, top_h);
        let body = Rect::new(
            area.x,
            area.y + top_h,
            area.width,
            area.height.saturating_sub(top_h),
        );

        let pending_queries = self
            .snapshot
            .questions
            .values()
            .filter(|q| q.status == QuestionStatus::Pending)
            .count();
        let processing_queries = self
            .snapshot
            .questions
            .values()
            .filter(|q| q.status == QuestionStatus::Processing)
            .count();

        render_topbar(
            top_area,
            buf,
            &TopbarState {
                active_tab: self.active_tab,
                repo_scope: &self.repo_scope,
                repo_count: self.snapshot.repos.len(),
                pending_queries,
                processing_queries,
                running: self.running,
                palette: &palette,
                focused: self.focus == FocusZone::Topbar,
            },
            &mut self.hits,
        );

        let show_right = body.width >= 88;
        let right_w = if show_right {
            ((u32::from(body.width) * u32::from(DASHBOARD_RIGHT_SHARE)) / 100)
                .max(u32::from(DASHBOARD_MIN_RIGHT_COLS))
                .min(u32::from(body.width / 2)) as u16
        } else {
            0
        };
        let center_w = body.width.saturating_sub(right_w);
        let center = Rect::new(body.x, body.y, center_w, body.height);
        let cmd_h =
            if center.height >= 18 { 3u16 } else { 2u16 }.min(center.height.saturating_sub(4));
        let above_cmd = center.height.saturating_sub(cmd_h);
        let logs_h = ((u32::from(above_cmd) * 30) / 100)
            .max(3)
            .min(u32::from(above_cmd.saturating_sub(4))) as u16;
        let viewport = Rect::new(
            center.x,
            center.y,
            center.width,
            above_cmd.saturating_sub(logs_h),
        );
        let logs_area = Rect::new(center.x, viewport.bottom(), center.width, logs_h);
        let cmd_area = Rect::new(center.x, logs_area.bottom(), center.width, cmd_h);

        match self.active_tab {
            FoundryTab::Fortress => {
                let selected_room = match &self.selected {
                    InspectorTarget::Room(id) => FoundryRoom::from_id(id),
                    _ => None,
                };
                let selected_agent = match self.selected {
                    InspectorTarget::Agent(idx) => Some(idx),
                    _ => None,
                };
                self.floor_animator
                    .fit(viewport.width, viewport.height.saturating_sub(1));
                render_floor6(
                    viewport,
                    buf,
                    &Floor6State {
                        snapshot: &self.snapshot,
                        repo_scope: &self.repo_scope,
                        selected_room,
                        selected_agent,
                        show_bubbles: self.show_bubbles,
                        show_trails: self.show_trails,
                        show_packets: self.show_packets,
                        tick: self.tick,
                        animator: Some(&self.floor_animator),
                        palette: &palette,
                        focused: self.focus == FocusZone::Viewport,
                        ascii: std::env::var("TANDEM_ASCII").is_ok_and(|v| v == "1"),
                        now: system_clock(),
                    },
                    &mut self.hits,
                );
            }
            FoundryTab::Inbox => {
                render_inbox(
                    viewport,
                    buf,
                    &InboxViewState {
                        snapshot: &self.snapshot,
                        filter: self.idea_filter,
                        selected: self.list_index,
                        input_mode: self.inbox_input_mode.as_ref(),
                        title_input: &self.inbox_title_input,
                        text_input: &self.inbox_text_input,
                        confirm_delete: self.confirm_pending == Some("delete_idea"),
                        confirm_target: self.confirm_target_id.as_deref(),
                        confirm_input: &self.confirm_input,
                        show_inline_detail: !show_right,
                        pending_choice: self
                            .pending_choice
                            .as_ref()
                            .map(|(id, option)| (id.as_str(), option.as_str())),
                        palette: &palette,
                    },
                    &mut self.hits,
                );
            }
            FoundryTab::Queries => {
                render_queries(
                    viewport,
                    buf,
                    &QueriesViewState {
                        snapshot: &self.snapshot,
                        repo_scope: &self.repo_scope,
                        filter: self.query_filter,
                        selected: self.list_index,
                        reply_input: &self.reply_input,
                        typing_reply: self.typing_reply,
                        palette: &palette,
                    },
                    &mut self.hits,
                );
            }
            FoundryTab::Sprints => {
                render_sprints(
                    viewport,
                    buf,
                    &self.snapshot,
                    &self.repo_scope,
                    self.list_index,
                    &palette,
                    &mut self.hits,
                );
            }
            FoundryTab::Specs => {
                render_specs(
                    viewport,
                    buf,
                    &self.snapshot,
                    &self.repo_scope,
                    self.list_index,
                    &palette,
                    &mut self.hits,
                );
            }
            FoundryTab::Tasks => {
                render_tasks(
                    viewport,
                    buf,
                    &TasksViewState {
                        snapshot: &self.snapshot,
                        repo_scope: &self.repo_scope,
                        spec_filter: self.spec_filter.as_deref(),
                        room_filter: self.room_filter.as_deref(),
                        status_filter: self.status_filter,
                        selected: self.list_index,
                        creating: self.creating_task,
                        new_task_title: &self.new_task_title,
                        palette: &palette,
                    },
                    &mut self.hits,
                );
            }
            FoundryTab::Prs => {
                let prs = PrsState {
                    snapshot: &self.snapshot,
                    repo_scope: &self.repo_scope,
                    statuses: &self.statuses,
                    selected: self.list_index,
                };
                render_prs(viewport, buf, &prs, &palette, &mut self.hits);
            }
            FoundryTab::Settings => {
                render_settings_tab(
                    viewport,
                    buf,
                    &SettingsTabState {
                        config: &self.config,
                        auto_merge_unconfirmed: self.auto_merge_unconfirmed,
                        theme: self.theme,
                        show_bubbles: self.show_bubbles,
                        show_trails: self.show_trails,
                        show_packets: self.show_packets,
                        auto_assign: self.auto_assign,
                        selected: self.list_index.min(SETTINGS_ROWS - 1),
                        confirm_pending: self.confirm_pending,
                        confirm_input: &self.confirm_input,
                        repo_input: &self.repo_input,
                        adding_repo: self.adding_repo,
                        typing_gemini_key: self.typing_gemini_key,
                        gemini_key_len: self.gemini_key_input.chars().count(),
                        gemini_key_status: &self.gemini_key_status,
                        agy_status: &self.agy_status,
                        notice: self.notice.as_deref(),
                        palette: &palette,
                    },
                    &mut self.hits,
                );
            }
        }

        render_logs(
            logs_area,
            buf,
            &mut self.logs,
            &self.repo_scope,
            &palette,
            self.focus == FocusZone::Logs,
            &mut self.hits,
        );

        render_command_pane(
            cmd_area,
            buf,
            &self.command_pane,
            self.focus == FocusZone::Command,
            &palette,
            &mut self.hits,
        );

        if show_right {
            let right_area = Rect::new(center.right(), body.y, right_w, body.height);
            let insp_area = render_overview(
                right_area,
                buf,
                &RightColumnState {
                    snapshot: &self.snapshot,
                    metrics: self.metrics,
                    budget: self.budget,
                    repo_scope: &self.repo_scope,
                    selected: &self.selected,
                    palette: &palette,
                    focused: self.focus == FocusZone::Right,
                },
                &mut self.hits,
            );
            render_inspector(
                insp_area,
                buf,
                &self.snapshot,
                &self.selected,
                self.pr_diff_preview.as_deref(),
                &palette,
                &mut self.hits,
            );
        }

        if let Some(modal) = self.menu_modal.as_mut() {
            modal.render(area, buf, &palette, &mut self.hits);
        }
        if let Some(modal) = self.quota_modal.as_mut() {
            let breakdown = quota_breakdown(&self.snapshot, &self.config, &self.budget);
            modal.render(area, buf, &breakdown, &palette);
        }
        if let Some((_, reader)) = self.reader.as_mut() {
            let base = Style::default().bg(palette.bg_panel);
            let theme = ReaderTheme {
                text: base.fg(palette.white),
                dim: base.fg(palette.slate),
                accent: base.fg(palette.cyan),
                heading: base.fg(palette.amber).add_modifier(Modifier::BOLD),
                alert: base.fg(palette.yellow),
            };
            reader.render(area, buf, &theme);
        }
        if let Some(dialog) = &self.dialog {
            dialog.render(area, buf, &palette);
        }
    }
}

fn next_task_status(current: TaskStatus) -> TaskStatus {
    match current {
        TaskStatus::Queued => TaskStatus::Coding,
        TaskStatus::Coding => TaskStatus::PrOpen,
        TaskStatus::PrOpen => TaskStatus::InReview,
        TaskStatus::InReview | TaskStatus::Remediating => TaskStatus::WaitingCi,
        TaskStatus::WaitingCi => TaskStatus::MergeReady,
        TaskStatus::MergeReady => TaskStatus::Merged,
        TaskStatus::Merged => TaskStatus::Queued,
        TaskStatus::BlockedUser | TaskStatus::Failed => TaskStatus::Queued,
    }
}

pub const DASHBOARD_TICK: Duration = Duration::from_millis(250);
