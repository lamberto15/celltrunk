//! SIP backend abstraction (`baresip` `ctrl_tcp` implementation + in-memory test fake).

use crate::cause::DisconnectCause;
use crate::GatewayError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::fmt;
use tokio::sync::broadcast;

/// Opaque SIP call identifier (`baresip` `id` field).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SipCallId(pub String);

impl fmt::Display for SipCallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Typed events emitted by a [`SipBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SipEvent {
    Registered {
        aor: String,
    },
    RegisterFailed {
        aor: String,
        reason: String,
    },
    IncomingInvite {
        call_id: SipCallId,
        dialed_number: String,
        from_uri: String,
    },
    OutgoingCreated {
        call_id: SipCallId,
    },
    Ringing {
        call_id: SipCallId,
    },
    Established {
        call_id: SipCallId,
    },
    Closed {
        call_id: SipCallId,
        reason: String,
    },
    DtmfReceived {
        call_id: SipCallId,
        digit: char,
    },
    Disconnected {
        reason: String,
    },
    Reconnected,
}

/// SIP user-agent control interface implemented by `BaresipClient` and in-memory test fakes.
#[async_trait]
pub trait SipBackend: Send + Sync {
    /// Place an outbound SIP INVITE to the SIP server for an inbound cellular call.
    ///
    /// Must originate from the same registered UDP socket, with `caller_id` in `From`
    /// and the configured inbound DID in the Request-URI.
    async fn place_inbound_call(&self, caller_id: &str) -> Result<SipCallId, GatewayError>;

    /// Accept an incoming SIP `INVITE` with `200 OK`.
    async fn answer(&self, call_id: &SipCallId) -> Result<(), GatewayError>;

    /// Reject an unanswered incoming SIP `INVITE` with the status mapped from `cause`.
    async fn reject(&self, call_id: &SipCallId, cause: DisconnectCause)
        -> Result<(), GatewayError>;

    /// Terminate an active or outgoing SIP call (`BYE` or `CANCEL`).
    async fn hangup(&self, call_id: &SipCallId, cause: DisconnectCause)
        -> Result<(), GatewayError>;

    /// Terminate all SIP calls on the user agent (recovery / timeout fallback).
    async fn hangup_all(&self) -> Result<(), GatewayError>;

    /// Transmit an RFC 2833 DTMF digit on an active SIP call.
    async fn send_dtmf(&self, call_id: &SipCallId, digit: char) -> Result<(), GatewayError>;

    /// Subscribe to SIP events.
    fn subscribe(&self) -> broadcast::Receiver<SipEvent>;
}
