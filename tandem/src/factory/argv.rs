//! Checks for a command that tandem runs as an argv, never through a shell.

const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ksh",
    "csh",
    "tcsh",
    "ash",
    "cmd",
    "powershell",
    "pwsh",
    "env",
    "xargs",
    "eval",
    "exec",
];

/// Whether any element names a shell, or a wrapper that starts one.
pub fn wraps_a_shell(argv: &[String]) -> bool {
    argv.iter().any(|arg| {
        let name = arg.rsplit(['/', '\\']).next().unwrap_or(arg).to_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        SHELLS.contains(&name)
    })
}

pub fn has_control_chars(argv: &[String]) -> bool {
    argv.iter().any(|a| a.chars().any(char::is_control))
}
