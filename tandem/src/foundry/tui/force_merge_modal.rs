//! The user's acknowledgement of exactly what a force merge skips.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Clear, Widget};

use super::chat_pane::wrap;
use crate::prs::gated_merge::{ForceMergeAck, MergeGate, MergeGateEvidence, StagingGate};
use crate::prs::{CiStatus, VcsProvider};

const CONFIRM_WORD: &str = "MERGE";
const WIDTH: u16 = 64;
const MIN_WIDTH: u16 = 36;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalOutcome {
    Pending,
    Cancel,
    Confirm(ForceMergeAck),
}

pub struct ForceMergeModal {
    pr_id: String,
    evidence: MergeGateEvidence,
    input: String,
    error: Option<&'static str>,
    /// Whether the last frame showed every risk. Nothing is confirmed unseen.
    shown: bool,
}

fn ci_text(status: CiStatus) -> &'static str {
    match status {
        CiStatus::Pending => "still waiting to run",
        CiStatus::Running => "still running",
        CiStatus::Passed => "passed",
        CiStatus::Failed => "FAILED",
        CiStatus::Canceled => "canceled",
        CiStatus::Manual => "waiting for a manual step",
    }
}

fn staging_text(status: StagingGate) -> &'static str {
    match status {
        StagingGate::Passed => "passed",
        StagingGate::NotConfigured => "not configured",
        StagingGate::Pending => "NOT RUN",
        StagingGate::Failed => "FAILED",
        StagingGate::Timeout => "timed out",
    }
}

impl ForceMergeModal {
    pub fn new(pr_id: String, evidence: MergeGateEvidence) -> Self {
        Self {
            pr_id,
            evidence,
            input: String::new(),
            error: None,
            shown: false,
        }
    }

    pub fn pr_id(&self) -> &str {
        &self.pr_id
    }

    pub fn evidence(&self) -> &MergeGateEvidence {
        &self.evidence
    }

    pub fn handle_key(&mut self, key: &KeyEvent) -> ModalOutcome {
        match key.code {
            KeyCode::Esc => return ModalOutcome::Cancel,
            KeyCode::Enter if !self.shown => {
                self.error = Some("Enlarge the window to read the risks first.");
            }
            KeyCode::Enter if self.input == CONFIRM_WORD => {
                return ModalOutcome::Confirm(ForceMergeAck {
                    pr_number: self.evidence.pr_number,
                    head_sha: self.evidence.head_sha.clone(),
                    bypassed_gates: self.evidence.unmet(),
                    acknowledged: true,
                });
            }
            KeyCode::Enter => self.error = Some("Type MERGE in capitals to confirm."),
            KeyCode::Backspace => {
                self.input.pop();
                self.error = None;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && self.input.len() < CONFIRM_WORD.len() * 2 =>
            {
                self.input.push(c);
                self.error = None;
            }
            _ => {}
        }
        ModalOutcome::Pending
    }

    fn gate_line(&self, gate: MergeGate) -> String {
        let evidence = &self.evidence;
        match gate {
            MergeGate::Review
                if evidence.review_rounds == 0 || evidence.open_review_issues == u32::MAX =>
            {
                "• Review: NOT FINISHED".to_string()
            }
            MergeGate::Review => format!("• Review: {} open issue(s)", evidence.open_review_issues),
            MergeGate::Ci => format!("• CI: {}", ci_text(evidence.ci_status)),
            MergeGate::Staging => format!(
                "• Staging smoke test: {}",
                staging_text(evidence.staging_status)
            ),
        }
    }

    fn body(&self) -> Vec<(String, Style)> {
        let plain = Style::default();
        let warn = Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
        let (request, cli) = match self.evidence.provider {
            VcsProvider::GitHub => (format!("PR #{}", self.evidence.pr_number), "gh"),
            VcsProvider::GitLab => (format!("MR !{}", self.evidence.pr_number), "glab"),
        };
        let sha: String = self.evidence.head_sha.chars().take(8).collect();
        let mut body = vec![(format!("{request} at {sha} · {cli}"), plain)];
        let unmet = self.evidence.unmet();
        if unmet.is_empty() {
            body.push(("Every gate passes.".to_string(), plain));
        } else {
            body.push(("Gates you are skipping:".to_string(), warn));
            body.extend(unmet.into_iter().map(|g| (self.gate_line(g), warn)));
        }
        body.push((
            "Merging now accepts the risk of these unfinished checks.".to_string(),
            plain,
        ));
        body.push((
            format!("Type {CONFIRM_WORD} to confirm: [{}_]", self.input),
            plain,
        ));
        if let Some(error) = self.error {
            body.push((error.to_string(), warn));
        }
        body.push(("[Enter] Force merge   [Esc] Cancel".to_string(), plain));
        body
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
        let modal = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        Clear.render(modal, buf);
        let block = Block::bordered()
            .border_style(Style::default().fg(Color::Red))
            .title("⚠ FORCE MERGE [RISK ACK]");
        let content = block.inner(modal);
        block.render(modal, buf);
        let rows = if self.shown {
            rows
        } else {
            wrap(
                "Enlarge the window to read the risks. [Esc] Cancel",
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
