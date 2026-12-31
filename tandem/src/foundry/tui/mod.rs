//! `tandem foundry`: the single process that owns the Foundry database and shows
//! it. The screen follows `LIVE SELECT` events; it never polls the database.

pub mod actions;
pub mod activities;
pub mod activity_panel;
pub mod app;
pub mod chat_pane;
pub mod command_pane;
pub mod dashboard;
pub mod footer;
pub mod force_merge_modal;
pub mod fortress;
pub mod inspect_overlay;
pub mod inspector;
pub mod layout;
pub mod logs_panel;
pub mod menu_modal;
pub mod merge_dialog;
pub mod personas;
pub mod prs_panel;
pub mod quota_modal;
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
use self::personas::{DEFAULT_ROLES, PersonaOverrides, assign_persona, dwarf_title};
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
use crate::foundry::orchestrator::staffing::GUILDMASTER_SLOT;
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

/// The Guildmaster's title in rosters stored by earlier versions.
const FORMER_TITLE: &str = "High Thane";

/// Gives a new workspace its dwarves. Existing slots are left as they are, but for
/// the Guildmaster's former title.
async fn seed_roster<D: FoundryDb>(
    repo: &Repo<D>,
    overrides: &PersonaOverrides,
) -> Result<(), FoundryDbError> {
    let slots = repo.list::<AgentSlot>().await?;
    if let Some(master) = slots
        .iter()
        .find(|slot| slot.slot_index == GUILDMASTER_SLOT && slot.dwarf_role == FORMER_TITLE)
    {
        repo.update::<AgentSlot>(&master.id, |slot| {
            slot.dwarf_role = dwarf_title("orchestrator").to_string();
        })
        .await?;
    }
    if !slots.is_empty() {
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
            auto_assign: self.config.auto_assign,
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
            auto_assign: self.config.auto_assign,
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
pub use crate::prs::repos::detect_git_branch;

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
    use crossterm::event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    };
    use crossterm::terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    };

    use crate::planning_view::texts::{TextTarget, comment_text, open_text, save_text};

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
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<(self::logs_panel::LogLevel, String, bool)>(64);

    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut last_tick = Instant::now();
    let mut last_frame = Instant::now();
    let result: Result<(), FoundryTuiError> = async {
        loop {
            dash.metrics = sampler.snapshot();
            dash.animate(last_frame.elapsed());
            last_frame = Instant::now();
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
                msg = cmd_rx.recv() => {
                    if let Some((level, line, done)) = msg {
                        apply_command_reply(&mut dash, level, &line, done);
                    }
                }
                () = tokio::time::sleep(timeout) => {}
            }

            while crossterm::event::poll(Duration::ZERO)? {
                let effect = match crossterm::event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => dash.handle_key(key),
                    Event::Mouse(mouse) => dash.handle_mouse(mouse),
                    Event::Paste(text) => {
                        dash.handle_paste(&text);
                        DashboardEffect::None
                    }
                    _ => DashboardEffect::None,
                };
                if let Some(action) = decision(&mut dash, &effect) {
                    run_action(&mut dash, &executor, action, cmd_tx.clone());
                }
                match effect {
                    DashboardEffect::Quit => {
                        let _ = execute_save_session(&repo, dash.current_tui_state()).await;
                        return Ok(());
                    }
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
                    DashboardEffect::AnswerQuery { .. } | DashboardEffect::ChooseIdea { .. } => {}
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
                    DashboardEffect::OpenPrUrl { pr_id } => {
                        dash.notice = Some(
                            execute_tui_open_pr(
                                &repo,
                                &pr_id,
                                std::env::consts::OS,
                                &crate::ui::link::ProcessUrlSpawner,
                            )
                            .await,
                        );
                    }
                    DashboardEffect::ApprovePr { pr_id } => {
                        dash.notice = Some(execute_tui_approve_pr(&repo, &pr_id).await);
                    }
                    DashboardEffect::MergePr { pr_id } => {
                        let gate = build_live_merge_gate(workspace, &dash.config, &repo, &pr_id).await;
                        dash.notice =
                            Some(execute_tui_merge_pr(&repo, &pr_id, gate.as_deref()).await);
                    }
                    DashboardEffect::MergeSet { group } => {
                        dash.notice =
                            Some(execute_tui_merge_set(workspace, &dash.config, &repo, &group).await);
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
                    DashboardEffect::SaveSession => {
                        dash.notice = Some(
                            execute_save_session(&repo, dash.current_tui_state()).await,
                        );
                    }
                    DashboardEffect::UpdateFoundry => {
                        let _ = execute_save_session(&repo, dash.current_tui_state()).await;
                        dash.notice = Some(execute_update_foundry(workspace, &repo).await);
                    }
                    DashboardEffect::RunCommand(raw) => {
                        execute_dashboard_command(
                            &raw,
                            &mut dash,
                            &repo,
                            &executor,
                            cmd_tx.clone(),
                        )
                        .await;
                    }
                    DashboardEffect::CreateIdea { title, text } => {
                        dash.notice = Some(execute_tui_create_idea(&repo, title, text).await);
                    }
                    DashboardEffect::UpdateIdea { id, title, text } => {
                        dash.notice = Some(execute_tui_update_idea(&repo, &id, title, text).await);
                    }
                    DashboardEffect::CommentIdea { id, text } => {
                        dash.notice = Some(execute_tui_comment_idea(&repo, &id, text).await);
                    }
                    DashboardEffect::OpenText(target) => {
                        let result = open_text(workspace, &repo, &target).await;
                        dash.text_opened(target, result);
                    }
                    DashboardEffect::SaveText { target, title, body, version } => {
                        dash.text_saved(
                            save_text(workspace, &repo, &target, &title, &body, &version).await,
                        );
                    }
                    DashboardEffect::CommentText { target, text } => {
                        let kept = match &target {
                            TextTarget::Idea(id) => comment_idea(&repo, id, text).await.map(|_| ()),
                            _ => comment_text(workspace, &repo, &target, &text).await,
                        };
                        let result = match kept {
                            Ok(()) => Ok(open_text(workspace, &repo, &target).await),
                            Err(reason) => Err(reason),
                        };
                        dash.text_commented(result);
                    }
                    DashboardEffect::RetryIdea { id } => {
                        let label = crate::foundry::orchestrator::intake::label(&id);
                        execute_dashboard_command(
                            &format!("/retry {label}"),
                            &mut dash,
                            &repo,
                            &executor,
                            cmd_tx.clone(),
                        )
                        .await;
                    }
                    DashboardEffect::DeleteIdea { id } => {
                        dash.notice = Some(execute_tui_delete_idea(&repo, &id).await);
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
                    let _ = execute_save_session(&repo, dash.current_tui_state()).await;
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
        DisableMouseCapture,
        DisableBracketedPaste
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

#[cfg(unix)]
fn apply_command_reply(
    dash: &mut self::dashboard::FoundryDashboard,
    level: self::logs_panel::LogLevel,
    line: &str,
    done: bool,
) {
    let redaction = crate::factory::redact::RedactContext::from_env();
    let safe =
        crate::factory::redact::redact(&crate::sanitize::clean(line), &redaction).into_string();
    let mut lines = safe.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next().unwrap_or_default();
    dash.log_command(level, first);
    for line in lines {
        dash.log_command(level, line);
    }
    if done {
        dash.command_pane.end_command();
        dash.notice = Some(first.to_string());
    }
}

#[cfg(unix)]
async fn execute_dashboard_command<D: FoundryDb + 'static, R: AgentRunner + 'static>(
    raw: &str,
    dash: &mut self::dashboard::FoundryDashboard,
    _repo: &Repo<D>,
    executor: &Arc<Executor<D, R>>,
    cmd_tx: mpsc::Sender<(self::logs_panel::LogLevel, String, bool)>,
) {
    use self::actions::Action;
    use self::chat_pane::{SlashCommand, parse_command, resolve_choice};
    use self::command_pane::COMMAND_HELP;
    use self::logs_panel::LogLevel;
    use self::right_column::InspectorTarget;
    use self::topbar::FoundryTab;

    let redaction = crate::factory::redact::RedactContext::from_env();
    let safe_raw =
        crate::factory::redact::redact(&crate::sanitize::clean(raw), &redaction).into_string();
    dash.log_command(LogLevel::Info, &safe_raw);

    if raw.trim() == "/help" {
        for line in COMMAND_HELP {
            dash.log_command(LogLevel::Info, line);
        }
        dash.notice = Some("Command list written to Logs.".to_string());
        return;
    }

    let command = match parse_command(raw) {
        Ok(cmd) => cmd,
        Err(err) => {
            let safe_err =
                crate::factory::redact::redact(&crate::sanitize::clean(&err), &redaction)
                    .into_string();
            dash.log_command(LogLevel::Warn, &safe_err);
            dash.notice = Some(safe_err);
            return;
        }
    };

    let action = match command {
        SlashCommand::Settings => {
            dash.set_tab(FoundryTab::Settings);
            return;
        }
        SlashCommand::Prs => {
            dash.set_tab(FoundryTab::Prs);
            return;
        }
        SlashCommand::Status => {
            let st = &dash.snapshot.state;
            let active = dash
                .snapshot
                .slots
                .values()
                .filter(|s| s.status == SlotStatus::Working)
                .count();
            let summary = format!(
                "status={:?} paused={} sprint={} active_slots={} tasks={} ideas={} open_prs={}",
                st.status,
                st.paused,
                st.current_sprint.as_deref().unwrap_or("none"),
                active,
                dash.snapshot.tasks.len(),
                dash.snapshot.ideas.len(),
                dash.snapshot
                    .prs
                    .values()
                    .filter(|p| p.state == PrState::Open)
                    .count()
            );
            dash.log_command(LogLevel::Info, &summary);
            dash.notice = Some(summary);
            return;
        }
        SlashCommand::Idea(text) => Action::Idea(text),
        SlashCommand::Retry(idea) => Action::Retry(idea),
        SlashCommand::Choose { idea, option } => {
            match resolve_choice(&dash.snapshot.ideas, idea.as_deref(), option) {
                Ok((idea, option)) => choose_action(dash, idea, option),
                Err(reason) => {
                    dash.log_command(LogLevel::Warn, &reason);
                    dash.notice = Some(reason);
                    return;
                }
            }
        }
        SlashCommand::Revise(note) => Action::Revise(note),
        SlashCommand::Reject => Action::Reject,
        SlashCommand::Plan(spec) => Action::Plan(spec),
        SlashCommand::Build(sprint) => Action::Build(sprint),
        SlashCommand::Hotfix(desc) => Action::Hotfix(desc),
        SlashCommand::Wake(dwarf) => Action::Wake(dwarf),
        SlashCommand::Dismiss(dwarf) => Action::Dismiss(dwarf),
        SlashCommand::Abort => Action::Abort,
        SlashCommand::Activity => Action::Activity,
        SlashCommand::Inspect(slot) => Action::Inspect { slot },
        SlashCommand::InspectRole(role, number) => {
            let mut matching: Vec<u32> = dash
                .snapshot
                .slots
                .values()
                .filter(|s| s.role == Some(role))
                .map(|s| s.slot_index)
                .collect();
            matching.sort();
            match matching.get(number.saturating_sub(1)) {
                Some(&slot) => Action::Inspect { slot },
                None => {
                    let msg = format!("No {role:?} #{number} found.");
                    dash.log_command(LogLevel::Warn, &msg);
                    dash.notice = Some(msg);
                    return;
                }
            }
        }
        SlashCommand::Merge {
            provider,
            number,
            force,
        } => {
            let scoped: Vec<_> = dash
                .snapshot
                .prs
                .values()
                .filter(|p| {
                    p.pr_number == number
                        && provider.is_none_or(|want| p.provider == want)
                        && p.state == PrState::Open
                        && (dash.repo_scope == "ALL"
                            || p.repo_id.as_deref() == Some(dash.repo_scope.as_str()))
                })
                .collect();
            let pr = match scoped.as_slice() {
                [] => {
                    let msg = format!("Open PR/MR #{number} not found.");
                    dash.log_command(LogLevel::Warn, &msg);
                    dash.notice = Some(msg);
                    return;
                }
                [single] => *single,
                many => {
                    let repos: Vec<_> = many
                        .iter()
                        .map(|p| p.repo_id.as_deref().unwrap_or("default"))
                        .collect();
                    let msg = format!(
                        "Ambiguous PR/MR #{number} across repos ({}); switch repo scope first.",
                        repos.join(", ")
                    );
                    dash.log_command(LogLevel::Warn, &msg);
                    dash.notice = Some(msg);
                    return;
                }
            };
            let pr_id = pr.id.clone();
            let pr_number = pr.pr_number;
            dash.set_tab(FoundryTab::Prs);
            dash.selected = InspectorTarget::Pr(pr_id.clone());
            if force {
                // Keep force-merge behind explicit user confirmation rather than running from a command line.
                let msg = format!(
                    "Force merge for #{pr_number} requires explicit confirmation in PRS or via confirmed MCP tool."
                );
                dash.log_command(LogLevel::Warn, &msg);
                dash.notice = Some(msg);
                return;
            }
            Action::CheckMerge {
                pr_id,
                force: false,
            }
        }
    };

    run_action(dash, executor, action, cmd_tx);
}

/// The user's answer or pick as the action that makes it take effect.
#[cfg(unix)]
fn decision(
    dash: &mut self::dashboard::FoundryDashboard,
    effect: &self::dashboard::DashboardEffect,
) -> Option<self::actions::Action> {
    use self::dashboard::DashboardEffect;

    match effect {
        DashboardEffect::AnswerQuery { query_id, answer } => {
            dash.log_command(
                self::logs_panel::LogLevel::Info,
                &format!("Answer to {query_id}: {answer}"),
            );
            Some(self::actions::Action::Answer {
                question: query_id.clone(),
                answer: answer.clone(),
            })
        }
        DashboardEffect::ChooseIdea { id, option } => {
            Some(choose_action(dash, id.clone(), option.clone()))
        }
        _ => None,
    }
}

/// The action for a picked direction, after saying in Logs what happens next.
#[cfg(unix)]
fn choose_action(
    dash: &mut self::dashboard::FoundryDashboard,
    idea: String,
    option: String,
) -> self::actions::Action {
    use crate::foundry::orchestrator::intake::{REJECT_OPTION, label};

    let next = if option == REJECT_OPTION {
        ""
    } else {
        " Planning starts now and can take a few minutes."
    };
    dash.log_command(
        self::logs_panel::LogLevel::Info,
        &format!("{}: \"{option}\".{next}", label(&idea)),
    );
    self::actions::Action::Choose { idea, option }
}

/// Runs `action` in the background and sends its replies to the dashboard.
#[cfg(unix)]
fn run_action<D: FoundryDb + 'static, R: AgentRunner + 'static>(
    dash: &mut self::dashboard::FoundryDashboard,
    executor: &Arc<Executor<D, R>>,
    action: self::actions::Action,
    cmd_tx: mpsc::Sender<(self::logs_panel::LogLevel, String, bool)>,
) {
    use self::logs_panel::LogLevel;

    dash.command_pane.begin_command();
    let executor = executor.clone();
    tokio::spawn(async move {
        struct DoneGuard {
            tx: tokio::sync::mpsc::Sender<(LogLevel, String, bool)>,
            sent: bool,
        }
        impl Drop for DoneGuard {
            fn drop(&mut self) {
                if !self.sent {
                    let _ = self.tx.try_send((
                        LogLevel::Error,
                        "Command terminated unexpectedly.".to_string(),
                        true,
                    ));
                }
            }
        }
        let mut guard = DoneGuard {
            tx: cmd_tx,
            sent: false,
        };
        let replies = executor.execute(action).await;
        if replies.is_empty() {
            guard.sent = true;
            let _ = guard
                .tx
                .send((LogLevel::Info, "Command completed.".to_string(), true))
                .await;
            return;
        }
        let last = replies.len() - 1;
        for (idx, reply) in replies.into_iter().enumerate() {
            let (level, line) = format_command_reply(reply);
            let done = idx == last;
            if done {
                guard.sent = true;
            }
            let _ = guard.tx.send((level, line, done)).await;
        }
    });
}

#[cfg(unix)]
fn format_command_reply(reply: Reply) -> (self::logs_panel::LogLevel, String) {
    use self::logs_panel::LogLevel;

    match reply {
        Reply::Said(msg) => (LogLevel::Info, msg),
        Reply::Failed(msg) => (LogLevel::Error, msg),
        Reply::Log { slot, lines } => {
            let tail = lines
                .into_iter()
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" | ");
            (LogLevel::Info, format!("slot-{slot}: {tail}"))
        }
        Reply::MergeChecked {
            pr_id,
            readiness,
            note,
            ..
        } => (
            LogLevel::Info,
            format!(
                "merge check {pr_id}: {readiness:?}{}",
                note.map(|n| format!(" ({n})")).unwrap_or_default()
            ),
        ),
        Reply::MergeCheckFailed { pr_id, error } => (
            LogLevel::Error,
            format!("merge check failed for {pr_id}: {error}"),
        ),
        Reply::ConfirmForceMerge { pr_id, .. } => (
            LogLevel::Warn,
            format!("force merge for {pr_id} requires explicit user confirmation."),
        ),
        Reply::Activity { agents, host } => (
            LogLevel::Info,
            format!(
                "activity: {} agent(s), {} host event(s)",
                agents.len(),
                host.len()
            ),
        ),
        Reply::Settings { .. } => (LogLevel::Info, "Settings loaded.".to_string()),
        Reply::Antigravity(status) => (LogLevel::Info, status.text),
        Reply::PrStatuses(map) => (
            LogLevel::Info,
            format!("Refreshed {} PR status(es).", map.len()),
        ),
    }
}

#[cfg(unix)]
fn dashboard_user_actor() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "user".to_string(),
    }
}

#[cfg(unix)]
async fn execute_tui_create_idea<D: FoundryDb>(
    repo: &Repo<D>,
    title: String,
    text: String,
) -> String {
    let title = crate::sanitize::clean(&title).trim().to_string();
    let text = crate::sanitize::clean(&text).trim().to_string();
    if title.is_empty() || title.chars().count() > MAX_IDEA_TITLE {
        return format!("Idea title must be 1..={MAX_IDEA_TITLE} characters.");
    }
    if text.chars().count() > MAX_IDEA_TEXT {
        return format!("Idea text exceeds {MAX_IDEA_TEXT} characters.");
    }
    let _guard = repo.write_guard().await;
    let ideas = match repo.list::<IdeaRecord>().await {
        Ok(ideas) => ideas,
        Err(err) => return format!("Failed to list ideas: {err}"),
    };
    let next = ideas
        .iter()
        .filter_map(|i| i.id.strip_prefix("idea-")?.parse::<u32>().ok())
        .max()
        .map_or(1, |m| m + 1);
    let actor = dashboard_user_actor();
    let idea = IdeaRecord {
        id: format!("idea-{next}"),
        title: title.clone(),
        text,
        status: IdeaStatus::Inbox,
        feasibility_path: None,
        verdict: None,
        effort: None,
        risks: Vec::new(),
        options: Vec::new(),
        chosen_option: None,
        spec: None,
        sprint: None,
        task_ids: Vec::new(),
        comments: Vec::new(),
        actor: actor.clone(),
        created_at: repo.now(),
    };
    let id = idea.id.clone();
    match repo.put(idea).await {
        Ok(()) => {
            let _ = repo
                .audit(actor, "foundry.idea.create", &id, json!({ "title": title }))
                .await;
            format!("Created {id}.")
        }
        Err(err) => format!("Failed to create idea: {err}"),
    }
}

#[cfg(unix)]
async fn execute_tui_update_idea<D: FoundryDb>(
    repo: &Repo<D>,
    id: &str,
    title: String,
    text: String,
) -> String {
    let title = crate::sanitize::clean(&title).trim().to_string();
    let text = crate::sanitize::clean(&text).trim().to_string();
    if title.is_empty() || title.chars().count() > MAX_IDEA_TITLE {
        return format!("Idea title must be 1..={MAX_IDEA_TITLE} characters.");
    }
    if text.chars().count() > MAX_IDEA_TEXT {
        return format!("Idea text exceeds {MAX_IDEA_TEXT} characters.");
    }
    match repo
        .update::<IdeaRecord>(id, |idea| {
            idea.title = title.clone();
            idea.text = text.clone();
        })
        .await
    {
        Ok(Some(_)) => {
            let _ = repo
                .audit(
                    dashboard_user_actor(),
                    "foundry.idea.update",
                    id,
                    json!({ "via": "inbox" }),
                )
                .await;
            format!("Updated {id}.")
        }
        Ok(None) => format!("Idea {id} not found."),
        Err(err) => format!("Failed to update {id}: {err}"),
    }
}

#[cfg(unix)]
async fn execute_tui_comment_idea<D: FoundryDb>(repo: &Repo<D>, id: &str, text: String) -> String {
    comment_idea(repo, id, text).await.unwrap_or_else(|e| e)
}

/// Adds the user's comment to an idea. Both results are messages for the user.
#[cfg(unix)]
async fn comment_idea<D: FoundryDb>(
    repo: &Repo<D>,
    id: &str,
    text: String,
) -> Result<String, String> {
    let text = crate::sanitize::clean(&text).trim().to_string();
    if text.is_empty() || text.chars().count() > MAX_COMMENT_TEXT {
        return Err(format!(
            "Comment must be 1..={MAX_COMMENT_TEXT} characters."
        ));
    }
    let actor = dashboard_user_actor();
    let comment_id = format!("cmt-{}", uuid::Uuid::new_v4().simple());
    let comment = IdeaComment {
        id: comment_id.clone(),
        author: actor.clone(),
        text,
        created_at: repo.now(),
    };
    let mut limit_reached = false;
    match repo
        .update::<IdeaRecord>(id, |idea| {
            if idea.comments.len() >= MAX_COMMENTS_PER_IDEA {
                limit_reached = true;
                return;
            }
            idea.comments.push(comment.clone());
        })
        .await
    {
        Ok(Some(_)) if limit_reached => Err(format!(
            "Idea {id} reached the {MAX_COMMENTS_PER_IDEA}-comment limit."
        )),
        Ok(Some(_)) => {
            let _ = repo
                .audit(
                    actor,
                    "foundry.idea.comment",
                    id,
                    json!({ "comment_id": comment_id }),
                )
                .await;
            Ok(format!("Comment added to {id}."))
        }
        Ok(None) => Err(format!("Idea {id} not found.")),
        Err(err) => Err(format!("Failed to comment on {id}: {err}")),
    }
}

#[cfg(unix)]
async fn execute_tui_delete_idea<D: FoundryDb>(repo: &Repo<D>, id: &str) -> String {
    match repo.get::<IdeaRecord>(id).await {
        Ok(Some(_)) => {}
        Ok(None) => return format!("Idea {id} not found."),
        Err(err) => return format!("Failed to delete {id}: {err}"),
    }
    match repo.delete::<IdeaRecord>(id).await {
        Ok(()) => {
            let _ = repo
                .audit(dashboard_user_actor(), "foundry.idea.delete", id, json!({}))
                .await;
            format!("Deleted {id}.")
        }
        Err(err) => format!("Failed to delete {id}: {err}"),
    }
}

struct ForgeLiveGateAdapter<D: FoundryDb> {
    repo: Repo<D>,
    code_path: PathBuf,
    remote: crate::prs::remote::Remote,
}

impl<D: FoundryDb + 'static> crate::mcp::foundry_prs::LiveMergeGate for ForgeLiveGateAdapter<D> {
    fn merge_state(
        &self,
        pr_number: u64,
    ) -> Result<crate::foundry::forge::MergeState, crate::foundry::forge::ForgeError> {
        match self.remote.provider {
            crate::prs::VcsProvider::GitHub => forge::ForgeClient::merge_state(
                &GhCli::system(self.code_path.clone(), self.remote.clone()),
                pr_number,
            ),
            crate::prs::VcsProvider::GitLab => forge::ForgeClient::merge_state(
                &GlabCli::system(self.code_path.clone(), self.remote.clone()),
                pr_number,
            ),
        }
    }

    fn list_checks(
        &self,
        head_sha: &str,
    ) -> Result<Vec<crate::foundry::forge::Check>, crate::foundry::forge::ForgeError> {
        match self.remote.provider {
            crate::prs::VcsProvider::GitHub => forge::ForgeClient::list_checks(
                &GhCli::system(self.code_path.clone(), self.remote.clone()),
                head_sha,
            ),
            crate::prs::VcsProvider::GitLab => forge::ForgeClient::list_checks(
                &GlabCli::system(self.code_path.clone(), self.remote.clone()),
                head_sha,
            ),
        }
    }

    fn merge_pr(
        &self,
        pr_number: u64,
        head_sha: &str,
        force: bool,
    ) -> Result<(), crate::foundry::forge::ForgeError> {
        if force {
            return Err(crate::foundry::forge::ForgeError::InvalidInput(
                "force merge is not permitted from quick TUI action",
            ));
        }
        let rt = tokio::runtime::Handle::try_current()
            .map_err(|_| crate::foundry::forge::ForgeError::Cli("no async runtime"))?;
        let state = crate::mcp::foundry_prs::LiveMergeGate::merge_state(self, pr_number)?;
        if !state.open
            || state.draft
            || state.blocked
            || state.mergeable != crate::foundry::forge::Mergeable::Yes
            || state.head_sha != head_sha
            || state.review != crate::foundry::forge::ReviewDecision::Approved
        {
            return Err(crate::foundry::forge::ForgeError::InvalidInput(
                "live forge gate rejected merge",
            ));
        }
        let checks = crate::mcp::foundry_prs::LiveMergeGate::list_checks(self, head_sha)?;
        let ci = crate::foundry::forge::summarize(&checks).status;
        if ci != crate::prs::CiStatus::Passed {
            return Err(crate::foundry::forge::ForgeError::InvalidInput(
                "live CI checks have not passed",
            ));
        }
        let evidence = crate::prs::gated_merge::MergeGateEvidence {
            provider: self.remote.provider,
            pr_number,
            head_sha: state.head_sha,
            review_rounds: 1,
            open_review_issues: 0,
            ci_status: ci,
            staging_status: crate::prs::gated_merge::StagingGate::NotConfigured,
        };
        tokio::task::block_in_place(|| {
            rt.block_on(async {
                match self.remote.provider {
                    crate::prs::VcsProvider::GitHub => forge::ForgeClient::merge_pr(
                        &GhCli::system(self.code_path.clone(), self.remote.clone()),
                        &self.repo,
                        &evidence,
                    )
                    .await
                    .map(|_| ()),
                    crate::prs::VcsProvider::GitLab => forge::ForgeClient::merge_pr(
                        &GlabCli::system(self.code_path.clone(), self.remote.clone()),
                        &self.repo,
                        &evidence,
                    )
                    .await
                    .map(|_| ()),
                }
            })
        })
    }
}

async fn build_live_merge_gate<D: FoundryDb + 'static>(
    workspace: &Path,
    config: &FactoryConfig,
    repo: &Repo<D>,
    pr_id: &str,
) -> Option<Box<dyn crate::mcp::foundry_prs::LiveMergeGate>> {
    let pr = repo.get::<PullRequestRecord>(pr_id).await.ok()??;
    let code_path = if let Some(ref rid) = pr.repo_id
        && let Ok(Some(rec)) = repo.get::<RepoRecord>(rid).await
    {
        let candidate = PathBuf::from(&rec.path);
        if candidate.is_absolute() {
            candidate
        } else {
            workspace.join(candidate)
        }
    } else {
        workspace.to_path_buf()
    };
    let remote = forge::select(config, &code_path).ok()?;
    Some(Box::new(ForgeLiveGateAdapter {
        repo: repo.clone(),
        code_path,
        remote,
    }))
}

fn agent_session_active() -> bool {
    crate::factory::approval::AGENT_ENV_VARS
        .iter()
        .any(|var| std::env::var(var).is_ok_and(|v| !v.trim().is_empty()))
}

pub async fn execute_tui_open_pr<D: FoundryDb>(
    repo: &Repo<D>,
    pr_id: &str,
    platform: &str,
    spawner: &dyn crate::ui::link::UrlSpawner,
) -> String {
    let user = Actor {
        kind: ActorKind::User,
        id: "user".to_string(),
    };
    let Ok(Some(pr)) = repo.get::<PullRequestRecord>(pr_id).await else {
        return format!("PR {pr_id} not found.");
    };
    match crate::ui::link::open_pr_url(&pr.url, platform, spawner) {
        Ok(()) => {
            let _ = repo
                .audit(
                    user,
                    "foundry.pr.open_url",
                    pr_id,
                    json!({ "pr_number": pr.pr_number }),
                )
                .await;
            format!("Opened PR #{} in browser.", pr.pr_number)
        }
        Err(err) => {
            let _ = repo
                .audit(
                    user,
                    "foundry.pr.open_url_denied",
                    pr_id,
                    json!({ "reason": err.to_string() }),
                )
                .await;
            format!("Refused PR #{} link: {err}", pr.pr_number)
        }
    }
}

pub async fn execute_tui_approve_pr<D: FoundryDb>(repo: &Repo<D>, pr_id: &str) -> String {
    let user = Actor {
        kind: ActorKind::User,
        id: "user".to_string(),
    };
    if agent_session_active() {
        let _ = repo
            .audit(
                user,
                "foundry.pr.approve_denied",
                pr_id,
                json!({ "reason": "agent_env" }),
            )
            .await;
        return "PR approval requires a direct user session (not an agent terminal).".to_string();
    }
    let Ok(Some(mut pr)) = repo.get::<PullRequestRecord>(pr_id).await else {
        return format!("PR {pr_id} not found.");
    };
    if pr.state != PrState::Open {
        let _ = repo
            .audit(
                user,
                "foundry.pr.approve_denied",
                pr_id,
                json!({ "reason": "not_open", "state": format!("{:?}", pr.state) }),
            )
            .await;
        return format!(
            "PR #{} is {:?}; only open PRs can be approved.",
            pr.pr_number, pr.state
        );
    }
    pr.review_status = "APPROVED".to_string();
    if let Err(err) = repo.put(pr.clone()).await {
        return format!("Approve failed for PR #{}: {err}", pr.pr_number);
    }
    let _ = repo
        .audit(
            user,
            "foundry.pr.approve",
            pr_id,
            json!({ "pr_number": pr.pr_number, "head_sha": pr.head_sha }),
        )
        .await;
    format!("Approved PR #{} (recorded as user action).", pr.pr_number)
}

async fn validate_pr_for_merge<D: FoundryDb>(
    repo: &Repo<D>,
    pr: &PullRequestRecord,
    gate: &dyn crate::mcp::foundry_prs::LiveMergeGate,
    user: &Actor,
) -> Result<String, String> {
    if pr.state != PrState::Open {
        let _ = repo
            .audit(
                user.clone(),
                "foundry.pr.merge_denied",
                &pr.id,
                json!({ "reason": "not_open", "state": format!("{:?}", pr.state) }),
            )
            .await;
        return Err(format!(
            "PR #{} is {:?}; cannot merge.",
            pr.pr_number, pr.state
        ));
    }
    if pr.open_review_issues.unwrap_or(0) > 0 {
        let _ = repo
            .audit(
                user.clone(),
                "foundry.pr.merge_denied",
                &pr.id,
                json!({ "reason": "open_review_issues", "count": pr.open_review_issues }),
            )
            .await;
        return Err(format!(
            "Merge blocked for PR #{}: {} open review issue(s).",
            pr.pr_number,
            pr.open_review_issues.unwrap_or(0)
        ));
    }
    let state = match gate.merge_state(pr.pr_number) {
        Ok(s) => s,
        Err(err) => {
            let _ = repo
                .audit(
                    user.clone(),
                    "foundry.pr.merge_denied",
                    &pr.id,
                    json!({ "reason": "forge_error", "error": err.to_string() }),
                )
                .await;
            return Err(format!("Merge failed checking PR #{}: {err}", pr.pr_number));
        }
    };
    if !state.open
        || state.draft
        || state.blocked
        || state.mergeable != crate::foundry::forge::Mergeable::Yes
    {
        let _ = repo
            .audit(
                user.clone(),
                "foundry.pr.merge_denied",
                &pr.id,
                json!({
                    "reason": "not_mergeable",
                    "open": state.open,
                    "draft": state.draft,
                    "blocked": state.blocked,
                    "mergeable": format!("{:?}", state.mergeable),
                }),
            )
            .await;
        return Err(format!(
            "Merge blocked for PR #{}: open={} draft={} blocked={} mergeable={:?}.",
            pr.pr_number, state.open, state.draft, state.blocked, state.mergeable
        ));
    }
    if state.head_sha != pr.head_sha {
        let _ = repo
            .audit(
                user.clone(),
                "foundry.pr.merge_denied",
                &pr.id,
                json!({ "reason": "stale_head_sha", "expected": pr.head_sha, "actual": state.head_sha }),
            )
            .await;
        return Err(format!(
            "Merge blocked for PR #{}: head SHA moved (stale).",
            pr.pr_number
        ));
    }
    let checks = match gate.list_checks(&state.head_sha) {
        Ok(c) => c,
        Err(err) => {
            let _ = repo
                .audit(
                    user.clone(),
                    "foundry.pr.merge_denied",
                    &pr.id,
                    json!({ "reason": "checks_error", "error": err.to_string() }),
                )
                .await;
            return Err(format!(
                "Merge failed listing checks for PR #{}: {err}",
                pr.pr_number
            ));
        }
    };
    let ci = crate::foundry::forge::summarize(&checks).status;
    let review_ok = state.review == crate::foundry::forge::ReviewDecision::Approved;
    if ci != crate::prs::CiStatus::Passed || !review_ok {
        let _ = repo
            .audit(
                user.clone(),
                "foundry.pr.merge_denied",
                &pr.id,
                json!({ "reason": "gates_unmet", "ci": format!("{ci:?}"), "review": format!("{:?}", state.review) }),
            )
            .await;
        return Err(format!(
            "Merge blocked for PR #{}: CI={ci:?} review={:?}.",
            pr.pr_number, state.review
        ));
    }
    Ok(state.head_sha)
}

pub async fn execute_tui_merge_pr<D: FoundryDb>(
    repo: &Repo<D>,
    pr_id: &str,
    gate: Option<&dyn crate::mcp::foundry_prs::LiveMergeGate>,
) -> String {
    let user = Actor {
        kind: ActorKind::User,
        id: "user".to_string(),
    };
    if agent_session_active() {
        let _ = repo
            .audit(
                user,
                "foundry.pr.merge_denied",
                pr_id,
                json!({ "reason": "agent_env" }),
            )
            .await;
        return "PR merge requires a direct user session (not an agent terminal).".to_string();
    }
    let Ok(Some(mut pr)) = repo.get::<PullRequestRecord>(pr_id).await else {
        return format!("PR {pr_id} not found.");
    };
    let Some(gate) = gate else {
        let _ = repo
            .audit(
                user,
                "foundry.pr.merge_denied",
                pr_id,
                json!({ "reason": "forge_unavailable" }),
            )
            .await;
        return format!(
            "Merge blocked for PR #{}: no live forge gate available.",
            pr.pr_number
        );
    };
    let head_sha = match validate_pr_for_merge(repo, &pr, gate, &user).await {
        Ok(sha) => sha,
        Err(msg) => return msg,
    };
    let _ = repo
        .audit(
            user.clone(),
            "foundry.pr.merge",
            pr_id,
            json!({ "pr_number": pr.pr_number, "head_sha": head_sha, "phase": "pre_merge" }),
        )
        .await;
    if let Err(err) = gate.merge_pr(pr.pr_number, &head_sha, false) {
        let _ = repo
            .audit(
                user,
                "foundry.pr.merge_failed",
                pr_id,
                json!({ "error": err.to_string() }),
            )
            .await;
        return format!("Merge failed for PR #{}: {err}", pr.pr_number);
    }
    pr.state = PrState::Merged;
    pr.ci_status = "PASSED".to_string();
    let _ = repo.put(pr.clone()).await;
    let _ = repo
        .audit(
            user,
            "foundry.pr.merge",
            pr_id,
            json!({ "pr_number": pr.pr_number, "head_sha": head_sha, "phase": "completed" }),
        )
        .await;
    format!(
        "Merged PR #{} at {}.",
        pr.pr_number,
        &head_sha[..head_sha.len().min(7)]
    )
}

async fn execute_tui_merge_set<D: FoundryDb + 'static>(
    workspace: &Path,
    config: &FactoryConfig,
    repo: &Repo<D>,
    group: &str,
) -> String {
    let user = Actor {
        kind: ActorKind::User,
        id: "user".to_string(),
    };
    if agent_session_active() {
        let _ = repo
            .audit(
                user,
                "foundry.pr.merge_set_denied",
                group,
                json!({ "reason": "agent_env" }),
            )
            .await;
        return "Merge set requires a direct user session (not an agent terminal).".to_string();
    }
    let Ok(mut prs) = repo.list::<PullRequestRecord>().await else {
        let _ = repo
            .audit(
                user,
                "foundry.pr.merge_set_denied",
                group,
                json!({ "reason": "store_error" }),
            )
            .await;
        return format!("Could not read PRs for merge set '{group}'.");
    };
    prs.retain(|pr| pr.state == PrState::Open && pr.merge_set.as_deref() == Some(group));
    prs.sort_by_key(|pr| (pr.merge_order.unwrap_or(999), pr.pr_number));
    if prs.is_empty() {
        let _ = repo
            .audit(
                user,
                "foundry.pr.merge_set_denied",
                group,
                json!({ "reason": "empty" }),
            )
            .await;
        return format!("No open PRs in merge set '{group}'.");
    }
    // Pre-validate every PR in the set before merging any PR.
    let mut gates = Vec::with_capacity(prs.len());
    for pr in &prs {
        let Some(gate) = build_live_merge_gate(workspace, config, repo, &pr.id).await else {
            let _ = repo
                .audit(
                    user.clone(),
                    "foundry.pr.merge_set_denied",
                    group,
                    json!({ "reason": "forge_unavailable", "pr_id": pr.id }),
                )
                .await;
            return format!(
                "Merge set '{group}' blocked before merge: no live forge gate for PR #{}.",
                pr.pr_number
            );
        };
        if let Err(msg) = validate_pr_for_merge(repo, pr, gate.as_ref(), &user).await {
            return format!("Merge set '{group}' blocked before merge: {msg}");
        }
        gates.push(gate);
    }
    let mut merged = Vec::new();
    for (pr, gate) in prs.into_iter().zip(gates) {
        let msg = execute_tui_merge_pr(repo, &pr.id, Some(gate.as_ref())).await;
        if msg.starts_with("Merged PR #") {
            merged.push(format!("#{}", pr.pr_number));
        } else {
            return format!(
                "Merge set '{group}' stopped after [{}]: {msg}",
                merged.join(", ")
            );
        }
    }
    format!("Merge set '{group}' merged: {}.", merged.join(", "))
}

pub async fn execute_save_session<D: FoundryDb>(
    repo: &Repo<D>,
    tui_state: FoundryTuiState,
) -> String {
    let user = Actor {
        kind: ActorKind::User,
        id: "user".to_string(),
    };
    match repo.put_tui_state(tui_state).await {
        Ok(()) => {
            let _ = repo
                .audit(
                    user,
                    "foundry.session.save",
                    "tui_state",
                    json!({ "ok": true }),
                )
                .await;
            "Session saved (TUI state flushed to store).".to_string()
        }
        Err(err) => {
            let _ = repo
                .audit(
                    user,
                    "foundry.session.save_failed",
                    "tui_state",
                    json!({ "error": err.to_string() }),
                )
                .await;
            format!("Session save failed: {err}")
        }
    }
}

pub async fn execute_update_foundry<D: FoundryDb>(workspace: &Path, repo: &Repo<D>) -> String {
    let user = Actor {
        kind: ActorKind::User,
        id: "user".to_string(),
    };
    if agent_session_active() {
        let _ = repo
            .audit(
                user,
                "foundry.update_denied",
                "run.sh",
                json!({ "reason": "agent_env" }),
            )
            .await;
        return "Update requires a direct user session (not an agent terminal).".to_string();
    }
    let _ = repo
        .audit(
            user.clone(),
            "foundry.update.started",
            "run.sh",
            json!({ "mode": "fetch-only" }),
        )
        .await;
    let msg = match crate::ui::link::run_workspace_update_check(workspace).await {
        Ok(true) => {
            "Foundry & tandem update check completed. Restart if a newer version was installed."
                .to_string()
        }
        Ok(false) => "Update check failed (non-zero exit).".to_string(),
        Err(err) => format!("Update failed: {err}"),
    };
    let _ = repo
        .audit(
            user,
            "foundry.update.finished",
            "run.sh",
            json!({ "message": &msg }),
        )
        .await;
    msg
}

#[cfg(test)]
mod tui_pr_action_tests {
    use super::*;
    use crate::foundry::forge::{Check, ForgeError, MergeState, ReviewDecision};
    use crate::foundry::store::FakeFoundryDb;
    use crate::prs::CiStatus;
    use std::sync::Mutex;

    struct RecordingSpawner {
        calls: Mutex<Vec<String>>,
    }

    impl crate::ui::link::UrlSpawner for RecordingSpawner {
        fn spawn(&self, _program: &str, args: &[&str]) -> std::io::Result<()> {
            self.calls.lock().unwrap().push(args.join(" "));
            Ok(())
        }
    }

    struct StubGate {
        state: MergeState,
        checks: Vec<Check>,
    }

    impl crate::mcp::foundry_prs::LiveMergeGate for StubGate {
        fn merge_state(&self, _pr: u64) -> Result<MergeState, ForgeError> {
            Ok(self.state.clone())
        }
        fn list_checks(&self, _sha: &str) -> Result<Vec<Check>, ForgeError> {
            Ok(self.checks.clone())
        }
        fn merge_pr(&self, _pr: u64, _sha: &str, _force: bool) -> Result<(), ForgeError> {
            Ok(())
        }
    }

    fn open_pr(id: &str, num: u64, url: &str) -> PullRequestRecord {
        PullRequestRecord {
            id: id.into(),
            task: None,
            provider: crate::foundry::store::models::VcsProvider::Github,
            pr_number: num,
            url: url.into(),
            head_branch: "feature/x".into(),
            head_sha: "a".repeat(40),
            ci_status: "PASS".into(),
            review_status: "PENDING".into(),
            staging_status: "PENDING".into(),
            state: PrState::Open,
            review_rounds: 0,
            open_review_issues: None,
            waiting_ci_since: None,
            title: None,
            author: None,
            repo_id: None,
            room_id: None,
            merge_set: None,
            merge_order: None,
            additions: 1,
            deletions: 0,
            diff_preview: None,
        }
    }

    #[tokio::test]
    async fn open_pr_url_rejects_malicious_urls_and_allows_valid_pr() {
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        repo.put(open_pr("bad", 1, "javascript:alert(1)"))
            .await
            .unwrap();
        repo.put(open_pr("good", 42, "https://github.com/org/repo/pull/42"))
            .await
            .unwrap();
        let spawner = RecordingSpawner {
            calls: Mutex::new(Vec::new()),
        };

        let denied = execute_tui_open_pr(&repo, "bad", "macos", &spawner).await;
        assert!(denied.contains("Refused"));
        assert!(spawner.calls.lock().unwrap().is_empty());

        let allowed = execute_tui_open_pr(&repo, "good", "macos", &spawner).await;
        assert!(allowed.contains("Opened PR #42"));
        assert_eq!(
            *spawner.calls.lock().unwrap(),
            vec!["https://github.com/org/repo/pull/42"]
        );
    }

    #[tokio::test]
    async fn approve_and_merge_enforce_user_audit_and_live_gates() {
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        repo.put(open_pr("pr-1", 7, "https://github.com/org/repo/pull/7"))
            .await
            .unwrap();

        let approved = execute_tui_approve_pr(&repo, "pr-1").await;
        assert!(approved.contains("Approved PR #7"));
        let pr = repo
            .get::<PullRequestRecord>("pr-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pr.review_status, "APPROVED");

        let stale = StubGate {
            state: MergeState {
                open: true,
                draft: false,
                mergeable: crate::foundry::forge::Mergeable::Yes,
                blocked: false,
                head_sha: "b".repeat(40),
                review: ReviewDecision::Approved,
            },
            checks: vec![],
        };
        let blocked = execute_tui_merge_pr(&repo, "pr-1", Some(&stale)).await;
        assert!(blocked.contains("stale"));

        let failing_ci = StubGate {
            state: MergeState {
                open: true,
                draft: false,
                mergeable: crate::foundry::forge::Mergeable::Yes,
                blocked: false,
                head_sha: "a".repeat(40),
                review: ReviewDecision::Approved,
            },
            checks: vec![Check {
                id: "1".into(),
                run_id: "1".into(),
                name: "ci".into(),
                workflow: "ci".into(),
                status: CiStatus::Failed,
                conclusion: Some("failure".into()),
                failure: None,
                started_at: None,
                completed_at: None,
                url: String::new(),
            }],
        };
        let blocked_ci = execute_tui_merge_pr(&repo, "pr-1", Some(&failing_ci)).await;
        assert!(blocked_ci.contains("Merge blocked"));

        let green = StubGate {
            state: MergeState {
                open: true,
                draft: false,
                mergeable: crate::foundry::forge::Mergeable::Yes,
                blocked: false,
                head_sha: "a".repeat(40),
                review: ReviewDecision::Approved,
            },
            checks: vec![Check {
                id: "1".into(),
                run_id: "1".into(),
                name: "ci".into(),
                workflow: "ci".into(),
                status: CiStatus::Passed,
                conclusion: Some("success".into()),
                failure: None,
                started_at: None,
                completed_at: None,
                url: String::new(),
            }],
        };
        let merged = execute_tui_merge_pr(&repo, "pr-1", Some(&green)).await;
        assert!(merged.contains("Merged PR #7"));
        assert_eq!(
            repo.get::<PullRequestRecord>("pr-1")
                .await
                .unwrap()
                .unwrap()
                .state,
            PrState::Merged
        );
    }
}

#[cfg(all(test, unix))]
mod command_log_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::foundry::runner::RunnerEvent;
    use crate::foundry::runner::env::SignIn;
    use crate::foundry::runner::installed::InstalledRunner;
    use crate::foundry::runner::mock::MockAgentRunner;
    use crate::foundry::store::FakeFoundryDb;
    use crate::foundry::store::models::FactoryStatus;
    use crate::foundry::tui::dashboard::{DashboardEffect, FocusZone, FoundryDashboard};
    use crate::foundry::tui::logs_panel::LogLevel;

    #[tokio::test]
    async fn command_lines_and_replies_show_under_any_repo_scope() {
        let root = std::env::temp_dir().join(format!("tandem-cmd-log-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
        let agents = InstalledRunner::discover(repo.clone(), root.clone(), SignIn::ApiKey);
        let executor = Arc::new(
            Executor::with_agents(repo.clone(), sync, root.clone(), Arc::new(agents)).with_env(
                Arc::new(|name| (name == "TANDEM_ROLE").then(|| "orchestrator".to_string())),
            ),
        );
        let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
        dash.repo_scope = "proving-grounds".to_string();
        dash.logs
            .push("LIVE", LogLevel::Info, "other-repo", "elsewhere");
        let (tx, mut rx) = mpsc::channel(8);
        let secret = "sk-ant-api03-SECRETCOMMANDTOKEN1234567890abcdef";
        for raw in [
            "/retry I#1".to_string(),
            "/nope".to_string(),
            "/help".to_string(),
            "/status".to_string(),
            format!("/idea {secret}"),
        ] {
            execute_dashboard_command(&raw, &mut dash, &repo, &executor, tx.clone()).await;
        }
        for _ in 0..2 {
            let (level, line, done) = rx.recv().await.unwrap();
            apply_command_reply(&mut dash, level, &line, done);
        }

        let shown: Vec<&str> = dash
            .logs
            .visible(&dash.repo_scope)
            .iter()
            .map(|entry| entry.message.as_str())
            .collect();
        let all = shown.join("\n");
        for expected in ["/retry I#1", "/nope", "/help", "status=", "/idea"] {
            assert!(all.contains(expected), "{expected} is hidden: {all}");
        }
        assert_eq!(all.matches("agent's terminal").count(), 2, "{all}");
        assert!(!all.contains("elsewhere"), "{all}");
        assert!(!all.contains("SECRETCOMMANDTOKEN"), "{all}");
        let _ = std::fs::remove_dir_all(&root);
    }

    const REPORT: &str = "# Feasibility: dark mode\n<!-- feasibility: {\"verdict\": \"feasible\", \"effort\": \"M\", \"recommended\": \"A\", \"unknowns\": 0} -->\n\n**Verdict**: Feasible — one stylesheet\n**Effort**: M — three components\n\n## Approaches\n| | Approach | Pros | Cons | Effort |\n|---|---|---|---|---|\n| A (Recommended) | CSS variables | a | b | M |\n\n## Risks & regressions\n- none known\n";
    const TASK: &str = "# t-001: Theme tokens\n\n## Objectives\n- [ ] do it\n\n## Affected Paths\n- `web/theme`\n\n## Depends On\n- None\n\n## Status\n- [ ] Pending\n";

    type Replies = mpsc::Receiver<(LogLevel, String, bool)>;
    type MockExecutor = Arc<Executor<FakeFoundryDb, MockAgentRunner>>;

    struct Screen {
        dash: FoundryDashboard,
        repo: Repo<FakeFoundryDb>,
        executor: MockExecutor,
        tx: mpsc::Sender<(LogLevel, String, bool)>,
        rx: Replies,
    }

    impl Screen {
        /// Presses `code`, then does what the dashboard's loop does with the effect.
        async fn press(&mut self, code: KeyCode) {
            let effect = self
                .dash
                .handle_key(KeyEvent::new(code, KeyModifiers::NONE));
            if let Some(action) = decision(&mut self.dash, &effect) {
                run_action(&mut self.dash, &self.executor, action, self.tx.clone());
                self.settle().await;
            } else if let DashboardEffect::RunCommand(raw) = effect {
                execute_dashboard_command(
                    &raw,
                    &mut self.dash,
                    &self.repo,
                    &self.executor,
                    self.tx.clone(),
                )
                .await;
                if self.dash.command_pane.is_running() {
                    self.settle().await;
                }
            }
        }

        async fn command(&mut self, text: &str) {
            self.dash.focus = FocusZone::Command;
            for c in text.chars() {
                self.press(KeyCode::Char(c)).await;
            }
            self.press(KeyCode::Enter).await;
            self.press(KeyCode::Esc).await;
        }

        /// Waits for the running action's last reply, then reloads from the store.
        async fn settle(&mut self) {
            loop {
                let (level, line, done) =
                    tokio::time::timeout(Duration::from_secs(60), self.rx.recv())
                        .await
                        .expect("a reply")
                        .unwrap();
                apply_command_reply(&mut self.dash, level, &line, done);
                if done {
                    break;
                }
            }
            self.dash.snapshot = load_snapshot(&self.repo).await.unwrap();
        }

        fn text(&mut self) -> String {
            let area = ratatui::layout::Rect::new(0, 0, 160, 50);
            let mut buf = ratatui::buffer::Buffer::empty(area);
            self.dash.render(area, &mut buf);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        fn logs(&self) -> String {
            let entries = self.dash.logs.visible("ALL");
            let lines: Vec<&str> = entries.iter().map(|e| e.message.as_str()).collect();
            lines.join("\n")
        }
    }

    fn screen(root: &Path, agents: &MockAgentRunner, repo: Repo<FakeFoundryDb>) -> Screen {
        let sync = Arc::new(MarkdownSync::new(repo.clone(), root));
        let executor = Executor::with_agents(
            repo.clone(),
            sync,
            root.to_path_buf(),
            Arc::new(agents.clone()),
        )
        .with_lint(Arc::new(|_, _| Ok(())))
        .with_env(Arc::new(|_| None));
        let (tx, rx) = mpsc::channel(64);
        Screen {
            dash: FoundryDashboard::new(FactoryConfig::default(), true),
            repo,
            executor: Arc::new(executor),
            tx,
            rx,
        }
    }

    fn done() -> Vec<RunnerEvent> {
        vec![RunnerEvent::Completed {
            summary: "Done.".into(),
            files_changed: vec![],
        }]
    }

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn workspace() -> (Folder, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tandem-dash-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.canonicalize().unwrap();
        let dir = Folder(root.clone());
        for sub in ["specs/feasibility", "sprints"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        let skills = Path::new(env!("CARGO_MANIFEST_DIR")).join("../templates/skills");
        for sub in ["pm-new-sprint/scripts", "pm-new-sprint/assets"] {
            let to = root.join(".agents/skills").join(sub);
            std::fs::create_dir_all(&to).unwrap();
            for entry in std::fs::read_dir(skills.join(sub)).unwrap().flatten() {
                if entry.file_type().unwrap().is_file() {
                    std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
                }
            }
        }
        for sub in ["objects", "refs/heads"] {
            std::fs::create_dir_all(root.join(".git").join(sub)).unwrap();
        }
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        (dir, root)
    }

    #[tokio::test]
    async fn the_dashboard_takes_an_idea_to_a_started_sprint() {
        let (_dir, root) = workspace();
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        let agents = MockAgentRunner::new().recording(repo.clone());
        let mut screen = screen(&root, &agents, repo);

        let report = root.join("specs/feasibility/dark.md");
        agents.push_effect(done(), move || std::fs::write(report, REPORT).unwrap());
        screen.command("/idea add dark mode").await;

        screen.press(KeyCode::Char('i')).await;
        let shown = screen.text();
        assert!(shown.contains("I#1 CHOOSE A DIRECTION"), "{shown}");
        assert!(shown.contains("[1] CSS variables"), "{shown}");

        let plan = root.join("specs/p-001-web");
        agents.push_effect(done(), move || {
            std::fs::create_dir_all(&plan).unwrap();
            let body = "# Implementation Plan: Dark mode\n\n## Tasks\n- [ ] t-001: [New Feature] Theme tokens\n\n## Open Questions\n- None\n";
            std::fs::write(plan.join("impl.md"), body).unwrap();
            std::fs::write(plan.join("t-001.md"), TASK).unwrap();
            let tasks = json!({ "tasks": [{
                "code": "t-001", "title": "Theme tokens", "owned_paths": ["web/theme"],
                "depends_on": [], "verify_cmd": null
            }] });
            std::fs::write(plan.join("tasks.json"), tasks.to_string()).unwrap();
        });
        screen.press(KeyCode::Char('1')).await;
        assert!(screen.text().contains("Choose for I#1: CSS variables"));
        screen.press(KeyCode::Enter).await;
        let logs = screen.logs();
        assert!(logs.contains("[PLAN REVIEW] p-001-web"), "{logs}");
        assert!(logs.contains("t-001 Theme tokens"), "{logs}");

        screen.command("/build").await;
        screen.press(KeyCode::Char('2')).await;
        let shown = screen.text();
        assert!(shown.contains("[1] Yes, create a sprint for"), "{shown}");
        assert!(shown.contains("[2] No"), "{shown}");
        screen.press(KeyCode::Char('1')).await;

        let state = screen.repo.factory_state().await.unwrap();
        assert_eq!(
            state.status,
            FactoryStatus::ExecutingSprint,
            "{}",
            screen.logs()
        );
        let audits: Vec<AuditRecord> = screen.repo.list().await.unwrap();
        for expected in ["choose", "answer", "build"] {
            assert!(
                audits
                    .iter()
                    .any(|a| a.action == "foundry.command" && a.subject == expected),
                "{expected} is not in the audit log"
            );
        }
    }

    #[tokio::test]
    async fn an_answer_puts_the_blocked_task_back_in_the_queue() {
        let (_dir, root) = workspace();
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()));
        let task = json!({
            "code": "t-001", "title": "Blocked", "owned_paths": [], "depends_on": [],
            "status": "BLOCKED_USER", "objectives_done": 0, "objectives_total": 0,
            "progress_pct": 0.0, "retry_count": 0, "review_rounds": 0
        });
        let mut task: TaskRecord = serde_json::from_value(task).unwrap();
        task.id = "p-001-web/t-001".into();
        repo.put(task).await.unwrap();
        repo.put(QuestionRecord {
            id: "question-1".into(),
            sprint: None,
            task: Some("p-001-web/t-001".into()),
            kind: crate::foundry::store::models::QuestionKind::Decision,
            prompt: "Which colour?".into(),
            options: vec!["Blue".into(), "Green".into(), "Red".into(), "Grey".into()],
            answer: None,
            kb_checked_paths: Vec::new(),
            kb_vagueness_reason: None,
            status: QuestionStatus::Pending,
            actor: dashboard_user_actor(),
            severity: None,
            progress_pct: 0,
            resolved_at: None,
            repo_id: None,
            room_id: None,
            priority: None,
        })
        .await
        .unwrap();
        let mut screen = screen(&root, &MockAgentRunner::new(), repo);
        screen.dash.snapshot = load_snapshot(&screen.repo).await.unwrap();

        screen.press(KeyCode::Char('2')).await;
        assert!(screen.text().contains("[4] Grey"));
        screen.press(KeyCode::Char('4')).await;

        let question: QuestionRecord = screen.repo.get("question-1").await.unwrap().unwrap();
        assert_eq!(question.status, QuestionStatus::Answered);
        assert_eq!(question.answer.as_deref(), Some("Grey"));
        let task: TaskRecord = screen.repo.get("p-001-web/t-001").await.unwrap().unwrap();
        assert_eq!(task.status, TaskStatus::Queued);
    }
}
