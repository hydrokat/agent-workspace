//! `tandem foundry`: the single process that owns the Foundry database and shows
//! it. The screen follows `LIVE SELECT` events; it never polls the database.

pub mod actions;
pub mod activities;
pub mod activity_panel;
pub mod app;
pub mod chat_pane;
pub mod dashboard;
pub mod footer;
pub mod force_merge_modal;
pub mod fortress;
pub mod inspect_overlay;
pub mod inspector;
pub mod layout;
pub mod logs_panel;
pub mod merge_dialog;
pub mod personas;
pub mod prs_panel;
pub mod right_column;
pub mod settings;
pub mod telemetry;
pub mod theme;
pub mod topbar;
pub mod views;

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyEventKind};
use futures_util::FutureExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

use self::actions::{Executor, Reply};
use self::activities::Library;
use self::app::{ANIMATION_TICK, FoundryApp, FrameClock, Snapshot};
use self::footer::BudgetConfig;
use self::personas::{DEFAULT_ROLES, PersonaOverrides, assign_persona};
use crate::foundry::config::{ConfigError, FactoryConfig, Seed};
use crate::foundry::forge::{self, gh::GhCli, glab::GlabCli};
use crate::foundry::git::GitManager;
use crate::foundry::git::worktrees::SystemGit;
use crate::foundry::orchestrator::Orchestrator;
use crate::foundry::orchestrator::cleanup::Cleaner;
use crate::foundry::orchestrator::delivery::{
    CHECKS_FILE, ConfirmedChecksFile, Delivery, DeliveryConfig, HostChecks,
};
use crate::foundry::orchestrator::kb_resolver::KbResolver;
use crate::foundry::orchestrator::merge::{CiWatch, MergeProbe};
use crate::foundry::orchestrator::pr_status::StatusPoller;
use crate::foundry::orchestrator::recovery::Recovery;
use crate::foundry::orchestrator::supervisor::{Supervisor, SupervisorConfig, TaskDelivery};
use crate::foundry::orchestrator::vcs_poller::VcsPoller;
use crate::foundry::orchestrator::verify::{DeployWatch, VerifyGate};
use crate::foundry::runner::AgentRunner;
use crate::foundry::runner::session::WorkerRunner;
use crate::foundry::store::bootstrap::{ensure_factory_layout, factory_root};
#[cfg(unix)]
use crate::foundry::store::client::{RemoteDb, acquire_dashboard_lock};
use crate::foundry::store::ipc::IpcServer;
use crate::foundry::store::live::{EventReceiver, LiveBridge};
use crate::foundry::store::migrate;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
#[cfg(unix)]
use crate::foundry::store::service::{StoreClient, ensure_service_running_with};
use crate::foundry::store::sync::MarkdownSync;
use crate::foundry::store::{FoundryDb, FoundryDbError, SurrealKvDb, Table};
use crate::prs::{Runners, glab};

const POLL_INTERVAL: Duration = Duration::from_secs(30);
/// How often the staging gate looks at the sprint.
const VERIFY_TICK: Duration = Duration::from_secs(5);
/// CI of the requests the user waits on is looked at every sixth tick (30 s).
const CI_WATCH_EVERY: u32 = 6;
const SUPERVISOR_TICK: Duration = Duration::from_secs(2);
/// Finished runs waiting for the delivery loop; the supervisor waits when it is full.
const SUPERVISOR_BUFFER: usize = 16;
const ACTIVITIES_CHECK: Duration = Duration::from_secs(2);
const ACTIVITIES_DIR: &str = "idle-activities";
const INPUT_WAIT: Duration = Duration::from_millis(50);
const RELEASE_TRIES: usize = 500;

#[derive(Debug, thiserror::Error)]
pub enum FoundryTuiError {
    #[error("tandem foundry needs a terminal")]
    NeedsTerminal,
    #[error(transparent)]
    Db(#[from] FoundryDbError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// Reads everything the screen shows, for the first frame and after missed events.
pub async fn load_snapshot<D: FoundryDb>(repo: &Repo<D>) -> Result<Snapshot, FoundryDbError> {
    let mut snapshot = Snapshot {
        state: repo.factory_state().await?,
        ..Snapshot::default()
    };
    for record in repo.list::<SpecRecord>().await? {
        let progress = app::Progress {
            status: record.status,
            percent: record.progress_pct,
        };
        snapshot.progress.insert((Table::Spec, record.id), progress);
    }
    for record in repo.list::<SprintRecord>().await? {
        let progress = app::Progress {
            status: record.status,
            percent: record.progress_pct,
        };
        snapshot
            .progress
            .insert((Table::Sprint, record.id), progress);
    }
    for record in repo.list::<TaskRecord>().await? {
        snapshot.tasks.insert(record.id.clone(), record);
    }
    for record in repo.list::<QuestionRecord>().await? {
        snapshot.questions.insert(record.id.clone(), record);
    }
    for record in repo.list::<AgentSlot>().await? {
        snapshot.slots.insert(record.id.clone(), record);
    }
    for record in repo.list::<WorkerRunRecord>().await? {
        snapshot.runs.insert(record.id.clone(), record);
    }
    for record in repo.list::<PullRequestRecord>().await? {
        snapshot.prs.insert(record.id.clone(), record);
    }
    for record in repo.list::<IdeaRecord>().await? {
        snapshot.ideas.insert(record.id.clone(), record);
    }
    for record in repo.list::<RepoRecord>().await? {
        snapshot.repos.insert(record.id.clone(), record);
    }
    snapshot.tui_state = repo.tui_state().await?;
    let mut messages = repo.list::<AgentMessageRecord>().await?;
    messages.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    for message in messages {
        snapshot.push_message(message);
    }
    Ok(snapshot)
}

const PERSONAS_FILE: &str = "personas.toml";
const BUDGET_FILE: &str = "budget.toml";
const MAX_SETTINGS_BYTES: u64 = 64 * 1024;

/// A small settings file of the user's, parsed; the default when there is none.
fn settings<T: Default>(
    factory_dir: &Path,
    name: &str,
    parse: impl Fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    let path = factory_dir.join(name);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e.to_string()),
    };
    if !metadata.is_file() || metadata.len() > MAX_SETTINGS_BYTES {
        return Err("it must be a regular file of at most 64 KiB".to_string());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    parse(&text)
}

/// Gives a new workspace its dwarves. Existing slots are left as they are.
async fn seed_roster<D: FoundryDb>(
    repo: &Repo<D>,
    overrides: &PersonaOverrides,
) -> Result<(), FoundryDbError> {
    if !repo.list::<AgentSlot>().await?.is_empty() {
        return Ok(());
    }
    for (index, role) in (0u32..).zip(DEFAULT_ROLES) {
        repo.put(assign_persona(index, role, overrides).new_slot(index))
            .await?;
    }
    Ok(())
}

/// The database and the services that only its owning process may run.
pub struct Runtime {
    workspace: PathBuf,
    db: Arc<SurrealKvDb>,
    repo: Repo<SurrealKvDb>,
    sync: Arc<MarkdownSync<SurrealKvDb>>,
    bridge: LiveBridge,
    ipc: IpcServer,
    poller: Option<JoinHandle<()>>,
    supervisor: Option<(watch::Sender<bool>, JoinHandle<()>)>,
    notices: Vec<String>,
    config: FactoryConfig,
}

impl Runtime {
    pub async fn start(workspace: &Path) -> Result<Self, FoundryTuiError> {
        let factory_dir = ensure_factory_layout(workspace)?;
        let db = Arc::new(SurrealKvDb::open(&factory_dir).await?);
        let repo = Repo::new(db.clone());
        // Before the state is read, which creates it and would keep the worker
        // limit from being imported.
        let mut notices =
            migrate::import_once(workspace, &factory_dir.join(CHECKS_FILE), &repo).await;
        let state = repo.factory_state().await?;
        let seed = Seed {
            token_budget: settings(&factory_dir, BUDGET_FILE, BudgetConfig::parse)
                .ok()
                .and_then(|budget| budget.token_limit),
            ..Seed::from_state(&state)
        };
        let config = match FactoryConfig::load(&factory_dir, &seed) {
            Ok(config) => config,
            Err(error) => {
                drop(repo);
                if let Ok(owned) = Arc::try_unwrap(db) {
                    owned.close().await;
                }
                return Err(error.into());
            }
        };
        let sync = Arc::new(MarkdownSync::new(repo.clone(), workspace));
        match sync.sync_all().await {
            Ok(report) => notices.extend(
                report
                    .rejected
                    .iter()
                    .map(|(path, error)| format!("{path} was not imported: {error}")),
            ),
            Err(error) => notices.push(format!("The plans could not be imported: {error}")),
        }
        let overrides = settings(&factory_dir, PERSONAS_FILE, PersonaOverrides::parse)
            .unwrap_or_else(|error| {
                notices.push(format!("{PERSONAS_FILE} was not used: {error}"));
                PersonaOverrides::default()
            });
        seed_roster(&repo, &overrides).await?;
        if let Err(error) = activities::seed(&factory_dir.join(ACTIVITIES_DIR)) {
            notices.push(format!("The starter activities were not written: {error}"));
        }
        let bridge = LiveBridge::start(db.clone()).await?;
        let ipc = IpcServer::start(workspace, repo.clone(), sync.clone()).await?;
        Ok(Self {
            workspace: workspace.to_path_buf(),
            db,
            repo,
            sync,
            bridge,
            ipc,
            poller: None,
            supervisor: None,
            notices,
            config,
        })
    }

    /// The settings read from `.factory/config.toml` at start.
    pub fn config(&self) -> &FactoryConfig {
        &self.config
    }

    pub fn executor(&self) -> Executor<SurrealKvDb> {
        Executor::new(self.repo.clone(), self.sync.clone(), self.workspace.clone())
            .with_ci_fix_cap(self.config.ci_fix_cap)
    }

    pub fn repo(&self) -> &Repo<SurrealKvDb> {
        &self.repo
    }

    pub fn socket(&self) -> &Path {
        self.ipc.path()
    }

    pub fn subscribe(&self) -> EventReceiver {
        self.bridge.subscribe()
    }

    /// Problems found while starting, for the user to read.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// Follows pull requests and CI runs with `gh` and `glab` until shutdown.
    pub fn start_polling(&mut self) {
        if self.poller.is_some() {
            return;
        }
        let runners = Runners {
            gh: crate::prs::default_runner(),
            glab: glab::default_runner(),
        };
        let poller = VcsPoller::new(self.repo.clone(), self.workspace.clone(), runners);
        self.poller = Some(tokio::spawn(async move {
            loop {
                // A failed poll is retried; the poller backs off per repository.
                let _ = poller.poll_once().await;
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }));
    }

    /// Hands the executing sprint's ready tasks to coders until shutdown. Each
    /// store change wakes it, besides its tick. Finished runs are audited for the
    /// delivery loop.
    /// Starts the supervisor, with the delivery loop when there is a base branch
    /// and a forge to open pull requests on. Without them, returns why none will
    /// be opened.
    pub fn start_supervisor<R: AgentRunner + 'static>(
        &mut self,
        workers: Arc<WorkerRunner<SurrealKvDb, R>>,
        code: PathBuf,
    ) -> Option<String> {
        let git = Arc::new(GitManager::new(
            code.clone(),
            factory_root(&self.workspace),
            SystemGit,
        ));
        let base = self
            .config
            .base_branch
            .clone()
            .or_else(|| git.current_branch().ok());
        let orchestrator = Arc::new(Orchestrator::new(self.repo.clone(), self.sync.clone()));
        let gate = self.verify_gate(orchestrator.clone(), &code, base.clone());
        let recovery = Recovery::new(self.repo.clone(), git.clone());
        let ci_watch = self.ci_watch(&code);
        let mut cleaner = Cleaner::new(
            orchestrator,
            self.repo.clone(),
            SystemGit,
            code.clone(),
            factory_root(&self.workspace),
            Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_secs_f64())
            }),
        );
        if let Some(base) = &base {
            cleaner = cleaner.with_base_branch(base.clone());
        }
        let (delivery, warning) = match (&base, forge::select(&self.config, &code)) {
            (Some(base), Ok(remote)) => (
                Some(self.delivery(workers.clone(), git.clone(), base.clone(), code, remote)),
                None,
            ),
            (None, _) => (
                None,
                Some("No pull request will be opened: set base_branch in .factory/config.toml or check out a branch.".to_string()),
            ),
            (_, Err(error)) => (
                None,
                Some(format!("No pull request will be opened: {error}")),
            ),
        };
        let config = SupervisorConfig {
            base_branch: base.unwrap_or_else(|| "HEAD".to_string()),
            coders: self.config.max_workers as usize,
            tick: SUPERVISOR_TICK,
            max_workers: self.config.max_workers,
        };
        let (done_tx, mut done) = mpsc::channel(SUPERVISOR_BUFFER);
        let mut supervisor =
            Supervisor::new(self.repo.clone(), workers, git, config, done_tx).with_kb(self.kb());
        if let Some(delivery) = delivery {
            supervisor = supervisor.with_delivery(delivery);
        }
        let (stop, stopped) = watch::channel(false);
        let (nudge, nudges) = mpsc::channel(1);
        let mut changes = self.bridge.subscribe();
        let repo = self.repo.clone();
        let mut verify_stop = stopped.clone();
        let handle = tokio::spawn(async move {
            if let Err(error) = recovery.run().await {
                let _ = gate
                    .notify(format!("Recovery after the restart stopped: {error}"))
                    .await;
            }
            let verifying = tokio::spawn(async move {
                let mut reported: Option<String> = None;
                let mut blocked: Option<String> = None;
                let mut since_watch = CI_WATCH_EVERY;
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(VERIFY_TICK) => {}
                        _ = verify_stop.changed() => break,
                    }
                    match gate.tick().await {
                        Ok(_) => reported = None,
                        Err(error) => {
                            let text = error.to_string();
                            if reported.as_deref() != Some(text.as_str()) {
                                let _ = gate.report(&error).await;
                                reported = Some(text);
                            }
                        }
                    }
                    match cleaner.clean_if_due().await {
                        Ok(Some(_)) => {
                            blocked = None;
                            let _ = gate
                                .notify(
                                    "Cleanup finished: the sprint is done and the Foundry is idle."
                                        .into(),
                                )
                                .await;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            let text = error.to_string();
                            if blocked.as_deref() != Some(text.as_str()) {
                                let _ = gate.notify(format!("Cleanup stopped: {text}")).await;
                                blocked = Some(text);
                            }
                        }
                    }
                    since_watch += 1;
                    if let Some(watch) = &ci_watch
                        && since_watch >= CI_WATCH_EVERY
                    {
                        since_watch = 0;
                        for card in watch.tick().await.unwrap_or_default() {
                            let _ = gate.notify(card).await;
                        }
                    }
                }
            });
            let forward = tokio::spawn(async move {
                while changes.recv().await.is_some() {
                    let _ = nudge.try_send(());
                }
            });
            let record = tokio::spawn(async move {
                while let Some(finished) = done.recv().await {
                    let actor = Actor {
                        kind: ActorKind::System,
                        id: "supervisor".to_string(),
                    };
                    let details = json!({
                        "slot": finished.slot,
                        "branch": finished.worktree.branch,
                        "status": finished.outcome.as_ref().map(|o| o.status.as_str()).unwrap_or("error"),
                        "delivery": finished.delivery.as_ref().map(|d| match d {
                            Ok(end) => end.clone(),
                            Err(error) => format!("error: {error}"),
                        }),
                    });
                    let _ = repo
                        .audit(actor, "supervisor.coding_done", &finished.task, details)
                        .await;
                }
            });
            let _ = supervisor.run(nudges, stopped).await;
            forward.abort();
            let _ = verifying.await;
            let _ = record.await;
        });
        self.supervisor = Some((stop, handle));
        warning
    }

    /// The staging gate, watching the deploy workflow on `base` when the forge is known.
    fn verify_gate(
        &self,
        orchestrator: Arc<Orchestrator<SurrealKvDb>>,
        code: &Path,
        base: Option<String>,
    ) -> VerifyGate<SurrealKvDb> {
        let gate = VerifyGate::new(
            self.repo.clone(),
            orchestrator,
            self.sync.clone(),
            self.workspace.clone(),
            code.to_path_buf(),
            self.config.staging.clone(),
        );
        let (Some(base), Ok(remote)) = (base, forge::select(&self.config, code)) else {
            return gate;
        };
        let deploys: Arc<dyn DeployWatch> = match remote.provider {
            crate::prs::VcsProvider::GitHub => Arc::new(GhCli::system(code.to_path_buf(), remote)),
            crate::prs::VcsProvider::GitLab => {
                Arc::new(GlabCli::system(code.to_path_buf(), remote))
            }
        };
        gate.with_deploys(deploys, base)
    }

    /// Watches the requests the user chose to wait on, through the forge of
    /// `code`; none when its `origin` names no forge.
    fn ci_watch(&self, code: &Path) -> Option<CiWatch<SurrealKvDb>> {
        let remote = forge::select(&self.config, code).ok()?;
        let probe: Arc<dyn MergeProbe> = match remote.provider {
            crate::prs::VcsProvider::GitHub => Arc::new(GhCli::system(code.to_path_buf(), remote)),
            crate::prs::VcsProvider::GitLab => {
                Arc::new(GlabCli::system(code.to_path_buf(), remote))
            }
        };
        Some(CiWatch::new(self.repo.clone(), probe))
    }

    fn kb(&self) -> Arc<KbResolver<SurrealKvDb>> {
        Arc::new(KbResolver::new(
            self.repo.clone(),
            self.sync.clone(),
            self.workspace.clone(),
        ))
    }

    fn delivery<R: AgentRunner + 'static>(
        &self,
        workers: Arc<WorkerRunner<SurrealKvDb, R>>,
        git: Arc<GitManager<SystemGit>>,
        base: String,
        code: PathBuf,
        remote: crate::prs::remote::Remote,
    ) -> Arc<dyn TaskDelivery> {
        let checks: Arc<dyn HostChecks> =
            Arc::new(ConfirmedChecksFile::new(factory_root(&self.workspace)));
        let config = DeliveryConfig::new(&self.config, base);
        let repo = self.repo.clone();
        match remote.provider {
            crate::prs::VcsProvider::GitHub => Arc::new(
                Delivery::new(
                    repo,
                    workers,
                    Arc::new(GhCli::system(code, remote)),
                    git,
                    checks,
                    config,
                )
                .with_kb(self.kb())
                .with_settings(factory_root(&self.workspace)),
            ),
            crate::prs::VcsProvider::GitLab => Arc::new(
                Delivery::new(
                    repo,
                    workers,
                    Arc::new(GlabCli::system(code, remote)),
                    git,
                    checks,
                    config,
                )
                .with_kb(self.kb())
                .with_settings(factory_root(&self.workspace)),
            ),
        }
    }

    /// The idle activities now, then again each time a script file changes. Files
    /// are read away from the render loop; the watch ends with the receiver.
    pub fn watch_activities(&mut self, every: Duration) -> mpsc::Receiver<Library> {
        let dir = factory_root(&self.workspace).join(ACTIVITIES_DIR);
        let (sender, receiver) = mpsc::channel(1);
        tokio::task::spawn_blocking(move || {
            let mut seen = None;
            while !sender.is_closed() {
                let now = Library::signature(&dir);
                if seen.as_ref() != Some(&now) {
                    if sender.blocking_send(Library::load(&dir)).is_err() {
                        break;
                    }
                    seen = Some(now);
                }
                let mut waited = Duration::ZERO;
                while waited < every && !sender.is_closed() {
                    std::thread::sleep(INPUT_WAIT.min(every));
                    waited += INPUT_WAIT.min(every);
                }
            }
        });
        receiver
    }

    /// The token ceiling, `token_budget` in `.factory/config.toml`.
    pub fn budget(&self) -> BudgetConfig {
        BudgetConfig {
            token_limit: Some(self.config.token_budget),
        }
    }

    pub async fn shutdown(self) {
        let Self {
            db,
            repo,
            sync,
            bridge,
            ipc,
            poller,
            supervisor,
            ..
        } = self;
        if let Some((stop, handle)) = supervisor {
            let _ = stop.send(true);
            let _ = handle.await;
        }
        if let Some(poller) = poller {
            poller.abort();
            let _ = poller.await;
        }
        ipc.shutdown().await;
        bridge.shutdown().await;
        drop((repo, sync));
        // Connections aborted above let go of the database as they unwind.
        let mut db = db;
        for _ in 0..RELEASE_TRIES {
            match Arc::try_unwrap(db) {
                Ok(owned) => return owned.close().await,
                Err(shared) => db = shared,
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> std::io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        let guard = Self;
        crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::EnterAlternateScreen,
            crossterm::event::EnableMouseCapture
        )?;
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::LeaveAlternateScreen,
            crossterm::event::DisableMouseCapture,
            crossterm::cursor::Show
        );
    }
}

/// Reads terminal events on a thread of its own, so waiting for one blocks nothing.
fn read_input(stop: Arc<AtomicBool>) -> mpsc::Receiver<Event> {
    let (sender, receiver) = mpsc::channel(64);
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match crossterm::event::poll(INPUT_WAIT) {
                Ok(false) => continue,
                Ok(true) => {}
                Err(_) => break,
            }
            let Ok(event) = crossterm::event::read() else {
                break;
            };
            if sender.blocking_send(event).is_err() {
                break;
            }
        }
    });
    receiver
}

fn handle_input(app: &mut FoundryApp, event: Event) {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => app.handle_key(&key),
        Event::Mouse(mouse) => app.handle_mouse(&mouse),
        _ => {}
    }
}

#[cfg(unix)]
pub struct RemoteRuntime {
    workspace: PathBuf,
    _dashboard_lock: std::fs::File,
    db: Arc<RemoteDb>,
    repo: Repo<RemoteDb>,
    sync: Arc<MarkdownSync<RemoteDb>>,
    bridge: LiveBridge,
    poller: Option<JoinHandle<()>>,
    supervisor: Option<(watch::Sender<bool>, JoinHandle<()>)>,
    notices: Vec<String>,
    config: FactoryConfig,
}

#[cfg(unix)]
impl RemoteRuntime {
    pub async fn start(workspace: &Path, client: StoreClient) -> Result<Self, FoundryTuiError> {
        let factory_dir = ensure_factory_layout(workspace)?;
        let dashboard_lock = acquire_dashboard_lock(workspace)?;
        let db = Arc::new(RemoteDb::from_client(client));
        let repo = Repo::new(db.clone());
        let mut notices =
            migrate::import_once(workspace, &factory_dir.join(CHECKS_FILE), &repo).await;
        let state = repo.factory_state().await?;
        let seed = Seed {
            token_budget: settings(&factory_dir, BUDGET_FILE, BudgetConfig::parse)
                .ok()
                .and_then(|budget| budget.token_limit),
            ..Seed::from_state(&state)
        };
        let config = FactoryConfig::load(&factory_dir, &seed)?;
        let sync = Arc::new(MarkdownSync::new(repo.clone(), workspace));
        match sync.sync_all().await {
            Ok(report) => notices.extend(
                report
                    .rejected
                    .iter()
                    .map(|(path, error)| format!("{path} was not imported: {error}")),
            ),
            Err(error) => notices.push(format!("The plans could not be imported: {error}")),
        }
        let overrides = settings(&factory_dir, PERSONAS_FILE, PersonaOverrides::parse)
            .unwrap_or_else(|error| {
                notices.push(format!("{PERSONAS_FILE} was not used: {error}"));
                PersonaOverrides::default()
            });
        seed_roster(&repo, &overrides).await?;
        if let Err(error) = activities::seed(&factory_dir.join(ACTIVITIES_DIR)) {
            notices.push(format!("The starter activities were not written: {error}"));
        }
        let bridge = LiveBridge::start(db.clone()).await?;
        Ok(Self {
            workspace: workspace.to_path_buf(),
            _dashboard_lock: dashboard_lock,
            db,
            repo,
            sync,
            bridge,
            poller: None,
            supervisor: None,
            notices,
            config,
        })
    }

    pub fn config(&self) -> &FactoryConfig {
        &self.config
    }

    pub fn repo(&self) -> &Repo<RemoteDb> {
        &self.repo
    }

    pub fn db(&self) -> &Arc<RemoteDb> {
        &self.db
    }

    pub fn executor(&self) -> Executor<RemoteDb> {
        Executor::new(self.repo.clone(), self.sync.clone(), self.workspace.clone())
            .with_ci_fix_cap(self.config.ci_fix_cap)
    }

    pub fn subscribe(&self) -> EventReceiver {
        self.bridge.subscribe()
    }

    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    pub fn start_polling(&mut self) {
        if self.poller.is_some() {
            return;
        }
        let runners = Runners {
            gh: crate::prs::default_runner(),
            glab: glab::default_runner(),
        };
        let poller = VcsPoller::new(self.repo.clone(), self.workspace.clone(), runners);
        self.poller = Some(tokio::spawn(async move {
            loop {
                let _ = poller.poll_once().await;
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }));
    }

    pub fn watch_activities(&mut self, every: Duration) -> mpsc::Receiver<Library> {
        let dir = factory_root(&self.workspace).join(ACTIVITIES_DIR);
        let (sender, receiver) = mpsc::channel(1);
        tokio::task::spawn_blocking(move || {
            let mut seen = None;
            while !sender.is_closed() {
                let now = Library::signature(&dir);
                if seen.as_ref() != Some(&now) {
                    if sender.blocking_send(Library::load(&dir)).is_err() {
                        break;
                    }
                    seen = Some(now);
                }
                let mut waited = Duration::ZERO;
                while waited < every && !sender.is_closed() {
                    std::thread::sleep(INPUT_WAIT.min(every));
                    waited += INPUT_WAIT.min(every);
                }
            }
        });
        receiver
    }

    pub fn budget(&self) -> BudgetConfig {
        BudgetConfig {
            token_limit: Some(self.config.token_budget),
        }
    }

    pub fn start_supervisor<R: AgentRunner + 'static>(
        &mut self,
        workers: Arc<WorkerRunner<RemoteDb, R>>,
        code: PathBuf,
    ) -> Option<String> {
        if self.supervisor.is_some() {
            return None;
        }
        let git = Arc::new(GitManager::new(
            code.clone(),
            factory_root(&self.workspace),
            SystemGit,
        ));
        let base = self
            .config
            .base_branch
            .clone()
            .or_else(|| git.current_branch().ok());
        let orchestrator = Arc::new(Orchestrator::new(self.repo.clone(), self.sync.clone()));
        let mut gate = VerifyGate::new(
            self.repo.clone(),
            orchestrator.clone(),
            self.sync.clone(),
            self.workspace.clone(),
            code.clone(),
            self.config.staging.clone(),
        );
        if let (Some(base_ref), Ok(remote)) = (&base, forge::select(&self.config, &code)) {
            let deploys: Arc<dyn DeployWatch> = match remote.provider {
                crate::prs::VcsProvider::GitHub => Arc::new(GhCli::system(code.clone(), remote)),
                crate::prs::VcsProvider::GitLab => Arc::new(GlabCli::system(code.clone(), remote)),
            };
            gate = gate.with_deploys(deploys, base_ref.clone());
        }
        let recovery = Recovery::new(self.repo.clone(), git.clone());
        let ci_watch = forge::select(&self.config, &code).ok().map(|remote| {
            let probe: Arc<dyn MergeProbe> = match remote.provider {
                crate::prs::VcsProvider::GitHub => Arc::new(GhCli::system(code.clone(), remote)),
                crate::prs::VcsProvider::GitLab => Arc::new(GlabCli::system(code.clone(), remote)),
            };
            CiWatch::new(self.repo.clone(), probe)
        });
        let mut cleaner = Cleaner::new(
            orchestrator,
            self.repo.clone(),
            SystemGit,
            code.clone(),
            factory_root(&self.workspace),
            Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_secs_f64())
            }),
        );
        if let Some(base_ref) = &base {
            cleaner = cleaner.with_base_branch(base_ref.clone());
        }
        let kb = Arc::new(KbResolver::new(
            self.repo.clone(),
            self.sync.clone(),
            self.workspace.clone(),
        ));
        let (delivery, warning): (Option<Arc<dyn TaskDelivery>>, Option<String>) = match (&base, forge::select(&self.config, &code)) {
            (Some(base_ref), Ok(remote)) => {
                let checks: Arc<dyn HostChecks> =
                    Arc::new(ConfirmedChecksFile::new(factory_root(&self.workspace)));
                let config = DeliveryConfig::new(&self.config, base_ref.clone());
                let task_delivery: Arc<dyn TaskDelivery> = match remote.provider {
                    crate::prs::VcsProvider::GitHub => Arc::new(
                        Delivery::new(
                            self.repo.clone(),
                            workers.clone(),
                            Arc::new(GhCli::system(code.clone(), remote)),
                            git.clone(),
                            checks,
                            config,
                        )
                        .with_kb(kb.clone())
                        .with_settings(factory_root(&self.workspace)),
                    ),
                    crate::prs::VcsProvider::GitLab => Arc::new(
                        Delivery::new(
                            self.repo.clone(),
                            workers.clone(),
                            Arc::new(GlabCli::system(code.clone(), remote)),
                            git.clone(),
                            checks,
                            config,
                        )
                        .with_kb(kb.clone())
                        .with_settings(factory_root(&self.workspace)),
                    ),
                };
                (Some(task_delivery), None)
            }
            (None, _) => (
                None,
                Some("No pull request will be opened: set base_branch in .factory/config.toml or check out a branch.".to_string()),
            ),
            (_, Err(error)) => (
                None,
                Some(format!("No pull request will be opened: {error}")),
            ),
        };
        let config = SupervisorConfig {
            base_branch: base.unwrap_or_else(|| "HEAD".to_string()),
            coders: self.config.max_workers as usize,
            tick: SUPERVISOR_TICK,
            max_workers: self.config.max_workers,
        };
        let (done_tx, mut done) = mpsc::channel(SUPERVISOR_BUFFER);
        let mut supervisor =
            Supervisor::new(self.repo.clone(), workers, git, config, done_tx).with_kb(kb);
        if let Some(delivery) = delivery {
            supervisor = supervisor.with_delivery(delivery);
        }
        let (stop, stopped) = watch::channel(false);
        let (nudge, nudges) = mpsc::channel(1);
        let mut changes = self.bridge.subscribe();
        let repo = self.repo.clone();
        let mut verify_stop = stopped.clone();
        let handle = tokio::spawn(async move {
            if let Err(error) = recovery.run().await {
                let _ = gate
                    .notify(format!("Recovery after the restart stopped: {error}"))
                    .await;
            }
            let verifying = tokio::spawn(async move {
                let mut reported: Option<String> = None;
                let mut blocked: Option<String> = None;
                let mut since_watch = CI_WATCH_EVERY;
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(VERIFY_TICK) => {}
                        _ = verify_stop.changed() => break,
                    }
                    match gate.tick().await {
                        Ok(_) => reported = None,
                        Err(error) => {
                            let text = error.to_string();
                            if reported.as_deref() != Some(text.as_str()) {
                                let _ = gate.report(&error).await;
                                reported = Some(text);
                            }
                        }
                    }
                    match cleaner.clean_if_due().await {
                        Ok(Some(_)) => {
                            blocked = None;
                            let _ = gate
                                .notify(
                                    "Cleanup finished: the sprint is done and the Foundry is idle."
                                        .into(),
                                )
                                .await;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            let text = error.to_string();
                            if blocked.as_deref() != Some(text.as_str()) {
                                let _ = gate.notify(format!("Cleanup stopped: {text}")).await;
                                blocked = Some(text);
                            }
                        }
                    }
                    since_watch += 1;
                    if let Some(watch) = &ci_watch
                        && since_watch >= CI_WATCH_EVERY
                    {
                        since_watch = 0;
                        for card in watch.tick().await.unwrap_or_default() {
                            let _ = gate.notify(card).await;
                        }
                    }
                }
            });
            let forward = tokio::spawn(async move {
                while changes.recv().await.is_some() {
                    let _ = nudge.try_send(());
                }
            });
            let record = tokio::spawn(async move {
                while let Some(finished) = done.recv().await {
                    let actor = Actor {
                        kind: ActorKind::System,
                        id: "supervisor".to_string(),
                    };
                    let details = json!({
                        "slot": finished.slot,
                        "branch": finished.worktree.branch,
                        "status": finished.outcome.as_ref().map(|o| o.status.as_str()).unwrap_or("error"),
                        "delivery": finished.delivery.as_ref().map(|d| match d {
                            Ok(end) => end.clone(),
                            Err(error) => format!("error: {error}"),
                        }),
                    });
                    let _ = repo
                        .audit(actor, "supervisor.coding_done", &finished.task, details)
                        .await;
                }
            });
            let _ = supervisor.run(nudges, stopped).await;
            forward.abort();
            let _ = verifying.await;
            let _ = record.await;
        });
        self.supervisor = Some((stop, handle));
        warning
    }

    /// Leaves the store service running for other clients when the dashboard exits.
    pub async fn shutdown(self) {
        if let Some((stop, handle)) = self.supervisor {
            let _ = stop.send(true);
            let _ = handle.await;
        }
        if let Some(poller) = self.poller {
            poller.abort();
            let _ = poller.await;
        }
        self.bridge.shutdown().await;
    }
}

async fn event_loop_generic<D: FoundryDb + 'static>(
    repo: &Repo<D>,
    app: &mut FoundryApp,
    events: &mut EventReceiver,
    executor: &Arc<Executor<D>>,
    running: &mut JoinSet<()>,
    libraries: &mut mpsc::Receiver<Library>,
    mut statused: mpsc::Receiver<Reply>,
) -> Result<(), FoundryTuiError> {
    let _guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    let stop = Arc::new(AtomicBool::new(false));
    let mut input = read_input(stop.clone());
    let mut ticks = tokio::time::interval(ANIMATION_TICK);
    let mut clock = FrameClock::default();
    let mut resized = false;
    let (reply_to, mut replies) = mpsc::channel::<Vec<Reply>>(16);

    while !app.should_quit() {
        let wait = clock.wait(Instant::now());
        if (app.is_dirty() || resized) && wait.is_zero() {
            terminal.draw(|f| app.render(f.area(), f.buffer_mut()))?;
            clock.painted(Instant::now());
            resized = false;
        }
        tokio::select! {
            event = input.recv() => match event {
                Some(Event::Resize(_, _)) => resized = true,
                Some(event) => handle_input(app, event),
                None => break,
            },
            event = events.recv() => {
                let Some(event) = event else { break };
                app.apply(event);
                while let Some(Some(event)) = events.recv().now_or_never() {
                    app.apply(event);
                }
            },
            Some(answered) = replies.recv() => {
                answered.into_iter().for_each(|reply| app.reply(reply));
            },
            _ = tokio::time::sleep(wait), if app.is_dirty() || resized => {},
            Some(library) = libraries.recv() => app.set_activities(library),
            Some(badges) = statused.recv() => app.reply(badges),
            _ = ticks.tick() => app.tick(),
        }
        for action in app.take_actions() {
            let (executor, reply_to) = (executor.clone(), reply_to.clone());
            running.spawn(async move {
                let _ = reply_to.send(executor.execute(action).await).await;
            });
        }
        while running.try_join_next().is_some() {}
        if app.needs_resync() {
            app.load(load_snapshot(repo).await?);
        }
    }
    stop.store(true, Ordering::SeqCst);
    Ok(())
}

/// Asks the forge about every request again and again, for the badges and for
/// auto-merge. A stop ends it at once, except during a merge, which is finished and
/// recorded first.
pub async fn follow_requests<D: FoundryDb + 'static>(
    executor: Arc<Executor<D>>,
    repo: Repo<D>,
    every: Duration,
    statuses: mpsc::Sender<Reply>,
    mut stop: watch::Receiver<bool>,
) {
    let mut poller = StatusPoller::new(repo);
    let probe_for = |pull: &_| executor.probe_for(pull);
    loop {
        let seen = tokio::select! {
            _ = stop.changed() => return,
            seen = poller.poll(&probe_for) => seen,
        };
        // A store or forge error is tried again at the next poll.
        let _ = executor.auto_merge(&seen).await;
        if statuses.send(Reply::PrStatuses(seen)).await.is_err() {
            return;
        }
        tokio::select! {
            _ = stop.changed() => return,
            () = tokio::time::sleep(every) => {}
        }
    }
}

#[cfg(unix)]
async fn serve(workspace: &Path, reduced_motion: bool) -> Result<(), FoundryTuiError> {
    let client = ensure_service_running_with(
        workspace,
        env!("CARGO_PKG_VERSION"),
        crate::store_cmd::spawn_service,
    )
    .await?;
    let mut runtime = RemoteRuntime::start(workspace, client).await?;
    let mut events = runtime.subscribe();
    let mut app = FoundryApp::new(reduced_motion);
    app.load(load_snapshot(runtime.repo()).await?);
    app.set_budget(runtime.budget());
    app.set_ascii(std::env::var("TANDEM_ASCII").is_ok_and(|v| v == "1"));
    for notice in runtime.take_notices() {
        app.reply(Reply::Failed(notice));
    }
    runtime.start_polling();
    let executor = Arc::new(runtime.executor());
    match executor.code_repository() {
        Ok(code) => {
            if let Some(warning) = runtime.start_supervisor(executor.workers(), code) {
                app.reply(Reply::Failed(warning));
            }
        }
        Err(reason) => app.reply(Reply::Failed(format!("No task will be started: {reason}"))),
    }
    let mut running = JoinSet::new();
    let (statuses, statused) = mpsc::channel(1);
    let (stop, stopped) = watch::channel(false);
    let following = tokio::spawn(follow_requests(
        executor.clone(),
        runtime.repo().clone(),
        Duration::from_secs(runtime.config.ci_poll_secs),
        statuses,
        stopped,
    ));
    let mut libraries = runtime.watch_activities(ACTIVITIES_CHECK);
    let outcome = event_loop_generic(
        runtime.repo(),
        &mut app,
        &mut events,
        &executor,
        &mut running,
        &mut libraries,
        statused,
    )
    .await;
    let _ = stop.send(true);
    let _ = following.await;
    while running.join_next().await.is_some() {}
    drop((executor, events, libraries));
    runtime.shutdown().await;
    outcome
}

#[cfg(not(unix))]
async fn serve(_workspace: &Path, _reduced_motion: bool) -> Result<(), FoundryTuiError> {
    Err(FoundryTuiError::Db(FoundryDbError::Backend(
        "tandem foundry needs a Unix system".to_string(),
    )))
}

pub fn run(workspace: &Path, reduced_motion: bool) -> Result<(), FoundryTuiError> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(FoundryTuiError::NeedsTerminal);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(serve(workspace, reduced_motion))
}

pub fn run_dashboard(workspace: &Path, reduced_motion: bool) -> Result<(), FoundryTuiError> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(FoundryTuiError::NeedsTerminal);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(serve_dashboard(workspace, reduced_motion))
}

/// Reads the current git branch of `repo_path`, returning `"unknown"` if it
/// cannot be determined rather than guessing `"main"`.
pub fn detect_git_branch(repo_path: &Path) -> String {
    let git = GitManager::new(repo_path.to_path_buf(), repo_path.to_path_buf(), SystemGit);
    git.current_branch()
        .ok()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Discovers repositories in `workspace` and `codebase-symlinks/` without
/// requiring manual registration, deriving CI status from stored pull requests.
pub fn discover_repos_for_snapshot(
    workspace: &Path,
    existing: &std::collections::BTreeMap<String, RepoRecord>,
    prs: &std::collections::BTreeMap<String, PullRequestRecord>,
) -> std::collections::BTreeMap<String, RepoRecord> {
    let mut repos = existing.clone();
    for disc in crate::prs::repos::discover(workspace) {
        if repos.contains_key(&disc.name) {
            continue;
        }
        let ci_status = prs
            .values()
            .filter(|pr| pr.repo_id.as_deref() == Some(disc.name.as_str()))
            .map(|pr| pr.ci_status.as_str())
            .find(|s| !s.is_empty())
            .unwrap_or("UNKNOWN")
            .to_string();
        let branch = detect_git_branch(&disc.path);
        repos.insert(
            disc.name.clone(),
            RepoRecord {
                id: disc.name.clone(),
                name: disc.name,
                path: disc.path.to_string_lossy().into_owned(),
                stack: "Unknown".to_string(),
                branch,
                color: "#33e6ff".to_string(),
                ci_status,
                is_symlink: disc.path != workspace,
            },
        );
    }
    repos
}

/// Removes plain (non-symlink) files directly under `logs_dir`.
pub fn clear_factory_logs(logs_dir: &Path) -> Result<usize, std::io::Error> {
    let Ok(dir_meta) = std::fs::symlink_metadata(logs_dir) else {
        return Ok(0);
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Ok(0);
    }
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return Ok(0);
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        std::fs::remove_file(&path)?;
        removed += 1;
    }
    Ok(removed)
}

#[cfg(unix)]
async fn serve_dashboard(workspace: &Path, reduced_motion: bool) -> Result<(), FoundryTuiError> {
    use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
    use crossterm::terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    };

    use self::dashboard::{DASHBOARD_TICK, DashboardEffect, FoundryDashboard};
    use self::telemetry::TelemetrySampler;

    let client = ensure_service_running_with(
        workspace,
        env!("CARGO_PKG_VERSION"),
        crate::store_cmd::spawn_service,
    )
    .await?;
    let mut runtime = RemoteRuntime::start(workspace, client).await?;
    let mut events = runtime.subscribe();
    let repo = runtime.repo().clone();
    let factory_dir = factory_root(workspace);
    let mut dash = FoundryDashboard::new(runtime.config.clone(), reduced_motion);
    dash.budget = runtime.budget();
    let mut snap = load_snapshot(&repo).await?;
    snap.repos = discover_repos_for_snapshot(workspace, &snap.repos, &snap.prs);
    dash.load(snap);
    for notice in runtime.take_notices() {
        dash.notice = Some(notice);
    }
    runtime.start_polling();
    let executor = Arc::new(runtime.executor());
    match executor.code_repository() {
        Ok(code) => {
            if let Some(warning) = runtime.start_supervisor(executor.workers(), code) {
                dash.notice = Some(warning);
            }
        }
        Err(reason) => dash.notice = Some(format!("No task will be started: {reason}")),
    }

    let sampler = TelemetrySampler::new();
    sampler.spawn_background();

    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut last_tick = Instant::now();
    let result: Result<(), FoundryTuiError> = async {
        loop {
            dash.metrics = sampler.snapshot();
            terminal.draw(|frame| {
                dash.render(frame.area(), frame.buffer_mut());
            })?;

            let timeout = DASHBOARD_TICK.saturating_sub(last_tick.elapsed()).min(INPUT_WAIT);
            tokio::select! {
                ev = events.recv() => {
                    if let Some(event) = ev {
                        dash.apply_event(event);
                    }
                }
                () = tokio::time::sleep(timeout) => {}
            }

            while crossterm::event::poll(Duration::ZERO)? {
                let effect = match crossterm::event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => dash.handle_key(key),
                    Event::Mouse(mouse) => dash.handle_mouse(mouse),
                    _ => DashboardEffect::None,
                };
                match effect {
                    DashboardEffect::Quit => return Ok(()),
                    DashboardEffect::PersistTuiState(ts) => {
                        let _ = repo.put_tui_state(ts).await;
                    }
                    DashboardEffect::ToggleRunning(running) => {
                        let mut st = repo.factory_state().await?;
                        st.paused = !running;
                        let _ = repo.put(st).await;
                    }
                    DashboardEffect::SetConfig { key, value } => {
                        if let Ok(updated) = FactoryConfig::set(&factory_dir, &key, &value) {
                            dash.config = updated;
                            dash.notice = Some(format!("Saved {key} = {value}"));
                        }
                    }
                    DashboardEffect::ConfirmSetting { target } => {
                        use crate::foundry::runner::agy::AgyPermissions;
                        use crate::foundry::runner::settings::Confirmation;
                        let user = Actor {
                            kind: ActorKind::User,
                            id: "dashboard".to_string(),
                        };
                        if target == "auto_merge" {
                            let next = if dash.config.auto_merge { "off" } else { "on" };
                            if let Ok(updated) = FactoryConfig::set(&factory_dir, "auto_merge", next) {
                                let conf_id = Confirmation::AutoMerge.id();
                                if next == "on" {
                                    let _ = repo
                                        .put(AuditRecord {
                                            id: conf_id,
                                            at: repo.now(),
                                            actor: user,
                                            action: "settings.confirm".to_string(),
                                            subject: "auto_merge".to_string(),
                                            details: serde_json::json!({ "value": "on" }),
                                        })
                                        .await;
                                } else {
                                    let _ = repo.delete::<AuditRecord>(&conf_id).await;
                                }
                                dash.config = updated;
                                dash.notice = Some(format!("auto_merge = {next}"));
                            }
                        } else if target == "agy_permissions_auto" || target == "agy_permissions_skip" {
                            let (mode, perm) = if target == "agy_permissions_auto" {
                                ("auto", AgyPermissions::Auto)
                            } else {
                                ("skip", AgyPermissions::Skip)
                            };
                            if let Ok(updated) =
                                FactoryConfig::set(&factory_dir, "agy_permissions", mode)
                            {
                                let _ = repo
                                    .put(AuditRecord {
                                        id: Confirmation::AgyPermissions(perm).id(),
                                        at: repo.now(),
                                        actor: user,
                                        action: "settings.confirm".to_string(),
                                        subject: "agy_permissions".to_string(),
                                        details: serde_json::json!({ "value": mode }),
                                    })
                                    .await;
                                dash.config = updated;
                                dash.notice = Some(format!("agy_permissions = {mode}"));
                            }
                        }
                    }
                    DashboardEffect::AnswerQuery { query_id, answer } => {
                        if let Ok(Some(mut q)) = repo.get::<QuestionRecord>(&query_id).await {
                            q.status = QuestionStatus::Processing;
                            q.answer = Some(answer);
                            q.progress_pct = 10;
                            let _ = repo.put(q).await;
                        }
                    }
                    DashboardEffect::CreateTask { title, repo_id, room_id } => {
                        let next_num = repo.list::<TaskRecord>().await.map(|v| v.len() + 1).unwrap_or(1);
                        let id = format!("task-{next_num}");
                        let rec = TaskRecord {
                            id: id.clone(),
                            spec: None,
                            sprint: dash.snapshot.tui_state.focus_sprint.clone(),
                            code: id,
                            title,
                            file_path: None,
                            content_hash: None,
                            owned_paths: Vec::new(),
                            depends_on: Vec::new(),
                            verify_cmd: None,
                            status: TaskStatus::Queued,
                            objectives_done: 0,
                            objectives_total: 0,
                            progress_pct: 0.0,
                            worktree_path: None,
                            branch_name: None,
                            retry_count: 0,
                            review_rounds: 0,
                            repo_id,
                            room_id,
                            assignee: None,
                        };
                        let _ = repo.put(rec).await;
                    }
                    DashboardEffect::CycleTaskStatus { task_id, next } => {
                        if let Ok(Some(mut task)) = repo.get::<TaskRecord>(&task_id).await {
                            task.status = next;
                            let _ = repo.put(task).await;
                        }
                    }
                    DashboardEffect::ApprovePr { pr_id } => {
                        dash.notice = Some(format!(
                            "Approval for {pr_id} must go through the live review/merge gate as a user action."
                        ));
                    }
                    DashboardEffect::MergePr { pr_id } => {
                        dash.notice = Some(format!(
                            "Use the Orchestrator CLI /merge or PR merge dialog to gate-check {pr_id}."
                        ));
                    }
                    DashboardEffect::MergeSet { group } => {
                        dash.notice = Some(format!(
                            "Coordinated merge set '{group}': run foundry_pr_merge_set via Orchestrator."
                        ));
                    }
                    DashboardEffect::LinkRepo { path } => {
                        match crate::prs::repos::link_codebase_repo(workspace, Path::new(&path), None) {
                            Ok((name, linked)) => {
                                let branch = detect_git_branch(&linked);
                                let rec = RepoRecord {
                                    id: name.clone(),
                                    name,
                                    path,
                                    stack: String::new(),
                                    branch,
                                    color: "#33e6ff".into(),
                                    ci_status: "UNKNOWN".into(),
                                    is_symlink: true,
                                };
                                let _ = repo.put(rec).await;
                                dash.notice = Some("Repository linked.".into());
                            }
                            Err(err) => {
                                dash.notice = Some(format!("Link failed: {err}"));
                            }
                        }
                    }
                    DashboardEffect::SaveGeminiKey(key_val) => {
                        use crate::foundry::runner::gemini_key::{GeminiKey, system_store};
                        let key_store = system_store();
                        let saved = GeminiKey::parse(&key_val).and_then(|k| key_store.save(&k));
                        match saved {
                            Ok(()) => {
                                let _ = FactoryConfig::set(&factory_dir, "gemini_sdk_enabled", "on")
                                    .map(|u| dash.config = u);
                                dash.gemini_key_status = "key saved".into();
                                dash.notice = Some("Gemini API key saved (never written to files or logs).".into());
                                let _ = repo
                                    .audit(
                                        Actor {
                                            kind: ActorKind::User,
                                            id: "user".into(),
                                        },
                                        crate::foundry::runner::provider::KEY_CHANGED,
                                        "gemini_api_key",
                                        json!({ "set": true }),
                                    )
                                    .await;
                            }
                            Err(err) => {
                                dash.notice = Some(format!(
                                    "Could not save key ({err}). Set GEMINI_API_KEY in your environment."
                                ));
                            }
                        }
                    }
                    DashboardEffect::ClearGeminiKey => {
                        use crate::foundry::runner::gemini_key::system_store;
                        let key_store = system_store();
                        match key_store.remove() {
                            Ok(()) => {
                                let _ = FactoryConfig::set(&factory_dir, "gemini_sdk_enabled", "off")
                                    .map(|u| dash.config = u);
                                dash.gemini_key_status = "no key".into();
                                dash.notice = Some("Gemini API key removed.".into());
                                let _ = repo
                                    .audit(
                                        Actor {
                                            kind: ActorKind::User,
                                            id: "user".into(),
                                        },
                                        crate::foundry::runner::provider::KEY_CHANGED,
                                        "gemini_api_key",
                                        json!({ "set": false }),
                                    )
                                    .await;
                            }
                            Err(err) => {
                                dash.notice = Some(format!("Could not remove key: {err}"));
                            }
                        }
                    }
                    DashboardEffect::ToggleAgyProvider(enabled) => {
                        let val = if enabled { "on" } else { "off" };
                        if let Ok(updated) = FactoryConfig::set(&factory_dir, "agy_enabled", val) {
                            dash.config = updated;
                            dash.notice = Some(if enabled {
                                "agy enabled. Run `agy login` in a terminal if not signed in.".into()
                            } else {
                                "agy disabled.".into()
                            });
                        }
                    }
                    DashboardEffect::ResetFactory => {
                        match clear_factory_logs(&factory_dir.join("logs")) {
                            Ok(count) => {
                                dash.notice = Some(format!(
                                    "Reset confirmed; cleared {count} log file(s)."
                                ));
                            }
                            Err(err) => {
                                dash.notice = Some(format!("Reset failed clearing logs: {err}"));
                            }
                        }
                    }
                    DashboardEffect::None => {}
                }
                if dash.should_quit {
                    return Ok(());
                }
            }

            if last_tick.elapsed() >= DASHBOARD_TICK {
                dash.tick();
                last_tick = Instant::now();
            }
        }
    }
    .await;

    let _ = disable_raw_mode();
    let _ = crossterm::execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    );
    let _ = terminal.show_cursor();
    drop((executor, events));
    runtime.shutdown().await;
    result
}

#[cfg(not(unix))]
async fn serve_dashboard(_workspace: &Path, _reduced_motion: bool) -> Result<(), FoundryTuiError> {
    Err(FoundryTuiError::Db(FoundryDbError::Backend(
        "tandem foundry needs a Unix system".to_string(),
    )))
}
