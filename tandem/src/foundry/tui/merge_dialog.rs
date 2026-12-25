//! The `/merge` dialog: the evidence of a ready request, the reasons a request
//! is not ready with the steps the user can take, or why it cannot be merged.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Clear, Widget};

use super::chat_pane::wrap;
use crate::foundry::orchestrator::merge::{NextStep, Readiness};
use crate::prs::gated_merge::{MergeGateEvidence, StagingGate};
use crate::prs::{CiStatus, VcsProvider};
use crate::sanitize::clean;

const WIDTH: u16 = 68;
const MIN_WIDTH: u16 = 36;

#[derive(Debug, Clone, PartialEq)]
pub enum DialogOutcome {
    Pending,
    Cancel,
    /// Enter on a ready request: merge it at the checked commit.
    Merge(MergeGateEvidence),
    Step(NextStep),
}

pub struct MergeDialog {
    pr_id: String,
    label: String,
    readiness: Readiness,
    error: Option<&'static str>,
    /// Whether the last frame showed everything. Nothing is chosen unseen.
    shown: bool,
}

fn label_of(evidence: &MergeGateEvidence) -> String {
    match evidence.provider {
        VcsProvider::GitHub => format!("PR #{}", evidence.pr_number),
        VcsProvider::GitLab => format!("MR !{}", evidence.pr_number),
    }
}

fn staging_text(status: StagingGate) -> &'static str {
    match status {
        StagingGate::Passed => "passed",
        StagingGate::NotConfigured => "not configured",
        StagingGate::Pending => "runs once the sprint is merged",
        StagingGate::Failed => "FAILED",
        StagingGate::Timeout => "timed out",
    }
}

impl MergeDialog {
    /// `label` names the request when the readiness carries no evidence.
    pub fn new(pr_id: String, label: String, readiness: Readiness) -> Self {
        let label = match &readiness {
            Readiness::Ready { evidence } | Readiness::NotReady { evidence, .. } => {
                label_of(evidence)
            }
            Readiness::Blocked { .. } => label,
        };
        Self {
            pr_id,
            label,
            readiness,
            error: None,
            shown: false,
        }
    }

    pub fn pr_id(&self) -> &str {
        &self.pr_id
    }

    pub fn readiness(&self) -> &Readiness {
        &self.readiness
    }

    pub fn handle_key(&mut self, key: &KeyEvent) -> DialogOutcome {
        if key.code == KeyCode::Esc {
            return DialogOutcome::Cancel;
        }
        if !self.shown {
            self.error = Some("Enlarge the window to read it all first.");
            return DialogOutcome::Pending;
        }
        match (&self.readiness, key.code) {
            (Readiness::Ready { evidence }, KeyCode::Enter) => {
                return DialogOutcome::Merge(evidence.clone());
            }
            (Readiness::Ready { .. }, _) => {}
            (_, KeyCode::Char(c @ '1'..='9')) => {
                let steps = self.readiness.steps();
                match steps.get(c as usize - '1' as usize) {
                    Some(step) => return DialogOutcome::Step(*step),
                    None => self.error = Some("Pick one of the numbers shown."),
                }
            }
            (_, KeyCode::Enter) => self.error = Some("Pick a number, or Esc to cancel."),
            _ => {}
        }
        DialogOutcome::Pending
    }

    fn body(&self) -> Vec<(String, Style)> {
        let plain = Style::default();
        let good = Style::default().fg(Color::Green);
        let warn = Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
        let mut body = Vec::new();
        match &self.readiness {
            Readiness::Ready { evidence } => {
                let sha: String = evidence.head_sha.chars().take(8).collect();
                body.push((format!("{} at {sha} is ready to merge.", self.label), plain));
                body.push((
                    format!(
                        "- Review: passed ({} round(s) on this commit, no open issues)",
                        evidence.review_rounds
                    ),
                    good,
                ));
                body.push(("- CI: every check passed".to_string(), good));
                body.push((
                    format!("- Staging: {}", staging_text(evidence.staging_status)),
                    good,
                ));
                body.push((
                    "- No conflicts, not a draft, no rule holds it back".into(),
                    good,
                ));
                body.push(("[Enter] Merge   [Esc] Cancel".to_string(), plain));
            }
            Readiness::NotReady { evidence, reasons } => {
                let sha: String = evidence.head_sha.chars().take(8).collect();
                body.push((format!("{} at {sha} is not ready:", self.label), warn));
                body.extend(reasons.iter().map(|r| (format!("- {}", r.text()), warn)));
                body.push(("How do you want to proceed?".to_string(), plain));
                self.numbered(&mut body);
                body.push(("[1-9] Choose   [Esc] Cancel".to_string(), plain));
            }
            Readiness::Blocked { reasons, url } => {
                body.push((format!("{} cannot be merged:", self.label), warn));
                body.extend(reasons.iter().map(|r| (format!("- {}", r.text()), warn)));
                let url: String = clean(url).chars().take(200).collect();
                body.push((format!("Link: {url}"), plain));
                if !self.readiness.steps().is_empty() {
                    body.push(("How do you want to proceed?".to_string(), plain));
                    self.numbered(&mut body);
                }
                body.push(("[1-9] Choose   [Esc] Close".to_string(), plain));
            }
        }
        if let Some(error) = self.error {
            body.push((error.to_string(), warn));
        }
        body
    }

    fn numbered(&self, body: &mut Vec<(String, Style)>) {
        for (n, step) in self.readiness.steps().iter().enumerate() {
            body.push((format!("{}. {}", n + 1, step.label()), Style::default()));
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let width = WIDTH.min(area.width);
        let inner = width.saturating_sub(2) as usize;
        let rows: Vec<(String, Style)> = self
            .body()
            .into_iter()
            .flat_map(|(text, style)| wrap(&text, inner).into_iter().map(move |row| (row, style)))
            .collect();
        let wanted = rows.len() as u16 + 2;
        self.shown = width >= MIN_WIDTH && wanted <= area.height;
        let height = wanted.min(area.height);
        let dialog = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        Clear.render(dialog, buf);
        let (title, color) = match &self.readiness {
            Readiness::Ready { .. } => ("MERGE [READY]", Color::Green),
            Readiness::NotReady { evidence, .. } if evidence.ci_status == CiStatus::Failed => {
                ("MERGE [NOT READY]", Color::Red)
            }
            Readiness::NotReady { .. } => ("MERGE [NOT READY]", Color::Yellow),
            Readiness::Blocked { .. } => ("MERGE [BLOCKED]", Color::Red),
        };
        let block = Block::bordered()
            .border_style(Style::default().fg(color))
            .title(title);
        let content = block.inner(dialog);
        block.render(dialog, buf);
        let rows = if self.shown {
            rows
        } else {
            wrap(
                "Enlarge the window to read it all. [Esc] Cancel",
                content.width as usize,
            )
            .into_iter()
            .map(|row| (row, Style::default()))
            .collect()
        };
        for (offset, (row, style)) in rows.iter().take(content.height as usize).enumerate() {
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
