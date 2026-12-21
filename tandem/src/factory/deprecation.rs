//! The one Factory Mode deprecation notice, shown only to people.
//!
//! Factory agents call `tandem factory …` all the time, and tandem-web and
//! the Factory skills parse its output, so the notice goes to stderr and only
//! when a person is at a terminal.

use std::io::{self, Write};

use super::approval::{Caller, require_user};

pub const NOTICE: &str = "Factory Mode is deprecated: the Foundry will replace it (./run.sh foundry).\n\
It keeps working until the Foundry runs ideas to pull requests.";

pub const TAB_NOTICE: &str = "Deprecated: the Foundry replaces Factory Mode. Try ./run.sh foundry";

/// True only for a person: no agent marker in the environment, not an agent's
/// tmux pane, and stderr is a terminal.
pub fn should_show(
    env: &dyn Fn(&str) -> Option<String>,
    pane_role: &dyn Fn(&str) -> Option<String>,
    stderr_is_terminal: bool,
) -> bool {
    require_user(&Caller::cli(stderr_is_terminal, env, pane_role)).is_ok()
}

pub fn write_notice(out: &mut dyn Write, show: bool) -> io::Result<()> {
    if show {
        writeln!(out, "{NOTICE}")?;
    }
    Ok(())
}
