//! `/activity`: what runs now. The agents' tool calls, the CI jobs of each open
//! request, and what the host did on the forge.

use std::collections::BTreeMap;

use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};

use super::prs_panel::ordered;
use crate::foundry::orchestrator::merge::{NextStep, request_label};
use crate::foundry::orchestrator::pr_status::{PrStatus, job_name};
use crate::foundry::store::models::*;
use crate::prs::CiStatus;
use crate::sanitize::clean;

/// How many of an agent's latest actions are listed under it.
const SHOWN_ACTIONS: usize = 3;
pub const MAX_HOST_ROWS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentActivity {
    pub slot: u32,
    pub role: String,
    pub task: String,
    pub seconds: u64,
    pub actions: Vec<String>,
    /// The run is over; it stays listed for a few minutes.
    pub ended: bool,
}

/// What a key or click in a panel asks the dashboard to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelAct {
    Close,
    Activity,
    Merge(String),
    Step(String, NextStep),
    /// Open the log of the task's coder.
    Logs(String),
}

#[derive(Default)]
pub struct Hits(Vec<(Rect, PanelAct)>);

impl Hits {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn push(&mut self, rect: Rect, act: PanelAct) {
        self.0.push((rect, act));
    }

    pub fn at(&self, column: u16, row: u16) -> Option<PanelAct> {
        self.0
            .iter()
            .find(|(rect, _)| rect.contains((column, row).into()))
            .map(|(_, act)| act.clone())
    }
}

/// Below this the sections of the Activity panel are shown one at a time.
const WIDE: u16 = 110;
const MIN_WIDTH: u16 = 36;
const MIN_HEIGHT: u16 = 10;
const SECTIONS: [&str; 3] = ["Agents", "CI", "Host"];

/// The panel's border over the dashboard; returns the room inside, or `None`
/// when the window is too small to show anything.
pub fn frame(area: Rect, buf: &mut Buffer, title: &str) -> Option<Rect> {
    let margin = if area.width >= 100 { 2 } else { 0 };
    let outer = Rect::new(
        area.x + margin,
        area.y + 1,
        area.width.saturating_sub(margin * 2),
        area.height.saturating_sub(2),
    );
    Clear.render(outer, buf);
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        let text = "Enlarge the window. Esc closes";
        buf.set_stringn(area.x, area.y, text, area.width.into(), Style::default());
        return None;
    }
    let block = Block::default().borders(Borders::ALL).title(title);
    let inner = block.inner(outer);
    block.render(outer, buf);
    Some(inner)
}

enum Line {
    Heading(&'static str),
    Text(String),
    /// A failed job, with the request whose buttons follow it.
    Failed(String, String),
}

#[derive(Default)]
pub struct ActivityPanel {
    agents: Vec<AgentActivity>,
    host: Vec<String>,
    back: usize,
    /// The section on show in a narrow window.
    section: usize,
    hits: Hits,
}

impl ActivityPanel {
    pub fn update(&mut self, agents: Vec<AgentActivity>, host: Vec<String>) {
        self.agents = agents;
        self.host = host;
    }

    pub fn scroll(&mut self, rows: isize) {
        self.back = self.back.saturating_add_signed(rows);
    }

    pub fn handle_key(&mut self, code: KeyCode) -> Option<PanelAct> {
        match code {
            KeyCode::Esc => return Some(PanelAct::Close),
            KeyCode::Tab => {
                self.section = (self.section + 1) % SECTIONS.len();
                self.back = 0;
            }
            KeyCode::Up => self.scroll(-1),
            KeyCode::Down => self.scroll(1),
            KeyCode::PageUp => self.scroll(-10),
            KeyCode::PageDown => self.scroll(10),
            _ => {}
        }
        None
    }

    pub fn click(&self, column: u16, row: u16) -> Option<PanelAct> {
        self.hits.at(column, row)
    }

    fn lines(
        &self,
        prs: &BTreeMap<String, PullRequestRecord>,
        statuses: &BTreeMap<String, PrStatus>,
    ) -> Vec<Line> {
        let mut lines = vec![Line::Heading("Agents")];
        if self.agents.is_empty() {
            lines.push(Line::Text("No agent is running.".to_string()));
        }
        for agent in &self.agents {
            let who = if agent.ended {
                // Only the planner runs without a task.
                let task = Some(agent.task.as_str()).filter(|task| !task.is_empty());
                format!("ended · {}", clean(task.unwrap_or("planner")))
            } else {
                format!(
                    "slot {} {} · {}",
                    agent.slot,
                    clean(&agent.role),
                    clean(&agent.task)
                )
            };
            lines.push(Line::Text(format!(
                "{who} · {}m {}s",
                agent.seconds / 60,
                agent.seconds % 60
            )));
            let skip = agent.actions.len().saturating_sub(SHOWN_ACTIONS);
            for action in agent.actions.iter().skip(skip) {
                lines.push(Line::Text(format!("    {action}")));
            }
        }

        lines.push(Line::Heading("CI"));
        let mut listed = false;
        for pr in ordered(prs).iter().filter(|pr| pr.state == PrState::Open) {
            let label = request_label(pr.provider, pr.pr_number);
            let Some(status) = statuses.get(&pr.id) else {
                continue;
            };
            listed = true;
            if status.checks.is_empty() {
                lines.push(Line::Text(format!("{label}  CI jobs unavailable")));
            }
            for check in &status.checks {
                let word = match check.status {
                    CiStatus::Pending => "queued",
                    CiStatus::Running => "running",
                    CiStatus::Passed => "passed",
                    CiStatus::Failed => "failed",
                    CiStatus::Canceled => "canceled",
                    CiStatus::Manual => "manual",
                };
                let text = format!("{label}  {word:<8} {}", job_name(&check.name));
                lines.push(if check.status == CiStatus::Failed {
                    Line::Failed(text, pr.id.clone())
                } else {
                    Line::Text(text)
                });
            }
        }
        if !listed {
            lines.push(Line::Text("No CI jobs.".to_string()));
        }

        lines.push(Line::Heading("Host"));
        if self.host.is_empty() {
            lines.push(Line::Text("No host actions yet.".to_string()));
        }
        lines.extend(
            self.host
                .iter()
                .take(MAX_HOST_ROWS)
                .map(|row| Line::Text(clean(row))),
        );
        lines
    }

    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        prs: &BTreeMap<String, PullRequestRecord>,
        statuses: &BTreeMap<String, PrStatus>,
    ) {
        self.hits.clear();
        let narrow = area.width < WIDE;
        let title = if narrow {
            " ACTIVITY · Tab section · Esc closes "
        } else {
            " ACTIVITY · ↑↓ scroll · Esc closes "
        };
        let Some(inner) = frame(area, buf, title) else {
            return;
        };
        let mut lines = self.lines(prs, statuses);
        if narrow {
            let mut section = 0;
            lines.retain(|line| {
                if let Line::Heading(name) = line {
                    section = SECTIONS.iter().position(|s| s == name).unwrap_or(0);
                }
                section == self.section
            });
        }
        let height = usize::from(inner.height);
        self.back = self.back.min(lines.len().saturating_sub(height));
        for (row, line) in lines.iter().skip(self.back).take(height).enumerate() {
            let y = inner.y + row as u16;
            let width = usize::from(inner.width);
            match line {
                Line::Heading(text) => {
                    let bold = Style::default().add_modifier(Modifier::BOLD);
                    buf.set_stringn(inner.x, y, text, width, bold);
                }
                Line::Text(text) => {
                    buf.set_stringn(inner.x, y, text, width, Style::default());
                }
                Line::Failed(text, pr) => {
                    let (mut x, _) = buf.set_stringn(inner.x, y, text, width, Style::default());
                    for (button, step) in [
                        ("[ Fix it ]", NextStep::FixIt),
                        ("[ Re-run ]", NextStep::RerunCi),
                    ] {
                        x += 2;
                        let room = inner.right().saturating_sub(x);
                        let (end, _) = buf.set_stringn(x, y, button, room.into(), Style::default());
                        self.hits.push(
                            Rect::new(x, y, end.saturating_sub(x), 1),
                            PanelAct::Step(pr.clone(), step),
                        );
                        x = end;
                    }
                }
            }
        }
    }
}
