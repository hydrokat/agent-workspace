use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout as RLayout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{StatefulWidget, Widget};

use crate::config::Config;
use crate::coordination::store::CoordStore;
use crate::notice::read_notice;
use crate::snapshot::{StatusSnapshot, collect_with_factory};
use crate::status::banners::{
    BannerAction, ModelOutdatedBanner, OfferBanner, ReadyGraceBanner, UpdateBanner,
};
use crate::status::notify::Notifier;
use crate::status::queries_tab::QueriesTab;
use crate::status::render;
use crate::status::spec_tab;
use crate::status::sprint_tab;
use crate::status::task_tab;
use crate::tmux::client::TmuxClient;
use crate::tmux::keys::{
    FACTORY_TAB_KEY, FACTORY_UNDO_READY_KEY, GO_TO_AGENT, STATUS_REFRESH, crossterm_key,
    display_shortcut, matches_crossterm_event,
};
use crate::ui::collapsible::Collapsible;
use crate::ui::footer::{Footer, FooterItem};
use crate::ui::option_list::{OptionItem, OptionList, OptionListState};
use crate::ui::scroll::ScrollView;
use crate::ui::tabs::TabBar;
use crate::update_check::{
    Runner as UpdateRunner, due, installed_version_from_manifest, latest_version, read_state,
    record, should_offer,
};

pub const COMPACT_BELOW_ROWS: u16 = 8;
pub const AUTOSAVE_SECONDS: f64 = 15.0;
pub const CHECK_INTERVAL_SECONDS: f64 = 600.0;
pub const UPDATE_NOW_KEY: &str = "Alt+u";

pub type ModelProbeRunner = Arc<
    dyn Fn(&str) -> Result<Vec<crate::adapters::base::Model>, crate::adapters::base::AdapterError>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTab {
    Status,
    Sprint,
    Spec,
    Task,
    Queries,
    Web,
    Settings,
    Factory,
}

impl StatusTab {
    pub const ALL: [StatusTab; 7] = [
        StatusTab::Status,
        StatusTab::Sprint,
        StatusTab::Spec,
        StatusTab::Task,
        StatusTab::Queries,
        StatusTab::Web,
        StatusTab::Settings,
    ];

    pub const FACTORY_TABS: [StatusTab; 4] = [
        StatusTab::Factory,
        StatusTab::Queries,
        StatusTab::Web,
        StatusTab::Settings,
    ];

    pub fn visible(factory: bool) -> &'static [StatusTab] {
        if factory {
            &Self::FACTORY_TABS
        } else {
            &Self::ALL
        }
    }

    pub fn index_for(&self, factory: bool) -> usize {
        Self::visible(factory)
            .iter()
            .position(|t| t == self)
            .unwrap_or(0)
    }

    pub fn index(&self) -> usize {
        match self {
            StatusTab::Status => 0,
            StatusTab::Sprint => 1,
            StatusTab::Spec => 2,
            StatusTab::Task => 3,
            StatusTab::Queries => 4,
            StatusTab::Web => 5,
            StatusTab::Settings => 6,
            StatusTab::Factory => 7,
        }
    }

    pub fn from_index(index: usize) -> Option<Self> {
        Self::from_index_for(index, false)
    }

    pub fn from_index_for(index: usize, factory: bool) -> Option<Self> {
        Self::visible(factory).get(index).copied()
    }

    pub fn next(&self) -> Self {
        self.next_for(false)
    }

    pub fn next_for(&self, factory: bool) -> Self {
        let tabs = Self::visible(factory);
        let pos = tabs.iter().position(|t| t == self).unwrap_or(0);
        tabs[(pos + 1) % tabs.len()]
    }

    pub fn prev(&self) -> Self {
        self.prev_for(false)
    }

    pub fn prev_for(&self, factory: bool) -> Self {
        let tabs = Self::visible(factory);
        let pos = tabs.iter().position(|t| t == self).unwrap_or(0);
        tabs[(pos + tabs.len() - 1) % tabs.len()]
    }

    pub fn title(&self, open_queries: usize) -> String {
        match self {
            StatusTab::Status => "Status".to_string(),
            StatusTab::Sprint => "Sprint".to_string(),
            StatusTab::Spec => "Spec".to_string(),
            StatusTab::Task => "Task".to_string(),
            StatusTab::Queries => {
                if open_queries > 0 {
                    format!("Queries ({open_queries})")
                } else {
                    "Queries".to_string()
                }
            }
            StatusTab::Web => "Web".to_string(),
            StatusTab::Settings => "Settings".to_string(),
            StatusTab::Factory => "Factory".to_string(),
        }
    }

    pub fn short_title(&self, open_queries: usize) -> String {
        match self {
            StatusTab::Status => "Sta".to_string(),
            StatusTab::Sprint => "Spr".to_string(),
            StatusTab::Spec => "Spe".to_string(),
            StatusTab::Task => "Tsk".to_string(),
            StatusTab::Queries => {
                if open_queries > 0 {
                    format!("Q {open_queries}")
                } else {
                    "Q".to_string()
                }
            }
            StatusTab::Web => "Web".to_string(),
            StatusTab::Settings => "Set".to_string(),
            StatusTab::Factory => "Fac".to_string(),
        }
    }

    pub fn number_title(&self, open_queries: usize) -> String {
        match self {
            StatusTab::Status => "1".to_string(),
            StatusTab::Sprint => "2".to_string(),
            StatusTab::Spec => "3".to_string(),
            StatusTab::Task => "4".to_string(),
            StatusTab::Queries => {
                if open_queries > 0 {
                    "5•".to_string()
                } else {
                    "5".to_string()
                }
            }
            StatusTab::Web => "6".to_string(),
            StatusTab::Settings => "7".to_string(),
            StatusTab::Factory => "8".to_string(),
        }
    }
}

pub struct StatusApp {
    pub workspace: PathBuf,
    pub store: Arc<CoordStore>,
    pub tmux: Option<TmuxClient>,
    pub refresh_seconds: f64,
    pub autosave: Option<Arc<dyn Fn() + Send + Sync>>,
    pub autosave_seconds: f64,
    pub quit_menu: Option<Arc<dyn Fn() + Send + Sync>>,
    pub snapshot: StatusSnapshot,
    pub notifier: Notifier,
    pub config: Option<Config>,
    pub update_runner: Option<UpdateRunner>,
    pub now_fn: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
    pub notified_versions: HashSet<String>,
    pub offered_versions: HashSet<String>,

    pub update_banner: Option<UpdateBanner>,
    pub offer_banner: Option<OfferBanner>,
    pub ready_grace_banner: Option<ReadyGraceBanner>,
    pub model_banner: Option<ModelOutdatedBanner>,

    pub tab: StatusTab,
    pub tab_bar: TabBar,
    pub sessions_state: OptionListState,
    pub session_items: Vec<OptionItem>,

    pub sprint_scroll: ScrollView,
    pub spec_scroll: ScrollView,
    pub task_scroll: ScrollView,

    pub collapsible_repos: Collapsible,
    pub collapsible_conflicts: Collapsible,

    pub queries_tab: QueriesTab,
    pub settings_tab: crate::status::settings_tab::SettingsTab,
    pub web_tab: crate::status::web_tab::WebTab,
    pub factory_tab: crate::status::factory_tab::FactoryTab,
    pub risks: Vec<crate::factory::auth_risk::RiskItem>,
    pub risk_confirm: Option<crate::status::risk_confirm::RiskConfirm>,
    risk_rx: Option<Receiver<Vec<crate::factory::auth_risk::RiskItem>>>,
    pub model_report: Option<crate::factory::model_catalog::ModelVerificationReport>,
    pub model_picker: Option<crate::status::model_picker::ModelUpdatePicker>,
    model_rx: Option<Receiver<crate::factory::model_catalog::ModelVerificationReport>>,
    pub web_daemon: Arc<dyn crate::web_manager::DaemonRunner + Send + Sync>,
    pub web_state_dir: Option<PathBuf>,
    pub deps: Arc<dyn crate::web_deps::DepsRuntime>,
    pub deps_install_rx: Option<Receiver<crate::web_deps::InstallOutcome>>,
    pub platform: String,

    pub last_refresh: f64,
    pub last_autosave: f64,
    pub last_update_check: f64,
    pub dirty: bool,

    pub banner_area: Rect,
    pub last_area: Rect,
    pub tabs_area: Rect,
    pub body_area: Rect,
    pub sessions_area: Rect,
    pub repos_header_y: u16,
    pub conflicts_header_y: u16,
}

impl StatusApp {
    pub fn new(
        workspace: PathBuf,
        store: CoordStore,
        tmux: Option<TmuxClient>,
        config: Option<Config>,
    ) -> Self {
        let store_arc = Arc::new(store);
        let notice = read_notice(&workspace);
        let update_banner = notice
            .filter(|n| !n.seen)
            .map(|n| UpdateBanner::new(n, workspace.clone(), tmux.clone()));

        let queries_tab = QueriesTab::new(store_arc.clone(), tmux.clone());
        let notifier = Notifier::new(tmux.clone());

        let factory = config.as_ref().is_some_and(|c| c.mode.is_factory());
        let initial_tab = if factory {
            StatusTab::Factory
        } else {
            StatusTab::Status
        };
        let tab_bar = TabBar::from_tabs(StatusTab::visible(factory), 0, initial_tab);

        let factory_ws = workspace.clone();
        let mut app = Self {
            workspace,
            store: store_arc,
            tmux,
            refresh_seconds: 2.0,
            autosave: None,
            autosave_seconds: AUTOSAVE_SECONDS,
            quit_menu: None,
            snapshot: StatusSnapshot::default(),
            notifier,
            config,
            update_runner: None,
            now_fn: None,
            notified_versions: HashSet::new(),
            offered_versions: HashSet::new(),

            update_banner,
            offer_banner: None,
            ready_grace_banner: None,
            model_banner: None,

            tab: initial_tab,
            tab_bar,
            sessions_state: OptionListState::default(),
            session_items: Vec::new(),

            sprint_scroll: ScrollView::new(),
            spec_scroll: ScrollView::new(),
            task_scroll: ScrollView::new(),

            collapsible_repos: Collapsible::new(
                "Repositories · * main checkout · → linked worktree",
                true,
            ),
            collapsible_conflicts: Collapsible::new("Conflicts", false),

            queries_tab,
            settings_tab: crate::status::settings_tab::SettingsTab::default(),
            risks: Vec::new(),
            risk_confirm: None,
            risk_rx: None,
            model_report: None,
            model_picker: None,
            model_rx: None,
            web_tab: crate::status::web_tab::WebTab::default(),
            factory_tab: crate::status::factory_tab::FactoryTab::new(
                Some(factory_ws),
                crate::wizard::runner::installed_clis(),
                Arc::new(crate::wizard::runner::load_models),
            ),
            web_daemon: Arc::new(crate::web_manager::SystemDaemonRunner),
            web_state_dir: None,
            deps: Arc::new(crate::web_deps::SystemDepsRuntime),
            deps_install_rx: None,
            platform: "linux".to_string(),

            last_refresh: 0.0,
            last_autosave: 0.0,
            last_update_check: 0.0,
            dirty: true,

            banner_area: Rect::default(),
            last_area: Rect::default(),
            tabs_area: Rect::default(),
            body_area: Rect::default(),
            sessions_area: Rect::default(),
            repos_header_y: 0,
            conflicts_header_y: 0,
        };
        app.action_refresh_now();
        if factory {
            app.refresh_model_check();
        }
        app
    }

    pub fn with_refresh_seconds(mut self, s: f64) -> Self {
        self.refresh_seconds = s;
        self
    }

    pub fn with_autosave(mut self, f: Arc<dyn Fn() + Send + Sync>, seconds: f64) -> Self {
        self.autosave = Some(f);
        self.autosave_seconds = seconds;
        self
    }

    pub fn with_web_daemon(
        mut self,
        daemon: Arc<dyn crate::web_manager::DaemonRunner + Send + Sync>,
        state_dir: PathBuf,
    ) -> Self {
        self.web_daemon = daemon;
        self.web_state_dir = Some(state_dir);
        self
    }

    pub fn with_deps_runtime(mut self, deps: Arc<dyn crate::web_deps::DepsRuntime>) -> Self {
        self.deps = deps;
        self
    }

    fn web_state_dir(&self) -> PathBuf {
        self.web_state_dir
            .clone()
            .unwrap_or_else(crate::registry::resolve_state_dir)
    }

    pub fn with_quit_menu(mut self, f: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.quit_menu = Some(f);
        self
    }

    pub fn with_now(mut self, now: Arc<dyn Fn() -> f64 + Send + Sync>) -> Self {
        self.now_fn = Some(now);
        self
    }

    pub fn with_update_runner(mut self, runner: UpdateRunner) -> Self {
        self.update_runner = Some(runner);
        self
    }

    pub fn now(&self) -> f64 {
        if let Some(ref f) = self.now_fn {
            f()
        } else {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0)
        }
    }

    pub fn is_factory(&self) -> bool {
        self.config.as_ref().is_some_and(|c| c.mode.is_factory())
    }

    pub fn action_refresh_now(&mut self) {
        let snapshot = collect_with_factory(
            &self.workspace,
            &self.store,
            Duration::from_secs(3),
            self.is_factory(),
        );
        self.apply(snapshot);
        self.last_refresh = self.now();
    }

    pub fn apply(&mut self, snapshot: StatusSnapshot) {
        self.snapshot = snapshot;
        let highlighted = self.sessions_state.selected;
        self.session_items.clear();
        for index in 0..self.snapshot.sessions.len() {
            let row_str = render::session_row(&self.snapshot, index);
            let sess_id = &self.snapshot.sessions[index].id;
            self.session_items.push(OptionItem::new(sess_id, row_str));
        }
        if let Some(hl) = highlighted
            && hl < self.session_items.len()
        {
            self.sessions_state.selected = Some(hl);
        } else if !self.session_items.is_empty() {
            self.sessions_state.selected = Some(0);
        } else {
            self.sessions_state.selected = None;
        }

        self.queries_tab.update_data(
            self.snapshot.queries.clone(),
            self.snapshot.sessions.clone(),
        );

        if self.settings_tab.editing_workspace_name.is_none() {
            let factory = self.config.as_ref().is_some_and(|c| c.mode.is_factory());
            let session_file = crate::state::state_path_for(&self.workspace, factory);
            if let Ok(bytes) = std::fs::read(&session_file) {
                let wname = serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .and_then(|val| {
                        val.get("workspace_name")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                    });
                if let Some(wname) = wname {
                    self.settings_tab.workspace_name = wname;
                }
            }
        }

        if !self.settings_tab.is_editing_or_modal() {
            self.settings_tab
                .configure_factory(self.is_factory(), Some(self.workspace.clone()));
        }

        let pane_open = self.is_factory_pane_open();
        self.factory_tab.platform = self.platform.clone();
        self.factory_tab.sync_snapshot(&self.snapshot, pane_open);
        self.refresh_ready_grace_banner();

        self.tab_bar = TabBar::from_tabs(
            StatusTab::visible(self.is_factory()),
            self.snapshot.open_queries(),
            self.tab,
        );
        self.apply_agent_count_to_titles();

        self.notifier.notify(&self.snapshot.queries);
        self.dirty = true;
    }

    fn refresh_ready_grace_banner(&mut self) {
        if !self.is_factory() {
            self.ready_grace_banner = None;
            return;
        }
        let store = crate::factory::store::FactoryStore::new(&self.workspace);
        if !store.exists() {
            self.ready_grace_banner = None;
            return;
        }
        let grace_secs = store
            .settings()
            .map(|s| s.approval_grace_secs)
            .unwrap_or(30);
        if grace_secs == 0 {
            self.ready_grace_banner = None;
            return;
        }
        let now = self.now();
        let undo_shortcut = display_shortcut(FACTORY_UNDO_READY_KEY, &self.platform)
            .unwrap_or_else(|_| FACTORY_UNDO_READY_KEY.to_string());
        let found = store.list_ideas().ok().and_then(|ideas| {
            ideas
                .into_iter()
                .filter(|i| i.state == crate::factory::model::IdeaState::ReadyForDevelopment)
                .filter_map(|i| {
                    let ready_at = i
                        .ready_at
                        .or_else(|| i.plan_snapshot.as_ref().map(|s| s.created))
                        .unwrap_or(i.updated);
                    let deadline = ready_at + grace_secs as f64;
                    if deadline > now {
                        let remaining_secs = (deadline - now).ceil().max(1.0) as u64;
                        let via = i.ready_via.unwrap_or_else(|| "cli".to_string());
                        Some(ReadyGraceBanner {
                            idea_id: i.id,
                            via,
                            remaining_secs,
                            undo_shortcut: undo_shortcut.clone(),
                        })
                    } else {
                        None
                    }
                })
                .min_by_key(|b| b.remaining_secs)
        });
        self.ready_grace_banner = found;
    }

    fn undo_ready_from_banner(&mut self, idea_id: &str) {
        let store = crate::factory::store::FactoryStore::new(&self.workspace);
        let owner = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_else(|_| "user".to_string());
        let env_fn = |k: &str| std::env::var(k).ok();
        let no_pane = |_: &str| None;
        let caller = crate::factory::approval::Caller::tui(&env_fn, &no_pane);
        if crate::factory::approval::revoke_ready(&store, idea_id, &owner, &caller).is_ok() {
            self.ready_grace_banner = None;
            self.dirty = true;
            self.action_refresh_now();
        }
    }

    pub fn maybe_check_update(&mut self) {
        if let Some(ref cfg) = self.config {
            if !cfg.update_check {
                return;
            }
            let state = read_state(&self.workspace);
            let now = self.now();
            if due(&state, now, cfg.update_interval as i64) {
                let spec = &cfg.update_spec;
                let latest = if let Some(ref runner) = self.update_runner {
                    latest_version(spec, &self.workspace, |a, p, d| runner(a, p, d))
                } else {
                    latest_version(spec, &self.workspace, |a, p, d| {
                        Ok(crate::updater::default_quiet_runner(a, p, d))
                    })
                };
                let new_state = record(&self.workspace, &state, now, latest.as_deref())
                    .unwrap_or_else(|_| state.clone());
                let installed = installed_version_from_manifest(&self.workspace);
                if should_offer(
                    installed.as_deref(),
                    Some(&new_state.latest),
                    &new_state.skip,
                ) {
                    self.show_offer(&installed.unwrap_or_default(), &new_state.latest);
                }
                self.last_update_check = now;
            }
        }
    }

    pub fn show_offer(&mut self, installed: &str, latest: &str) {
        if self.offered_versions.contains(latest) {
            return;
        }
        self.offered_versions.insert(latest.to_string());
        self.offer_banner = Some(OfferBanner::new(
            installed,
            latest,
            self.workspace.clone(),
            self.tmux.clone(),
        ));
        self.dirty = true;
        if let Some(ref tmux) = self.tmux
            && !self.notified_versions.contains(latest)
        {
            self.notified_versions.insert(latest.to_string());
            let _ = tmux.run_checked(&[
                "display-message",
                &format!("tandem: update {latest} available — see the Status window"),
            ]);
        }
    }

    pub fn check_action(&self, action: &str) -> bool {
        if action == "update_now" {
            self.offer_banner.is_some()
        } else {
            true
        }
    }

    pub fn set_tab(&mut self, tab: StatusTab) {
        let factory = self.is_factory();
        let tab = if factory && !StatusTab::FACTORY_TABS.contains(&tab) {
            StatusTab::Factory
        } else {
            tab
        };
        self.tab = tab;
        self.tab_bar.selected = tab.index_for(factory);
        if factory && tab == StatusTab::Settings {
            self.settings_tab.ensure_logins_probed();
        }
        self.dirty = true;
    }

    pub fn poll_factory_intent(&mut self) {
        if !self.is_factory() {
            return;
        }
        let Some(intent) = crate::factory::ui_intent::take_intent(&self.workspace) else {
            return;
        };
        self.set_tab(StatusTab::Factory);
        match intent {
            crate::factory::ui_intent::FactoryIntent::NewIdea => self.factory_tab.open_new_idea(),
            crate::factory::ui_intent::FactoryIntent::OpenIdea { idea_id } => {
                self.factory_tab.focus_idea(&idea_id);
            }
        }
    }

    pub fn action_show_status(&mut self) {
        self.set_tab(StatusTab::Status);
    }

    pub fn action_show_queries(&mut self) {
        self.set_tab(StatusTab::Queries);
    }

    pub fn action_update_now(&mut self) {
        if let Some(ref offer) = self.offer_banner {
            offer.run_update_popup();
        }
    }

    pub fn action_goto(&mut self) {
        if self.tab == StatusTab::Status
            && let Some(idx) = self.sessions_state.selected
            && let Some(sess) = self.snapshot.sessions.get(idx)
        {
            let pane = &sess.pane;
            if pane.starts_with('%')
                && let Some(ref tmux) = self.tmux
            {
                let _ = tmux.run_checked(&["select-pane", "-t", pane]);
            }
        } else if self.tab == StatusTab::Task
            && let Some(first_task) = self.snapshot.ongoing_tasks.first()
            && let Some(ref pane) = first_task.session_pane
            && pane.starts_with('%')
            && let Some(ref tmux) = self.tmux
        {
            let _ = tmux.run_checked(&["select-pane", "-t", pane]);
        }
    }

    pub fn apply_settings_changed(&mut self) {
        if let Some(ref tmux) = self.tmux {
            let layout = crate::tmux::layout::Layout::new(tmux);
            let _ =
                layout.save_grid_prefs(&self.settings_tab.prefs, self.settings_tab.sidebar_mode);
            let _ = layout.reflow(0, 0);
        }

        if let Some(ref autosave) = self.autosave {
            autosave();
        }
        self.dirty = true;
    }

    fn handle_web_action(&mut self, action: Option<crate::status::web_tab::WebAction>) {
        use crate::status::web_tab::WebAction;
        match action {
            Some(WebAction::Changed) | Some(WebAction::Regenerated) => self.apply_web_changed(),
            Some(WebAction::InstallDeps) => self.start_deps_install(),
            Some(WebAction::ManualInstall) => self.show_manual_install(),
            Some(WebAction::ShowQr) => {
                if !self.open_qr_popup() {
                    self.web_tab.open_inline_qr();
                }
                self.dirty = true;
            }
            None => {}
        }
    }

    fn apply_agent_count_to_titles(&mut self) {
        let running = self
            .snapshot
            .factory
            .as_ref()
            .map_or(0, |f| f.agents_active);
        if running == 0 {
            return;
        }
        let Some(idx) = StatusTab::visible(self.is_factory())
            .iter()
            .position(|t| *t == StatusTab::Factory)
        else {
            return;
        };
        if let Some(title) = self.tab_bar.titles.get_mut(idx) {
            *title = format!("Factory ({running})");
        }
        if let Some(title) = self.tab_bar.short_titles.get_mut(idx) {
            *title = format!("Fac {running}");
        }
        if let Some(title) = self.tab_bar.number_titles.get_mut(idx) {
            *title = format!("8 ({running})");
        }
    }

    fn is_factory_pane_open(&self) -> bool {
        let Some(ref detail) = self.factory_tab.detail else {
            return false;
        };
        if self.tmux.is_none() {
            return false;
        }
        let cfg = self.config.clone().unwrap_or_default();
        let layout = crate::commands::make_layout(&self.workspace, &cfg);
        layout
            .panes()
            .map(|panes| panes.iter().any(|p| p.idea == detail.idea_id))
            .unwrap_or(false)
    }

    pub fn set_risks(&mut self, risks: Vec<crate::factory::auth_risk::RiskItem>) {
        self.settings_tab.set_risks(risks.clone());
        self.factory_tab.set_risks(risks.clone());
        self.risks = risks;
        self.dirty = true;
    }

    pub fn refresh_risks(&mut self) {
        if !self.is_factory() || self.risk_rx.is_some() {
            return;
        }
        let workspace = self.workspace.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.risk_rx = Some(rx);
        std::thread::spawn(move || {
            let probe = crate::factory::login::HostLoginProbe;
            let items = crate::factory::login::all_statuses(&probe);
            let store = crate::factory::store::FactoryStore::new(&workspace);
            let risks = crate::factory::auth_risk::risk_report(
                &store,
                &items,
                &crate::factory::dates::today_iso_date(),
                crate::factory::broker::terms::PROVIDER_TERMS,
            );
            let _ = tx.send(risks);
        });
    }

    pub fn set_model_report(
        &mut self,
        report: crate::factory::model_catalog::ModelVerificationReport,
    ) {
        let attention: Vec<String> = report
            .items
            .iter()
            .filter(|i| i.needs_attention)
            .map(|i| {
                let tier = match i.tier {
                    crate::factory::routing::ModelTier::Economy => "economy",
                    crate::factory::routing::ModelTier::Standard => "standard",
                    crate::factory::routing::ModelTier::Premium => "premium",
                };
                format!("{}.{tier}", i.cli)
            })
            .collect();
        self.model_banner = (!attention.is_empty()).then_some(ModelOutdatedBanner {
            count: attention.len(),
            labels: attention,
        });
        self.model_rx = None;
        self.settings_tab.model_report = Some(report.clone());
        self.model_report = Some(report);
        self.dirty = true;
    }

    pub fn refresh_model_check(&mut self) {
        self.trigger_model_check_with(Arc::new(|cli| {
            let adapter = crate::adapters::adapter_for(cli)
                .map_err(|e| crate::adapters::base::AdapterError::UnknownCli(e.to_string()))?;
            adapter.list_models()
        }));
    }

    pub fn trigger_model_check_with(&mut self, runner: ModelProbeRunner) {
        if !self.is_factory() || self.model_rx.is_some() {
            return;
        }
        let workspace = self.workspace.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.model_rx = Some(rx);
        std::thread::spawn(move || {
            let store = crate::factory::store::FactoryStore::new(&workspace);
            let settings = crate::factory::settings::load(&store).unwrap_or_default();
            let report = crate::factory::model_catalog::verify_configured_models(
                &crate::state::CLIS,
                &settings,
                &workspace.join(".agent-workspace/factory"),
                false,
                &|cli| runner(cli),
            );
            let _ = tx.send(report);
        });
    }

    fn poll_model_check(&mut self) {
        let Some(ref rx) = self.model_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(report) => {
                self.model_rx = None;
                self.set_model_report(report);
            }
            Err(TryRecvError::Disconnected) => {
                self.model_rx = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    pub fn open_model_picker(&mut self) {
        let Some(ref report) = self.model_report else {
            self.settings_tab
                .flash("Model catalog check still running...");
            self.refresh_model_check();
            return;
        };
        if let Some(picker) = crate::status::model_picker::ModelUpdatePicker::from_report(
            self.workspace.clone(),
            report,
        ) {
            self.model_picker = Some(picker);
            self.dirty = true;
        } else {
            self.settings_tab
                .flash("All configured models are up to date");
        }
    }

    fn open_model_picker_for_tier(&mut self, cli: &str, tier: crate::factory::routing::ModelTier) {
        let Some(ref report) = self.model_report else {
            return;
        };
        if let Some(item) = report
            .items
            .iter()
            .find(|i| i.cli == cli && i.tier == tier && !i.available_models.is_empty())
            .cloned()
        {
            self.model_picker = Some(crate::status::model_picker::ModelUpdatePicker::new(
                self.workspace.clone(),
                vec![item],
            ));
            self.dirty = true;
        }
    }

    fn finish_model_picker_outcome(
        &mut self,
        outcome: crate::status::model_picker::ModelPickerOutcome,
    ) {
        use crate::status::model_picker::ModelPickerOutcome;
        match outcome {
            ModelPickerOutcome::Pending => {}
            ModelPickerOutcome::Cancelled => {
                self.model_picker = None;
            }
            ModelPickerOutcome::Completed { saved: _, summary } => {
                let decided_items: Vec<_> = self
                    .model_picker
                    .take()
                    .map(|p| p.items)
                    .unwrap_or_default();
                let store = crate::factory::store::FactoryStore::new(&self.workspace);
                let new_settings = crate::factory::settings::load(&store).unwrap_or_default();
                self.settings_tab.factory_settings = new_settings.clone();
                self.settings_tab.flash(&summary);
                self.factory_tab.notice = summary;

                if let Some(mut report) = self.model_report.clone() {
                    for resolved in &decided_items {
                        if let Some(entry) = report
                            .items
                            .iter_mut()
                            .find(|i| i.cli == resolved.cli && i.tier == resolved.tier)
                        {
                            if let Some(tiers) = new_settings.model_tiers.get(&resolved.cli) {
                                entry.configured = tiers.for_tier(resolved.tier).to_string();
                            }
                            entry.needs_attention = false;
                        }
                    }
                    self.set_model_report(report);
                }
            }
        }
        self.dirty = true;
    }

    fn handle_model_picker_key(&mut self, event: &KeyEvent) {
        let Some(ref mut picker) = self.model_picker else {
            return;
        };
        let outcome = picker.handle_key(event);
        self.finish_model_picker_outcome(outcome);
    }

    fn handle_settings_action(&mut self, action: crate::status::settings_tab::SettingsAction) {
        use crate::status::settings_tab::SettingsAction;
        match action {
            SettingsAction::Changed => self.apply_settings_changed(),
            SettingsAction::ResetUi => self.action_reset_ui(),
            SettingsAction::QuitMenu => {
                if let Some(ref quit_menu) = self.quit_menu {
                    quit_menu();
                }
            }
            SettingsAction::RenameWorkspace(ref new_name) => {
                crate::commands::rename_workspace_cmd(&self.workspace, Some(new_name));
            }
            SettingsAction::ReviewRisk(ref cli) => self.open_risk_confirm(cli),
            SettingsAction::CheckModels => {
                if self
                    .model_report
                    .as_ref()
                    .is_some_and(|r| r.needs_attention_count() > 0)
                {
                    self.open_model_picker();
                } else {
                    self.refresh_model_check();
                    self.settings_tab
                        .flash("Checking latest CLI model catalogs...");
                }
            }
            SettingsAction::OpenModelTierPicker(ref cli, tier) => {
                self.open_model_picker_for_tier(cli, tier);
            }
        }
    }

    fn poll_risks(&mut self) {
        let Some(ref rx) = self.risk_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(risks) => {
                self.risk_rx = None;
                self.set_risks(risks);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.risk_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }

    fn mark_risk_acknowledged(&mut self, cli: &str) {
        let mut risks = self.risks.clone();
        for item in risks.iter_mut().filter(|r| r.cli == cli) {
            item.risk = Some("acknowledged".to_string());
            item.acknowledge_command = None;
            item.reason = None;
        }
        self.set_risks(risks);
    }

    pub fn open_risk_confirm(&mut self, cli: &str) {
        match self
            .risks
            .iter()
            .find(|r| r.cli == cli && r.risk.as_deref() == Some("risky"))
        {
            Some(item) => {
                self.risk_confirm =
                    Some(crate::status::risk_confirm::RiskConfirm::new(item.clone()));
            }
            None => {
                self.factory_tab.notice = format!("{cli}: no risk confirmation needed.");
            }
        }
        self.dirty = true;
    }

    fn handle_risk_confirm_key(&mut self, event: &KeyEvent) {
        use crate::status::risk_confirm::RiskConfirmOutcome;
        let Some(ref mut confirm) = self.risk_confirm else {
            return;
        };
        match confirm.handle_key(event) {
            RiskConfirmOutcome::Pending => {}
            RiskConfirmOutcome::Cancelled => {
                self.risk_confirm = None;
            }
            RiskConfirmOutcome::Confirmed => {
                let item = confirm.item.clone();
                match self.acknowledge_risk(&item) {
                    Ok(()) => {
                        self.risk_confirm = None;
                        self.factory_tab.notice =
                            format!("Acknowledged {} sign-in risk ({}).", item.cli, item.method);
                        self.mark_risk_acknowledged(&item.cli);
                    }
                    Err(err) => {
                        if let Some(ref mut c) = self.risk_confirm {
                            c.error = Some(err);
                        }
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn acknowledge_risk(&self, item: &crate::factory::auth_risk::RiskItem) -> Result<(), String> {
        use crate::factory::approval::Caller;
        let store = crate::factory::store::FactoryStore::new(&self.workspace);
        let owner = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_else(|_| "you".to_string());
        let env_fn = |var: &str| std::env::var(var).ok();
        let no_pane = |_: &str| None;
        let caller = Caller::tui(&env_fn, &no_pane);
        let detected = crate::factory::broker::terms::AuthType::parse(&item.method);
        crate::factory::auth_risk::acknowledge(
            &store,
            &item.cli,
            detected,
            &item.method,
            &item.cli,
            &owner,
            &caller,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    pub fn handle_factory_action(
        &mut self,
        action: Option<crate::status::factory_tab::FactoryAction>,
    ) {
        use crate::status::factory_tab::FactoryAction;
        let Some(action) = action else {
            return;
        };
        let cfg = self.config.clone().unwrap_or_default();
        match action {
            FactoryAction::StartIdea {
                cli,
                model,
                title,
                text,
            } => {
                if let Some(msg) =
                    crate::status::risk_confirm::risk_block_message(&self.risks, &cli)
                {
                    self.factory_tab.notice = msg;
                    self.open_risk_confirm(&cli);
                    return;
                }
                match crate::factory::commands::start_idea_with_text(
                    &self.workspace,
                    &cfg,
                    &cli,
                    &model,
                    title.as_deref(),
                    &text,
                ) {
                    Ok(idea) => {
                        self.factory_tab.selected_id = Some(idea.id);
                        self.factory_tab.notice.clear();
                        self.action_refresh_now();
                    }
                    Err(err) => {
                        self.factory_tab.notice = err;
                    }
                }
            }
            FactoryAction::CancelIdea { idea_id } => {
                use crate::factory::approval::Caller;
                use crate::factory::model::{Actor, ActorKind};
                let store = crate::factory::store::FactoryStore::new(&self.workspace);
                let owner = std::env::var("USER")
                    .or_else(|_| std::env::var("LOGNAME"))
                    .unwrap_or_else(|_| "you".to_string());
                let actor = Actor {
                    kind: ActorKind::User,
                    id: owner,
                };
                let env_fn = |var: &str| std::env::var(var).ok();
                let no_pane = |_: &str| None;
                let caller = Caller::tui(&env_fn, &no_pane);
                match crate::factory::runner::cancel_idea(
                    &store, &idea_id, &idea_id, &actor, &caller,
                ) {
                    Ok(_) => {
                        self.factory_tab.notice = format!("Cancelled {idea_id}.");
                        self.action_refresh_now();
                    }
                    Err(err) => {
                        self.factory_tab.notice = err.to_string();
                    }
                }
            }
            FactoryAction::OpenOrResumeOrchestrator { idea_id } => {
                match crate::factory::commands::resume_idea(&self.workspace, &cfg, &idea_id) {
                    Ok(_) => {
                        self.action_refresh_now();
                    }
                    Err(err) => {
                        if let Some(ref mut detail) = self.factory_tab.detail {
                            detail.notice = err;
                        } else {
                            self.factory_tab.notice = err;
                        }
                    }
                }
            }
            FactoryAction::OpenWorkerPane { pane_id } => {
                let err_msg = match self.tmux {
                    Some(ref tmux) => crate::tmux::layout::Layout::new(tmux)
                        .select_agent(&pane_id, false)
                        .err()
                        .map(|err| format!("Could not focus worker pane {pane_id}: {err}")),
                    None => Some(format!("Tmux client unavailable for pane {pane_id}.")),
                };
                if let Some(msg) = err_msg {
                    if let Some(ref mut mon) = self.factory_tab.run_monitor {
                        mon.notice = msg;
                    } else if let Some(ref mut agents) = self.factory_tab.agents {
                        agents.notice = msg;
                    } else {
                        self.factory_tab.notice = msg;
                    }
                }
            }
            FactoryAction::ReviewRisk { cli } => {
                self.open_risk_confirm(&cli);
            }
            FactoryAction::OpenLoginPane { cli } => {
                if let Some(ref tmux) = self.tmux {
                    match crate::factory::login::open_login_pane(
                        tmux,
                        &self.workspace,
                        &cli,
                        &crate::factory::login::HostLoginProbe,
                    ) {
                        Ok(res) => {
                            if let Some(ref mut mon) = self.factory_tab.run_monitor {
                                mon.notice =
                                    format!("Opened {cli} sign-in pane ({}).", res.pane_id);
                            }
                            self.action_refresh_now();
                        }
                        Err(err) => {
                            if let Some(ref mut mon) = self.factory_tab.run_monitor {
                                mon.notice = err.to_string();
                            }
                        }
                    }
                } else if let Some(ref mut mon) = self.factory_tab.run_monitor {
                    mon.notice =
                        format!("Run `tandem factory login open {cli}` in tmux to sign in.");
                }
            }
            FactoryAction::Refresh => {
                self.action_refresh_now();
            }
        }
    }

    fn open_qr_popup(&self) -> bool {
        let Some(ref client) = self.tmux else {
            return false;
        };
        let url = crate::web_manager::access_url_for_workspace(
            &self.web_tab.web_config,
            self.web_tab.workspace_socket.as_deref(),
        );
        let (w, h) = crate::status::qr::qr_popup_size(&url);
        let ws = self.workspace.to_string_lossy();
        let launcher = crate::tmux::keys::launcher_for(None, Some(&ws));
        let cmd = format!("{launcher} web-qr");
        client
            .run_checked(&[
                "display-popup",
                "-E",
                "-w",
                &w.to_string(),
                "-h",
                &h.to_string(),
                "-T",
                " Scan to connect ",
                &cmd,
            ])
            .is_ok()
    }

    fn dependencies_ready(&mut self, state_dir: &std::path::Path) -> bool {
        use crate::status::web_tab::DepsPrompt;
        use crate::web_deps::{BUN_DOCS_URL, manual_lines, plan_from_facts, platform_label};
        let ttyd_enabled = self.web_tab.web_config.ttyd_enabled;
        let report = self.deps.check(ttyd_enabled);
        let plan = plan_from_facts(&report.facts);
        if !plan.bun_missing {
            if plan.ttyd_missing {
                let hint = plan
                    .manual
                    .iter()
                    .find(|m| m.dep == "ttyd")
                    .and_then(|m| m.commands.first().cloned())
                    .unwrap_or_default();
                self.web_tab.flash(&format!(
                    "ttyd is not installed, so terminal attach is unavailable: {hint}"
                ));
            }
            return true;
        }

        self.web_tab.web_config.enabled = false;
        let cfg_path = crate::web_manager::web_config_path(state_dir);
        let _ = crate::web_manager::save_web_config(&cfg_path, &self.web_tab.web_config);
        self.web_tab.web_status = crate::web_manager::WebStatus::Off;
        self.dirty = true;

        let label = platform_label(&report.facts.platform);
        if !plan.supported {
            self.web_tab.deps_help = Some(vec![
                format!(
                    "bun is required for tandem-web but is not available for {label}: {}.",
                    plan.unsupported_reason.clone().unwrap_or_default()
                ),
                format!("See {BUN_DOCS_URL}"),
            ]);
            return false;
        }
        if !plan.can_auto_install {
            let mut lines = vec![format!(
                "bun is required for tandem-web and tandem cannot install it for you on {label}."
            )];
            lines.extend(manual_lines(&plan, None));
            self.web_tab.deps_help = Some(lines);
            return false;
        }

        let script_path = plan
            .script
            .as_ref()
            .and_then(|s| self.deps.write_script(state_dir, s).ok());
        let preview = plan
            .auto_install
            .iter()
            .filter_map(|dep| plan.manual.iter().find(|m| &m.dep == dep))
            .filter_map(|m| m.commands.first().cloned())
            .collect::<Vec<_>>()
            .join(" ; ");
        self.web_tab.deps_prompt = Some(DepsPrompt {
            platform_label: label,
            missing: plan.auto_install.join(", "),
            script_path,
            preview,
            focus: 0,
        });
        false
    }

    fn start_deps_install(&mut self) {
        let Some(prompt) = self.web_tab.deps_prompt.take() else {
            return;
        };
        let Some(script) = prompt.script_path else {
            self.web_tab.web_status = crate::web_manager::WebStatus::Error(
                "could not write the installer script".to_string(),
            );
            return;
        };
        let log = self.web_state_dir().join("install-web-deps.log");
        self.web_tab.installing = true;
        self.web_tab.flash("Installing dependencies…");
        self.deps_install_rx = Some(self.deps.start_install(&script, &log));
        self.dirty = true;
    }

    fn show_manual_install(&mut self) {
        use crate::web_deps::{manual_lines, plan_from_facts};
        let script_path = self.web_tab.deps_prompt.take().and_then(|p| p.script_path);
        let report = self.deps.check(self.web_tab.web_config.ttyd_enabled);
        let plan = plan_from_facts(&report.facts);
        self.web_tab.deps_help = Some(manual_lines(&plan, script_path.as_deref()));
        self.dirty = true;
    }

    fn poll_deps_install(&mut self) {
        use crate::web_deps::plan_from_facts;
        use crate::web_manager::WebStatus;
        let Some(rx) = self.deps_install_rx.as_ref() else {
            return;
        };
        let outcome = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
            Ok(outcome) => Some(outcome),
        };
        self.deps_install_rx = None;
        self.web_tab.installing = false;
        self.dirty = true;

        match outcome {
            None => {
                self.web_tab.web_status =
                    WebStatus::Error("the installer stopped unexpectedly".to_string());
            }
            Some(o) if !o.success => {
                self.web_tab.web_status = WebStatus::Error(o.message);
            }
            Some(_) => {
                let report = self.deps.check(self.web_tab.web_config.ttyd_enabled);
                if plan_from_facts(&report.facts).bun_missing {
                    self.web_tab.web_status = WebStatus::Error(
                        "the installer finished, but bun is still not available; open a new terminal or check that ~/.bun/bin is on your PATH".to_string(),
                    );
                } else {
                    self.web_tab.web_config.enabled = true;
                    self.apply_web_changed();
                }
            }
        }
    }

    pub fn apply_web_changed(&mut self) {
        let state_dir = self.web_state_dir();
        if self.web_tab.web_config.enabled && !self.dependencies_ready(&state_dir) {
            return;
        }
        let cfg_path = crate::web_manager::web_config_path(&state_dir);
        let cfg = self.web_tab.web_config.clone();
        let _ = crate::web_manager::save_web_config(&cfg_path, &cfg);

        let _ = self.web_daemon.stop_daemon(&state_dir);
        self.web_tab.web_status = if cfg.enabled {
            match self
                .web_daemon
                .start_daemon(&cfg, &self.workspace, &state_dir)
            {
                Ok(_) => self.web_daemon.status(&cfg, &state_dir),
                Err(err) => crate::web_manager::WebStatus::Error(err.to_string()),
            }
        } else {
            self.web_daemon.status(&cfg, &state_dir)
        };
        self.dirty = true;
    }

    pub fn action_reset_ui(&mut self) {
        if let Some(ref tmux) = self.tmux {
            let mut layout = crate::tmux::layout::Layout::new(tmux);
            layout.factory = self.is_factory();
            let _ = layout.reset_ui();
        }
        self.settings_tab.prefs = crate::tmux::grid::GridPrefs::default();
        self.settings_tab.sidebar_mode = crate::tmux::grid::SidebarMode::default();
        self.set_tab(StatusTab::Status);
        if let Some(ref autosave) = self.autosave {
            autosave();
        }
        self.dirty = true;
    }

    pub fn tick_timers(&mut self) {
        self.poll_risks();
        self.poll_model_check();
        self.poll_deps_install();
        self.poll_factory_intent();
        if self.factory_tab.poll_background() {
            self.dirty = true;
        }
        let now = self.now();
        if now - self.last_refresh >= self.refresh_seconds {
            self.action_refresh_now();
        }
        if let Some(ref autosave) = self.autosave
            && now - self.last_autosave >= self.autosave_seconds
        {
            autosave();
            self.last_autosave = now;
        }
        if now - self.last_update_check >= CHECK_INTERVAL_SECONDS {
            self.maybe_check_update();
        }
    }

    pub fn handle_key(&mut self, event: &KeyEvent) {
        if self.model_picker.is_some() {
            self.handle_model_picker_key(event);
            return;
        }
        if self.risk_confirm.is_some() {
            self.handle_risk_confirm_key(event);
            return;
        }
        if event.code == KeyCode::Char('M')
            && !self.settings_tab.is_editing_or_modal()
            && !self.factory_tab.captures_input()
            && (self.model_banner.is_some() || self.model_report.is_some())
        {
            self.open_model_picker();
            return;
        }
        if let Some(ref banner) = self.ready_grace_banner
            && matches_crossterm_event(FACTORY_UNDO_READY_KEY, event, &self.platform)
        {
            let idea_id = banner.idea_id.clone();
            self.undo_ready_from_banner(&idea_id);
            return;
        }

        if let Ok(k_refresh) = crossterm_key(STATUS_REFRESH)
            && event.code == k_refresh.code
            && event.modifiers == k_refresh.modifiers
        {
            self.action_refresh_now();
            return;
        }

        if let Ok(k_goto) = crossterm_key(GO_TO_AGENT)
            && event.code == k_goto.code
            && event.modifiers == k_goto.modifiers
        {
            self.action_goto();
            return;
        }

        if let Ok(k_status) = crossterm_key("Alt+s")
            && event.code == k_status.code
            && event.modifiers == k_status.modifiers
        {
            self.action_show_status();
            return;
        }

        if let Ok(k_queries) = crossterm_key("Alt+q")
            && event.code == k_queries.code
            && event.modifiers == k_queries.modifiers
        {
            self.action_show_queries();
            return;
        }

        let is_alt_comma = (event.code == KeyCode::Char(',')
            && event
                .modifiers
                .contains(crossterm::event::KeyModifiers::ALT))
            || event.code == KeyCode::Char('≤');
        if is_alt_comma {
            self.set_tab(StatusTab::Settings);
            return;
        }

        if self.is_factory() && matches_crossterm_event(FACTORY_TAB_KEY, event, &self.platform) {
            self.set_tab(StatusTab::Factory);
            return;
        }

        if let Ok(k_update) = crossterm_key(UPDATE_NOW_KEY)
            && event.code == k_update.code
            && event.modifiers == k_update.modifiers
            && self.offer_banner.is_some()
        {
            self.action_update_now();
            return;
        }

        let is_shift_tab = event.code == KeyCode::BackTab
            || (event.code == KeyCode::Tab
                && event
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::SHIFT));

        if is_shift_tab {
            self.set_tab(self.tab.prev_for(self.is_factory()));
            return;
        }

        let web_captures = self.tab == StatusTab::Web && self.web_tab.captures_input();
        let factory_captures = self.tab == StatusTab::Factory && self.factory_tab.captures_input();
        if event.modifiers.is_empty()
            && !web_captures
            && !factory_captures
            && let KeyCode::Char(c @ '1'..='7') = event.code
        {
            let index = c as usize - '1' as usize;
            if let Some(tab) = StatusTab::from_index_for(index, self.is_factory()) {
                self.set_tab(tab);
            }
            return;
        }

        if self.tab == StatusTab::Queries {
            if self.queries_tab.handle_key(event) {
                self.action_refresh_now();
            }
            return;
        }

        if self.tab == StatusTab::Web {
            if !web_captures && event.code == KeyCode::Tab {
                self.set_tab(self.tab.next_for(self.is_factory()));
                return;
            }
            let action = self.web_tab.handle_key(event);
            self.handle_web_action(action);
            self.dirty = true;
            return;
        }

        if self.tab == StatusTab::Settings {
            if !self.settings_tab.is_editing_or_modal() && event.code == KeyCode::Tab {
                self.set_tab(self.tab.next_for(self.is_factory()));
                return;
            }
            if let Some(action) = self.settings_tab.handle_key(event) {
                self.handle_settings_action(action);
            }
            self.dirty = true;
            return;
        }

        if event.code == KeyCode::Tab
            && !(self.tab == StatusTab::Factory
                && self.factory_tab.view != crate::status::factory_tab::FactoryView::Board)
        {
            self.set_tab(self.tab.next_for(self.is_factory()));
            return;
        }

        let view_h = if self.body_area.height > 0 {
            self.body_area.height as usize
        } else {
            20
        };
        let view_w = if self.body_area.width > 0 {
            self.body_area.width
        } else {
            80
        };

        match self.tab {
            StatusTab::Status => match event.code {
                KeyCode::Up => {
                    self.sessions_state.select_prev(&self.session_items);
                }
                KeyCode::Down => {
                    self.sessions_state.select_next(&self.session_items);
                }
                KeyCode::Enter => {
                    self.action_goto();
                }
                _ => {}
            },
            StatusTab::Sprint => {
                let lines = sprint_tab::lines(&self.snapshot, view_w);
                self.sprint_scroll
                    .handle_key(event.code, lines.len(), view_h);
            }
            StatusTab::Spec => {
                let lines = spec_tab::lines(&self.snapshot, view_w);
                self.spec_scroll.handle_key(event.code, lines.len(), view_h);
            }
            StatusTab::Task => {
                let lines = task_tab::lines(&self.snapshot, view_w);
                self.task_scroll.handle_key(event.code, lines.len(), view_h);
            }
            StatusTab::Factory => {
                self.factory_tab.platform = self.platform.clone();
                let action = self.factory_tab.handle_key(event, &self.snapshot);
                self.handle_factory_action(action);
                self.dirty = true;
            }
            StatusTab::Queries | StatusTab::Web | StatusTab::Settings => {}
        }
    }

    pub fn handle_mouse(&mut self, event: &MouseEvent) {
        if self.model_picker.is_some() {
            let key = self.model_picker.as_mut().and_then(|p| p.mouse_key(event));
            if let Some(key) = key {
                self.handle_model_picker_key(&key);
            }
            self.dirty = true;
            return;
        }
        if self.risk_confirm.is_some() {
            let full = self.last_area;
            if let Some(key) = self
                .risk_confirm
                .as_ref()
                .and_then(|c| c.key_for_click(event, full))
            {
                self.handle_risk_confirm_key(&key);
            }
            return;
        }
        let col = event.column;
        let row = event.row;

        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(ref banner) = self.ready_grace_banner {
                    let action = banner.click_at(col, row, self.banner_area);
                    if let BannerAction::UndoReady(idea_id) = action {
                        self.undo_ready_from_banner(&idea_id);
                        return;
                    }
                }

                if let Some(ref banner) = self.model_banner {
                    let action = banner.click_at(col, row, self.banner_area);
                    if action == BannerAction::ReviewModels {
                        self.open_model_picker();
                        return;
                    }
                }

                if let Some(ref banner) = self.update_banner {
                    let action = banner.click_at(col, row, self.banner_area);
                    if action == BannerAction::DismissUpdate {
                        self.update_banner = None;
                        return;
                    }
                }

                if let Some(ref banner) = self.offer_banner {
                    let action = banner.click_at(col, row, self.banner_area);
                    match action {
                        BannerAction::Later | BannerAction::SkipVersion(_) => {
                            self.offer_banner = None;
                            return;
                        }
                        BannerAction::RunUpdate => {
                            return;
                        }
                        _ => {}
                    }
                }

                if row == self.tabs_area.y
                    && let Some(new_idx) =
                        self.tab_bar
                            .click_at(col, self.tabs_area.x, self.tabs_area.width)
                {
                    if let Some(tab) = StatusTab::from_index_for(new_idx, self.is_factory()) {
                        self.set_tab(tab);
                    }
                    return;
                }

                match self.tab {
                    StatusTab::Status => {
                        if self.collapsible_repos.click_at(row, self.repos_header_y) {
                            return;
                        }
                        if self
                            .collapsible_conflicts
                            .click_at(row, self.conflicts_header_y)
                        {
                            return;
                        }
                        if let Some(_idx) = self.sessions_state.click_at(
                            col,
                            row,
                            self.sessions_area.y,
                            self.sessions_area.height,
                            &self.session_items,
                        ) {
                            self.action_goto();
                        }
                    }
                    StatusTab::Queries
                        if self.queries_tab.handle_mouse(event, self.sessions_area) =>
                    {
                        self.action_refresh_now();
                    }
                    StatusTab::Factory => {
                        self.factory_tab.platform = self.platform.clone();
                        let action = self.factory_tab.handle_mouse(event, &self.snapshot);
                        self.handle_factory_action(action);
                        self.dirty = true;
                    }
                    StatusTab::Web => {
                        let action = self.web_tab.handle_mouse(event, self.body_area);
                        self.handle_web_action(action);
                        self.dirty = true;
                    }
                    StatusTab::Settings => {
                        if let Some(action) = self.settings_tab.handle_mouse(event, self.body_area)
                        {
                            self.handle_settings_action(action);
                            self.dirty = true;
                        }
                    }
                    _ => {}
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let view_h = if self.body_area.height > 0 {
                    self.body_area.height as usize
                } else {
                    20
                };
                let view_w = if self.body_area.width > 0 {
                    self.body_area.width
                } else {
                    80
                };
                match self.tab {
                    StatusTab::Sprint => {
                        let lines = sprint_tab::lines(&self.snapshot, view_w);
                        self.sprint_scroll
                            .handle_mouse(event.kind, lines.len(), view_h);
                    }
                    StatusTab::Spec => {
                        let lines = spec_tab::lines(&self.snapshot, view_w);
                        self.spec_scroll
                            .handle_mouse(event.kind, lines.len(), view_h);
                    }
                    StatusTab::Task => {
                        let lines = task_tab::lines(&self.snapshot, view_w);
                        self.task_scroll
                            .handle_mouse(event.kind, lines.len(), view_h);
                    }
                    StatusTab::Factory => {
                        self.factory_tab.platform = self.platform.clone();
                        let action = self.factory_tab.handle_mouse(event, &self.snapshot);
                        self.handle_factory_action(action);
                        self.dirty = true;
                    }
                    StatusTab::Settings => {
                        self.settings_tab.handle_mouse(event, self.body_area);
                        self.dirty = true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.last_area = area;
        self.render_base(area, buf);
        if let Some(ref confirm) = self.risk_confirm {
            confirm.render(area, buf);
        }
        if let Some(ref mut picker) = self.model_picker {
            picker.render(area, buf);
        }
    }

    fn render_base(&mut self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 || area.width == 0 {
            return;
        }

        let compact = area.height < COMPACT_BELOW_ROWS;

        let has_ready_banner = !compact && self.ready_grace_banner.is_some();
        let has_model_banner = !compact && self.model_banner.is_some();
        let has_update_banner = !compact && self.update_banner.is_some();
        let has_offer_banner = !compact && self.offer_banner.is_some();
        let banner_height =
            if has_ready_banner || has_model_banner || has_update_banner || has_offer_banner {
                1
            } else {
                0
            };

        let chunks = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(banner_height), // Banner (if any)
                Constraint::Length(1),             // Tab bar
                Constraint::Length(1),             // Summary line
                Constraint::Min(0),                // Body / Queries
                Constraint::Length(1),             // Footer
            ])
            .split(area);

        self.banner_area = chunks[0];
        if has_ready_banner {
            if let Some(ref banner) = self.ready_grace_banner {
                banner.render(chunks[0], buf);
            }
        } else if has_model_banner {
            if let Some(ref banner) = self.model_banner {
                banner.render(chunks[0], buf);
            }
        } else if has_update_banner {
            if let Some(ref banner) = self.update_banner {
                banner.render(chunks[0], buf);
            }
        } else if has_offer_banner && let Some(ref banner) = self.offer_banner {
            banner.render(chunks[0], buf);
        }

        self.tabs_area = chunks[1];
        (&self.tab_bar).render(chunks[1], buf);

        let summary_text = render::summary_line(&self.snapshot);
        let summary_style = Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD);
        buf.set_stringn(
            chunks[2].x + 1,
            chunks[2].y,
            &summary_text,
            chunks[2].width.saturating_sub(2) as usize,
            summary_style,
        );

        self.body_area = chunks[3];
        if !compact {
            match self.tab {
                StatusTab::Status => {
                    self.render_status_tab(chunks[3], buf);
                }
                StatusTab::Sprint => {
                    let lines = sprint_tab::lines(&self.snapshot, chunks[3].width);
                    self.sprint_scroll.render_lines(&lines, chunks[3], buf);
                }
                StatusTab::Spec => {
                    let lines = spec_tab::lines(&self.snapshot, chunks[3].width);
                    self.spec_scroll.render_lines(&lines, chunks[3], buf);
                }
                StatusTab::Task => {
                    let lines = task_tab::lines(&self.snapshot, chunks[3].width);
                    self.task_scroll.render_lines(&lines, chunks[3], buf);
                }
                StatusTab::Queries => {
                    self.queries_tab.render(chunks[3], buf);
                }
                StatusTab::Web => {
                    self.web_tab.render(chunks[3], buf);
                }
                StatusTab::Settings => {
                    self.settings_tab.render(chunks[3], buf);
                }
                StatusTab::Factory => {
                    self.factory_tab.render(&self.snapshot, chunks[3], buf);
                }
            }
        }

        self.render_footer(chunks[4], buf);
    }

    fn render_status_tab(&mut self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 || area.width == 0 {
            return;
        }

        let mut y = area.y;
        let bottom = area.y + area.height;

        if let Some(headline) = render::sprint_line(&self.snapshot)
            && y < bottom
        {
            buf.set_stringn(
                area.x + 1,
                y,
                &headline,
                (area.width as usize).saturating_sub(2),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            );
            y += 1;
        }

        if let Some(notice) = self.snapshot.planning_notice.as_deref() {
            for line in render::planning_notice_lines(notice, area.width.saturating_sub(2)) {
                if y >= bottom {
                    break;
                }
                buf.set_line(area.x + 1, y, &line, area.width.saturating_sub(2));
                y += 1;
            }
        }

        let label_style = Style::default().fg(Color::Yellow);
        buf.set_string(area.x + 1, y, "In progress", label_style);
        y += 1;

        let sess_count = self.session_items.len().min(6) as u16;
        let sess_height = sess_count.min(bottom.saturating_sub(y));
        self.sessions_area = Rect::new(area.x, y, area.width, sess_height);
        if sess_height > 0 {
            let opt_list = OptionList::new(&self.session_items);
            opt_list.render(self.sessions_area, buf, &mut self.sessions_state);
            y += sess_height;
        }

        let in_prog = render::in_progress_text(&self.snapshot);
        for line in in_prog.lines() {
            if y >= bottom {
                break;
            }
            buf.set_stringn(
                area.x + 1,
                y,
                line,
                (area.width as usize).saturating_sub(2),
                Style::default().fg(Color::DarkGray),
            );
            y += 1;
        }

        if y < bottom {
            buf.set_stringn(
                area.x + 1,
                y,
                "Sprint, Spec and Task have their own tabs",
                (area.width as usize).saturating_sub(2),
                Style::default().fg(Color::DarkGray),
            );
            y += 1;
        }

        if y < bottom {
            self.repos_header_y = y;
            self.collapsible_repos.render_header(
                Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1),
                buf,
            );
            y += 1;
            if self.collapsible_repos.expanded && y < bottom {
                let repos_w = (area.width.saturating_sub(6) as usize).max(render::MIN_WIDTH);
                let repos_text = render::repos_text(&self.snapshot, repos_w);
                for line in repos_text.lines() {
                    if y >= bottom {
                        break;
                    }
                    buf.set_stringn(
                        area.x + 3,
                        y,
                        line,
                        area.width.saturating_sub(4) as usize,
                        Style::default().fg(Color::White),
                    );
                    y += 1;
                }
            }
        }

        if y < bottom {
            self.conflicts_header_y = y;
            self.collapsible_conflicts.render_header(
                Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1),
                buf,
            );
            y += 1;
            if self.collapsible_conflicts.expanded && y < bottom {
                let conflicts_text = render::conflicts_text(&self.snapshot);
                for line in conflicts_text.lines() {
                    if y >= bottom {
                        break;
                    }
                    buf.set_stringn(
                        area.x + 3,
                        y,
                        line,
                        area.width.saturating_sub(4) as usize,
                        Style::default().fg(Color::Red),
                    );
                    y += 1;
                }
            }
        }
    }

    fn render_footer(&self, area: Rect, buf: &mut Buffer) {
        let d = |k: &str| display_shortcut(k, &self.platform).unwrap_or_else(|_| k.to_string());
        let jump_range = if self.is_factory() { "1-8" } else { "1-7" };
        let mut items = Vec::new();
        match self.tab {
            StatusTab::Status => {
                items.push(FooterItem::new("Tab", "Switch tabs"));
                items.push(FooterItem::new(jump_range, "Jump"));
                items.push(FooterItem::new("↑↓", "Move"));
                items.push(FooterItem::new(d(GO_TO_AGENT), "Go to agent"));
                items.push(FooterItem::new(d(STATUS_REFRESH), "Refresh"));
                items.push(FooterItem::new(d("Alt+s"), "Status"));
                items.push(FooterItem::new(d("Alt+q"), "Queries"));
            }
            StatusTab::Sprint | StatusTab::Spec | StatusTab::Task => {
                items.push(FooterItem::new("Tab", "Switch tabs"));
                items.push(FooterItem::new(jump_range, "Jump"));
                items.push(FooterItem::new("↑↓", "Scroll"));
                items.push(FooterItem::new(d(STATUS_REFRESH), "Refresh"));
                items.push(FooterItem::new(d("Alt+s"), "Status"));
                items.push(FooterItem::new(d("Alt+q"), "Queries"));
            }
            StatusTab::Queries => {
                items.push(FooterItem::new("Tab", "Next element"));
                items.push(FooterItem::new("Shift+Tab", "Prev tab"));
                items.push(FooterItem::new(jump_range, "Jump"));
                items.push(FooterItem::new("↑↓", "Move"));
                items.push(FooterItem::new(d(STATUS_REFRESH), "Refresh"));
                items.push(FooterItem::new(d("Alt+s"), "Status"));
                items.push(FooterItem::new(d("Alt+q"), "Queries"));
            }
            StatusTab::Web if self.web_tab.editing_port.is_some() => {
                items.push(FooterItem::new("0-9", "Type port"));
                items.push(FooterItem::new("Enter", "Save"));
                items.push(FooterItem::new("Esc", "Cancel"));
            }
            StatusTab::Web => {
                items.push(FooterItem::new("↑↓", "Move"));
                items.push(FooterItem::new("←→", "Change"));
                items.push(FooterItem::new("Enter", "Activate"));
                items.push(FooterItem::new("Tab", "Next tab"));
            }
            StatusTab::Settings => {
                items.push(FooterItem::new("↑↓", "Move"));
                items.push(FooterItem::new("←→", "Change"));
                items.push(FooterItem::new("Enter", "Activate"));
                items.push(FooterItem::new("Tab", "Next tab"));
            }
            StatusTab::Factory => {
                items.push(FooterItem::new("Tab", "Switch tabs"));
                items.push(FooterItem::new(jump_range, "Jump"));
                items.push(FooterItem::new("↑↓", "Move"));
                items.push(FooterItem::new(d(STATUS_REFRESH), "Refresh"));
                items.push(FooterItem::new(d("Alt+s"), "Status"));
                items.push(FooterItem::new(d("Alt+q"), "Queries"));
            }
        }
        if self.offer_banner.is_some() {
            items.push(FooterItem::new(d(UPDATE_NOW_KEY), "Update now"));
        }
        let footer = Footer::new(&items);
        footer.render(area, buf);
    }

    pub fn run<B: ratatui::backend::Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
    ) -> Result<(), std::io::Error> {
        self.action_refresh_now();
        self.refresh_risks();
        let mut last_tick = std::time::Instant::now();
        let mut last_risk_refresh = std::time::Instant::now();
        loop {
            if self.dirty {
                terminal.draw(|f| self.render(f.area(), f.buffer_mut()))?;
                self.dirty = false;
            }
            let timeout = Duration::from_millis(200);
            if crossterm::event::poll(timeout)? {
                match crossterm::event::read()? {
                    crossterm::event::Event::Key(key) => {
                        if key
                            .modifiers
                            .contains(crossterm::event::KeyModifiers::CONTROL)
                            && key.code == KeyCode::Char('c')
                        {
                            break;
                        }
                        self.handle_key(&key);
                        self.dirty = true;
                    }
                    crossterm::event::Event::Mouse(mouse) => {
                        self.handle_mouse(&mouse);
                        self.dirty = true;
                    }
                    crossterm::event::Event::Resize(..) => {
                        self.dirty = true;
                    }
                    _ => {}
                }
            }
            if last_tick.elapsed() >= Duration::from_millis(500) {
                self.tick_timers();
                last_tick = std::time::Instant::now();
            }
            if last_risk_refresh.elapsed() >= Duration::from_secs(60) && self.risk_confirm.is_none()
            {
                self.refresh_risks();
                last_risk_refresh = std::time::Instant::now();
                self.dirty = true;
            }
        }
        Ok(())
    }
}

pub fn run_status(workspace: &std::path::Path, config: &Config) -> Result<(), std::io::Error> {
    let layout = Arc::new(crate::commands::make_layout(workspace, config));
    let socket = crate::tmux::client::socket_for(workspace);
    let tmux = TmuxClient::new(&socket, None);
    let coord_dir = crate::commands::coord_dir_for(workspace, config);
    let store = CoordStore::new(coord_dir);
    let ws = workspace.to_path_buf();
    let autosave_factory = config.mode.is_factory();
    let autosave_layout = Arc::clone(&layout);
    let autosave = Arc::new(move || {
        let _ = crate::commands::autosave_for(&autosave_layout, &ws, autosave_factory);
    });
    let quit_layout = Arc::clone(&layout);
    let quit_ws = layout.workspace.clone();
    let quit_menu = Arc::new(move || {
        crate::commands::quit_menu(&quit_layout, quit_ws.as_deref());
    });
    let mut app = StatusApp::new(
        workspace.to_path_buf(),
        store,
        Some(tmux),
        Some(config.clone()),
    )
    .with_autosave(autosave, AUTOSAVE_SECONDS)
    .with_quit_menu(quit_menu);

    let state_dir = crate::registry::resolve_state_dir();
    let cfg_path = crate::web_manager::web_config_path(&state_dir);
    let web_cfg = crate::web_manager::load_web_config(&cfg_path).unwrap_or_default();
    let ip_candidates = crate::net_interfaces::discover_ips();
    app.web_tab.set_web_config(web_cfg);
    app.web_tab.set_workspace_socket(Some(socket));
    app.web_tab.set_ip_candidates(ip_candidates);
    if app.web_tab.web_config.enabled
        && crate::web_manager::daemon_needs_restart(workspace, &state_dir)
    {
        app.apply_web_changed();
    } else {
        app.web_tab.web_status = app.web_daemon.status(&app.web_tab.web_config, &state_dir);
    }

    run_app_in_terminal(&mut app)
}

fn run_app_in_terminal(app: &mut StatusApp) -> Result<(), std::io::Error> {
    crossterm::terminal::enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(
        stdout,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture
    )?;
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;

    let res = app.run(&mut terminal);

    let _ = crossterm::terminal::disable_raw_mode();
    let _ = crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture
    );
    let _ = terminal.show_cursor();

    res
}
