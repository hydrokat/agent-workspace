//! `tandem --foundry`: the three launch modes, how they conflict, and what the
//! registry and saved sessions keep.

mod common;

use std::collections::HashMap;
use std::io::Cursor;
use std::process::{Command, Stdio};

use common::TempDir;
use tandem::cli::parse_from;
use tandem::commands::{
    ModeConflictChoice, ask_mode_conflict_with, mode_mismatch_message, mode_mismatch_prompt,
};
use tandem::config::{Config, LaunchMode};
use tandem::registry::{
    default_registry_path, factory_enabled, launch_mode, load_registry, register_or_heartbeat,
    register_or_heartbeat_with_mode,
};
use tandem::tmux::tabs::{FORMAT, FOUNDRY_LABEL, parse_panes, render_title};

use LaunchMode::{Factory, Foundry, Tandem};

#[test]
fn the_flag_parses_and_cannot_be_combined_with_factory() {
    assert!(parse_from(["tandem", "--foundry"]).unwrap().foundry);
    assert!(parse_from(["tandem", "--foundry", "--resume"]).is_ok());
    let error = parse_from(["tandem", "--foundry", "--factory"]).unwrap_err();
    assert_eq!(error.exit_code(), 2);
}

#[test]
fn the_environment_of_a_pane_says_its_mode() {
    let mode = |pairs: &[(&str, &str)]| {
        let env: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_env_source(&env).unwrap().mode
    };
    assert_eq!(mode(&[]), Tandem);
    assert_eq!(mode(&[("TANDEM_FACTORY", "1")]), Factory);
    assert_eq!(mode(&[("TANDEM_FOUNDRY", "1")]), Foundry);
}

#[test]
fn only_different_modes_conflict() {
    for mode in [Tandem, Factory, Foundry] {
        assert_eq!(mode_mismatch_prompt(mode, mode), None);
        assert_eq!(mode_mismatch_message(mode, mode), None);
    }
    for (requested, running) in [
        (Foundry, Tandem),
        (Foundry, Factory),
        (Tandem, Foundry),
        (Factory, Foundry),
    ] {
        let prompt = mode_mismatch_prompt(requested, running).unwrap();
        for part in ["[1]", "[2]", "[3] Cancel", "Foundry"] {
            assert!(
                prompt.contains(part),
                "{requested:?} over {running:?}: {prompt}"
            );
        }
        let message = mode_mismatch_message(requested, running).unwrap();
        assert!(message.contains("Quit it first"), "{message}");
    }
}

#[test]
fn a_foundry_conflict_cancels_unless_a_number_says_otherwise() {
    let ask = |typed: &str| {
        let mut out = Vec::new();
        ask_mode_conflict_with(Foundry, Factory, true, &mut Cursor::new(typed), &mut out)
    };
    assert_eq!(ask("\n"), Some(ModeConflictChoice::Cancel));
    assert_eq!(ask("1\n"), Some(ModeConflictChoice::TerminateAndLaunch));
    assert_eq!(ask("2\n"), Some(ModeConflictChoice::AttachRunning));
    assert_eq!(ask("3\n"), Some(ModeConflictChoice::Cancel));
    assert_eq!(ask("y\n1\n"), Some(ModeConflictChoice::TerminateAndLaunch));
    assert_eq!(ask(""), Some(ModeConflictChoice::Cancel));
    let mut out = Vec::new();
    assert_eq!(
        ask_mode_conflict_with(Foundry, Tandem, false, &mut Cursor::new("1\n"), &mut out),
        None
    );
}

#[test]
fn the_registry_keeps_the_mode_and_reads_the_old_boolean() {
    let state = TempDir::new();
    let workspace = TempDir::new();
    let (dir, ws) = (state.path(), workspace.path());

    register_or_heartbeat_with_mode(dir, ws, None, Foundry).unwrap();
    assert_eq!(launch_mode(dir, ws), Foundry);
    assert!(!factory_enabled(dir, ws));
    register_or_heartbeat(dir, ws, Some(1)).unwrap();
    assert_eq!(launch_mode(dir, ws), Foundry, "a heartbeat keeps the mode");

    register_or_heartbeat_with_mode(dir, ws, None, Factory).unwrap();
    let written = std::fs::read_to_string(default_registry_path(dir)).unwrap();
    assert!(
        written.contains("\"factory\": true"),
        "older readers: {written}"
    );
    assert!(factory_enabled(dir, ws));

    register_or_heartbeat_with_mode(dir, ws, None, Tandem).unwrap();
    assert_eq!(launch_mode(dir, ws), Tandem);
    let written = std::fs::read_to_string(default_registry_path(dir)).unwrap();
    assert!(
        !written.contains("mode") && !written.contains("factory"),
        "{written}"
    );

    let entry = load_registry(&default_registry_path(dir))
        .unwrap()
        .workspaces[0]
        .clone();
    let old = serde_json::json!({"workspaces": [{
        "id": entry.id, "name": entry.name, "path": entry.path,
        "socket": entry.socket, "updated_at": 1, "factory": true
    }]});
    std::fs::write(default_registry_path(dir), old.to_string()).unwrap();
    assert_eq!(launch_mode(dir, ws), Factory);
}

fn tandem(dir: &TempDir, args: &[&str], agent: bool) -> (Option<i32>, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tandem"));
    command
        .args(args)
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.path())
        .env("TANDEM_STATE_DIR", dir.path().join("state"))
        .env("TMUX_TMPDIR", dir.path())
        .env("TANDEM_UPDATE_CHECK", "0")
        .stdin(Stdio::null());
    if agent {
        command.env("TANDEM_ROLE", "planner");
    }
    let out = command.output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn an_agent_cannot_start_the_foundry_and_neither_can_a_script() {
    let dir = TempDir::new();
    let (code, said) = tandem(&dir, &["--foundry"], true);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("agent"), "{said}");

    let (code, said) = tandem(&dir, &["--foundry"], false);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("terminal"), "{said}");
}

#[test]
fn the_dashboard_pane_is_titled_for_what_it_runs() {
    let pane = |label: &str| {
        let line = ["%1", "main", "own", "agent", "0", label, "0", "", ""].join("\t");
        parse_panes(&line)
    };
    let foundry = pane(FOUNDRY_LABEL);
    assert_eq!(foundry.len(), 1, "{FORMAT}");
    assert!(render_title(&foundry, "agent").contains("FOUNDRY"));
    assert!(render_title(&pane("placeholder"), "agent").contains("to add one"));
}

struct Servers(Vec<String>);

impl Drop for Servers {
    fn drop(&mut self) {
        for server in &self.0 {
            let _ = Command::new("tmux")
                .args(["-L", server, "kill-server"])
                .output();
        }
    }
}

#[test]
fn the_dashboard_has_the_keyboard_when_the_session_opens() {
    if !common::require_tool("tmux") {
        return;
    }
    let dir = TempDir::new();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(workspace.join(".factory")).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let fake_bin = dir.path().join("bin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let fake_claude = fake_bin.join("claude");
    std::fs::write(
        &fake_claude,
        "#!/usr/bin/env sh\nif [ \"$1\" = \"--version\" ]; then echo \"1.0.0\"; exit 0; fi\nsleep 30\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        workspace.join(".factory/config.toml"),
        "[orchestrator]\ncli = \"claude\"\n",
    )
    .unwrap();
    let inner = tandem::tmux::client::socket_for(&workspace);
    let outer = format!("tandem-test-outer-{}", std::process::id());
    let _servers = Servers(vec![inner.clone(), outer.clone()]);
    let path_env = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH")
            .unwrap_or_default()
            .to_string_lossy()
    );

    let started = Command::new("tmux")
        .args(["-L", &outer, "-f", "/dev/null", "new-session", "-d"])
        .args(["-x", "160", "-y", "45", "-c"])
        .arg(&workspace)
        .arg(format!(
            "'{}' --foundry; sleep 30",
            env!("CARGO_BIN_EXE_tandem")
        ))
        .env_clear()
        .env("PATH", path_env)
        .env("HOME", dir.path())
        .env("TANDEM_STATE_DIR", dir.path().join("state"))
        .env("TANDEM_UPDATE_CHECK", "0")
        .env("TERM", "xterm-256color")
        .status()
        .unwrap();
    assert!(started.success());

    let mut seen = String::new();
    for _ in 0..100 {
        let clients = Command::new("tmux")
            .args(["-L", &inner, "list-clients"])
            .output()
            .unwrap();
        if clients.status.success() && !clients.stdout.is_empty() {
            let panes = Command::new("tmux")
                .args(["-L", &inner, "list-panes", "-t", "tandem:main", "-F"])
                .arg("#{pane_active} #{@tandem_role} #{@tandem_kind} #{@tandem_mode}")
                .output()
                .unwrap();
            seen = String::from_utf8_lossy(&panes.stdout).into_owned();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        seen.contains("1 orchestrator agent foundry"),
        "panes: {seen:?}"
    );
    assert!(
        seen.contains("0 foundry_dashboard foundry_dashboard foundry"),
        "panes: {seen:?}"
    );
}
