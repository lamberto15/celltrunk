//! Loads and validates the TOML configuration file.

use anyhow::{bail, Context, Result};
use baresip_ctrl::{AudioMode, BaresipClientConfig, BaresipProcessConfig, BaresipRenderConfig};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellularBackendKind {
    Mock,
    Pipewire,
    Ofono,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayConfig {
    pub sip: SipConfig,
    #[serde(default)]
    pub audio: AudioConfig,
    pub cellular: CellularConfig,
    #[serde(default)]
    pub gateway: GatewaySection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SipConfig {
    pub registrar_host: String,
    #[serde(default = "default_registrar_port")]
    pub registrar_port: u16,
    pub register_username: String,
    pub register_password: String,
    #[serde(default = "default_register_expires")]
    pub register_expires: u16,
    #[serde(default = "default_inbound_did")]
    pub inbound_did: String,
    #[serde(default = "default_local_bind_ip")]
    pub local_bind_ip: String,
    #[serde(default = "default_local_sip_port")]
    pub local_sip_port: u16,
    #[serde(default)]
    pub net_interface: String,
    #[serde(default = "default_ctrl_tcp_host")]
    pub ctrl_tcp_host: String,
    #[serde(default = "default_ctrl_tcp_port")]
    pub ctrl_tcp_port: u16,
    #[serde(default = "default_true")]
    pub manage_baresip: bool,
    #[serde(default)]
    pub baresip_bin: String,
    #[serde(default)]
    pub baresip_module_path: String,
    #[serde(default = "default_runtime_dir")]
    pub baresip_runtime_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioConfig {
    #[serde(default = "default_audio_mode")]
    pub mode: AudioMode,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub player: String,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            mode: default_audio_mode(),
            source: String::new(),
            player: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CellularConfig {
    pub backend: CellularBackendKind,
    #[serde(default)]
    pub bluetooth_address: String,
    #[serde(default)]
    pub ofono_modem_path: String,
    #[serde(default = "default_mock_http_bind")]
    pub mock_http_bind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewaySection {
    #[serde(default = "default_hangup_timeout_secs")]
    pub hangup_timeout_secs: u64,
    #[serde(default = "default_reconnect_initial_ms")]
    pub baresip_reconnect_initial_ms: u64,
    #[serde(default = "default_reconnect_max_ms")]
    pub baresip_reconnect_max_ms: u64,
}

impl Default for GatewaySection {
    fn default() -> Self {
        Self {
            hangup_timeout_secs: default_hangup_timeout_secs(),
            baresip_reconnect_initial_ms: default_reconnect_initial_ms(),
            baresip_reconnect_max_ms: default_reconnect_max_ms(),
        }
    }
}

fn default_registrar_port() -> u16 {
    5060
}
fn default_register_expires() -> u16 {
    25
}
fn default_inbound_did() -> String {
    "inbound".to_string()
}
fn default_local_bind_ip() -> String {
    "0.0.0.0".to_string()
}
fn default_local_sip_port() -> u16 {
    5070
}
fn default_ctrl_tcp_host() -> String {
    "127.0.0.1".to_string()
}
fn default_ctrl_tcp_port() -> u16 {
    4444
}
fn default_runtime_dir() -> PathBuf {
    PathBuf::from("./runtime/baresip")
}
fn default_audio_mode() -> AudioMode {
    AudioMode::Mock
}
fn default_mock_http_bind() -> String {
    "127.0.0.1:8088".to_string()
}
fn default_hangup_timeout_secs() -> u64 {
    5
}
fn default_reconnect_initial_ms() -> u64 {
    500
}
fn default_reconnect_max_ms() -> u64 {
    10_000
}
fn default_true() -> bool {
    true
}

impl GatewayConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("failed to parse TOML in {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.sip.registrar_host.trim().is_empty() {
            bail!("sip.registrar_host must not be empty");
        }
        if self.sip.registrar_port == 0 {
            bail!("sip.registrar_port must be > 0");
        }
        if self.sip.local_sip_port == 0 {
            bail!("sip.local_sip_port must be > 0");
        }
        if self.sip.ctrl_tcp_port == 0 {
            bail!("sip.ctrl_tcp_port must be > 0");
        }
        if self.sip.inbound_did.trim().is_empty() {
            bail!("sip.inbound_did must not be empty");
        }
        if self.sip.register_username.trim().is_empty() {
            bail!("sip.register_username must not be empty");
        }
        if self.sip.register_expires == 0 {
            bail!("sip.register_expires must be > 0");
        }
        let _: IpAddr =
            self.sip.ctrl_tcp_host.parse().with_context(|| {
                format!("invalid sip.ctrl_tcp_host '{}'", self.sip.ctrl_tcp_host)
            })?;
        if self.cellular.backend == CellularBackendKind::Mock {
            let _: SocketAddr = self.cellular.mock_http_bind.parse().with_context(|| {
                format!(
                    "invalid cellular.mock_http_bind '{}'",
                    self.cellular.mock_http_bind
                )
            })?;
        }
        Ok(())
    }

    pub fn ctrl_addr(&self) -> Result<SocketAddr> {
        let ip: IpAddr = self.sip.ctrl_tcp_host.parse()?;
        Ok(SocketAddr::new(ip, self.sip.ctrl_tcp_port))
    }

    pub fn mock_http_addr(&self) -> Result<SocketAddr> {
        Ok(self.cellular.mock_http_bind.parse()?)
    }

    pub fn to_baresip_render_config(&self) -> BaresipRenderConfig {
        BaresipRenderConfig {
            registrar_host: self.sip.registrar_host.clone(),
            registrar_port: self.sip.registrar_port,
            register_username: self.sip.register_username.clone(),
            register_password: self.sip.register_password.clone(),
            register_expires: self.sip.register_expires,
            local_bind_ip: self.sip.local_bind_ip.clone(),
            local_sip_port: self.sip.local_sip_port,
            net_interface: non_empty(&self.sip.net_interface),
            ctrl_tcp_host: self.sip.ctrl_tcp_host.clone(),
            ctrl_tcp_port: self.sip.ctrl_tcp_port,
            module_path: non_empty(&self.sip.baresip_module_path).map(PathBuf::from),
            audio_mode: self.audio.mode.clone(),
            audio_source: non_empty(&self.audio.source),
            audio_player: non_empty(&self.audio.player),
        }
    }

    pub fn to_baresip_client_config(&self) -> Result<BaresipClientConfig> {
        Ok(BaresipClientConfig {
            ctrl_addr: self.ctrl_addr()?,
            registrar_host: self.sip.registrar_host.clone(),
            registrar_port: self.sip.registrar_port,
            register_username: self.sip.register_username.clone(),
            inbound_did: self.sip.inbound_did.clone(),
            reconnect_initial: Duration::from_millis(self.gateway.baresip_reconnect_initial_ms),
            reconnect_max: Duration::from_millis(self.gateway.baresip_reconnect_max_ms),
            command_timeout: Duration::from_secs(5),
        })
    }

    pub fn to_baresip_process_config(&self) -> BaresipProcessConfig {
        BaresipProcessConfig {
            bin_path: non_empty(&self.sip.baresip_bin).map(PathBuf::from),
            runtime_dir: self.sip.baresip_runtime_dir.clone(),
            restart_delay: Duration::from_secs(2),
        }
    }
}

pub fn non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_config() {
        let example = include_str!("../../../config.example.toml");
        let cfg: GatewayConfig = toml::from_str(example).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.sip.registrar_port, 5060);
        assert_eq!(cfg.cellular.backend, CellularBackendKind::Mock);
    }

    #[test]
    fn rejects_empty_username_and_zero_expires() {
        let example = include_str!("../../../config.example.toml");
        let mut cfg: GatewayConfig = toml::from_str(example).unwrap();
        cfg.sip.register_username = " ".into();
        assert!(cfg.validate().is_err());

        cfg.sip.register_username = "trunk1".into();
        cfg.sip.register_expires = 0;
        assert!(cfg.validate().is_err());
    }
}
