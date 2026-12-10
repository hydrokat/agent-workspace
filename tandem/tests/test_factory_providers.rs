mod common;

use std::collections::{BTreeMap, HashMap};

use common::TempDir;
use common::factory_fixture::{FactoryFixture, prepare_ready_idea, sys_actor, user_caller};
use tandem::config::Config;
use tandem::factory::commands::start_idea;
use tandem::factory::permissions;
use tandem::factory::providers::{
    FACTORY_ENABLED_CLIS, FACTORY_KNOWN_CLIS, disabled_reason, is_factory_cli_enabled,
};
use tandem::factory::routing::RoutingContext;
use tandem::factory::run::{CreateRunOptions, create_run, get_run};
use tandem::factory::settings;
use tandem::factory::store::FactoryStore;
use tandem::factory::team::{
    AssignmentSource, AssignmentsFile, StageAssignment, resolve_stage_assignment, save_assignments,
};
use tandem::factory::workflow::parse::load_workflow_file;
use tandem::factory::workflow::validate::validate;
use tandem::status::factory_tab::NewIdeaModal;

#[test]
fn agy_disabled_by_default() {
    assert_eq!(FACTORY_ENABLED_CLIS, ["claude", "opencode"]);
    assert_eq!(FACTORY_KNOWN_CLIS, ["claude", "agy", "opencode"]);
    assert!(is_factory_cli_enabled("claude"));
    assert!(is_factory_cli_enabled("opencode"));
    assert!(!is_factory_cli_enabled("agy"));
    assert!(!is_factory_cli_enabled("bogus"));
    assert_eq!(
        disabled_reason("agy").as_deref(),
        Some("Gemini (agy) is disabled in Factory Mode for now")
    );
    assert_eq!(disabled_reason("claude"), None);
}

#[test]
fn settings_agy_rejected() {
    let ws = TempDir::new();
    let store = FactoryStore::new(ws.path());
    let caller = user_caller();

    let err = settings::set(&store, "default_worker_cli", "agy", "you", &caller).unwrap_err();
    assert!(
        err.to_string().contains("disabled in Factory Mode"),
        "{err}"
    );

    for cli in ["auto", "claude", "opencode"] {
        let ok = settings::set(&store, "default_worker_cli", cli, "you", &caller).unwrap();
        assert_eq!(ok.settings.default_worker_cli, cli);
    }
}

#[test]
fn stale_agy_default_worker_cli_still_loads_and_other_settings_can_change() {
    let ws = TempDir::new();
    let store = FactoryStore::new(ws.path());
    store.ensure().unwrap();
    let mut cfg = store.settings().unwrap();
    cfg.default_worker_cli = "agy".to_string();
    settings::validate(&cfg).unwrap();
    std::fs::write(
        store.root.join("settings.json"),
        serde_json::to_vec_pretty(&cfg).unwrap(),
    )
    .unwrap();

    let loaded = store.settings().unwrap();
    assert_eq!(loaded.default_worker_cli, "agy", "never silently rewritten");
    let changed = settings::set(
        &store,
        "orchestrator_may_choose",
        "false",
        "you",
        &user_caller(),
    )
    .unwrap();
    assert_eq!(changed.settings.default_worker_cli, "agy");
}

#[test]
fn start_idea_refuses_agy_orchestrator() {
    let ws = TempDir::new();
    let err = start_idea(ws.path(), &Config::default(), "agy", "gemini-2.5-pro", None).unwrap_err();
    assert!(
        err.contains("Gemini (agy) is disabled in Factory Mode"),
        "{err}"
    );
}

#[test]
fn new_idea_modal_shows_agy_disabled_even_when_installed() {
    let installed: HashMap<String, bool> = ["claude", "agy", "opencode"]
        .iter()
        .map(|c| (c.to_string(), true))
        .collect();
    let modal = NewIdeaModal::new(installed, std::sync::Arc::new(|_cli: &str| Ok(Vec::new())));
    let labels: Vec<(String, bool)> = modal
        .cli_items
        .iter()
        .map(|i| (i.label.clone(), !i.disabled))
        .collect();
    assert!(
        labels.iter().any(|(label, enabled)| label.contains("agy")
            && label.contains("disabled")
            && !enabled),
        "{labels:?}"
    );
    assert!(
        labels
            .iter()
            .any(|(label, enabled)| label == "claude" && *enabled)
    );
}

fn run_with_stale_assignment(cli: &str, model: &str) -> (FactoryFixture, String) {
    let fixture = FactoryFixture::new("success");
    let idea_id = prepare_ready_idea(&fixture, "Providers");
    let run = create_run(
        &fixture.store,
        &fixture.workspace,
        &idea_id,
        CreateRunOptions::default(),
        &sys_actor(),
    )
    .unwrap();
    let mut stages = BTreeMap::new();
    stages.insert(
        "develop".to_string(),
        StageAssignment {
            stage: "develop".to_string(),
            cli: cli.to_string(),
            model: model.to_string(),
            role: "senior-backend-dev".to_string(),
            source: AssignmentSource::User,
            updated: 0.0,
            updated_by: "alice".to_string(),
            selection: None,
        },
    );
    save_assignments(&fixture.store, &run.id, &AssignmentsFile { stages }).unwrap();
    (fixture, run.id)
}

#[test]
fn saved_agy_assignment_refused_at_launch() {
    let (fixture, run_id) = run_with_stale_assignment("agy", "gemini-2.5-pro");
    let run = get_run(&fixture.store, &run_id).unwrap().unwrap();
    let cfg = fixture.store.settings().unwrap();
    let wf = validate(
        &load_workflow_file(&fixture.store.run_dir(&run_id).join("workflow.yaml")).unwrap(),
        &cfg,
    )
    .unwrap();
    let dev = wf.stages.iter().find(|s| s.name == "develop").unwrap();
    let grant = permissions::grant(dev.agent, dev, "workspace", &wf, &cfg, false).unwrap();

    let err = resolve_stage_assignment(
        &fixture.store,
        &run,
        dev,
        &grant,
        &wf,
        &cfg,
        &["claude", "agy", "opencode"],
        1,
        &RoutingContext::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("Gemini (agy) is disabled in Factory Mode"),
        "{err}"
    );
}

#[test]
fn auto_routing_never_picks_agy() {
    let (fixture, run_id) = run_with_stale_assignment("claude", "claude-sonnet-4-6");
    let run = get_run(&fixture.store, &run_id).unwrap().unwrap();
    let cfg = fixture.store.settings().unwrap();
    let wf = validate(
        &load_workflow_file(&fixture.store.run_dir(&run_id).join("workflow.yaml")).unwrap(),
        &cfg,
    )
    .unwrap();
    for stage in wf
        .stages
        .iter()
        .filter(|s| s.name == "plan" || s.name == "review")
    {
        let grant = permissions::grant(stage.agent, stage, "workspace", &wf, &cfg, false).unwrap();
        let ctx = RoutingContext {
            preferred_provider: Some("agy".to_string()),
            ..RoutingContext::default()
        };
        let resolved = resolve_stage_assignment(
            &fixture.store,
            &run,
            stage,
            &grant,
            &wf,
            &cfg,
            &["agy", "claude"],
            1,
            &ctx,
        )
        .unwrap();
        assert_eq!(resolved.route.provider, "claude", "stage {}", stage.name);
    }
}

#[test]
fn executor_refuses_disabled_provider_when_only_agy_is_ready() {
    let (fixture, run_id) = run_with_stale_assignment("claude", "claude-sonnet-4-6");
    let run = get_run(&fixture.store, &run_id).unwrap().unwrap();
    let cfg = fixture.store.settings().unwrap();
    let wf = validate(
        &load_workflow_file(&fixture.store.run_dir(&run_id).join("workflow.yaml")).unwrap(),
        &cfg,
    )
    .unwrap();
    let plan = wf.stages.iter().find(|s| s.name == "plan").unwrap();
    let grant = permissions::grant(plan.agent, plan, "workspace", &wf, &cfg, false).unwrap();
    let err = resolve_stage_assignment(
        &fixture.store,
        &run,
        plan,
        &grant,
        &wf,
        &cfg,
        &["agy"],
        1,
        &RoutingContext::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("disabled in Factory Mode"),
        "{err}"
    );
}

#[test]
fn stale_agy_default_worker_cli_refused_with_reason() {
    let (fixture, run_id) = run_with_stale_assignment("claude", "claude-sonnet-4-6");
    let run = get_run(&fixture.store, &run_id).unwrap().unwrap();
    let mut cfg = fixture.store.settings().unwrap();
    cfg.default_worker_cli = "agy".to_string();
    cfg.orchestrator_may_choose = false;
    let wf = validate(
        &load_workflow_file(&fixture.store.run_dir(&run_id).join("workflow.yaml")).unwrap(),
        &cfg,
    )
    .unwrap();
    let plan = wf.stages.iter().find(|s| s.name == "plan").unwrap();
    let grant = permissions::grant(plan.agent, plan, "workspace", &wf, &cfg, false).unwrap();
    let err = resolve_stage_assignment(
        &fixture.store,
        &run,
        plan,
        &grant,
        &wf,
        &cfg,
        &["claude", "agy"],
        1,
        &RoutingContext::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("Gemini (agy) is disabled in Factory Mode"),
        "{err}"
    );
}
