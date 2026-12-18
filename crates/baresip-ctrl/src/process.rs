//! Optional `baresip` child-process supervisor.

use gateway_core::GatewayError;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;
use tracing::{debug, info, warn};

#[derive(Debug, Clone)]
pub struct BaresipProcessConfig {
    pub bin_path: Option<PathBuf>,
    pub runtime_dir: PathBuf,
    pub restart_delay: Duration,
}

/// Auto-detect the `baresip` binary on macOS or Linux.
pub fn detect_baresip_bin() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("baresip");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let fallbacks = [
        "/opt/homebrew/opt/baresip/bin/baresip",
        "/opt/homebrew/bin/baresip",
        "/usr/local/opt/baresip/bin/baresip",
        "/usr/local/bin/baresip",
        "/usr/bin/baresip",
    ];
    for f in fallbacks {
        let p = Path::new(f);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

/// Supervises a managed `baresip -f <runtime_dir>` child process until shutdown.
pub struct BaresipProcess {
    handle: tokio::task::JoinHandle<()>,
}

impl BaresipProcess {
    pub fn spawn(
        cfg: BaresipProcessConfig,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<Self, GatewayError> {
        let bin = cfg
            .bin_path
            .clone()
            .or_else(detect_baresip_bin)
            .ok_or_else(|| {
                GatewayError::NotReady(
                    "baresip binary not found; install baresip or set sip.baresip_bin".into(),
                )
            })?;

        // Absolute, because baresip also runs from this directory: its aufile player
        // writes speaker.wav into the working directory.
        let runtime_dir = std::path::absolute(&cfg.runtime_dir)?;
        let handle = tokio::spawn(async move {
            loop {
                if *shutdown.borrow() {
                    break;
                }

                info!(bin = %bin.display(), dir = %cfg.runtime_dir.display(), "starting baresip child process");
                let mut cmd = Command::new(&bin);
                cmd.arg("-f")
                    .arg(&runtime_dir)
                    .current_dir(&runtime_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);

                match cmd.spawn() {
                    Ok(mut child) => {
                        if let Some(stdout) = child.stdout.take() {
                            tokio::spawn(async move {
                                let mut lines = BufReader::new(stdout).lines();
                                while let Ok(Some(line)) = lines.next_line().await {
                                    debug!(target: "baresip", "{line}");
                                }
                            });
                        }
                        if let Some(stderr) = child.stderr.take() {
                            tokio::spawn(async move {
                                let mut lines = BufReader::new(stderr).lines();
                                while let Ok(Some(line)) = lines.next_line().await {
                                    warn!(target: "baresip", "{line}");
                                }
                            });
                        }

                        tokio::select! {
                            status = child.wait() => {
                                if *shutdown.borrow() {
                                    break;
                                }
                                warn!(?status, "baresip exited unexpectedly; restarting");
                            }
                            _ = shutdown.changed() => {
                                if *shutdown.borrow() {
                                    info!("stopping baresip child process");
                                    let _ = child.kill().await;
                                    let _ = child.wait().await;
                                    break;
                                }
                            }
                        }
                    }
                    Err(err) => {
                        warn!(%err, "failed to spawn baresip");
                    }
                }

                tokio::select! {
                    _ = tokio::time::sleep(cfg.restart_delay) => {}
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Self { handle })
    }

    pub async fn wait(self) {
        let _ = self.handle.await;
    }
}
