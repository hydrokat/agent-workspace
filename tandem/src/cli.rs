use std::io::{IsTerminal, Write};
use std::path::Path;

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};

use crate::adapters::AgentSpec;
use crate::config::{Config, LaunchMode};
use crate::state::SavedState;
use crate::tmux::client::TmuxClient;
use crate::tmux::layout::SESSION;

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error("command not implemented yet")]
    NotImplemented,
    #[error(transparent)]
    Anyhow(#[from] anyhow::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Parser, Debug, PartialEq, Eq)]
#[command(
    name = "tandem",
    bin_name = "tandem",
    version = env!("CARGO_PKG_VERSION"),
    about = "Launch planner and implementer AI CLIs side-by-side in tmux.",
    disable_help_subcommand = true
)]
pub struct Cli {
    #[arg(
        long,
        help = "resume the saved session without asking",
        conflicts_with = "fresh"
    )]
    pub resume: bool,

    #[arg(
        long,
        help = "start blank with new conversations, without asking (the saved session is replaced)",
        conflicts_with = "resume"
    )]
    pub fresh: bool,

    #[arg(long, help = "start in Factory Mode (deprecated)")]
    pub factory: bool,

    #[arg(
        long,
        help = "open a session whose main window runs the Foundry dashboard",
        conflicts_with = "factory"
    )]
    pub foundry: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum Command {
    #[command(about = "add an agent to the running session (opened by the add-agent key)")]
    AddAgent,

    #[command(about = "switch agent tab in the focused column")]
    Tab(TabArgs),

    #[command(about = "focus a column or the status window")]
    Focus(FocusArgs),

    #[command(about = "close the focused or target agent")]
    CloseAgent(CloseAgentArgs),

    #[command(about = "handle tmux pane-died hook")]
    PaneDied(PaneDiedArgs),

    #[command(about = "restart an exited agent")]
    Restart,

    #[command(about = "redraw tab titles")]
    Refresh,

    #[command(about = "re-stack columns for the terminal size")]
    Reflow,

    #[command(about = "reset pane sizes to the defaults")]
    ResetLayout,

    #[command(about = "detach or quit")]
    Quit,

    #[command(about = "show the key help")]
    Help,

    #[command(about = "open help once on first attach")]
    FirstRun,

    #[command(about = "run the status window")]
    Status,

    #[command(about = "show what changed in the last update")]
    WhatsNew,

    #[command(about = "update tandem and the workspace; agents keep running (F10 menu)")]
    Update(UpdateArgs),

    #[command(about = "dispatch a status-bar or pane-menu click action")]
    Click(ClickArgs),

    #[command(about = "open the agent menu for a clicked column title")]
    ClickTab(ClickTabArgs),

    #[command(about = "Claude Code statusline hook: record quota, then run your own statusline")]
    QuotaFeed,

    #[command(about = "print the quota line shown under the window")]
    QuotaLine,

    #[command(about = "save the session state and end the session")]
    SaveExit,

    #[command(about = "end the session and delete the saved state")]
    DiscardExit,

    #[command(about = "restart tandem's own windows on the installed code")]
    Reload,

    #[command(about = "empty-column placeholder")]
    Placeholder(PlaceholderArgs),

    #[command(about = "run the agent sidebar")]
    Sidebar,

    #[command(about = "show an agent in the main window")]
    Show(ShowArgs),

    #[command(about = "select an agent or toggle it in the grid")]
    Select(SelectArgs),

    #[command(about = "scroll the multi-agent grid")]
    GridScroll(GridScrollArgs),

    #[command(about = "run the grid overflow scrollbar")]
    Gridbar,

    #[command(about = "equalize pane split or reset border to default")]
    Equalize(EqualizeArgs),

    #[command(about = "reset UI layout, sizes, grid and sidebar to defaults")]
    ResetUi,

    #[command(about = "output workspace snapshot in JSON format")]
    Snapshot(SnapshotArgs),

    #[command(about = "answer an agent coordination query")]
    AnswerQuery(AnswerQueryArgs),

    #[command(about = "list host network IPs and active workspaces")]
    ListIps(ListIpsArgs),

    #[command(about = "rename the current workspace to a custom label")]
    RenameWorkspace(RenameWorkspaceArgs),

    #[command(about = "rename an agent to a custom label")]
    RenameAgent(RenameAgentArgs),

    #[command(about = "Factory Mode commands (deprecated): ideas, events, status, rebuild")]
    Factory(crate::factory::commands::FactoryArgs),

    #[command(
        hide = true,
        about = "show the tandem-web connect QR code (used by the Web tab popup)"
    )]
    WebQr,

    #[command(about = "list pull requests for the workspace repositories")]
    Prs(PrsArgs),

    #[command(about = "browse specs, tasks, sprints, ideas and feasibility reports")]
    Planning,

    #[command(about = "open the Foundry dashboard for this workspace")]
    Foundry(crate::foundry::orchestrator::act::FoundryArgs),

    #[command(about = "install the Foundry's agent: its script, and the locked packages from npm")]
    AgentSetup(AgentSetupArgs),

    #[command(about = "check what the Foundry needs: tandem, Bun, the agent and Claude Code")]
    SelfCheck(SelfCheckArgs),

    #[command(about = "manage the shared workspace store service")]
    Store(crate::store_cmd::StoreArgs),

    #[command(about = "manage specs stored in the workspace store")]
    Spec(crate::spec_cmd::SpecArgs),

    #[command(about = "manage sprints stored in the workspace store")]
    Sprint(crate::sprint_cmd::SprintArgs),

    #[command(about = "search and manage knowledgebase notes in the workspace store")]
    Kb(crate::kb_cmd::KbArgs),

    #[command(about = "run the stdio MCP server for specs, sprints, and knowledge")]
    Mcp(crate::mcp::McpArgs),

    #[command(about = "switch the workspace TUI between tandem and foundry modes")]
    Mode(ModeArgs),
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct ModeArgs {
    #[arg(value_enum, help = "target workspace TUI mode")]
    pub mode: TargetMode,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
#[value(rename_all = "lowercase")]
pub enum TargetMode {
    Tandem,
    Foundry,
}

impl From<TargetMode> for LaunchMode {
    fn from(value: TargetMode) -> Self {
        match value {
            TargetMode::Tandem => LaunchMode::Tandem,
            TargetMode::Foundry => LaunchMode::Foundry,
        }
    }
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct AgentSetupArgs {
    #[arg(
        long,
        help = "install what Gemini roles need instead: uv, Python, the Antigravity SDK and agy"
    )]
    pub antigravity: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct SelfCheckArgs {
    #[arg(long, help = "check only what this executable holds")]
    pub offline: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct PrsArgs {
    #[command(subcommand)]
    pub action: Option<PrsAction>,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum PrsAction {
    #[command(about = "list pull requests (JSON with --json)")]
    List(PrsListArgs),
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct PrsListArgs {
    #[arg(
        long,
        value_enum,
        default_value = "open",
        help = "open or closed pull requests"
    )]
    pub state: crate::prs::StateFilter,

    #[arg(long, help = "limit to one repository by name")]
    pub repo: Option<String>,

    #[arg(long, help = "print the result as JSON")]
    pub json: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct RenameWorkspaceArgs {
    #[arg(help = crate::adapters::base::LABEL_RULE_TEXT)]
    pub name: Option<String>,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct RenameAgentArgs {
    #[arg(help = "pane id (%...) or session id (role-index) to rename")]
    pub target: String,
    #[arg(help = crate::adapters::base::LABEL_RULE_TEXT)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct SnapshotArgs {
    #[arg(long, default_value_t = true, help = "output snapshot in JSON format")]
    pub json: bool,

    #[arg(
        long,
        help = "keep running; print one JSON line each time the snapshot changes"
    )]
    pub watch: bool,

    #[arg(
        long,
        default_value_t = 1000,
        value_parser = clap::value_parser!(u64).range(250..=60_000),
        help = "watch mode: milliseconds between checks"
    )]
    pub interval_ms: u64,

    #[arg(long, help = "indent the JSON (one-shot mode only)")]
    pub pretty: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct AnswerQueryArgs {
    #[arg(long, help = "query ID to answer")]
    pub id: String,
    #[arg(long, help = "answer text")]
    pub answer: String,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct ListIpsArgs {
    #[arg(
        long,
        default_value_t = true,
        help = "output candidate IPs in JSON format"
    )]
    pub json: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct EqualizeArgs {
    #[arg(default_value = "")]
    pub pane: String,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct SelectArgs {
    pub target: String,
    #[arg(long)]
    pub toggle: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct GridScrollArgs {
    pub delta: isize,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct TabArgs {
    #[arg(value_enum)]
    pub direction: TabDirection,
    pub number: Option<i32>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
#[value(rename_all = "snake_case")]
pub enum TabDirection {
    Prev,
    Next,
    Select,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct CloseAgentArgs {
    pub target: Option<String>,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct PaneDiedArgs {
    pub pane_id: String,
    #[arg(default_value_t = 1)]
    pub dead_status: i32,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct FocusArgs {
    #[arg(value_enum)]
    pub target: FocusTarget,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
#[value(rename_all = "snake_case")]
pub enum FocusTarget {
    Planner,
    Implementer,
    Status,
    Queries,
    Sidebar,
    Settings,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct UpdateArgs {
    #[arg(long, help = "do not ask for confirmation")]
    pub yes: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct ClickArgs {
    #[arg(default_value = "", help = "action name from the hint bar")]
    pub action: String,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct ClickTabArgs {
    #[arg(help = "pane id (%N format)")]
    pub pane: String,

    #[arg(long, default_value = "", help = "pane id of the agent to switch to")]
    pub select: String,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct PlaceholderArgs {
    pub role: String,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct ShowArgs {
    #[arg(help = "pane id (%N format)")]
    pub pane: String,
}

pub fn build_parser() -> clap::Command {
    Cli::command()
}

pub fn parse_from<I, T>(itr: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    Cli::try_parse_from(itr)
}

pub fn dispatch(cli: &Cli) -> Result<(), CliError> {
    let config = Config::from_env().map_err(|e| anyhow::anyhow!("{e}"))?;
    let workspace = config
        .workspace
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());

    match &cli.command {
        None => {
            let mode = if cli.foundry {
                LaunchMode::Foundry
            } else {
                cli.factory.into()
            };
            launch(&workspace, &config, cli.resume, cli.fresh, mode)?;
        }
        Some(Command::Help) => {
            crate::commands::show_help();
        }
        Some(Command::WhatsNew) => {
            crate::commands::show_whats_new(&workspace);
        }
        Some(Command::Placeholder(args)) => {
            crate::commands::placeholder(&args.role);
        }
        Some(Command::Status) => {
            crate::status::run_status(&workspace, &config)?;
        }
        Some(Command::QuotaFeed) => {
            crate::commands::quota_feed(&config);
        }
        Some(Command::QuotaLine) => {
            crate::commands::quota_line(&workspace, &config);
        }
        Some(Command::Update(args)) => {
            let code = crate::commands::run_update(&workspace, &config, args.yes);
            std::process::exit(code);
        }
        Some(Command::AddAgent) => {
            if crate::commands::is_foundry_session(&workspace) {
                return Err(anyhow::anyhow!(crate::commands::NO_AGENTS_IN_FOUNDRY).into());
            }
            let factory = crate::commands::is_factory_session(&workspace);
            let spec = crate::wizard::runner::run_add_agent_for_session(None, None, factory)?;
            if let Some(s) = spec {
                crate::commands::add_agent(&s, &workspace, &config)?;
            }
        }
        Some(Command::Sidebar) => {
            crate::sidebar::run_sidebar(&workspace, &config)?;
        }
        Some(Command::Show(args)) => {
            let layout = crate::commands::make_layout(&workspace, &config);
            let _ = layout.show_pane(&args.pane);
        }
        Some(Command::Select(args)) => {
            let layout = crate::commands::make_layout(&workspace, &config);
            let _ = layout.select_agent(&args.target, args.toggle);
        }
        Some(Command::GridScroll(args)) => {
            let layout = crate::commands::make_layout(&workspace, &config);
            let _ = layout.scroll_grid(args.delta);
        }
        Some(Command::Gridbar) => {
            crate::gridbar::run_gridbar(&workspace, &config)?;
        }
        Some(Command::Snapshot(args)) => {
            if args.watch {
                let interval = std::time::Duration::from_millis(args.interval_ms);
                let mut out = std::io::stdout().lock();
                let _ =
                    crate::commands::snapshot_watch(&workspace, &config, interval, &mut out, None);
            } else {
                crate::commands::snapshot_json(&workspace, &config, args.pretty);
            }
        }
        Some(Command::Prs(args)) => match &args.action {
            Some(PrsAction::List(list)) => {
                let runner = crate::prs::default_runner();
                let result =
                    crate::prs::list(&workspace, list.state, list.repo.as_deref(), &runner)
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                if list.json {
                    println!(
                        "{}",
                        serde_json::to_string(&result).map_err(anyhow::Error::from)?
                    );
                } else {
                    print!("{}", crate::prs::format_table(&result));
                }
            }
            None => {
                crate::prs_view::run_prs(&workspace)?;
            }
        },
        Some(Command::Planning) => {
            crate::planning_view::run_planning(&workspace)?;
        }
        Some(Command::AnswerQuery(args)) => {
            crate::commands::answer_query_cmd(&workspace, &config, &args.id, &args.answer);
        }
        Some(Command::ListIps(_)) => {
            crate::commands::list_ips_json(&workspace);
        }
        Some(Command::RenameWorkspace(args)) => {
            crate::commands::rename_workspace_cmd(&workspace, args.name.as_deref());
        }
        Some(Command::RenameAgent(args)) => {
            crate::commands::rename_agent_cmd(
                &workspace,
                &config,
                &args.target,
                args.name.as_deref(),
            );
        }
        Some(Command::Factory(args)) => {
            let code = crate::commands::factory_cmd(args, &workspace, &config);
            if code != 0 {
                std::process::exit(code);
            }
        }
        Some(Command::Foundry(args)) => match &args.action {
            Some(crate::foundry::orchestrator::act::FoundryAction::Act(act)) => {
                let code =
                    crate::foundry::orchestrator::act::run(act, |name| std::env::var(name).ok());
                if code != 0 {
                    std::process::exit(code);
                }
            }
            None => open_foundry(&workspace, args.reduced_motion, args.dashboard)?,
        },
        Some(Command::AgentSetup(args)) => {
            if args.antigravity {
                crate::commands::antigravity_setup_cmd(&workspace)?;
            } else {
                crate::commands::agent_setup_cmd()?;
            }
        }
        Some(Command::SelfCheck(args)) => {
            let code = crate::commands::self_check_cmd(&workspace, args.offline);
            if code != 0 {
                std::process::exit(code);
            }
        }
        Some(Command::Store(args)) => {
            crate::store_cmd::run_store_cmd(args)?;
        }
        Some(Command::Spec(args)) => {
            crate::spec_cmd::run_spec_cmd(args)?;
        }
        Some(Command::Sprint(args)) => {
            crate::sprint_cmd::run_sprint_cmd(args)?;
        }
        Some(Command::Kb(args)) => {
            crate::kb_cmd::run_kb_cmd(args)?;
        }
        Some(Command::Mcp(args)) => {
            crate::mcp::run_mcp_cmd(args)?;
        }
        Some(Command::Mode(args)) => {
            let target: LaunchMode = args.mode.into();
            let result = crate::commands::switch_mode(&workspace, &config, target)?;
            println!(
                "{}",
                serde_json::to_string(&result).map_err(anyhow::Error::from)?
            );
        }
        Some(Command::WebQr) => {
            crate::commands::web_qr_cmd(&workspace, &config)?;
        }
        Some(cmd) => {
            tmux_command(cmd, &workspace, &config)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn open_foundry(workspace: &Path, reduced_motion: bool, dashboard: bool) -> Result<(), CliError> {
    let still = std::env::var("TANDEM_REDUCED_MOTION").is_ok_and(|v| v == "1");
    let use_dash = dashboard || std::env::var("TANDEM_FOUNDRY").is_ok_and(|v| v == "1");
    let res = if use_dash {
        crate::foundry::tui::run_dashboard(workspace, reduced_motion || still)
    } else {
        crate::foundry::tui::run(workspace, reduced_motion || still)
    };
    res.map_err(|e| anyhow::anyhow!("{e}").into())
}

#[cfg(not(unix))]
fn open_foundry(
    _workspace: &Path,
    _reduced_motion: bool,
    _dashboard: bool,
) -> Result<(), CliError> {
    Err(anyhow::anyhow!("tandem foundry needs a Unix system").into())
}

fn tmux_command(cmd: &Command, workspace: &Path, config: &Config) -> Result<(), CliError> {
    let mut layout = crate::commands::make_layout(workspace, config);
    match cmd {
        Command::Tab(args) => {
            crate::commands::tab(&mut layout, config, args.direction, args.number);
        }
        Command::Focus(args) => {
            crate::commands::focus(&mut layout, config, args.target);
        }
        Command::CloseAgent(args) => {
            crate::commands::close_agent(&mut layout, config, args.target.as_deref());
        }
        Command::PaneDied(args) => {
            crate::commands::handle_pane_died(&mut layout, &args.pane_id, args.dead_status);
        }
        Command::Restart => {
            let pane = if !config.tmux_pane.is_empty() {
                config.tmux_pane.clone()
            } else {
                layout
                    .client
                    .run_checked(&["display-message", "-p", "#{pane_id}"])
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            };
            if !pane.is_empty() {
                crate::commands::restart(&mut layout, &pane, workspace, config);
            }
        }
        Command::Refresh => {
            let _ = layout.refresh();
        }
        Command::Reflow => {
            let (w, h) = layout.resolve_reflow_size();
            let _ = layout.reflow(w, h);
        }
        Command::ResetLayout => {
            let _ = layout.reset();
        }
        Command::ResetUi => {
            let _ = layout.reset_ui();
        }
        Command::Equalize(args) => {
            let _ = layout.equalize(&args.pane);
        }
        Command::Quit => {
            crate::commands::quit_menu(&layout, workspace.to_str());
        }
        Command::SaveExit => {
            crate::commands::save_exit_for(&layout, workspace, config.mode.is_factory());
        }
        Command::DiscardExit => {
            crate::commands::discard_exit_for(&layout, workspace, config.mode.is_factory());
        }
        Command::Reload => {
            crate::commands::reload_ui(&mut layout, workspace, config);
        }
        Command::Click(args) => {
            crate::commands::click(&mut layout, config, &args.action);
        }
        Command::ClickTab(args) => {
            crate::commands::click_tab(&mut layout, config, &args.pane, &args.select);
        }
        Command::FirstRun => {
            crate::commands::first_run(&layout, config);
        }
        _ => {}
    }
    Ok(())
}

pub fn launch(
    workspace: &Path,
    config: &Config,
    mut resume: bool,
    fresh: bool,
    flag: impl Into<LaunchMode>,
) -> Result<(), anyhow::Error> {
    let mode = match flag.into() {
        LaunchMode::Tandem => config.mode,
        flagged => flagged,
    };
    let factory = mode.is_factory();
    let mut effective_config = config.clone();
    effective_config.mode = mode;
    if mode == LaunchMode::Foundry {
        refuse_foundry_launch(workspace);
    }
    if factory {
        use std::io::IsTerminal;
        let env_fn = |k: &str| std::env::var(k).ok();
        let pane_fn = |pane: &str| crate::factory::commands::lookup_tmux_pane_role(workspace, pane);
        let show = crate::factory::deprecation::should_show(
            &env_fn,
            &pane_fn,
            std::io::stderr().is_terminal(),
        );
        let _ = crate::factory::deprecation::write_notice(&mut std::io::stderr(), show);
    }

    let inspect = crate::commands::inspect_layout(workspace, &effective_config);
    if inspect.exists() {
        let running = crate::registry::launch_mode(&effective_config.state_dir, workspace);
        if crate::commands::mode_mismatch_prompt(mode, running).is_some() {
            if running == LaunchMode::Foundry {
                refuse_foundry_launch(workspace);
            }
            match crate::commands::ask_mode_conflict(mode, running) {
                Some(crate::commands::ModeConflictChoice::TerminateAndLaunch) => {
                    let running_label = crate::commands::mode_label(running);
                    let target_label = crate::commands::mode_label(mode);
                    match crate::commands::terminate_for_mode_switch(
                        &inspect,
                        workspace,
                        &effective_config.state_dir,
                        running,
                    ) {
                        Ok(0) => eprintln!(
                            "Ending the running {running_label} session and launching {target_label}…"
                        ),
                        Ok(1) => eprintln!(
                            "Saved 1 agent from the running {running_label} session. Launching {target_label}…"
                        ),
                        Ok(n) => eprintln!(
                            "Saved {n} agents from the running {running_label} session. Launching {target_label}…"
                        ),
                        Err(e) => {
                            eprintln!("Could not switch modes: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                Some(crate::commands::ModeConflictChoice::AttachRunning) => {
                    let mut running_config = effective_config.clone();
                    running_config.mode = running;
                    let running_layout = crate::commands::make_layout(workspace, &running_config);
                    if let Some(notice) = crate::notice::read_notice(workspace)
                        && !notice.seen
                    {
                        crate::commands::reload_in_fresh_process(workspace, &running_layout);
                    }
                    crate::commands::attach(workspace);
                }
                Some(crate::commands::ModeConflictChoice::Cancel) => {
                    eprintln!("Cancelled.");
                    std::process::exit(2);
                }
                None => {
                    if let Some(msg) = crate::commands::mode_mismatch_message(mode, running) {
                        eprintln!("{msg}");
                    }
                    std::process::exit(2);
                }
            }
        }
    }
    let layout = crate::commands::make_layout(workspace, &effective_config);
    if fresh && layout.exists() {
        eprintln!("Ending the running tandem session so --fresh starts from a clean state…");
        crate::commands::discard_exit_for(&layout, workspace, factory);
        for _ in 0..50 {
            if !layout.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    if layout.exists() {
        if let Some(notice) = crate::notice::read_notice(workspace)
            && !notice.seen
        {
            crate::commands::reload_in_fresh_process(workspace, &layout);
        }
        crate::commands::attach(workspace);
    }
    note_legacy_session();
    if mode == LaunchMode::Foundry {
        let factory_dir = workspace.join(".factory");
        let cfg = crate::foundry::config::FactoryConfig::load(
            &factory_dir,
            &crate::foundry::config::Seed::default(),
        )
        .unwrap_or_default();
        let chosen = if let Some(cli) = cfg.orchestrator.cli {
            vec![AgentSpec {
                cli,
                role: "orchestrator".to_string(),
                model: cfg
                    .orchestrator
                    .model
                    .unwrap_or_else(|| "default".to_string()),
                index: 1,
                skip_permissions: false,
                cwd: Some(workspace.to_string_lossy().to_string()),
                conversation: None,
                name: Some("Foundry Guildmaster".to_string()),
                idea: None,
            }]
        } else {
            let installed = crate::wizard::runner::installed_clis();
            let any_installed = crate::foundry::config::ORCHESTRATOR_CLIS
                .iter()
                .any(|c| installed.get(*c).copied().unwrap_or(false));
            if any_installed {
                match crate::wizard::runner::run_foundry_orchestrator_picker(Some(installed), None)?
                {
                    Some(spec) => {
                        let _ = crate::foundry::config::FactoryConfig::set(
                            &factory_dir,
                            "orchestrator.cli",
                            &spec.cli,
                        );
                        if !spec.model.trim().is_empty() && spec.model != "default" {
                            let _ = crate::foundry::config::FactoryConfig::set(
                                &factory_dir,
                                "orchestrator.model",
                                &spec.model,
                            );
                        }
                        vec![spec]
                    }
                    None => {
                        eprintln!("Cancelled.");
                        std::process::exit(1);
                    }
                }
            } else {
                Vec::new()
            }
        };
        return crate::commands::start(&chosen, workspace, &effective_config, None);
    }
    let mut saved = if fresh {
        if let Err(e) = crate::state::discard(&crate::state::state_path_for(workspace, factory)) {
            eprintln!("Could not discard the saved session: {e}");
        }
        None
    } else {
        crate::state::load(&crate::state::state_path_for(workspace, factory))
    };

    if resume && saved.is_none() {
        eprintln!("No saved session to resume.");
        std::process::exit(1);
    }

    if !resume && let Some(ref st) = saved {
        resume = ask_resume(st);
    }

    let mut specs = None;
    if resume && let Some(ref st) = saved {
        let (resumed_specs, notes) = crate::commands::resume_specs_for(
            st,
            workspace,
            crate::versions::default_which,
            factory,
        );
        for note in notes {
            eprintln!("{note}");
        }
        if resumed_specs.is_empty() {
            eprintln!("Nothing from the saved session can be started. Starting blank.");
            saved = None;
        } else {
            specs = Some(resumed_specs);
        }
    }

    if specs.is_none() {
        saved = None;
    }
    let final_specs = match select_launch_specs(factory, specs, || {
        crate::wizard::runner::run_launch_wizard(None, None)
    })? {
        Some(s) => s,
        None => {
            eprintln!("Cancelled.");
            std::process::exit(1);
        }
    };

    crate::commands::start(&final_specs, workspace, &effective_config, saved.as_ref())
}

/// The Foundry session is opened by the user, at a terminal: an agent's terminal
/// or a script exits 2 with the session left as it is.
fn refuse_foundry_launch(workspace: &Path) {
    use std::io::IsTerminal;
    let env = |name: &str| std::env::var(name).ok();
    let pane_role = |pane: &str| crate::factory::commands::lookup_tmux_pane_role(workspace, pane);
    let caller = crate::factory::approval::Caller::tui(&env, &pane_role);
    if crate::factory::approval::require_user(&caller).is_err() {
        eprintln!(
            "This is an agent's terminal, so nothing was changed. Run tandem --foundry from your own terminal."
        );
        std::process::exit(2);
    }
    if !std::io::stdin().is_terminal() {
        eprintln!("tandem --foundry needs a terminal. Nothing was changed.");
        std::process::exit(2);
    }
}

pub fn select_launch_specs<F>(
    factory: bool,
    resumed: Option<Vec<AgentSpec>>,
    wizard: F,
) -> Result<Option<Vec<AgentSpec>>, std::io::Error>
where
    F: FnOnce() -> Result<Option<Vec<AgentSpec>>, std::io::Error>,
{
    if factory {
        return Ok(Some(resumed.unwrap_or_default()));
    }
    let specs = match resumed {
        Some(s) => Some(s),
        None => wizard()?,
    };
    Ok(specs.filter(|s| !s.is_empty()))
}

pub fn note_legacy_session() {
    let found = TmuxClient::new("tandem", None)
        .run(&["has-session", "-t", SESSION])
        .map(|r| r.code == 0)
        .unwrap_or(false);
    if found {
        eprintln!(
            "Note: an older tandem session (from before per-project sessions) is still running. \
             Detach and end it with `tmux -L tandem kill-server` once you no longer need it; \
             this project gets its own session."
        );
    }
}

pub fn ask_resume(saved: &SavedState) -> bool {
    if !std::io::stdin().is_terminal() {
        return false;
    }
    println!("{}", crate::state::describe(saved, None));
    loop {
        print!("\n[R]esume it, start [b]lank (new conversations), or [q]uit? ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_err() {
            return false;
        }
        let answer = line.trim().to_lowercase();
        if answer.is_empty() || answer == "r" || answer == "resume" {
            return true;
        }
        if answer == "b" || answer == "blank" {
            return false;
        }
        if answer == "q" || answer == "quit" {
            std::process::exit(0);
        }
    }
}

pub fn run() -> Result<(), anyhow::Error> {
    let cli = Cli::parse();
    dispatch(&cli)?;
    Ok(())
}
