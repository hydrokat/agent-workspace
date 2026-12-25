use std::collections::HashMap;
use std::process::Command;

use clap::CommandFactory;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::cli::Cli;
use tandem::factory::deprecation::{NOTICE, TAB_NOTICE, should_show, write_notice};
use tandem::snapshot::{FactorySummary, StatusSnapshot};
use tandem::status::factory_tab::FactoryTab;

fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |key: &str| map.get(key).cloned()
}

fn no_pane(_: &str) -> Option<String> {
    None
}

#[test]
fn shown_to_a_person_at_a_terminal() {
    assert!(should_show(&env_of(&[]), &no_pane, true));
}

#[test]
fn hidden_when_any_agent_marker_is_set() {
    for var in ["TANDEM_ROLE", "TANDEM_SESSION_ID", "TANDEM_FACTORY_IDEA"] {
        assert!(
            !should_show(&env_of(&[(var, "x")]), &no_pane, true),
            "{var} must hide the notice"
        );
    }
}

#[test]
fn blank_agent_marker_does_not_hide_it() {
    assert!(should_show(
        &env_of(&[("TANDEM_ROLE", "  ")]),
        &no_pane,
        true
    ));
}

#[test]
fn hidden_in_an_agent_pane() {
    let env = env_of(&[("TMUX_PANE", "%3")]);
    let agent_pane = |pane: &str| (pane == "%3").then(|| "implementer".to_string());
    assert!(!should_show(&env, &agent_pane, true));
    let user_pane = |_: &str| Some("not-an-agent".to_string());
    assert!(should_show(&env, &user_pane, true));
}

#[test]
fn hidden_when_stderr_is_not_a_terminal() {
    assert!(!should_show(&env_of(&[]), &no_pane, false));
}

#[test]
fn notice_names_the_successor_and_that_factory_mode_keeps_working() {
    assert!(NOTICE.contains("Factory Mode is deprecated"));
    assert!(NOTICE.contains("./run.sh foundry"));
    assert!(NOTICE.contains("keeps working until the Foundry runs ideas to pull requests"));
    assert!(TAB_NOTICE.contains("./run.sh foundry"));
    assert!(!TAB_NOTICE.contains('\n'));
}

#[test]
fn write_notice_writes_once_or_nothing() {
    let mut out = Vec::new();
    write_notice(&mut out, true).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.matches("Factory Mode is deprecated").count(), 1);
    assert!(text.ends_with('\n'));

    let mut out = Vec::new();
    write_notice(&mut out, false).unwrap();
    assert!(out.is_empty());
}

#[test]
fn help_marks_factory_flag_and_subcommand_deprecated() {
    let help = Cli::command().render_help().to_string();
    let flag = help
        .lines()
        .find(|line| line.contains("--factory"))
        .expect("--factory in help");
    assert!(flag.contains("(deprecated)"), "{flag}");
    let sub = help
        .lines()
        .find(|line| line.trim_start().starts_with("factory "))
        .expect("factory subcommand in help");
    assert!(sub.contains("(deprecated)"), "{sub}");
}

#[test]
fn factory_json_output_has_no_notice_when_piped() {
    let workspace = std::env::temp_dir().join(format!(
        "tandem-test-factory-deprecation-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(workspace.join(".agent-workspace")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tandem"))
        .args(["factory", "status", "--json"])
        .current_dir(&workspace)
        .env_remove("TANDEM_ROLE")
        .env_remove("TANDEM_SESSION_ID")
        .env_remove("TANDEM_FACTORY_IDEA")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains("deprecated"), "{stdout}");
    assert!(!stderr.contains("deprecated"), "{stderr}");
    let _ = std::fs::remove_dir_all(&workspace);
}

fn tab_text(width: u16, height: u16) -> Vec<String> {
    let snapshot = StatusSnapshot {
        now: 1_700_000_000.0,
        factory: Some(FactorySummary {
            enabled: true,
            ideas: Vec::new(),
            needs_you: 0,
            by_state: HashMap::new(),
            columns: Vec::new(),
            agents_active: 0,
            error: None,
        }),
        ..StatusSnapshot::default()
    };
    let mut tab = FactoryTab::default();
    tab.sync(snapshot.factory.as_ref());
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    tab.render(&snapshot, area, &mut buf);
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

#[test]
fn factory_tab_shows_one_notice_line_above_the_board() {
    let lines = tab_text(100, 6);
    assert_eq!(lines[0], TAB_NOTICE);
    assert!(lines[1].starts_with("FACTORY   ideas 0"), "{lines:?}");
}

#[test]
fn factory_tab_notice_is_truncated_at_narrow_widths_and_never_wraps() {
    let lines = tab_text(30, 6);
    assert!(lines[0].starts_with("Deprecated"));
    assert!(lines[0].chars().count() <= 30);
    assert!(lines[1].starts_with("FACTORY"), "{lines:?}");
}

#[test]
fn factory_tab_keeps_the_board_when_there_is_no_room_for_the_notice() {
    let lines = tab_text(100, 2);
    assert!(lines[0].starts_with("FACTORY   ideas 0"), "{lines:?}");
}
