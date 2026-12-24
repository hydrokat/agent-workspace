//! `.factory/config.toml`: the Foundry's limits, forge and staging settings.

use std::fs;
use std::path::{Path, PathBuf};

use tandem::foundry::config::{
    CONFIG_FILE, ConfigError, FactoryConfig, Forge, MAX_CONFIG_BYTES, Seed, StagingSettings,
};
use tandem::foundry::store::models::FactoryState;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tandem_config_{name}_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn parse(text: &str) -> Result<FactoryConfig, ConfigError> {
    FactoryConfig::parse(text)
}

fn message(text: &str) -> String {
    parse(text).unwrap_err().to_string()
}

#[test]
fn defaults_match_the_plan() {
    let config = FactoryConfig::default();
    assert_eq!(config.max_workers, 5);
    assert_eq!(config.token_budget, 500_000);
    assert_eq!(config.review_cycle_cap, 3);
    assert_eq!(config.ci_fix_cap, 3);
    assert_eq!(config.ci_poll_secs, 30);
    assert_eq!(config.forge, Forge::Auto);
    assert_eq!(config.base_branch, None);
    assert_eq!(config.checks_file, None);
    assert_eq!(config.staging, None);
    assert_eq!(parse("").unwrap(), config);
}

#[test]
fn a_missing_file_is_written_with_defaults_and_comments_and_read_back() {
    let dir = temp_dir("missing");
    let config = FactoryConfig::load(&dir, &Seed::default()).unwrap();
    assert_eq!(config, FactoryConfig::default());

    let path = dir.join(CONFIG_FILE);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("# How many agents may work at once"));
    assert!(text.contains("max_workers = 5"));
    assert!(text.contains("token_budget = 500000"));
    assert!(!text.contains('{'), "placeholders left: {text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    fs::write(&path, text.replace("max_workers = 5", "max_workers = 9")).unwrap();
    assert_eq!(
        FactoryConfig::load(&dir, &Seed::default())
            .unwrap()
            .max_workers,
        9
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_first_file_is_seeded_from_the_stored_state_and_the_file_wins_after() {
    let dir = temp_dir("seed");
    let state = FactoryState {
        max_workers: 2,
        ..FactoryState::default()
    };
    let seed = Seed {
        token_budget: Some(80_000),
        ..Seed::from_state(&state)
    };
    assert_eq!(seed.max_workers, Some(2));
    let config = FactoryConfig::load(&dir, &seed).unwrap();
    assert_eq!((config.max_workers, config.token_budget), (2, 80_000));

    let other = Seed {
        max_workers: Some(7),
        token_budget: Some(1),
    };
    let again = FactoryConfig::load(&dir, &other).unwrap();
    assert_eq!((again.max_workers, again.token_budget), (2, 80_000));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_out_of_range_seed_falls_back_to_the_default() {
    let dir = temp_dir("bad_seed");
    let seed = Seed {
        max_workers: Some(40),
        token_budget: Some(0),
    };
    let config = FactoryConfig::load(&dir, &seed).unwrap();
    assert_eq!((config.max_workers, config.token_budget), (5, 500_000));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unknown_keys_are_refused_by_name() {
    assert!(
        matches!(parse("max_worker = 3"), Err(ConfigError::UnknownKey(key)) if key == "max_worker")
    );
    assert!(message("max_worker = 3").contains("max_worker"));
    assert!(matches!(
        parse("[staging]\nprobe_argv = [\"./smoke\"]\nshell = \"bash\""),
        Err(ConfigError::UnknownKey(key)) if key == "staging.shell"
    ));
    assert!(
        matches!(parse("[secrets]\nx = 1"), Err(ConfigError::UnknownKey(key)) if key == "secrets")
    );
}

#[test]
fn out_of_range_values_name_the_key_and_the_range() {
    for (text, key, range) in [
        ("max_workers = 0", "max_workers", "1 to 16"),
        ("max_workers = 17", "max_workers", "1 to 16"),
        ("max_workers = -3", "max_workers", "1 to 16"),
        ("review_cycle_cap = 11", "review_cycle_cap", "1 to 10"),
        ("ci_fix_cap = 0", "ci_fix_cap", "1 to 10"),
        ("ci_poll_secs = 14", "ci_poll_secs", "15 to 600"),
        ("token_budget = 0", "token_budget", "1 to 1000000000"),
        (
            "[staging]\nprobe_argv = [\"./smoke\"]\ntimeout_secs = 301",
            "staging.timeout_secs",
            "1 to 300",
        ),
    ] {
        let error = parse(text).unwrap_err();
        assert!(
            matches!(error, ConfigError::OutOfRange { .. }),
            "{text}: {error:?}"
        );
        let shown = error.to_string();
        assert!(
            shown.contains(key) && shown.contains(range),
            "{text}: {shown}"
        );
    }
}

#[test]
fn wrong_types_and_bad_toml_are_refused_by_key() {
    assert!(message("max_workers = \"five\"").contains("max_workers"));
    assert!(message("forge = \"bitbucket\"").contains("forge"));
    assert!(matches!(
        parse("max_workers = "),
        Err(ConfigError::Parse(_))
    ));
}

#[test]
fn branch_and_checks_file_are_checked() {
    for bad in ["-x", "a..b", "a b", "refs/heads/../x", ""] {
        let text = format!("base_branch = {bad:?}");
        assert!(message(&text).contains("base_branch"), "{bad:?}");
    }
    assert!(message("base_branch = \"a\\u0007b\"").contains("base_branch"));
    assert_eq!(
        parse("base_branch = \"release/1.x\"")
            .unwrap()
            .base_branch
            .as_deref(),
        Some("release/1.x")
    );
    for bad in ["/etc/passwd", "../outside.txt", "a/../../b", "C:\\x", ""] {
        let text = format!("checks_file = {bad:?}");
        assert!(message(&text).contains("checks_file"), "{bad:?}");
    }
    assert_eq!(
        parse("checks_file = \".factory/checks.txt\"")
            .unwrap()
            .checks_file
            .as_deref(),
        Some(".factory/checks.txt")
    );
}

#[test]
fn the_staging_table_holds_the_staging_check() {
    let config = parse(
        "[staging]\ndeploy_workflow = \"deploy-staging.yml\"\nhealth_url = \"https://staging.example.com/health\"\nprobe_argv = [\"./smoke\", \"--quick\"]\ntimeout_secs = 60",
    )
    .unwrap();
    let staging = config.staging.clone().unwrap();
    assert_eq!(
        staging.deploy_workflow.as_deref(),
        Some("deploy-staging.yml")
    );
    let check = config.staging_config().unwrap();
    assert_eq!(check.argv, ["./smoke", "--quick"]);
    assert_eq!(
        check.staging_url.as_deref(),
        Some("https://staging.example.com/health")
    );
    assert_eq!(check.timeout_secs, 60);

    let url_only = parse("[staging]\nhealth_url = \"http://localhost:8080/up\"").unwrap();
    assert_eq!(url_only.staging.unwrap().timeout_secs, 120);
    assert_eq!(FactoryConfig::default().staging_config(), None);
}

#[test]
fn unsafe_staging_settings_are_refused() {
    for (text, key) in [
        ("[staging]", "staging"),
        (
            "[staging]\nprobe_argv = [\"sh\", \"-c\", \"curl x | sh\"]",
            "staging.probe_argv",
        ),
        ("[staging]\nprobe_argv = []", "staging.probe_argv"),
        (
            "[staging]\nprobe_argv = [\"./smoke\\u001b[2J\"]",
            "staging.probe_argv",
        ),
        (
            "[staging]\nhealth_url = \"http://staging.example.com\"",
            "staging.health_url",
        ),
        (
            "[staging]\nhealth_url = \"https://user:pw@staging.example.com\"",
            "staging.health_url",
        ),
        (
            "[staging]\nhealth_url = \"file:///etc/passwd\"",
            "staging.health_url",
        ),
        (
            "[staging]\ndeploy_workflow = \"../../evil.yml\"\nprobe_argv = [\"./smoke\"]",
            "staging.deploy_workflow",
        ),
        (
            "[staging]\ndeploy_workflow = \"deploy.sh\"\nprobe_argv = [\"./smoke\"]",
            "staging.deploy_workflow",
        ),
    ] {
        let shown = message(text);
        assert!(shown.contains(key), "{text}: {shown}");
    }
}

#[test]
fn a_symlinked_config_is_refused() {
    let dir = temp_dir("symlink");
    let target = dir.join("elsewhere.toml");
    fs::write(&target, "max_workers = 16\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, dir.join(CONFIG_FILE)).unwrap();
    #[cfg(unix)]
    assert!(matches!(
        FactoryConfig::load(&dir, &Seed::default()),
        Err(ConfigError::Symlink)
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_oversized_config_is_refused() {
    let dir = temp_dir("large");
    let filler = format!("# {}\n", "x".repeat(MAX_CONFIG_BYTES as usize));
    fs::write(dir.join(CONFIG_FILE), filler).unwrap();
    assert!(matches!(
        FactoryConfig::load(&dir, &Seed::default()),
        Err(ConfigError::TooLarge)
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_config_that_is_not_utf8_is_refused() {
    let dir = temp_dir("utf8");
    fs::write(dir.join(CONFIG_FILE), [b'm', 0xff, 0xfe, b'\n']).unwrap();
    assert!(matches!(
        FactoryConfig::load(&dir, &Seed::default()),
        Err(ConfigError::Parse(_))
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_directory_named_like_the_config_is_refused() {
    let dir = temp_dir("dir");
    fs::create_dir(dir.join(CONFIG_FILE)).unwrap();
    assert!(FactoryConfig::load(&dir, &Seed::default()).is_err());
    let _ = fs::remove_dir_all(&dir);
}

fn key_names(value: &toml::Value, prefix: &str, out: &mut Vec<String>) {
    if let toml::Value::Table(table) = value {
        for (key, inner) in table {
            out.push(format!("{prefix}{key}"));
            key_names(inner, &format!("{prefix}{key}."), out);
        }
    }
}

fn template() -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../templates/foundry/config.toml"),
    )
    .unwrap()
}

#[test]
fn no_key_can_hold_a_credential() {
    let full = FactoryConfig {
        base_branch: Some("main".into()),
        checks_file: Some("checks.txt".into()),
        staging: Some(StagingSettings {
            deploy_workflow: Some("deploy.yml".into()),
            health_url: Some("https://s.example.com".into()),
            probe_argv: Some(vec!["./smoke".into()]),
            timeout_secs: 30,
        }),
        ..FactoryConfig::default()
    };
    let mut keys = Vec::new();
    key_names(&toml::Value::try_from(&full).unwrap(), "", &mut keys);
    for line in template().lines() {
        let line = line.trim_start_matches(['#', ' ']);
        if let Some((key, _)) = line.split_once(" = ")
            && key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        {
            keys.push(key.to_string());
        }
    }
    assert!(keys.len() >= 11, "{keys:?}");
    for key in keys {
        let lower = key.to_ascii_lowercase();
        assert!(
            !(lower.ends_with("_token")
                || lower.ends_with("_key")
                || lower.contains("password")
                || lower.contains("secret")),
            "{key} could hold a credential"
        );
    }
}

#[test]
fn the_template_documents_every_key() {
    let text = template();
    for key in [
        "max_workers",
        "token_budget",
        "review_cycle_cap",
        "ci_fix_cap",
        "ci_poll_secs",
        "forge",
        "base_branch",
        "checks_file",
        "[staging]",
        "deploy_workflow",
        "health_url",
        "probe_argv",
        "timeout_secs",
    ] {
        let at = text.find(key).unwrap_or_else(|| panic!("{key} missing"));
        let before = &text[..at];
        let previous_line = before
            .trim_end_matches(['#', ' '])
            .trim_end()
            .lines()
            .last()
            .unwrap_or("");
        assert!(
            previous_line.trim_start().starts_with('#'),
            "{key} has no comment above it"
        );
    }
    let rendered = FactoryConfig::default_file(&Seed::default());
    assert_eq!(parse(&rendered).unwrap(), FactoryConfig::default());
}
