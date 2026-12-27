mod common;

use std::process::Command;

use clap::Parser;
use common::TempDir;
use tandem::cli::{Cli, Command as CliCommand};
use tandem::commands::{foundry_dashboard_launch, foundry_orchestrator_launch};
use tandem::foundry::config::{FOUNDRY_THEME_NAMES, FactoryConfig, ORCHESTRATOR_CLIS, Seed};
use tandem::tmux::keys::{FOUNDRY_FOCUS_TOGGLE_KEY, foundry_keymap};
use tandem::tmux::layout::{FOUNDRY_LEFT_MIN_COLS, foundry_left_cols};

#[test]
fn foundry_keymap_includes_focus_toggle() {
    let km = foundry_keymap();
    assert!(km.iter().any(|b| b.key == FOUNDRY_FOCUS_TOGGLE_KEY));
}

#[test]
fn foundry_left_cols_respects_share_and_bounds() {
    assert_eq!(foundry_left_cols(160), 44);
    assert_eq!(foundry_left_cols(100), FOUNDRY_LEFT_MIN_COLS);
    assert_eq!(foundry_left_cols(60), 20);
}

#[test]
fn factory_config_parses_and_validates_orchestrator_and_tui_prefs() {
    for cli in ORCHESTRATOR_CLIS {
        let src = format!("[orchestrator]\ncli = \"{cli}\"\nmodel = \"test-model\"\n");
        let cfg = FactoryConfig::parse(&src).expect("valid cli");
        assert_eq!(cfg.orchestrator.cli.as_deref(), Some(cli));
        assert_eq!(cfg.orchestrator.model.as_deref(), Some("test-model"));
    }
    assert!(FactoryConfig::parse("[orchestrator]\ncli = \"bash\"\n").is_err());
    assert!(FactoryConfig::parse("[orchestrator]\ncli = \"sh\"\n").is_err());
    for theme in FOUNDRY_THEME_NAMES {
        let cfg = FactoryConfig::parse(&format!("theme = \"{theme}\"\n")).unwrap();
        assert_eq!(cfg.theme, theme);
    }
    assert!(FactoryConfig::parse("theme = \"neon\"\n").is_err());

    let dir = TempDir::new();
    let cfg = FactoryConfig::load(dir.path(), &Seed::default()).unwrap();
    assert_eq!(cfg.theme, "foundry");
    assert!(cfg.show_bubbles && cfg.show_trails && cfg.show_packets && cfg.auto_assign);

    let updated = FactoryConfig::set(dir.path(), "orchestrator.cli", "claude").unwrap();
    assert_eq!(updated.orchestrator.cli.as_deref(), Some("claude"));
    let updated = FactoryConfig::set(dir.path(), "theme", "phosphor").unwrap();
    assert_eq!(updated.theme, "phosphor");
    let updated = FactoryConfig::set(dir.path(), "show_bubbles", "off").unwrap();
    assert!(!updated.show_bubbles);
}

#[test]
fn foundry_launch_builders_set_expected_tags_and_validate() {
    let dir = TempDir::new();
    let ws = dir.path();
    let coord = ws.join("coord");
    let dash = foundry_dashboard_launch(Some(&["tandem".to_string()]), Some(ws), true);
    assert_eq!(dash.kind, "foundry_dashboard");
    assert_eq!(
        dash.env.get("TANDEM_FOUNDRY").map(String::as_str),
        Some("1")
    );
    assert!(dash.argv.contains(&"--dashboard".to_string()));
    assert!(dash.argv.contains(&"--reduced-motion".to_string()));

    let orch =
        foundry_orchestrator_launch("claude", Some("claude-sonnet-5-6"), ws, &coord, None).unwrap();
    assert_eq!(orch.role, "orchestrator");
    assert_eq!(orch.kind, "agent");
    assert_eq!(
        orch.env.get("TANDEM_FOUNDRY").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        orch.env.get("TANDEM_ROLE").map(String::as_str),
        Some("orchestrator")
    );
    assert!(foundry_orchestrator_launch("bash", None, ws, &coord, None).is_err());
    assert!(foundry_orchestrator_launch("claude", Some("bad\nmodel"), ws, &coord, None).is_err());
}

#[test]
fn cli_parses_foundry_dashboard_flag() {
    let parsed = Cli::try_parse_from(["tandem", "foundry", "--dashboard"]).unwrap();
    match parsed.command {
        Some(CliCommand::Foundry(args)) => assert!(args.dashboard),
        other => panic!("unexpected command: {other:?}"),
    }
}

#[test]
fn idea_py_detects_foundry_mode() {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../templates/skills/idea/scripts/idea.py"
    );
    let out = Command::new("python3")
        .args([script, "mode", "--foundry"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"mode\": \"foundry\""), "{stdout}");

    let out = Command::new("python3")
        .args([script, "mode"])
        .env("TANDEM_FOUNDRY", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"mode\": \"foundry\""), "{stdout}");
}
