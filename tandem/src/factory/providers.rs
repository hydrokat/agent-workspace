//! Which AI CLIs Factory Mode may use. Tandem mode is not affected.

pub const FACTORY_KNOWN_CLIS: [&str; 3] = ["claude", "agy", "opencode"];

/// To re-enable Gemini, add `"agy"` here and update `tests/test_factory_providers.rs`.
pub const FACTORY_ENABLED_CLIS: [&str; 2] = ["claude", "opencode"];

pub fn is_factory_cli_enabled(cli: &str) -> bool {
    FACTORY_ENABLED_CLIS.contains(&cli)
}

pub fn disabled_reason(cli: &str) -> Option<String> {
    match cli {
        "agy" => Some("Gemini (agy) is disabled in Factory Mode for now".to_string()),
        _ if FACTORY_KNOWN_CLIS.contains(&cli) && !is_factory_cli_enabled(cli) => {
            Some(format!("{cli} is disabled in Factory Mode for now"))
        }
        _ => None,
    }
}

pub fn ensure_factory_cli_enabled(cli: &str) -> Result<(), String> {
    match disabled_reason(cli) {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

pub fn enabled_only<'a>(clis: &[&'a str]) -> Vec<&'a str> {
    clis.iter()
        .copied()
        .filter(|c| is_factory_cli_enabled(c))
        .collect()
}
