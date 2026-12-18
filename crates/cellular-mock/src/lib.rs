//! A fake phone for development and tests, with no Bluetooth needed.

pub mod http;

use async_trait::async_trait;
use gateway_core::{
    CallDirection, CellularBackend, CellularCallId, CellularEvent, DisconnectCause, GatewayError,
};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tokio::sync::broadcast;
use tracing::info;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MockCallState {
    Dialing,
    Alerting,
    Incoming,
    Active,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockCall {
    pub id: CellularCallId,
    pub direction: CallDirection,
    pub remote_number: String,
    pub state: MockCallState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockSnapshot {
    pub bluetooth_connected: bool,
    pub current_call: Option<MockCall>,
    pub dtmf_sent_to_cellular: Vec<String>,
}

struct MockInner {
    bluetooth_connected: bool,
    current_call: Option<MockCall>,
    dtmf_sent_to_cellular: Vec<String>,
    next_seq: u64,
}

/// A fake phone, driven by method calls or the HTTP control API.
pub struct MockCellularBackend {
    inner: Mutex<MockInner>,
    events_tx: broadcast::Sender<CellularEvent>,
}

impl Default for MockCellularBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockCellularBackend {
    pub fn new() -> Self {
        let (events_tx, _) = broadcast::channel(128);
        Self {
            inner: Mutex::new(MockInner {
                bluetooth_connected: true,
                current_call: None,
                dtmf_sent_to_cellular: Vec::new(),
                next_seq: 1,
            }),
            events_tx,
        }
    }

    pub fn snapshot(&self) -> MockSnapshot {
        let guard = self.inner.lock().unwrap();
        MockSnapshot {
            bluetooth_connected: guard.bluetooth_connected,
            current_call: guard.current_call.clone(),
            dtmf_sent_to_cellular: guard.dtmf_sent_to_cellular.clone(),
        }
    }

    /// Simulate an incoming GSM call arriving on the phone.
    pub fn trigger_inbound(&self, caller_id: String) -> Result<CellularCallId, String> {
        let mut guard = self.inner.lock().unwrap();
        if !guard.bluetooth_connected {
            return Err("bluetooth mock is disconnected".into());
        }
        if guard.current_call.is_some() {
            return Err("a mock cellular call is already active".into());
        }
        let id = CellularCallId(format!("mock-cell-{}", guard.next_seq));
        guard.next_seq += 1;
        guard.current_call = Some(MockCall {
            id: id.clone(),
            direction: CallDirection::Inbound,
            remote_number: caller_id.clone(),
            state: MockCallState::Incoming,
        });
        drop(guard);

        info!(%id, %caller_id, "mock cellular inbound call");
        let _ = self.events_tx.send(CellularEvent::IncomingCall {
            id: id.clone(),
            caller_id,
        });
        Ok(id)
    }

    /// Simulate remote carrier alerting (`180 Ringing` equivalent) on an outbound call.
    pub fn trigger_ringing(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap();
        let Some(call) = guard.current_call.as_mut() else {
            return Err("no active mock call".into());
        };
        if call.direction != CallDirection::Outbound || call.state != MockCallState::Dialing {
            return Err(format!("cannot ring call in state {:?}", call.state));
        }
        call.state = MockCallState::Alerting;
        let id = call.id.clone();
        drop(guard);

        let _ = self.events_tx.send(CellularEvent::Alerting { id });
        Ok(())
    }

    /// Simulate the remote GSM party answering an outbound call.
    pub fn trigger_answer(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap();
        let Some(call) = guard.current_call.as_mut() else {
            return Err("no active mock call".into());
        };
        if call.direction != CallDirection::Outbound {
            return Err("only outbound mock calls can be answered via /mock/answer".into());
        }
        if !matches!(call.state, MockCallState::Dialing | MockCallState::Alerting) {
            return Err(format!("cannot answer call in state {:?}", call.state));
        }
        call.state = MockCallState::Active;
        let id = call.id.clone();
        drop(guard);

        let _ = self.events_tx.send(CellularEvent::Active { id });
        let _ = self.events_tx.send(CellularEvent::AudioReady);
        Ok(())
    }

    /// Simulate the remote GSM party rejecting an unanswered outbound call.
    pub fn trigger_reject(&self, cause: DisconnectCause) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap();
        let Some(call) = guard.current_call.take() else {
            return Err("no active mock call".into());
        };
        if matches!(call.state, MockCallState::Active) {
            guard.current_call = Some(call);
            return Err("cannot reject an already active call; use /mock/hangup".into());
        }
        drop(guard);

        let _ = self
            .events_tx
            .send(CellularEvent::Disconnected { id: call.id, cause });
        Ok(())
    }

    /// Simulate the remote GSM party hanging up the current call.
    pub fn trigger_hangup(&self, cause: DisconnectCause) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap();
        let Some(call) = guard.current_call.take() else {
            return Err("no active mock call".into());
        };
        drop(guard);

        let _ = self
            .events_tx
            .send(CellularEvent::Disconnected { id: call.id, cause });
        Ok(())
    }

    /// Simulate DTMF digits arriving from the cellular network.
    pub fn trigger_dtmf(&self, digits: &str) -> Result<(), String> {
        let guard = self.inner.lock().unwrap();
        let Some(call) = guard.current_call.as_ref() else {
            return Err("no active mock call".into());
        };
        if call.state != MockCallState::Active {
            return Err("mock call is not active".into());
        }
        drop(guard);

        for digit in digits.chars() {
            let _ = self.events_tx.send(CellularEvent::DtmfReceived { digit });
        }
        Ok(())
    }

    /// Simulate Bluetooth HFP link drop mid-call or while idle.
    pub fn trigger_bt_disconnect(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap();
        guard.bluetooth_connected = false;
        guard.current_call = None;
        drop(guard);

        let _ = self.events_tx.send(CellularEvent::BackendLost {
            reason: "mock bluetooth HFP disconnected".into(),
        });
        Ok(())
    }

    /// Simulate Bluetooth HFP link reconnecting.
    pub fn trigger_bt_reconnect(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap();
        guard.bluetooth_connected = true;
        drop(guard);

        let _ = self.events_tx.send(CellularEvent::BackendReady);
        Ok(())
    }
}

#[async_trait]
impl CellularBackend for MockCellularBackend {
    async fn dial(&self, number: &str) -> Result<CellularCallId, GatewayError> {
        let mut guard = self.inner.lock().unwrap();
        if !guard.bluetooth_connected {
            return Err(GatewayError::NotReady("mock bluetooth disconnected".into()));
        }
        if guard.current_call.is_some() {
            return Err(GatewayError::InvalidArgument(
                "mock cellular already has a call".into(),
            ));
        }
        let id = CellularCallId(format!("mock-cell-{}", guard.next_seq));
        guard.next_seq += 1;
        guard.current_call = Some(MockCall {
            id: id.clone(),
            direction: CallDirection::Outbound,
            remote_number: number.to_string(),
            state: MockCallState::Dialing,
        });
        drop(guard);

        info!(%id, %number, "mock cellular dialing");
        let _ = self
            .events_tx
            .send(CellularEvent::Dialing { id: id.clone() });
        Ok(id)
    }

    async fn answer(&self, id: &CellularCallId) -> Result<(), GatewayError> {
        let mut guard = self.inner.lock().unwrap();
        let Some(call) = guard.current_call.as_mut() else {
            return Err(GatewayError::CallNotFound(id.0.clone()));
        };
        if &call.id != id {
            return Err(GatewayError::CallNotFound(id.0.clone()));
        }
        call.state = MockCallState::Active;
        drop(guard);

        let _ = self
            .events_tx
            .send(CellularEvent::Active { id: id.clone() });
        let _ = self.events_tx.send(CellularEvent::AudioReady);
        Ok(())
    }

    async fn hangup(&self, id: Option<&CellularCallId>) -> Result<(), GatewayError> {
        let mut guard = self.inner.lock().unwrap();
        let should_clear = match (&guard.current_call, id) {
            (Some(call), Some(target)) => &call.id == target,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if !should_clear {
            return Ok(());
        }
        let call = guard.current_call.take().unwrap();
        drop(guard);

        let _ = self.events_tx.send(CellularEvent::Disconnected {
            id: call.id,
            cause: DisconnectCause::NormalClearing,
        });
        Ok(())
    }

    async fn hangup_all(&self) -> Result<(), GatewayError> {
        let mut guard = self.inner.lock().unwrap();
        let call = guard.current_call.take();
        drop(guard);

        if let Some(c) = call {
            let _ = self.events_tx.send(CellularEvent::Disconnected {
                id: c.id,
                cause: DisconnectCause::NormalClearing,
            });
        }
        Ok(())
    }

    async fn send_dtmf(&self, digits: &str) -> Result<(), GatewayError> {
        let mut guard = self.inner.lock().unwrap();
        if guard.current_call.is_none() {
            return Err(GatewayError::CallNotFound("no active mock call".into()));
        }
        guard.dtmf_sent_to_cellular.push(digits.to_string());
        Ok(())
    }

    fn subscribe(&self) -> broadcast::Receiver<CellularEvent> {
        self.events_tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mock_outbound_and_inbound_flows() {
        let mock = MockCellularBackend::new();
        let mut rx = mock.subscribe();

        let id = mock.dial("+15551234").await.unwrap();
        assert_eq!(
            rx.recv().await.unwrap(),
            CellularEvent::Dialing { id: id.clone() }
        );

        mock.trigger_ringing().unwrap();
        assert_eq!(
            rx.recv().await.unwrap(),
            CellularEvent::Alerting { id: id.clone() }
        );

        mock.trigger_answer().unwrap();
        assert_eq!(
            rx.recv().await.unwrap(),
            CellularEvent::Active { id: id.clone() }
        );
        assert_eq!(rx.recv().await.unwrap(), CellularEvent::AudioReady);

        mock.send_dtmf("9").await.unwrap();
        assert_eq!(mock.snapshot().dtmf_sent_to_cellular, vec!["9"]);

        mock.hangup(Some(&id)).await.unwrap();
        assert_eq!(
            rx.recv().await.unwrap(),
            CellularEvent::Disconnected {
                id,
                cause: DisconnectCause::NormalClearing
            }
        );

        let in_id = mock.trigger_inbound("+14155550000".into()).unwrap();
        assert_eq!(
            rx.recv().await.unwrap(),
            CellularEvent::IncomingCall {
                id: in_id.clone(),
                caller_id: "+14155550000".into()
            }
        );
        mock.answer(&in_id).await.unwrap();
        assert_eq!(
            rx.recv().await.unwrap(),
            CellularEvent::Active { id: in_id }
        );
    }
}
