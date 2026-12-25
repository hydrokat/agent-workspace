//! What the dashboard shows about each request between `/merge` checks: the same
//! readiness verdict, its CI jobs, and the tool calls of running agents. Nothing
//! here merges, and `/merge` always checks again, live.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use serde_json::Value;

use super::merge::{MergeProbe, Readiness, Reason, readiness};
use crate::factory::redact::{RedactContext, redact};
use crate::foundry::forge::{Check, ForgeError, MergeState};
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::prs::CiStatus;
use crate::sanitize::clean;

pub const MAX_JOBS: usize = 20;
pub const MAX_ACTIONS: usize = 50;
const MAX_INPUT_CHARS: usize = 160;
const MAX_NAME_CHARS: usize = 40;
const MAX_SKIPPED: u32 = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct PrStatus {
    /// The last verdict the forge gave; `None` until it has answered once.
    pub verdict: Option<Readiness>,
    pub checks: Vec<Check>,
    pub checked_at: f64,
    /// The last look failed, so the verdict above may be old.
    pub unavailable: bool,
}

/// A CI job's name as shown: one clean line.
pub fn job_name(name: &str) -> String {
    let safe = redact(&clean(name), &RedactContext::from_env()).into_string();
    safe.chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect()
}

/// The badge spelled out, for the pull request panel.
pub fn describe(status: &PrStatus, ascii: bool) -> String {
    let short = badge(status, ascii);
    let (mark, word) = short.split_once(' ').unwrap_or(("", &short));
    let long = match word {
        "ready" => "Ready to merge".to_string(),
        "review" => "In review".to_string(),
        "changes" => "Changes requested".to_string(),
        "conflicts" => "Conflicts".to_string(),
        "approval" => "Needs approval".to_string(),
        "draft" => "Draft".to_string(),
        "merged" => "Merged".to_string(),
        _ => match word.strip_prefix("CI ") {
            Some(count) if count.contains('/') => format!("CI running {count}"),
            Some(job) => format!("CI failed: {job}"),
            None => word.to_string(),
        },
    };
    format!("{mark} {long}").trim_start().to_string()
}

/// The verdict in a symbol and words, such as `⏳ CI 3/5`.
pub fn badge(status: &PrStatus, ascii: bool) -> String {
    let mark = |fancy: &'static str, plain: &'static str| if ascii { plain } else { fancy };
    let (ok, wait, bad) = (mark("✔", "[ok]"), mark("⏳", "[..]"), mark("✖", "[x]"));
    let search = mark("🔍", "[..]");
    let Some(verdict) = &status.verdict else {
        return format!("{wait} checking");
    };
    match verdict {
        Readiness::Ready { .. } => format!("{ok} ready"),
        Readiness::Blocked { reasons, .. } => {
            if reasons.contains(&Reason::Merged) {
                format!("{ok} merged")
            } else if reasons.contains(&Reason::Closed) {
                "closed".to_string()
            } else if reasons.contains(&Reason::Conflicts) {
                format!("{} conflicts", mark("⚠", "[!]"))
            } else if reasons.contains(&Reason::Draft) {
                format!("{} draft", mark("◌", "[..]"))
            } else {
                format!("{} approval", mark("🔒", "[lock]"))
            }
        }
        Readiness::NotReady { reasons, .. } => {
            let has = |wanted: fn(&Reason) -> bool| reasons.iter().any(wanted);
            if has(|r| matches!(r, Reason::CiFailed(_))) {
                let failed = status
                    .checks
                    .iter()
                    .find(|c| c.status == CiStatus::Failed)
                    .map_or_else(|| "failed".to_string(), |c| job_name(&c.name));
                format!("{bad} CI {failed}")
            } else if has(|r| matches!(r, Reason::ReviewChanges(_))) {
                format!("{bad} changes")
            } else if has(|r| matches!(r, Reason::StagingFailed(_))) {
                format!("{bad} staging")
            } else if has(|r| matches!(r, Reason::CiRunning | Reason::CiPending)) {
                let done = status
                    .checks
                    .iter()
                    .filter(|c| !matches!(c.status, CiStatus::Pending | CiStatus::Running))
                    .count();
                format!("{wait} CI {done}/{}", status.checks.len())
            } else if has(|r| matches!(r, Reason::ReviewMissing | Reason::ReviewOutdated)) {
                format!("{search} review")
            } else if has(|r| matches!(r, Reason::CiCanceled)) {
                format!("{bad} CI canceled")
            } else if has(|r| matches!(r, Reason::CiManual)) {
                format!("{wait} CI manual")
            } else {
                format!("{wait} checking")
            }
        }
    }
}

/// The tool calls in a run log, oldest first, each a redacted line of the tool's
/// name and what it was used on. Only the last [`MAX_ACTIONS`] are kept.
pub fn tool_actions(log: &[String]) -> Vec<String> {
    let redaction = RedactContext::from_env();
    let mut actions = VecDeque::new();
    for line in log {
        let Some(message) = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|entry| serde_json::from_str::<Value>(entry["text"].as_str()?).ok())
        else {
            continue;
        };
        if message["type"] != "assistant" {
            continue;
        }
        let blocks = message["message"]["content"].as_array();
        for block in blocks.into_iter().flatten() {
            if block["type"] != "tool_use" {
                continue;
            }
            let name = block["name"].as_str().unwrap_or("tool");
            let input = ["command", "file_path", "notebook_path", "path", "pattern"]
                .iter()
                .find_map(|key| block["input"][key].as_str())
                .unwrap_or_default();
            // Redacted before it is cut, so a cut secret cannot slip through.
            let safe = redact(&clean(input), &redaction).into_string();
            let short: String = safe
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(MAX_INPUT_CHARS)
                .collect();
            actions.push_back(format!("{} {short}", job_name(name)).trim_end().to_string());
            if actions.len() > MAX_ACTIONS {
                actions.pop_front();
            }
        }
    }
    actions.into()
}

/// Asks the forge once and remembers the answers, so a verdict and the jobs
/// behind it come from the same look.
struct Remembered {
    probe: Arc<dyn MergeProbe>,
    checks: std::sync::Mutex<Vec<Check>>,
}

impl MergeProbe for Remembered {
    fn merge_state(&self, pr: u64) -> Result<MergeState, ForgeError> {
        self.probe.merge_state(pr)
    }

    fn list_checks(&self, head: &str) -> Result<Vec<Check>, ForgeError> {
        let found = self.probe.list_checks(head)?;
        if let Ok(mut kept) = self.checks.lock() {
            kept.clone_from(&found);
        }
        Ok(found)
    }

    fn rerun_failed_ci(&self, _head: &str) -> Result<usize, ForgeError> {
        Err(ForgeError::InvalidInput("the status poller only reads"))
    }

    fn fetch_failed_ci_logs(&self, _head: &str) -> Result<String, ForgeError> {
        Err(ForgeError::InvalidInput("the status poller only reads"))
    }
}

#[derive(Default, Clone, Copy)]
struct Backoff {
    failures: u32,
    skip: u32,
}

/// Follows every tracked request. A request the forge fails on is skipped for 1,
/// 2, 4 and then at most 8 polls, which covers its rate limits.
pub struct StatusPoller<D: FoundryDb> {
    repo: Repo<D>,
    seen: BTreeMap<String, PrStatus>,
    backoff: BTreeMap<String, Backoff>,
}

pub type ProbeFor<'a> =
    dyn Fn(&PullRequestRecord) -> Option<Arc<dyn MergeProbe>> + Send + Sync + 'a;

impl<D: FoundryDb> StatusPoller<D> {
    pub fn new(repo: Repo<D>) -> Self {
        Self {
            repo,
            seen: BTreeMap::new(),
            backoff: BTreeMap::new(),
        }
    }

    pub async fn poll(&mut self, probe_for: &ProbeFor<'_>) -> BTreeMap<String, PrStatus> {
        let pulls: Vec<PullRequestRecord> = self.repo.list().await.unwrap_or_default();
        for pull in pulls {
            let backoff = self.backoff.entry(pull.id.clone()).or_default();
            if backoff.skip > 0 {
                backoff.skip -= 1;
                continue;
            }
            // A finished request is judged from its record, without the forge.
            let finished = pull.state != PrState::Open;
            if finished && self.seen.get(&pull.id).is_some_and(|s| !s.unavailable) {
                let settled =
                    matches!(self.seen[&pull.id].verdict, Some(Readiness::Blocked { .. }));
                if settled {
                    continue;
                }
            }
            let Some(probe) = probe_for(&pull) else {
                continue;
            };
            let probe = Arc::new(Remembered {
                probe,
                checks: Default::default(),
            });
            let judged = readiness(&self.repo, probe.clone(), &pull.id).await;
            let now = self.repo.now();
            let status = self.seen.entry(pull.id.clone()).or_insert(PrStatus {
                verdict: None,
                checks: Vec::new(),
                checked_at: now,
                unavailable: false,
            });
            match judged {
                Ok(verdict) => {
                    let mut checks = probe.checks.lock().map(|c| c.clone()).unwrap_or_default();
                    // Failed and unfinished jobs first, so the cap never hides them.
                    checks.sort_by_key(|c| c.status == CiStatus::Passed);
                    checks.truncate(MAX_JOBS);
                    *status = PrStatus {
                        verdict: Some(verdict),
                        checks,
                        checked_at: now,
                        unavailable: false,
                    };
                    self.backoff.remove(&pull.id);
                }
                Err(_) => {
                    status.unavailable = true;
                    let backoff = self.backoff.entry(pull.id).or_default();
                    backoff.failures += 1;
                    backoff.skip = (1 << (backoff.failures - 1).min(3)).min(MAX_SKIPPED);
                }
            }
        }
        self.seen.clone()
    }
}
