//! The screen's state, built from live database events, and the dirty-flag renderer.
//!
//! Nothing here touches the database, the file system or a process: events and
//! snapshots are handed in, so drawing a frame can never block.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Widget};

use super::layout::{Regions, Tab, is_wide, regions};
use crate::factory::foundry_db::Table;
use crate::factory::foundry_db::live::FoundryEvent;
use crate::factory::foundry_db::models::*;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap, plain, seg};

/// Bursts of live events repaint at most this often (30 a second).
pub const FRAME_FLOOR: Duration = Duration::from_millis(33);
/// Animations advance at 12.5 frames a second.
pub const ANIMATION_TICK: Duration = Duration::from_millis(80);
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
            Table::FactoryState | Table::KbQueryCache | Table::AuditLog => {}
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

    pub fn load(&mut self, snapshot: Snapshot) {
        self.snapshot = snapshot;
        self.link = Link::Live;
        self.touch_all();
    }

    pub fn apply(&mut self, event: FoundryEvent) {
        use Region::{Canvas, Chat, Footer, Strip, Tabs};
        let snapshot = &mut self.snapshot;
        match event {
            FoundryEvent::StateChanged(state) => {
                snapshot.state = state;
                self.touch(&[Canvas, Strip, Footer]);
            }
            FoundryEvent::TaskUpdated(task) => {
                snapshot.tasks.insert(task.id.clone(), task);
                self.touch(&[Canvas, Strip]);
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
                snapshot.questions.insert(question.id.clone(), question);
                self.touch(&[Chat, Canvas]);
            }
            FoundryEvent::AgentMessageReceived(message) => {
                snapshot.push_message(message);
                self.touch(&[Canvas]);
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
                snapshot.prs.insert(pr.id.clone(), pr);
                self.touch(&[Canvas, Strip]);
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
        match key.code {
            KeyCode::Char('c') if control => self.quit = true,
            KeyCode::Tab => self.set_focus(match self.focus {
                Focus::Input => Focus::Stream,
                Focus::Stream => Focus::Fortress,
                Focus::Fortress => Focus::Input,
            }),
            KeyCode::Char('q') if self.focus != Focus::Input => self.quit = true,
            KeyCode::Char('1') if self.focus != Focus::Input && !is_wide(self.width) => {
                self.show(Tab::Chat)
            }
            KeyCode::Char('2') if self.focus != Focus::Input && !is_wide(self.width) => {
                self.show(Tab::Fortress)
            }
            _ => {}
        }
    }

    pub fn handle_mouse(&mut self, mouse: &MouseEvent) {
        let MouseEventKind::Down(_) = mouse.kind else {
            return;
        };
        let hit = self
            .painted
            .iter()
            .flatten()
            .find_map(|painted| painted.hits.at(mouse.column, mouse.row));
        match hit {
            Some(Hit::Cmd(1)) => self.show(Tab::Chat),
            Some(Hit::Cmd(2)) => self.show(Tab::Fortress),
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
        title.push_str(match self.link {
            Link::Connecting => " Connecting…",
            Link::Resyncing => " Resyncing…",
            Link::Live => "",
        });
        title
    }

    fn paint(&self, region: Region, area: Rect) -> Painted {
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
            Region::Chat => pane(
                "FACTORY CHAT & INBOX".to_string(),
                matches!(self.focus, Focus::Input | Focus::Stream),
            )
            .render(area, &mut buffer),
            Region::Canvas => {
                pane(self.header(), self.focus == Focus::Fortress).render(area, &mut buffer)
            }
            Region::Strip => self.paint_strip(area, &mut buffer),
            Region::Footer => self.paint_footer(area, &mut buffer),
        }
        Painted { buffer, hits }
    }

    fn paint_strip(&self, area: Rect, buffer: &mut Buffer) {
        let line = format!(
            "PRs/MRs: {} | Tasks: {}",
            self.snapshot.prs.len(),
            self.snapshot.tasks.len()
        );
        buffer.set_stringn(area.x, area.y, line, area.width as usize, Style::default());
    }

    fn paint_footer(&self, area: Rect, buffer: &mut Buffer) {
        if area.height == 0 {
            return;
        }
        let tokens = self
            .snapshot
            .runs
            .values()
            .fold(0u64, |sum, run| sum.saturating_add(run.tokens_used));
        buffer.set_stringn(
            area.x,
            area.y,
            format!("TOKENS: {tokens}"),
            area.width as usize,
            Style::default(),
        );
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
        self.dirty = [false; 5];
    }
}
