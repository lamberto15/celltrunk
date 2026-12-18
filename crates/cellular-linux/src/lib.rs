//! Linux Bluetooth HFP cellular backends (`org.pipewire.Telephony` and `org.ofono`) via `zbus`.

#[cfg(target_os = "linux")]
pub mod ofono;
#[cfg(target_os = "linux")]
pub mod pipewire;

#[cfg(target_os = "linux")]
pub use ofono::OfonoCellularBackend;
#[cfg(target_os = "linux")]
pub use pipewire::PipeWireCellularBackend;

/// Configuration for the PipeWire 1.4+ native HFP telephony backend (`org.pipewire.Telephony`).
#[derive(Debug, Clone, Default)]
pub struct PipeWireConfig {
    /// Optional Bluetooth MAC address filter (e.g. `AA:BB:CC:DD:EE:FF`).
    pub bluetooth_address: Option<String>,
}

/// Configuration for the oFono fallback backend (`org.ofono`).
#[derive(Debug, Clone, Default)]
pub struct OfonoConfig {
    /// Optional explicit modem D-Bus path (e.g. `/hfp/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF`).
    pub modem_path: Option<String>,
    /// Optional Bluetooth MAC address filter used when `modem_path` is empty.
    pub bluetooth_address: Option<String>,
}

#[cfg(not(target_os = "linux"))]
mod non_linux_stubs {
    use super::{OfonoConfig, PipeWireConfig};
    use async_trait::async_trait;
    use gateway_core::{CellularBackend, CellularCallId, CellularEvent, GatewayError};
    use tokio::sync::broadcast;

    pub struct PipeWireCellularBackend;
    pub struct OfonoCellularBackend;

    impl PipeWireCellularBackend {
        pub async fn connect(_cfg: PipeWireConfig) -> Result<Self, GatewayError> {
            Err(GatewayError::UnsupportedBackend(
                "pipewire cellular backend requires Linux (zbus / BlueZ / PipeWire 1.4+)".into(),
            ))
        }
    }

    impl OfonoCellularBackend {
        pub async fn connect(_cfg: OfonoConfig) -> Result<Self, GatewayError> {
            Err(GatewayError::UnsupportedBackend(
                "ofono cellular backend requires Linux (zbus / BlueZ / oFono)".into(),
            ))
        }
    }

    #[async_trait]
    impl CellularBackend for PipeWireCellularBackend {
        async fn dial(&self, _number: &str) -> Result<CellularCallId, GatewayError> {
            unreachable!()
        }
        async fn answer(&self, _id: &CellularCallId) -> Result<(), GatewayError> {
            unreachable!()
        }
        async fn hangup(&self, _id: Option<&CellularCallId>) -> Result<(), GatewayError> {
            unreachable!()
        }
        async fn hangup_all(&self) -> Result<(), GatewayError> {
            unreachable!()
        }
        async fn send_dtmf(&self, _digits: &str) -> Result<(), GatewayError> {
            unreachable!()
        }
        fn subscribe(&self) -> broadcast::Receiver<CellularEvent> {
            unreachable!()
        }
    }

    #[async_trait]
    impl CellularBackend for OfonoCellularBackend {
        async fn dial(&self, _number: &str) -> Result<CellularCallId, GatewayError> {
            unreachable!()
        }
        async fn answer(&self, _id: &CellularCallId) -> Result<(), GatewayError> {
            unreachable!()
        }
        async fn hangup(&self, _id: Option<&CellularCallId>) -> Result<(), GatewayError> {
            unreachable!()
        }
        async fn hangup_all(&self) -> Result<(), GatewayError> {
            unreachable!()
        }
        async fn send_dtmf(&self, _digits: &str) -> Result<(), GatewayError> {
            unreachable!()
        }
        fn subscribe(&self) -> broadcast::Receiver<CellularEvent> {
            unreachable!()
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub use non_linux_stubs::{OfonoCellularBackend, PipeWireCellularBackend};
