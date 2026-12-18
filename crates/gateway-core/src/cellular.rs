//! Cellular backend abstraction (Bluetooth HFP / oFono / HTTP mock).

use crate::cause::DisconnectCause;
use crate::GatewayError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::fmt;
use tokio::sync::broadcast;

/// Opaque identifier of a call on the cellular backend (e.g. D-Bus object path or mock ID).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CellularCallId(pub String);

impl fmt::Display for CellularCallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Typed events emitted by a [`CellularBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellularEvent {
    IncomingCall {
        id: CellularCallId,
        caller_id: String,
    },
    Dialing {
        id: CellularCallId,
    },
    Alerting {
        id: CellularCallId,
    },
    Active {
        id: CellularCallId,
    },
    Disconnected {
        id: CellularCallId,
        cause: DisconnectCause,
    },
    AudioReady,
    DtmfReceived {
        digit: char,
    },
    BackendLost {
        reason: String,
    },
    BackendReady,
}

/// Commands accepted by a [`CellularBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellularCommand {
    Dial { number: String },
    Answer { id: CellularCallId },
    Hangup { id: Option<CellularCallId> },
    HangupAll,
    SendDtmf { digits: String },
}

/// Single-channel cellular control interface implemented by `mock`, `pipewire`, and `ofono`.
#[async_trait]
pub trait CellularBackend: Send + Sync {
    /// Dial an outbound cellular call to `number`.
    async fn dial(&self, number: &str) -> Result<CellularCallId, GatewayError>;

    /// Answer an incoming cellular call.
    async fn answer(&self, id: &CellularCallId) -> Result<(), GatewayError>;

    /// Hang up a specific cellular call, or the current active call when `id` is `None`.
    async fn hangup(&self, id: Option<&CellularCallId>) -> Result<(), GatewayError>;

    /// Hang up any active/ringing/dialing calls on the phone.
    async fn hangup_all(&self) -> Result<(), GatewayError>;

    /// Send DTMF digits over the cellular voice call.
    async fn send_dtmf(&self, digits: &str) -> Result<(), GatewayError>;

    /// Subscribe to cellular backend events.
    fn subscribe(&self) -> broadcast::Receiver<CellularEvent>;
}
