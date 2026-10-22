mod config;
mod daemon;

use clap::{Parser, Subcommand};
use config::Config;
use std::path::PathBuf;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "ucm-core",
    about = "Universal Context Manager (UCM) Core Background Daemon & CLI Harness",
    version = env!("CARGO_PKG_VERSION")
)]
pub struct Cli {
    #[arg(short, long, global = true, help = "Base directory for UCM storage and runtime files (defaults to ~/.ucm)")]
    pub dir: Option<PathBuf>,

    #[arg(short, long, global = true, help = "Port for the local loopback proxy (default: 43110)")]
    pub port: Option<u16>,

    #[arg(long, global = true, help = "Output machine-readable JSON format")]
    pub json: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    #[command(about = "Start the ucm-core background daemon")]
    Start {
        #[arg(short, long, help = "Run daemon in the foreground (blocking)")]
        foreground: bool,
    },
    #[command(about = "Stop the running ucm-core daemon")]
    Stop,
    #[command(about = "Check status of the ucm-core daemon")]
    Status,
    #[command(about = "Check health of the ucm-core daemon and storage")]
    Health,
    #[command(about = "Initialize the ~/.ucm directory structure, database, and auth token")]
    Init,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Initialize tracing / logging
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    // Build configuration
    let config = if let Some(ref custom_dir) = cli.dir {
        Config::new_with_dir(custom_dir, cli.port)
    } else {
        let mut cfg = Config::default();
        if let Some(p) = cli.port {
            cfg.proxy_port = p;
        }
        cfg
    };

    match cli.command.unwrap_or(Commands::Start { foreground: true }) {
        Commands::Start { foreground } => {
            start_daemon(&config, foreground, cli.json).await?;
        }
        Commands::Stop => {
            stop_daemon(&config, cli.json)?;
        }
        Commands::Status => {
            show_status(&config, cli.json);
        }
        Commands::Health => {
            check_health(&config, cli.json).await?;
        }
        Commands::Init => {
            init_environment(&config, cli.json)?;
        }
    }

    Ok(())
}

async fn start_daemon(config: &Config, _foreground: bool, _json: bool) -> anyhow::Result<()> {
    info!("Starting ucm-core daemon v{}", env!("CARGO_PKG_VERSION"));
    info!("UCM Directory: {}", config.ucm_dir.display());

    // Check if already running
    if let Some(pid) = daemon::read_pid(&config.pid_file) {
        if daemon::is_process_alive(pid) {
            warn!("ucm-core is already running with PID {}", pid);
            return Ok(());
        } else {
            info!("Found stale PID file (PID {}). Cleaning up...", pid);
            let _ = daemon::remove_pid(&config.pid_file);
        }
    }

    // Ensure directories exist
    config.ensure_dirs()?;

    // Ensure auth token
    let _token = daemon::ensure_token(&config.token_file)?;
    info!("Auth token initialized at {}", config.token_file.display());

    // Initialize SQLite WAL Store
    info!("Initializing UIR SQLite WAL store at {}", config.db_path.display());
    let store = ucm_uir::UirStore::open(&config.db_path)?;

    // Initialize FTS5 Recall Engine
    let recall_db_path = config.store_dir.join("recall_fts5.sqlite");
    info!("Initializing FTS5 recall engine at {}", recall_db_path.display());
    let recall = ucm_compressor::FtsRecallEngine::open(&recall_db_path)?;

    // Write current PID
    let current_pid = std::process::id();
    daemon::write_pid(&config.pid_file, current_pid)?;
    info!("ucm-core running with PID {}", current_pid);

    // Setup Axum Router for Proxy Gateway & Context Transformer
    let app = ucm_proxy::create_proxy_router(store, recall);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], config.proxy_port));
    info!("Local loopback proxy gateway listening on http://{}", addr);

    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            error!("Failed to bind to {}: {}", addr, e);
            let _ = daemon::remove_pid(&config.pid_file);
            return Err(e.into());
        }
    };

    // Spawn server with graceful shutdown on SIGINT/Ctrl+C
    let pid_file = config.pid_file.clone();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        let _ = tokio::signal::ctrl_c().await;
        info!("Received shutdown signal. Stopping ucm-core...");
        let _ = daemon::remove_pid(&pid_file);
    });

    if let Err(e) = server.await {
        error!("Server encountered error: {}", e);
        let _ = daemon::remove_pid(&config.pid_file);
        return Err(e.into());
    }

    let _ = daemon::remove_pid(&config.pid_file);
    info!("ucm-core daemon shut down cleanly.");
    Ok(())
}


fn stop_daemon(config: &Config, json: bool) -> anyhow::Result<()> {
    let stopped = daemon::stop_daemon(config)?;
    if json {
        println!("{}", serde_json::json!({ "stopped": stopped }));
    } else if stopped {
        println!("ucm-core stopped successfully.");
    } else {
        println!("No active ucm-core daemon was running.");
    }
    Ok(())
}

fn show_status(config: &Config, json: bool) {
    let status = daemon::check_status(config);
    if json {
        println!("{}", serde_json::to_string_pretty(&status).unwrap());
    } else {
        println!("=== Universal Context Manager (ucm-core) Status ===");
        println!("Status:       {}", if status.running { "RUNNING" } else { "STOPPED" });
        if let Some(pid) = status.pid {
            println!("PID:          {}", pid);
        }
        println!("Proxy Port:   {}", status.port);
        println!("Directory:    {}", config.ucm_dir.display());
        println!("Database:     {}", if status.db_exists { "FOUND" } else { "NOT CREATED" });
        if let Some(tok) = daemon::read_token(&config.token_file) {
            let masked = if tok.len() > 8 {
                format!("{}...{}", &tok[..4], &tok[tok.len() - 4..])
            } else {
                "***".to_string()
            };
            println!("Auth Token:   CONFIGURED ({})", masked);
        } else {
            println!("Auth Token:   MISSING");
        }
        println!("Version:      {}", status.version);
    }
}

async fn check_health(config: &Config, json: bool) -> anyhow::Result<()> {
    let status = daemon::check_status(config);
    let mut db_ok = false;

    if config.db_path.exists() {
        if let Ok(store) = ucm_uir::UirStore::open(&config.db_path) {
            db_ok = store.check_health().is_ok();
        }
    }

    if json {
        println!("{}", serde_json::json!({
            "daemon_running": status.running,
            "database_healthy": db_ok,
            "port": status.port,
            "version": status.version
        }));
    } else {
        println!("=== ucm-core Health Diagnostics ===");
        println!("Daemon Process:  {}", if status.running { "OK (Running)" } else { "Offline" });
        println!("SQLite WAL Store:{}", if db_ok { " OK" } else { " Degraded / Not Found" });
        println!("Proxy Port:      {}", status.port);
        println!("Version:         {}", status.version);
    }
    Ok(())
}

fn init_environment(config: &Config, json: bool) -> anyhow::Result<()> {
    config.ensure_dirs()?;
    let token = daemon::ensure_token(&config.token_file)?;
    let _store = ucm_uir::UirStore::open(&config.db_path)?;

    if json {
        println!("{}", serde_json::json!({
            "initialized": true,
            "ucm_dir": config.ucm_dir,
            "store_dir": config.store_dir,
            "db_path": config.db_path,
            "token": token
        }));
    } else {
        println!("Universal Context Manager initialized successfully:");
        println!("  UCM Directory: {}", config.ucm_dir.display());
        println!("  SQLite Store:  {}", config.db_path.display());
        println!("  Auth Token:    {}", config.token_file.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_parsing() {
        let cli = Cli::parse_from(["ucm-core", "--port", "45000", "status"]);
        assert_eq!(cli.port, Some(45000));
        assert!(matches!(cli.command, Some(Commands::Status)));
    }
}
