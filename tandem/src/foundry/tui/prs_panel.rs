//! `/prs`: the Foundry's requests, each with its merge-ability badge and a Merge
//! button. The button asks for the `/merge` check; it never merges.

use std::collections::{BTreeMap, BTreeSet};

use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::activity_panel::{Hits, PanelAct, frame};
use crate::foundry::orchestrator::merge::{Readiness, request_label};
use crate::foundry::orchestrator::pr_status::{PrStatus, describe};
use crate::foundry::store::models::*;

/// What the panel draws from.
pub struct PrsView<'a> {
    pub prs: &'a BTreeMap<String, PullRequestRecord>,
    pub statuses: &'a BTreeMap<String, PrStatus>,
    pub now: f64,
    pub ascii: bool,
    /// Requests whose merge check is running.
    pub merging: &'a BTreeSet<String>,
}

#[derive(Default)]
pub struct PrsPanel {
    selected: usize,
    hits: Hits,
}

fn long(status: Option<&PrStatus>, ascii: bool) -> String {
    status.map_or_else(
        || "not checked yet".to_string(),
        |status| describe(status, ascii),
    )
}

fn age(now: f64, at: f64) -> String {
    let seconds = (now - at).max(0.0) as u64;
    match seconds {
        0..60 => format!("{seconds}s ago"),
        60..3600 => format!("{}m ago", seconds / 60),
        _ => format!("{}h ago", seconds / 3600),
    }
}

pub fn ordered(prs: &BTreeMap<String, PullRequestRecord>) -> Vec<&PullRequestRecord> {
    let mut requests: Vec<&PullRequestRecord> = prs.values().collect();
    requests.sort_by_key(|pr| (pr.state != PrState::Open, pr.pr_number));
    requests
}

impl PrsPanel {
    /// What the key does to the selected request.
    pub fn handle_key(
        &mut self,
        code: KeyCode,
        prs: &BTreeMap<String, PullRequestRecord>,
    ) -> Option<PanelAct> {
        let requests = ordered(prs);
        let last = requests.len().saturating_sub(1);
        self.selected = self.selected.min(last);
        let current = requests.get(self.selected);
        match code {
            KeyCode::Esc => Some(PanelAct::Close),
            KeyCode::Char('a') => Some(PanelAct::Activity),
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(last);
                None
            }
            KeyCode::Enter | KeyCode::Char('m') => current
                .filter(|pr| pr.state == PrState::Open)
                .map(|pr| PanelAct::Merge(pr.id.clone())),
            KeyCode::Char('l') => current.and_then(|pr| pr.task.clone()).map(PanelAct::Logs),
            _ => None,
        }
    }

    pub fn click(&self, column: u16, row: u16) -> Option<PanelAct> {
        self.hits.at(column, row)
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, view: &PrsView<'_>) {
        let &PrsView {
            prs,
            statuses,
            now,
            ascii,
            merging,
        } = view;
        self.hits.clear();
        let title = " PULL REQUESTS · Enter merges · a activity · Esc closes ";
        let Some(inner) = frame(area, buf, title) else {
            return;
        };
        let requests = ordered(prs);
        if requests.is_empty() {
            buf.set_stringn(
                inner.x,
                inner.y,
                "No pull requests yet.",
                inner.width.into(),
                Style::default(),
            );
            return;
        }
        self.selected = self.selected.min(requests.len() - 1);
        let height = usize::from(inner.height).max(1);
        let first = self.selected.saturating_sub(height - 1);
        for (row, (index, pr)) in requests
            .iter()
            .enumerate()
            .skip(first)
            .take(height)
            .enumerate()
        {
            let y = inner.y + row as u16;
            let status = statuses.get(&pr.id);
            let stale = status.map_or_else(String::new, |s| {
                let unreachable = if s.unavailable {
                    "forge unreachable, "
                } else {
                    ""
                };
                format!("  ({unreachable}checked {})", age(now, s.checked_at))
            });
            let button = match status.and_then(|s| s.verdict.as_ref()) {
                _ if pr.state != PrState::Open => "",
                _ if merging.contains(&pr.id) => "checking…",
                Some(Readiness::Ready { .. }) => "[ Merge ]",
                _ => "[ Merge… ]",
            };
            let style = if index == self.selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            let text = format!(
                "{:<8} {:<28} ",
                request_label(pr.provider, pr.pr_number),
                long(status, ascii)
            );
            let (end, _) = buf.set_stringn(inner.x, y, &text, inner.width.into(), style);
            let room = inner.right().saturating_sub(end);
            let (after, _) = buf.set_stringn(end, y, button, room.into(), style);
            if button.starts_with('[') {
                self.hits.push(
                    Rect::new(end, y, after - end, 1),
                    PanelAct::Merge(pr.id.clone()),
                );
            }
            let room = inner.right().saturating_sub(after);
            buf.set_stringn(after, y, stale, room.into(), Style::default());
        }
    }
}
