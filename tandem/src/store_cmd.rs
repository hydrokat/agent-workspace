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
    #[command(about = "write a verified backup outside the workspace")]
    Backup {
        #[arg(long, help = "override the backup directory")]
        dir: Option<std::path::PathBuf>,
    },
    #[command(about = "restore a backup into a fresh database (human terminals only)")]
    Restore {
        path: std::path::PathBuf,
        #[arg(long, help = "confirm replacing the local store database")]
        confirm: bool,
        #[arg(
            long,
            help = "restore into a temporary store and verify without replacing live data"
        )]
        verify_only: bool,
    },
    #[command(about = "export stored documents byte for byte into a directory")]
    Export {
        dir: std::path::PathBuf,
        #[arg(long, help = "overwrite an earlier tandem export in this directory")]
        force: bool,
    },
    #[command(about = "verify document hashes and metadata in the store")]
    Verify,
    #[command(
        about = "import specs/, sprints/, and knowledgebase/ into the store with byte-for-byte proof"
    )]
    Import {
        #[arg(
            long,
            help = "report what would be imported, skipped, and refused without writing"
        )]
        dry_run: bool,
        #[arg(
            long,
            help = "back up, then import missing documents from local and remote-tracking branches"
        )]
        all_branches: bool,
    },
    #[command(about = "set workspace_meta.authority in the database (store or files)")]
    Authority {
        #[arg(help = "authority value: store or files")]
        value: String,
    },
    #[command(about = "rebuild search passages and link graph from stored documents")]
    Reindex,
    #[command(
        about = "check specs/, sprints/, and knowledgebase/ across branches without changing git state"
    )]
    Check {
        #[arg(long, help = "scan all local and remote-tracking branches")]
        all_branches: bool,
        #[arg(long, help = "print JSON output")]
        json: bool,
    },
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
        StoreAction::Backup { ref dir } => {
            use crate::foundry::store::backup::{create_backup, default_backup_dir};
            use crate::foundry::store::client::RemoteDb;
            use crate::foundry::store::models::{WORKSPACE_META_ID, WorkspaceMetaRecord};
            use crate::foundry::store::repo::Repo;
            use crate::foundry::store::service::ensure_service_running_with;
            use std::sync::Arc;

            let info = runtime.block_on(async {
                let client = ensure_service_running_with(
                    &workspace,
                    env!("CARGO_PKG_VERSION"),
                    spawn_service,
                )
                .await?;
                let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
                let target = match dir {
                    Some(d) => d.clone(),
                    None => {
                        let meta = repo.get::<WorkspaceMetaRecord>(WORKSPACE_META_ID).await?;
                        let ws_id = meta
                            .map(|m| m.workspace_id)
                            .unwrap_or_else(|| "unknown".to_string());
                        default_backup_dir(&ws_id)?
                    }
                };
                create_backup(&repo, &target).await
            })?;
            println!("{}", serde_json::to_string(&info)?);
        }
        StoreAction::Restore {
            ref path,
            confirm,
            verify_only,
        } => {
            use crate::foundry::store::backup::{
                require_human_caller, restore_factory_db, test_restore_backup,
            };
            use crate::foundry::store::bootstrap::factory_root;

            if verify_only {
                let report = runtime.block_on(test_restore_backup(path))?;
                println!("{}", serde_json::to_string(&report)?);
                return Ok(());
            }
            require_human_caller("restore")?;
            if !confirm {
                anyhow::bail!("restore replaces the local store database; re-run with --confirm");
            }
            let report = runtime.block_on(async {
                if let Ok(client) = StoreClient::connect(&workspace) {
                    let _ = client.stop().await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                restore_factory_db(path, &factory_root(&workspace)).await
            })?;
            println!("{}", serde_json::to_string(&report)?);
        }
        StoreAction::Export { ref dir, force } => {
            use crate::foundry::store::backup::export_documents;
            use crate::foundry::store::client::RemoteDb;
            use crate::foundry::store::repo::Repo;
            use crate::foundry::store::service::ensure_service_running_with;
            use std::sync::Arc;

            let report = runtime.block_on(async {
                let client = ensure_service_running_with(
                    &workspace,
                    env!("CARGO_PKG_VERSION"),
                    spawn_service,
                )
                .await?;
                let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
                export_documents(&repo, dir, force).await
            })?;
            println!("{}", serde_json::to_string(&report)?);
        }
        StoreAction::Verify => {
            use crate::foundry::store::backup::verify_store;
            use crate::foundry::store::client::RemoteDb;
            use crate::foundry::store::repo::Repo;
            use crate::foundry::store::service::ensure_service_running_with;
            use std::sync::Arc;

            let report = runtime.block_on(async {
                let client = ensure_service_running_with(
                    &workspace,
                    env!("CARGO_PKG_VERSION"),
                    spawn_service,
                )
                .await?;
                let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
                verify_store(&repo).await
            })?;
            println!("{}", serde_json::to_string(&report)?);
            if !report.problems.is_empty() {
                std::process::exit(1);
            }
        }
        StoreAction::Import {
            dry_run,
            all_branches,
        } => {
            use crate::foundry::store::backup::{create_backup, default_backup_dir};
            use crate::foundry::store::client::RemoteDb;
            use crate::foundry::store::documents::DocumentStore;
            use crate::foundry::store::models::{WORKSPACE_META_ID, WorkspaceMetaRecord};
            use crate::foundry::store::repo::Repo;
            use crate::foundry::store::service::ensure_service_running_with;
            use crate::planning::branches::import_all_branches;
            use crate::planning::import::import_workspace;
            use crate::spec_cmd::current_actor;
            use std::sync::Arc;

            if all_branches {
                let report = runtime.block_on(async {
                    let client = ensure_service_running_with(
                        &workspace,
                        env!("CARGO_PKG_VERSION"),
                        spawn_service,
                    )
                    .await?;
                    let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
                    if !dry_run {
                        let ws_id = repo
                            .get::<WorkspaceMetaRecord>(WORKSPACE_META_ID)
                            .await?
                            .map(|m| m.workspace_id)
                            .ok_or_else(|| {
                                crate::foundry::store::FoundryDbError::Backend(
                                    "workspace_meta:main missing; initialize or migrate the store first"
                                        .to_string(),
                                )
                            })?;
                        let backup_dir = default_backup_dir(&ws_id).map_err(|e| {
                            crate::foundry::store::FoundryDbError::Backend(e.to_string())
                        })?;
                        create_backup(&repo, &backup_dir).await.map_err(|e| {
                            crate::foundry::store::FoundryDbError::Backend(e.to_string())
                        })?;
                    }
                    let store = DocumentStore::new(repo);
                    import_all_branches(&workspace, &store, current_actor(), dry_run).await
                })?;
                println!("{}", serde_json::to_string(&report)?);
                if !report.verified {
                    std::process::exit(1);
                }
                return Ok(());
            }

            let report = runtime.block_on(async {
                let client = ensure_service_running_with(
                    &workspace,
                    env!("CARGO_PKG_VERSION"),
                    spawn_service,
                )
                .await
                .map_err(|e| crate::planning::PlanningError::Invalid(e.to_string()))?;
                let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
                let store = DocumentStore::new(repo);
                import_workspace(&workspace, &store, current_actor(), dry_run).await
            })?;
            println!("{}", serde_json::to_string(&report)?);
            if !report.verified {
                std::process::exit(1);
            }
        }
        StoreAction::Authority { ref value } => {
            use crate::foundry::store::backup::require_human_caller;
            use crate::foundry::store::client::RemoteDb;
            use crate::foundry::store::models::{
                WORKSPACE_META_ID, WorkspaceAuthority, WorkspaceMetaRecord,
            };
            use crate::foundry::store::repo::Repo;
            use crate::foundry::store::service::ensure_service_running_with;
            use crate::spec_cmd::current_actor;
            use std::sync::Arc;

            require_human_caller("authority")?;
            let authority = match value.as_str() {
                "store" => WorkspaceAuthority::Store,
                "files" => WorkspaceAuthority::Files,
                other => anyhow::bail!("invalid authority {other:?}; expected 'store' or 'files'"),
            };
            runtime.block_on(async {
                let client = ensure_service_running_with(
                    &workspace,
                    env!("CARGO_PKG_VERSION"),
                    spawn_service,
                )
                .await?;
                let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
                let mut meta = repo
                    .get::<WorkspaceMetaRecord>(WORKSPACE_META_ID)
                    .await?
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "workspace_meta:main missing; initialize or migrate the store first"
                        )
                    })?;
                meta.authority = authority;
                repo.put(meta).await?;
                repo.audit(
                    current_actor(),
                    "store.authority_changed",
                    WORKSPACE_META_ID,
                    serde_json::json!({ "authority": value }),
                )
                .await?;
                Ok::<(), anyhow::Error>(())
            })?;
            println!("{}", serde_json::json!({ "authority": value }));
        }
        StoreAction::Reindex => {
            use crate::foundry::store::client::RemoteDb;
            use crate::foundry::store::repo::Repo;
            use crate::foundry::store::service::ensure_service_running_with;
            use crate::knowledge::search::reindex_all;
            use std::sync::Arc;

            let (docs, chunks) = runtime.block_on(async {
                let client = ensure_service_running_with(
                    &workspace,
                    env!("CARGO_PKG_VERSION"),
                    spawn_service,
                )
                .await?;
                let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
                reindex_all(&repo).await
            })?;
            println!(
                "{}",
                serde_json::json!({ "documents": docs, "chunks": chunks })
            );
        }
        StoreAction::Check {
            all_branches: _,
            json: _,
        } => {
            use crate::foundry::store::client::RemoteDb;
            use crate::foundry::store::repo::Repo;
            use crate::foundry::store::service::ensure_service_running_with;
            use crate::planning::branches::check_all_branches;
            use std::sync::Arc;

            let report = runtime.block_on(async {
                let client = ensure_service_running_with(
                    &workspace,
                    env!("CARGO_PKG_VERSION"),
                    spawn_service,
                )
                .await?;
                let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
                check_all_branches(&workspace, &repo).await
            })?;
            println!("{}", serde_json::to_string(&report)?);
            if !report.is_clean() {
                std::process::exit(1);
            }
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn run_store_cmd(_args: &StoreArgs) -> Result<(), anyhow::Error> {
    anyhow::bail!("tandem store needs Unix domain sockets; on Windows, run tandem inside WSL")
}
