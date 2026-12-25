//! An in-memory forge for tests: requests, CI checks, logs, merge states, head
//! changes, merge refusals and deploy runs are scripted, and every call is
//! recorded. It applies the same input checks and redaction as the CLI forges.
//!
//! With [`MockForge::with_git`] a push is a real push (to a test's bare remote)
//! and moves the head of the request open on that branch, and a commit's CI is
//! taken from a queue the first time it is asked for.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use super::*;
use crate::foundry::store::repo::sha256_hex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgeCall {
    Push {
        branch: String,
    },
    CreatePr {
        head: String,
        base: String,
        title: String,
        body: String,
        draft: bool,
    },
    FetchPrRef {
        pr: u64,
    },
    Review {
        pr: u64,
        body: String,
    },
    ListChecks {
        head: String,
    },
    FailedLogs {
        head: String,
    },
    Rerun {
        head: String,
    },
    MergeState {
        pr: u64,
    },
    Merge {
        pr: u64,
        head: String,
    },
    Deploy {
        workflow: String,
        branch: String,
    },
}

#[derive(Default)]
struct State {
    provider: Option<VcsProvider>,
    next_number: u64,
    heads: BTreeMap<String, String>,
    prs: BTreeMap<u64, MergeState>,
    checks: BTreeMap<String, Vec<Check>>,
    logs: BTreeMap<String, String>,
    deploys: BTreeMap<(String, String), DeployRun>,
    merge_refusal: Option<MergeError>,
    failures: BTreeMap<&'static str, ForgeError>,
    calls: Vec<ForgeCall>,
    /// The branch of each request.
    branches: BTreeMap<u64, String>,
    /// CI for commits nothing was scripted for, in the order they are asked about.
    ci_queue: VecDeque<Vec<Check>>,
}

pub struct MockForge {
    state: Mutex<State>,
    git: Option<Box<dyn GitRunner>>,
}

impl Default for MockForge {
    fn default() -> Self {
        Self::new()
    }
}

impl MockForge {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                next_number: 1,
                ..State::default()
            }),
            git: None,
        }
    }

    /// Pushes really go to `origin` through `git`, and set the branch's head.
    pub fn with_git(mut self, git: impl GitRunner + 'static) -> Self {
        self.git = Some(Box::new(git));
        self
    }

    /// The CI of the next commit asked about that has none scripted. Once the
    /// queue is empty, a commit's CI is one passing check.
    pub fn queue_ci(&self, checks: Vec<Check>) {
        self.state().ci_queue.push_back(checks);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn with_provider(self, provider: VcsProvider) -> Self {
        self.state().provider = Some(provider);
        self
    }

    /// The number the next `create_pr` gets.
    pub fn with_next_number(self, number: u64) -> Self {
        self.state().next_number = number;
        self
    }

    /// The commit a pushed branch points at. Without it, a fixed fake commit.
    pub fn set_branch_head(&self, branch: &str, head: &str) {
        self.state().heads.insert(branch.into(), head.into());
    }

    /// An open request at `head`: mergeable, no review yet. A request scripted
    /// before `create_pr` assigns its number keeps its scripted state.
    pub fn open_pr(&self, pr: u64, head: &str) {
        self.state().prs.insert(
            pr,
            MergeState {
                open: true,
                draft: false,
                mergeable: Mergeable::Yes,
                blocked: false,
                review: ReviewDecision::None,
                head_sha: head.into(),
            },
        );
    }

    pub fn set_merge_state(&self, pr: u64, merge_state: MergeState) {
        self.state().prs.insert(pr, merge_state);
    }

    /// Someone pushed to the request: its head moves to `head`.
    pub fn move_head(&self, pr: u64, head: &str) {
        if let Some(pr) = self.state().prs.get_mut(&pr) {
            pr.head_sha = head.into();
        }
    }

    pub fn set_checks(&self, head: &str, checks: Vec<Check>) {
        self.state().checks.insert(head.into(), checks);
    }

    /// The log of the failed job `job`.
    pub fn set_log(&self, job: &str, log: &str) {
        self.state().logs.insert(job.into(), log.into());
    }

    pub fn set_deploy(&self, workflow: &str, branch: &str, run: DeployRun) {
        self.state()
            .deploys
            .insert((workflow.into(), branch.into()), run);
    }

    /// The next merge is refused with `error`, as branch protection would.
    pub fn refuse_merge(&self, error: MergeError) {
        self.state().merge_refusal = Some(error);
    }

    /// The named call (`"push_branch"`, `"list_checks"`, …) fails with `error`.
    pub fn fail(&self, call: &'static str, error: ForgeError) {
        self.state().failures.insert(call, error);
    }

    pub fn calls(&self) -> Vec<ForgeCall> {
        self.state().calls.clone()
    }

    pub fn merge_calls(&self) -> Vec<ForgeCall> {
        self.calls()
            .into_iter()
            .filter(|c| matches!(c, ForgeCall::Merge { .. }))
            .collect()
    }

    fn record(
        &self,
        call: &'static str,
        entry: ForgeCall,
    ) -> Result<MutexGuard<'_, State>, ForgeError> {
        let mut state = self.state();
        state.calls.push(entry);
        match state.failures.get(call) {
            Some(error) => Err(error.clone()),
            None => Ok(state),
        }
    }

    fn failed(&self, head: &str) -> Vec<Check> {
        self.state()
            .checks
            .get(head)
            .map(|checks| {
                checks
                    .iter()
                    .filter(|c| c.status == CiStatus::Failed)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl ForgeClient for MockForge {
    fn provider(&self) -> VcsProvider {
        self.state().provider.unwrap_or(VcsProvider::GitHub)
    }

    fn push_branch(&self, worktree: &Path, branch: &str) -> Result<(), ForgeError> {
        if !is_foundry_branch(branch) {
            return Err(ForgeError::InvalidInput("branch"));
        }
        drop(self.record(
            "push_branch",
            ForgeCall::Push {
                branch: branch.into(),
            },
        )?);
        let Some(git) = &self.git else {
            return Ok(());
        };
        push_foundry_branch(git.as_ref(), worktree, branch)?;
        let head = git
            .run(AllowedGitSubcommand::RevParse, &["HEAD"], worktree)
            .map_err(git_error)?
            .trim()
            .to_string();
        let mut state = self.state();
        state.heads.insert(branch.into(), head.clone());
        let numbers: Vec<u64> = state
            .branches
            .iter()
            .filter(|(_, b)| b.as_str() == branch)
            .map(|(n, _)| *n)
            .collect();
        for number in numbers {
            if let Some(pr) = state.prs.get_mut(&number) {
                pr.head_sha = head.clone();
            }
        }
        Ok(())
    }

    fn create_pr(&self, request: &CreatePrRequest) -> Result<PrInfo, ForgeError> {
        if !is_foundry_branch(&request.head) {
            return Err(ForgeError::InvalidInput("branch"));
        }
        check_base(&request.base)?;
        let title = outbound_title(&request.title)?;
        let body = outbound(&request.body, MAX_POST_BYTES);
        let mut state = self.record(
            "create_pr",
            ForgeCall::CreatePr {
                head: request.head.clone(),
                base: request.base.clone(),
                title,
                body,
                draft: request.draft,
            },
        )?;
        let number = state.next_number;
        state.next_number += 1;
        let head = state
            .heads
            .get(&request.head)
            .cloned()
            .unwrap_or_else(|| sha256_hex(request.head.as_bytes())[..40].to_string());
        state.branches.insert(number, request.head.clone());
        let scripted = state.prs.contains_key(&number);
        drop(state);
        if !scripted {
            self.open_pr(number, &head);
        }
        if request.draft
            && let Some(pr) = self.state().prs.get_mut(&number)
        {
            pr.draft = true;
        }
        Ok(PrInfo {
            number,
            url: format!("https://github.com/example/repo/pull/{number}"),
            head_sha: head,
        })
    }

    fn fetch_pr_ref(&self, pr: u64) -> Result<String, ForgeError> {
        check_pr(pr)?;
        let state = self.record("fetch_pr_ref", ForgeCall::FetchPrRef { pr })?;
        state
            .prs
            .get(&pr)
            .map(|p| p.head_sha.clone())
            .ok_or_else(|| ForgeError::NotFound(format!("request {pr}")))
    }

    fn post_review(&self, pr: u64, review: &ReviewPayload) -> Result<(), ForgeError> {
        check_pr(pr)?;
        let body = review_text(review);
        drop(self.record("post_review", ForgeCall::Review { pr, body })?);
        Ok(())
    }

    fn list_checks(&self, head: &str) -> Result<Vec<Check>, ForgeError> {
        check_head(head)?;
        let mut state = self.record("list_checks", ForgeCall::ListChecks { head: head.into() })?;
        if !state.checks.contains_key(head) && self.git.is_some() {
            let next = state
                .ci_queue
                .pop_front()
                .unwrap_or_else(|| vec![passing_check(head)]);
            state.checks.insert(head.into(), next);
        }
        Ok(state.checks.get(head).cloned().unwrap_or_default())
    }

    fn fetch_failed_ci_logs(&self, head: &str) -> Result<String, ForgeError> {
        check_head(head)?;
        drop(self.record(
            "fetch_failed_ci_logs",
            ForgeCall::FailedLogs { head: head.into() },
        )?);
        let mut log = String::new();
        for check in self.failed(head) {
            let text = self
                .state()
                .logs
                .get(&check.id)
                .cloned()
                .unwrap_or_default();
            log.push_str(&format!(
                "== {} / {} ==\n{text}\n",
                check.workflow, check.name
            ));
        }
        Ok(inbound_log(&log))
    }

    fn rerun_failed_ci(&self, head: &str) -> Result<usize, ForgeError> {
        check_head(head)?;
        drop(self.record("rerun_failed_ci", ForgeCall::Rerun { head: head.into() })?);
        let mut runs: Vec<String> = self.failed(head).into_iter().map(|c| c.run_id).collect();
        runs.sort();
        runs.dedup();
        Ok(runs.len())
    }

    fn merge_state(&self, pr: u64) -> Result<MergeState, ForgeError> {
        check_pr(pr)?;
        let state = self.record("merge_state", ForgeCall::MergeState { pr })?;
        state
            .prs
            .get(&pr)
            .cloned()
            .ok_or_else(|| ForgeError::NotFound(format!("request {pr}")))
    }

    /// The same checks `prs::gated_merge` makes, in its order: the gates, then an
    /// open, non-draft request still at the reviewed head, then the merge.
    async fn merge_pr<D: FoundryDb>(
        &self,
        _repo: &Repo<D>,
        evidence: &MergeGateEvidence,
    ) -> Result<MergeReceipt, ForgeError> {
        check_pr(evidence.pr_number)?;
        check_head(&evidence.head_sha)?;
        let unmet = evidence.unmet();
        if !unmet.is_empty() {
            return Err(MergeError::GatesNotMet(unmet).into());
        }
        let mut state = self.state();
        let live = state
            .prs
            .get(&evidence.pr_number)
            .cloned()
            .ok_or(ForgeError::Merge(MergeError::NotMergeable))?;
        if !live.open || live.draft {
            return Err(MergeError::NotMergeable.into());
        }
        if live.head_sha != evidence.head_sha {
            return Err(ForgeError::HeadMoved);
        }
        state.calls.push(ForgeCall::Merge {
            pr: evidence.pr_number,
            head: evidence.head_sha.clone(),
        });
        if let Some(error) = state.merge_refusal.take() {
            return Err(error.into());
        }
        if let Some(pr) = state.prs.get_mut(&evidence.pr_number) {
            pr.open = false;
        }
        Ok(MergeReceipt {
            pr_number: evidence.pr_number,
            head_sha: evidence.head_sha.clone(),
        })
    }

    fn poll_deploy_workflow(
        &self,
        workflow: &str,
        branch: &str,
    ) -> Result<Option<DeployRun>, ForgeError> {
        check_workflow(workflow)?;
        check_base(branch)?;
        let state = self.record(
            "poll_deploy_workflow",
            ForgeCall::Deploy {
                workflow: workflow.into(),
                branch: branch.into(),
            },
        )?;
        Ok(state
            .deploys
            .get(&(workflow.to_string(), branch.to_string()))
            .cloned())
    }
}

fn passing_check(head: &str) -> Check {
    Check {
        id: format!("ci-{}", &head[..head.len().min(12)]),
        run_id: "ci".into(),
        name: "ci".into(),
        workflow: "ci".into(),
        status: CiStatus::Passed,
        conclusion: Some("success".into()),
        failure: None,
        started_at: None,
        completed_at: None,
        url: String::new(),
    }
}
