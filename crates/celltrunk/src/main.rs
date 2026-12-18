//! `celltrunk` CLI entrypoint.

mod config;

use anyhow::Result;
use baresip_ctrl::{write_baresip_dir, BaresipClient, BaresipProcess};
use cellular_linux::{OfonoCellularBackend, OfonoConfig, PipeWireCellularBackend, PipeWireConfig};
use cellular_mock::MockCellularBackend;
use clap::{Parser, Subcommand};
use config::{non_empty, CellularBackendKind, GatewayConfig};
use gateway_core::{CellularBackend, GatewayEngine};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "celltrunk",
    version,
    about = "Use a mobile phone as a one-line SIP trunk"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run the gateway daemon.
    Run {
        #[arg(short, long, value_name = "FILE")]
        config: PathBuf,
    },
    /// Generate baresip `config` and `accounts` files and exit.
    RenderBaresipConfig {
        #[arg(short, long, value_name = "FILE")]
        config: PathBuf,
        #[arg(short, long, value_name = "DIR")]
        out_dir: Option<PathBuf>,
    },
    /// Check the configuration file and exit.
    CheckConfig {
        #[arg(short, long, value_name = "FILE")]
        config: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_ansi(std::io::stdout().is_terminal())
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::CheckConfig { config } => {
            let cfg = GatewayConfig::load(&config)?;
            println!(
                "Configuration OK: backend={:?}, registrar={}:{}, user={}, expires={}s, local_sip={}:{}",
                cfg.cellular.backend,
                cfg.sip.registrar_host,
                cfg.sip.registrar_port,
                cfg.sip.register_username,
                cfg.sip.register_expires,
                cfg.sip.local_bind_ip,
                cfg.sip.local_sip_port
            );
            Ok(())
        }
        Commands::RenderBaresipConfig { config, out_dir } => {
            let cfg = GatewayConfig::load(&config)?;
            let dir = out_dir.unwrap_or_else(|| cfg.sip.baresip_runtime_dir.clone());
            let render_cfg = cfg.to_baresip_render_config();
            write_baresip_dir(&render_cfg, &dir)?;
            println!("Wrote baresip config & accounts to {}", dir.display());
            Ok(())
        }
        Commands::Run { config } => run_daemon(config).await,
    }
}

async fn run_daemon(config_path: PathBuf) -> Result<()> {
    let cfg = GatewayConfig::load(&config_path)?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let baresip_proc = if cfg.sip.manage_baresip {
        let render_cfg = cfg.to_baresip_render_config();
        write_baresip_dir(&render_cfg, &cfg.sip.baresip_runtime_dir)?;
        Some(BaresipProcess::spawn(
            cfg.to_baresip_process_config(),
            shutdown_rx.clone(),
        )?)
    } else {
        None
    };

    let sip = Arc::new(BaresipClient::start(cfg.to_baresip_client_config()?));
    let hangup_timeout = Duration::from_secs(cfg.gateway.hangup_timeout_secs);

    let sig_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        info!("received shutdown signal");
        let _ = sig_tx.send(true);
    });

    match cfg.cellular.backend {
        CellularBackendKind::Mock => {
            let mock = Arc::new(MockCellularBackend::new());
            let (engine, status_rx) = GatewayEngine::new(sip.clone(), mock.clone(), hangup_timeout);
            let http_addr = cfg.mock_http_addr()?;
            let http_shutdown = shutdown_rx.clone();
            let http_handle = tokio::spawn(async move {
                if let Err(err) =
                    cellular_mock::http::serve(http_addr, mock, status_rx, http_shutdown).await
                {
                    tracing::error!(%err, "mock HTTP control server exited with error");
                }
            });

            engine.run(shutdown_rx).await;
            let _ = http_handle.await;
        }
        CellularBackendKind::Pipewire => {
            let pw = Arc::new(
                PipeWireCellularBackend::connect(PipeWireConfig {
                    bluetooth_address: non_empty(&cfg.cellular.bluetooth_address),
                })
                .await?,
            );
            run_with_cellular(sip.clone(), pw, hangup_timeout, shutdown_rx).await;
        }
        CellularBackendKind::Ofono => {
            let ofono = Arc::new(
                OfonoCellularBackend::connect(OfonoConfig {
                    modem_path: non_empty(&cfg.cellular.ofono_modem_path),
                    bluetooth_address: non_empty(&cfg.cellular.bluetooth_address),
                })
                .await?,
            );
            run_with_cellular(sip.clone(), ofono, hangup_timeout, shutdown_rx).await;
        }
    }

    sip.stop().await;
    if let Some(proc) = baresip_proc {
        proc.wait().await;
    }

    Ok(())
}

async fn run_with_cellular<C: CellularBackend + 'static>(
    sip: Arc<BaresipClient>,
    cellular: Arc<C>,
    hangup_timeout: Duration,
    shutdown_rx: watch::Receiver<bool>,
) {
    let (engine, _status_rx) = GatewayEngine::new(sip, cellular, hangup_timeout);
    engine.run(shutdown_rx).await;
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("register SIGTERM");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
