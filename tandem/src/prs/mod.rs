//! Pull request listing shared by the TUI window and the web panel.
//!
//! `list` discovers the workspace repositories, runs `gh pr list` in each one
//! and returns a [`PrListResult`] (the JSON contract printed by
//! `tandem prs list --json`). A repository that cannot be listed is reported as
//! `unavailable` with a coarse reason; raw CLI output is never returned.

pub mod gated_merge;
pub mod gh;
pub mod glab;
pub mod model;
pub mod remote;
pub mod repos;
pub mod runner;

pub use gh::{GhRun, GhRunner, default_runner};
pub use model::{
    ChecksSummary, CiFailureKind, CiRunItem, CiStatus, EMPTY_MESSAGE, PrItem, PrListResult,
    PrState, RepoPrs, RepoStatus, StateFilter, VcsProvider,
};
pub use repos::RepoRef;
pub use runner::{CliRun, CliRunner, RunError, command_runner};

use crate::sanitize::clean;

pub const MAX_CONCURRENT_REPOS: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum PrsError {
    #[error("unknown repository: {0}")]
    UnknownRepo(String),
}

fn unavailable(name: &str, reason: &str) -> RepoPrs {
    RepoPrs {
        name: name.to_string(),
        status: RepoStatus::Unavailable,
        reason: Some(reason.to_string()),
        prs: Vec::new(),
    }
}

fn fetch_state(
    repo: &RepoRef,
    state: &str,
    runner: &GhRunner,
    hosts: &[String],
) -> Result<Vec<PrItem>, &'static str> {
    let run = runner(&repo.path, &gh::list_args(state)).map_err(gh::failure_reason)?;
    if run.code != 0 {
        return Err(gh::exit_reason(&run.stderr));
    }
    gh::parse_prs(&run.stdout, hosts).map_err(|_| "invalid_output")
}

fn fetch_github(
    repo: &RepoRef,
    filter: StateFilter,
    runner: &GhRunner,
) -> Result<Vec<PrItem>, &'static str> {
    let hosts: Vec<String> = remote::origin(&repo.path)
        .map(|r| r.host)
        .into_iter()
        .collect();
    let states: &[&str] = match filter {
        StateFilter::Open => &["open"],
        StateFilter::Closed => &["closed", "merged"],
    };
    let mut prs: Vec<PrItem> = Vec::new();
    for state in states {
        prs.append(&mut fetch_state(repo, state, runner, &hosts)?);
    }
    if filter == StateFilter::Closed {
        prs.sort_by_key(|pr| std::cmp::Reverse(closed_key(pr)));
        prs.truncate(gh::PR_LIMIT.parse().unwrap_or(50));
    }
    Ok(prs)
}

/// The pull or merge requests of one repository, through the CLI its origin needs.
pub(crate) fn fetch_items(
    repo: &RepoRef,
    origin: Option<&remote::Remote>,
    filter: StateFilter,
    runners: &Runners,
) -> Result<Vec<PrItem>, &'static str> {
    match origin {
        Some(origin) if origin.provider == VcsProvider::GitLab => {
            glab::list_mrs(&repo.path, origin, filter, &runners.glab).map_err(|e| e.0)
        }
        _ => fetch_github(repo, filter, &runners.gh),
    }
}

fn fetch_repo(repo: &RepoRef, filter: StateFilter, runners: &Runners) -> RepoPrs {
    let origin = remote::origin(&repo.path);
    let mut prs = match fetch_items(repo, origin.as_ref(), filter, runners) {
        Ok(prs) => prs,
        Err(reason) => return unavailable(&repo.name, reason),
    };
    for pr in &mut prs {
        pr.title = clean(&pr.title);
        pr.author = clean(&pr.author);
    }

    RepoPrs {
        name: repo.name.clone(),
        status: RepoStatus::Ok,
        reason: None,
        prs,
    }
}

fn closed_key(pr: &PrItem) -> String {
    pr.merged_at
        .clone()
        .or_else(|| pr.closed_at.clone())
        .unwrap_or_else(|| pr.created_at.clone())
}

/// The CLI runners for each provider.
#[derive(Clone)]
pub struct Runners {
    pub gh: GhRunner,
    pub glab: CliRunner,
}

pub fn list(
    workspace: &std::path::Path,
    state: StateFilter,
    repo: Option<&str>,
    runner: &GhRunner,
) -> Result<PrListResult, PrsError> {
    let runners = Runners {
        gh: runner.clone(),
        glab: glab::default_runner(),
    };
    list_with(workspace, state, repo, &runners)
}

pub fn list_with(
    workspace: &std::path::Path,
    state: StateFilter,
    repo: Option<&str>,
    runners: &Runners,
) -> Result<PrListResult, PrsError> {
    let mut repos = repos::discover(workspace);
    if let Some(name) = repo {
        repos.retain(|r| r.name == name);
        if repos.is_empty() {
            return Err(PrsError::UnknownRepo(name.to_string()));
        }
    }

    let mut results: Vec<RepoPrs> = Vec::with_capacity(repos.len());
    for chunk in repos.chunks(MAX_CONCURRENT_REPOS) {
        let batch: Vec<RepoPrs> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|r| scope.spawn(move || fetch_repo(r, state, runners)))
                .collect();
            handles
                .into_iter()
                .zip(chunk)
                .map(|(h, r)| {
                    h.join()
                        .unwrap_or_else(|_| unavailable(&r.name, "cli_failed"))
                })
                .collect()
        });
        results.extend(batch);
    }

    Ok(PrListResult::new(state, results))
}

pub fn format_table(result: &PrListResult) -> String {
    let mut out = String::new();
    for repo in &result.repos {
        out.push_str(&format!("{}\n", repo.name));
        if repo.status == RepoStatus::Unavailable || repo.prs.is_empty() {
            out.push_str(&format!("  {}\n", result.empty_message));
            continue;
        }
        for pr in &repo.prs {
            out.push_str(&format!(
                "  #{} {} ({}, {}/{} checks)\n",
                pr.number, pr.title, pr.author, pr.checks.passed, pr.checks.total
            ));
        }
    }
    out
}
