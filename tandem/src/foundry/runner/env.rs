//! The environment an agent run gets: an allowlist, never the host's whole
//! environment.
//!
//! Forge credentials never reach an agent: no `GH_TOKEN`, `GITLAB_TOKEN` or SSH agent,
//! and `gh` and `glab` see an empty config directory, so the host alone can push,
//! open pull requests and merge.

use std::collections::BTreeMap;
use std::path::Path;

/// How the agent signs in to Claude. It picks the variables the agent gets and the
/// `apiKeySource` the SDK must report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignIn {
    #[default]
    ApiKey,
    Bedrock,
    Vertex,
    /// A Claude subscription signed in through Claude Code's own login.
    Subscription,
}

const BASE: &[&str] = &["PATH", "HOME", "USER", "LOGNAME", "LANG", "TMPDIR"];
const API_KEY: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"];
const BEDROCK: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
    "AWS_PROFILE",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "ANTHROPIC_BEDROCK_BASE_URL",
];
const VERTEX: &[&str] = &[
    "CLAUDE_CODE_USE_VERTEX",
    "CLOUD_ML_REGION",
    "ANTHROPIC_VERTEX_PROJECT_ID",
    "ANTHROPIC_VERTEX_BASE_URL",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
];
const SUBSCRIPTION: &[&str] = &["CLAUDE_CONFIG_DIR"];

/// The prefix of the variables a run may add for its agent.
pub const RUN_PREFIX: &str = "TANDEM_RUN_";
/// Marks the process as an agent, so every user-only action refuses it. Set by the
/// runner, never copied from the host.
pub const AGENT_MARKER: (&str, &str) = ("TANDEM_ROLE", "worker");

impl SignIn {
    fn variables(self) -> &'static [&'static str] {
        match self {
            Self::ApiKey => API_KEY,
            Self::Bedrock => BEDROCK,
            Self::Vertex => VERTEX,
            Self::Subscription => SUBSCRIPTION,
        }
    }

    fn allows(self, name: &str) -> bool {
        self.variables().contains(&name)
            || (self == Self::Vertex && name.starts_with("VERTEX_REGION_"))
    }

    /// The `apiKeySource` values the SDK may report for this sign-in.
    pub fn api_key_sources(self) -> &'static [&'static str] {
        match self {
            Self::ApiKey => &["ANTHROPIC_API_KEY"],
            Self::Subscription => &["/login managed key", "oauth", "none"],
            Self::Bedrock | Self::Vertex => &["none"],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::Bedrock => "bedrock",
            Self::Vertex => "vertex",
            Self::Subscription => "subscription",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "api_key" | "api-key" => Some(Self::ApiKey),
            "bedrock" => Some(Self::Bedrock),
            "vertex" => Some(Self::Vertex),
            "subscription" => Some(Self::Subscription),
            _ => None,
        }
    }
}

/// A Claude agent's environment, sorted by name.
///
/// `forge_config_dir` is an empty private directory that `gh` and `glab` read instead
/// of the user's own config. `run` adds the run's `TANDEM_RUN_*` variables; any other
/// name in it is dropped.
pub fn sidecar_env(
    host: &[(String, String)],
    sign_in: SignIn,
    forge_config_dir: &Path,
    run: &[(String, String)],
) -> Vec<(String, String)> {
    agent_env(host, |name| sign_in.allows(name), forge_config_dir, run)
}

/// An Antigravity agent's environment. No key, base URL or cloud setting is in it: the
/// SDK gets its key over stdin, and `agy` uses the user's own login.
pub fn antigravity_env(
    host: &[(String, String)],
    forge_config_dir: &Path,
    run: &[(String, String)],
) -> Vec<(String, String)> {
    agent_env(host, |_| false, forge_config_dir, run)
}

/// The environment `agy login --status` is asked in.
pub fn login_env(host: &[(String, String)]) -> Vec<(String, String)> {
    host.iter()
        .filter(|(name, _)| basic(name))
        .cloned()
        .collect()
}

fn basic(name: &str) -> bool {
    BASE.contains(&name) || name.starts_with("LC_")
}

fn agent_env(
    host: &[(String, String)],
    allows: impl Fn(&str) -> bool,
    forge_config_dir: &Path,
    run: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env = BTreeMap::new();
    for (name, value) in host {
        if basic(name) || allows(name) {
            env.insert(name.clone(), value.clone());
        }
    }
    for (name, value) in run {
        if name.starts_with(RUN_PREFIX) && name.len() > RUN_PREFIX.len() {
            env.insert(name.clone(), value.clone());
        }
    }
    let forge = forge_config_dir.display().to_string();
    for (name, value) in [
        AGENT_MARKER,
        ("GH_CONFIG_DIR", forge.as_str()),
        ("GLAB_CONFIG_DIR", forge.as_str()),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_SSH_COMMAND", "false"),
        ("GIT_ASKPASS", "false"),
        // An empty `credential.helper` clears every helper git would otherwise ask.
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "credential.helper"),
        ("GIT_CONFIG_VALUE_0", ""),
    ] {
        env.insert(name.to_string(), value.to_string());
    }
    env.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::factory::approval::AGENT_ENV_VARS;

    #[test]
    fn the_agent_marker_is_one_the_user_gate_refuses() {
        assert!(AGENT_ENV_VARS.contains(&AGENT_MARKER.0));
        let env = sidecar_env(&[], SignIn::ApiKey, Path::new("/e"), &[]);
        assert!(env.contains(&(AGENT_MARKER.0.to_string(), AGENT_MARKER.1.to_string())));
    }
}
