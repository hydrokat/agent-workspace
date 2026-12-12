//! Which VCS host a repository's `origin` points at, and which pull or merge
//! request URLs from it are safe to keep.

use std::path::Path;
use std::process::{Command, Stdio};

use super::model::VcsProvider;

/// Comma separated self-hosted GitLab hosts whose name does not contain `gitlab`.
pub const GITLAB_HOSTS_ENV: &str = "TANDEM_GITLAB_HOSTS";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub provider: VcsProvider,
    /// The web host, with a port only when the origin is HTTPS on a non-default one.
    pub host: String,
}

pub fn configured_gitlab_hosts() -> Vec<String> {
    std::env::var(GITLAB_HOSTS_ENV)
        .unwrap_or_default()
        .split(',')
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect()
}

pub(crate) fn is_valid_host(host: &str) -> bool {
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && port.is_none_or(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

fn without_port(host: &str) -> &str {
    host.split(':').next().unwrap_or(host)
}

fn web_host(url: &str) -> Option<String> {
    let authority = |rest: &str| {
        let authority = rest.split('/').next().unwrap_or("");
        authority.rsplit('@').next().unwrap_or("").to_string()
    };
    let host = if let Some(rest) = url.strip_prefix("https://") {
        let host = authority(rest);
        host.strip_suffix(":443")
            .map(str::to_string)
            .unwrap_or(host)
    } else if let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("ssh://"))
    {
        without_port(&authority(rest)).to_string()
    } else if url.contains("://") {
        return None;
    } else {
        let (before, _) = url.split_once(':')?;
        if before.contains('/') || !(before.contains('@') || before.contains('.')) {
            return None;
        }
        before.rsplit('@').next().unwrap_or("").to_string()
    };
    is_valid_host(&host).then(|| host.to_ascii_lowercase())
}

pub fn parse_remote_url(url: &str, gitlab_hosts: &[String]) -> Option<Remote> {
    let host = web_host(url.trim())?;
    let name = without_port(&host);
    let gitlab = name.contains("gitlab") || gitlab_hosts.iter().any(|h| h == name || *h == host);
    Some(Remote {
        provider: if gitlab {
            VcsProvider::GitLab
        } else {
            VcsProvider::GitHub
        },
        host,
    })
}

pub fn origin(repo: &Path) -> Option<Remote> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["remote", "get-url", "origin"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_remote_url(
        &String::from_utf8_lossy(&out.stdout),
        &configured_gitlab_hosts(),
    )
}

fn is_path_segment(segment: &str) -> bool {
    !matches!(segment, "" | "." | ".." | "-")
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `https://<host>/<group…>/<repo>/-/merge_requests/<iid>`, nothing more.
pub fn is_merge_request_url_shape(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let parts: Vec<&str> = rest.split('/').collect();
    let [host, path @ .., dash, kind, iid] = parts.as_slice() else {
        return false;
    };
    is_valid_host(host)
        && path.len() >= 2
        && path.iter().all(|s| is_path_segment(s))
        && *dash == "-"
        && *kind == "merge_requests"
        && !iid.is_empty()
        && iid.chars().all(|c| c.is_ascii_digit())
}

pub fn is_safe_change_url(remote: &Remote, url: &str) -> bool {
    match remote.provider {
        VcsProvider::GitHub => super::gh::is_safe_pr_url(url, std::slice::from_ref(&remote.host)),
        VcsProvider::GitLab => {
            is_merge_request_url_shape(url)
                && url
                    .strip_prefix("https://")
                    .and_then(|rest| rest.split('/').next())
                    .is_some_and(|host| host.eq_ignore_ascii_case(&remote.host))
        }
    }
}

/// A branch name that is safe to pass to a CLI as a flag value.
pub fn is_safe_branch(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('-')
        && !name.contains("..")
        && !name
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
}

/// A CI run page on the origin host (or `github.com` for a GitHub origin).
pub fn is_run_url(remote: &Remote, url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    let on_origin = host.eq_ignore_ascii_case(&remote.host)
        || (remote.provider == VcsProvider::GitHub && host.eq_ignore_ascii_case("github.com"));
    on_origin
        && is_valid_host(host)
        && rest.len() > host.len()
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}
