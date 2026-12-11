use std::fs;
use std::path::{Path, PathBuf};

use clap::CommandFactory;
use tandem::cli::Cli;

fn documents() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = vec![root.join("README.md"), root.join("tandem/README.md")];
    for entry in fs::read_dir(root.join("templates/skills")).unwrap() {
        let skill = entry.unwrap().path().join("SKILL.md");
        let is_factory = skill.to_string_lossy().contains("/factory-");
        if is_factory && skill.is_file() {
            files.push(skill);
        }
    }
    files
}

/// Inline code spans and fenced lines that start a `tandem factory` command.
fn quoted_commands(text: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            commands.push(
                line.split(" #")
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            );
        } else {
            commands.extend(line.split('`').skip(1).step_by(2).map(str::to_string));
        }
    }
    commands.retain(|c| c.starts_with("tandem factory "));
    commands
}

/// Words and long flags of a documented synopsis; placeholders and values are skipped.
fn problem(command: &str) -> Option<String> {
    let mut current = Cli::command();
    current.build();
    let mut in_subcommands = true;
    let mut quoted = false;
    for raw in command.replace("\\|", "|").split_whitespace().skip(1) {
        let opens_or_closes = raw.matches('"').count() % 2 == 1;
        if quoted || opens_or_closes {
            quoted ^= opens_or_closes;
            continue;
        }
        let token = raw.trim_matches(['[', ']', '(', ')', '.', ',', '…']);
        if let Some(flag) = token.strip_prefix("--") {
            in_subcommands = false;
            let flag = flag.split(['|', '=', ']']).next().unwrap_or_default();
            if !flag.is_empty() && !current.get_arguments().any(|a| a.get_long() == Some(flag)) {
                return Some(format!("unknown flag --{flag}"));
            }
            continue;
        }
        if !in_subcommands || token.is_empty() || !current.has_subcommands() {
            in_subcommands = false;
            continue;
        }
        if token.starts_with('<') || token.chars().any(|c| c.is_ascii_uppercase()) {
            in_subcommands = false;
            continue;
        }
        let first = token.split('|').next().unwrap_or_default();
        for alternative in token.split('|') {
            if current.find_subcommand(alternative).is_none() {
                return Some(format!("unknown subcommand {alternative}"));
            }
        }
        current = current.find_subcommand(first).unwrap().clone();
    }
    None
}

#[test]
fn every_documented_factory_command_exists() {
    let mut checked = 0;
    let mut problems = Vec::new();
    for file in documents() {
        for command in quoted_commands(&fs::read_to_string(&file).unwrap()) {
            checked += 1;
            if let Some(why) = problem(&command) {
                problems.push(format!("{}: {why} in `{command}`", file.display()));
            }
        }
    }
    assert!(checked > 80, "only {checked} commands found");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn a_wrong_command_or_flag_is_reported() {
    assert!(problem("tandem factory agent staus").is_some());
    assert!(problem("tandem factory agent status --nope").is_some());
    assert!(problem("tandem factory settings get|set").is_none());
}
