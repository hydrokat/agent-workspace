//! `tandem store` subcommands and on-demand service spawning (kept outside
//! `src/foundry/` so `tos_guard` preserves its spawn-site boundary).

use std::path::Path;

use clap::{Args, Subcommand};

use crate::foundry::store::FoundryDbError;
use crate::foundry::store::bootstrap::resolve_workspace;

#[derive(Args, Debug, PartialEq, Eq)]
pub struct StoreArgs {
    #[arg(long, global = true, help = "workspace root directory")]
    pub root: Option<std::path::PathBuf>,

    #[command(subcommand)]
    pub action: StoreAction,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum StoreAction {
    #[command(about = "run the workspace store service (normally started on demand)")]
    Serve {
        #[arg(long, default_value_t = 600, help = "seconds idle before exiting")]
        idle_secs: u64,
    },
    #[command(about = "show whether the workspace store service is running")]
    Status,
    #[command(about = "stop the running workspace store service cleanly")]
    Stop,
}

pub fn resolve_root(explicit: Option<&Path>) -> Result<std::path::PathBuf, FoundryDbError> {
    let env_root = std::env::var_os("TANDEM_WORKSPACE").map(std::path::PathBuf::from);
    let cwd = std::env::current_dir()?;
    resolve_workspace(explicit, env_root.as_deref(), &cwd)
}

#[cfg(unix)]
pub fn spawn_service(workspace: &Path) -> Result<(), FoundryDbError> {
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe)
        .args(["store", "serve", "--root"])
        .arg(workspace)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(not(unix))]
pub fn spawn_service(_workspace: &Path) -> Result<(), FoundryDbError> {
    Err(FoundryDbError::Backend(
        "tandem store needs Unix domain sockets; on Windows, run tandem inside WSL".to_string(),
    ))
}

#[cfg(unix)]
pub fn run_store_cmd(args: &StoreArgs) -> Result<(), anyhow::Error> {
    use std::time::Duration;

    use crate::foundry::store::service::{StoreClient, StoreService};

    let workspace = resolve_root(args.root.as_deref())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    match args.action {
        StoreAction::Serve { idle_secs } => {
            runtime.block_on(async move {
                let service =
                    StoreService::start(&workspace, Duration::from_secs(idle_secs)).await?;
                let stop_tx = service.stop_handle();
                tokio::spawn(async move {
                    let stop_on_term = async {
                        if let Ok(mut sig) = tokio::signal::unix::signal(
                            tokio::signal::unix::SignalKind::terminate(),
                        ) {
                            sig.recv().await;
                        }
                    };
                    let stop_on_int = async {
                        let _ = tokio::signal::ctrl_c().await;
                    };
                    tokio::select! {
                        _ = stop_on_term => {}
                        _ = stop_on_int => {}
                    }
                    let _ = stop_tx.send(true);
                });
                service.wait_for_shutdown().await;
                Ok::<(), anyhow::Error>(())
            })?;
        }
        StoreAction::Status => {
            let status = runtime.block_on(async {
                let client = StoreClient::connect(&workspace)?;
                client.status().await
            })?;
            println!("{}", serde_json::to_string(&status)?);
        }
        StoreAction::Stop => {
            runtime.block_on(async {
                let client = StoreClient::connect(&workspace)?;
                client.stop().await
            })?;
            println!("{{\"stopping\":true}}");
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn run_store_cmd(_args: &StoreArgs) -> Result<(), anyhow::Error> {
    anyhow::bail!("tandem store needs Unix domain sockets; on Windows, run tandem inside WSL")
}
