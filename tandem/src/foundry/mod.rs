//! The Foundry: the idea-to-production software factory that replaces Factory Mode.
//!
//! Nothing here depends on Factory Mode code except the shared `factory::sdk`
//! transport and the helpers listed in `codebase-map.md`.

pub mod checks_sandbox;
pub mod config;
pub mod forge;
pub mod git;
pub mod orchestrator;
pub mod runner;
pub mod store;
#[cfg(unix)]
pub mod tui;
