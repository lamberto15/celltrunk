//! The backend traits, the call state machine and the engine that runs it.

pub mod cause;
pub mod cellular;
pub mod engine;
pub mod fsm;
pub mod sip;

pub use cause::DisconnectCause;
pub use cellular::{CellularBackend, CellularCallId, CellularCommand, CellularEvent};
pub use engine::{GatewayEngine, InMemorySipBackend};
pub use fsm::{CallDirection, FsmAction, FsmInput, GatewayFsm, GatewayState, GatewayStatus};
pub use sip::{SipBackend, SipCallId, SipEvent};

use thiserror::Error;

/// Errors emitted by SIP/cellular backends or the gateway engine.
#[derive(Debug, Error)]
pub enum GatewayError {
    #[error("backend not ready: {0}")]
    NotReady(String),

    #[error("unsupported backend on this platform: {0}")]
    UnsupportedBackend(String),

    #[error("invalid state or argument: {0}")]
    InvalidArgument(String),

    #[error("call not found: {0}")]
    CallNotFound(String),

    #[error("sip transport/protocol error: {0}")]
    Sip(String),

    #[error("cellular transport/protocol error: {0}")]
    Cellular(String),

    #[error("command timed out: {0}")]
    Timeout(String),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}
