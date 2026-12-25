//! `tandem agent-setup` and `self-check`: the sidecar files are written from what
//! the executable holds, installed once, and checked before they run.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::TempDir;
use tandem::agent_setup::{
    Check, Inputs, Payload, SetupError, agent_dir, claude_too_old, min_claude, self_check, setup,
    write_files,
};

const PAYLOAD: Payload<'static> = Payload {
    script: b"console.log('agent')\n",
    package_json: b"{\"name\":\"tandem-agent\"}\n",
    lock: b"lockfile\n",
};

/// A `bun` that logs its arguments, installs the SDK folder and answers the
/// self-check.
fn fake_bun(dir: &Path, install: &str) -> PathBuf {
    let path = dir.join("bun");
    let log = dir.join("bun.log");
    let script = format!(
        "#!/bin/sh\necho \"$@\" >> '{}'\nif [ \"$1\" = install ]; then\n  {install}\nelse\n  \
         echo '{{\"type\":\"tandem_self_check\",\"sdk_version\":\"0.0.0\"}}'\nfi\n",
        log.display()
    );
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

const INSTALLS: &str = "mkdir -p node_modules/@anthropic-ai/claude-agent-sdk";

fn installs(dir: &Path) -> usize {
    fs::read_to_string(dir.join("bun.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("install"))
        .count()
}

const LIMIT: Duration = Duration::from_secs(20);

#[test]
fn setup_writes_private_files_and_installs_once_per_version() {
    let tmp = TempDir::new();
    let bun = fake_bun(tmp.path(), INSTALLS);
    let dir = agent_dir(tmp.path(), "1.2.3");
    assert_eq!(dir, tmp.path().join("agent/1.2.3"));

    setup(&dir, &PAYLOAD, &bun, LIMIT).unwrap();
    setup(&dir, &PAYLOAD, &bun, LIMIT).unwrap();

    assert_eq!(installs(tmp.path()), 1);
    let log = fs::read_to_string(tmp.path().join("bun.log")).unwrap();
    assert!(
        log.contains("install --frozen-lockfile --production --omit=optional"),
        "{log}"
    );
    assert!(log.contains("tandem-agent.js --self-check"), "{log}");
    assert_eq!(
        fs::read(dir.join("tandem-agent.js")).unwrap(),
        PAYLOAD.script
    );
    assert_eq!(fs::read(dir.join("bun.lock")).unwrap(), PAYLOAD.lock);
    let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&tmp.path().join("agent")), 0o700);
    assert_eq!(mode(&dir.join("tandem-agent.js")), 0o600);
}

#[test]
fn a_script_changed_by_one_byte_is_replaced() {
    let tmp = TempDir::new();
    let dir = agent_dir(tmp.path(), "1");
    write_files(&dir, &PAYLOAD).unwrap();
    let mut tampered = PAYLOAD.script.to_vec();
    tampered[0] ^= 1;
    fs::write(dir.join("tandem-agent.js"), &tampered).unwrap();

    let replaced = write_files(&dir, &PAYLOAD).unwrap();

    assert_eq!(replaced, ["tandem-agent.js"]);
    assert_eq!(
        fs::read(dir.join("tandem-agent.js")).unwrap(),
        PAYLOAD.script
    );
    assert!(write_files(&dir, &PAYLOAD).unwrap().is_empty());
}

#[test]
fn a_symlinked_file_or_folder_is_refused() {
    let tmp = TempDir::new();
    let elsewhere = tmp.path().join("elsewhere");
    fs::write(&elsewhere, "keep me").unwrap();
    let dir = agent_dir(tmp.path(), "1");
    write_files(&dir, &PAYLOAD).unwrap();
    fs::remove_file(dir.join("tandem-agent.js")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join("tandem-agent.js")).unwrap();

    let error = write_files(&dir, &PAYLOAD).unwrap_err();
    assert!(matches!(error, SetupError::Unsafe(_)), "{error}");
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "keep me");

    let linked = agent_dir(tmp.path(), "2");
    std::os::unix::fs::symlink(tmp.path(), &linked).unwrap();
    let error = write_files(&linked, &PAYLOAD).unwrap_err();
    assert!(matches!(error, SetupError::Unsafe(_)), "{error}");
}

#[test]
fn a_lockfile_that_does_not_match_fails_setup_and_is_tried_again() {
    let tmp = TempDir::new();
    let bun = fake_bun(tmp.path(), "echo 'lockfile had changes' >&2; exit 1");
    let dir = agent_dir(tmp.path(), "1");

    for _ in 0..2 {
        let error = setup(&dir, &PAYLOAD, &bun, LIMIT).unwrap_err();
        assert!(
            error.to_string().contains("lockfile had changes"),
            "{error}"
        );
    }

    assert_eq!(installs(tmp.path()), 2);
}

#[test]
fn an_install_that_hangs_is_stopped() {
    let tmp = TempDir::new();
    let bun = fake_bun(tmp.path(), "exec sleep 30");
    let started = std::time::Instant::now();

    let error = setup(
        &agent_dir(tmp.path(), "1"),
        &PAYLOAD,
        &bun,
        Duration::from_millis(300),
    )
    .unwrap_err();

    assert!(matches!(error, SetupError::Timeout(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn two_setups_at_once_install_once() {
    let tmp = TempDir::new();
    let bun = fake_bun(tmp.path(), &format!("sleep 0.3; {INSTALLS}"));
    let dir = agent_dir(tmp.path(), "1");

    std::thread::scope(|scope| {
        let runs: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| setup(&dir, &PAYLOAD, &bun, LIMIT)))
            .collect();
        for run in runs {
            run.join().unwrap().unwrap();
        }
    });

    assert_eq!(installs(tmp.path()), 1);
}

fn fake_tool(dir: &Path, name: &str, version: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\necho '{version}'\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn inputs(tmp: &Path) -> Inputs<'static> {
    Inputs {
        offline: false,
        version: "1.2.3",
        payload: None,
        dir: agent_dir(tmp, "1.2.3"),
        bun: Some(fake_tool(tmp, "bun-tool", "1.3.12")),
        claude: Some(fake_tool(tmp, "claude", "2.1.400 (Claude Code)")),
        min_claude: Some("2.1.310".to_string()),
    }
}

fn lines(checks: &[Check]) -> Vec<String> {
    checks.iter().map(Check::line).collect()
}

#[test]
fn self_check_says_one_line_for_each_part() {
    let tmp = TempDir::new();

    let checks = self_check(&inputs(tmp.path()));

    assert!(checks.iter().all(|c| c.ok), "{checks:?}");
    assert_eq!(
        lines(&checks),
        [
            "tandem 1.2.3 ✔",
            "bun 1.3.12 ✔",
            "agent files from the source checkout ✔",
            "claude 2.1.400 ✔",
        ]
    );
}

#[test]
fn self_check_fails_each_missing_or_old_part() {
    let tmp = TempDir::new();
    let mut missing = inputs(tmp.path());
    missing.bun = None;
    missing.claude = Some(fake_tool(tmp.path(), "old-claude", "2.0.1"));
    missing.payload = Some(PAYLOAD);

    let checks = self_check(&missing);
    let failed: Vec<&str> = checks.iter().filter(|c| !c.ok).map(|c| c.name).collect();

    assert_eq!(failed, ["bun", "agent files", "claude"]);
    let said = lines(&checks).join("\n");
    assert!(said.contains("run tandem agent-setup"), "{said}");
    assert!(said.contains("older than the 2.1.310"), "{said}");
    assert!(!said.contains(&tmp.path().display().to_string()), "{said}");

    let mut no_claude = inputs(tmp.path());
    no_claude.claude = None;
    assert!(
        self_check(&no_claude)
            .iter()
            .any(|c| c.name == "claude" && !c.ok)
    );
}

#[test]
fn an_offline_check_looks_only_at_what_the_executable_holds() {
    let tmp = TempDir::new();
    let mut offline = inputs(tmp.path());
    offline.offline = true;
    offline.bun = None;
    offline.claude = None;

    assert!(
        self_check(&offline).iter().any(|c| !c.ok),
        "nothing embedded"
    );

    offline.payload = Some(Payload {
        package_json: br#"{"dependencies":{"@anthropic-ai/claude-agent-sdk":"9.9.9"}}"#,
        ..PAYLOAD
    });
    let checks = self_check(&offline);
    assert!(checks.iter().all(|c| c.ok), "{checks:?}");
    assert_eq!(
        checks[1].line(),
        "agent files embedded, for agent sdk 9.9.9 ✔"
    );
}

#[test]
fn the_minimum_claude_code_comes_from_the_workspace() {
    let tmp = TempDir::new();
    assert_eq!(min_claude(tmp.path()), None);
    let settings = tmp.path().join(".agent-workspace/tandem");
    fs::create_dir_all(&settings).unwrap();
    fs::write(
        settings.join("min-versions.env"),
        "TANDEM_MIN_NODE=20\nTANDEM_MIN_CLAUDE=2.1.310\n",
    )
    .unwrap();
    assert_eq!(min_claude(tmp.path()).as_deref(), Some("2.1.310"));
    assert!(claude_too_old("2.1.310", "2.1.310").is_none());
    assert!(claude_too_old("2.2.0", "2.1.310").is_none());
    assert!(
        claude_too_old("2.1.309", "2.1.310")
            .unwrap()
            .contains("./run.sh")
    );
}
