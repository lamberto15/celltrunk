//! Async gateway engine wiring [`SipBackend`], [`CellularBackend`], and [`GatewayFsm`].

use crate::cause::DisconnectCause;
use crate::cellular::{CellularBackend, CellularEvent};
use crate::fsm::{FsmAction, FsmInput, GatewayFsm, GatewayStatus};
use crate::sip::{SipBackend, SipCallId, SipEvent};
use crate::GatewayError;
use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tokio::time::Instant;
use tracing::{debug, info, warn};

/// Orchestrates the single-channel [`GatewayFsm`] over async SIP and cellular event streams.
pub struct GatewayEngine<S: SipBackend, C: CellularBackend> {
    sip: Arc<S>,
    cellular: Arc<C>,
    fsm: GatewayFsm,
    hangup_timeout: Duration,
    hangup_deadline: Option<Instant>,
    status_tx: watch::Sender<GatewayStatus>,
    pending_inputs: VecDeque<FsmInput>,
}

impl<S: SipBackend, C: CellularBackend> GatewayEngine<S, C> {
    pub fn new(
        sip: Arc<S>,
        cellular: Arc<C>,
        hangup_timeout: Duration,
    ) -> (Self, watch::Receiver<GatewayStatus>) {
        let fsm = GatewayFsm::new();
        let (status_tx, status_rx) = watch::channel(fsm.status());
        let engine = Self {
            sip,
            cellular,
            fsm,
            hangup_timeout,
            hangup_deadline: None,
            status_tx,
            pending_inputs: VecDeque::new(),
        };
        (engine, status_rx)
    }

    /// Run the gateway event loop until `shutdown` transitions to `true`.
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) {
        let mut sip_rx = self.sip.subscribe();
        let mut cell_rx = self.cellular.subscribe();

        info!("gateway engine started");

        loop {
            while let Some(input) = self.pending_inputs.pop_front() {
                self.dispatch_input(input).await;
            }

            if *shutdown.borrow() {
                break;
            }

            let timer_fut = async {
                match self.hangup_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!("gateway engine shutting down");
                        break;
                    }
                }
                _ = timer_fut => {
                    warn!("hangup timeout elapsed; forcing clean reset to idle");
                    self.hangup_deadline = None;
                    self.dispatch_input(FsmInput::HangupTimeout).await;
                }
                res = sip_rx.recv() => {
                    match res {
                        Ok(ev) => self.dispatch_input(FsmInput::Sip(ev)).await,
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            warn!(missed = n, "sip event receiver lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            warn!("sip event channel closed");
                            break;
                        }
                    }
                }
                res = cell_rx.recv() => {
                    match res {
                        Ok(ev) => self.dispatch_input(FsmInput::Cellular(ev)).await,
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            warn!(missed = n, "cellular event receiver lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            warn!("cellular event channel closed");
                            break;
                        }
                    }
                }
            }
        }

        // Best-effort cleanup of any active legs on shutdown.
        let _ = self.sip.hangup_all().await;
        let _ = self.cellular.hangup_all().await;
        info!("gateway engine stopped");
    }

    async fn dispatch_input(&mut self, input: FsmInput) {
        debug!(?input, state = self.fsm.state().name(), "fsm input");
        let actions = self.fsm.handle(input);
        let _ = self.status_tx.send(self.fsm.status());

        for action in actions {
            self.execute_action(action).await;
        }
    }

    async fn execute_action(&mut self, action: FsmAction) {
        debug!(?action, "fsm action");
        match action {
            FsmAction::ArmHangupTimer => {
                self.hangup_deadline = Some(Instant::now() + self.hangup_timeout);
            }
            FsmAction::CancelHangupTimer => {
                self.hangup_deadline = None;
            }
            FsmAction::SipPlaceInboundCall { caller_id } => {
                match self.sip.place_inbound_call(&caller_id).await {
                    Ok(call_id) => {
                        self.pending_inputs
                            .push_back(FsmInput::Sip(SipEvent::OutgoingCreated { call_id }));
                    }
                    Err(err) => {
                        warn!(%err, "failed to place inbound SIP INVITE");
                        self.pending_inputs.push_back(FsmInput::SipDialFailed {
                            reason: err.to_string(),
                        });
                    }
                }
            }
            FsmAction::SipAnswer { call_id } => {
                if let Err(err) = self.sip.answer(&call_id).await {
                    warn!(%call_id, %err, "failed to answer SIP call");
                }
            }
            FsmAction::SipReject { call_id, cause } => {
                if let Err(err) = self.sip.reject(&call_id, cause).await {
                    warn!(%call_id, ?cause, %err, "failed to reject SIP call");
                }
            }
            FsmAction::SipHangup { call_id, cause } => {
                if let Err(err) = self.sip.hangup(&call_id, cause).await {
                    warn!(%call_id, ?cause, %err, "failed to hang up SIP call");
                }
            }
            FsmAction::SipHangupAll => {
                if let Err(err) = self.sip.hangup_all().await {
                    warn!(%err, "failed to hang up all SIP calls");
                }
            }
            FsmAction::SipSendDtmf { call_id, digit } => {
                if let Err(err) = self.sip.send_dtmf(&call_id, digit).await {
                    warn!(%call_id, %digit, %err, "failed to send SIP DTMF");
                }
            }
            FsmAction::CellularDial { number } => match self.cellular.dial(&number).await {
                Ok(id) => {
                    self.pending_inputs
                        .push_back(FsmInput::Cellular(CellularEvent::Dialing { id }));
                }
                Err(err) => {
                    warn!(%number, %err, "cellular dial failed");
                    let cause = match err {
                        GatewayError::NotReady(_) => DisconnectCause::TemporaryFailure,
                        _ => DisconnectCause::CircuitCongestion,
                    };
                    self.pending_inputs
                        .push_back(FsmInput::CellularDialFailed { cause });
                }
            },
            FsmAction::CellularAnswer { id } => {
                if let Err(err) = self.cellular.answer(&id).await {
                    warn!(%id, %err, "cellular answer failed");
                }
            }
            FsmAction::CellularHangup { id } => {
                if let Err(err) = self.cellular.hangup(id.as_ref()).await {
                    warn!(?id, %err, "cellular hangup failed");
                }
            }
            FsmAction::CellularHangupAll => {
                if let Err(err) = self.cellular.hangup_all().await {
                    warn!(%err, "cellular hangup_all failed");
                }
            }
            FsmAction::CellularSendDtmf { digits } => {
                if let Err(err) = self.cellular.send_dtmf(&digits).await {
                    warn!(%digits, %err, "cellular send_dtmf failed");
                }
            }
        }
    }
}

/// Recorded command issued to [`InMemorySipBackend`] for unit & engine tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedSipCommand {
    PlaceInboundCall {
        caller_id: String,
        call_id: SipCallId,
    },
    Answer {
        call_id: SipCallId,
    },
    Reject {
        call_id: SipCallId,
        cause: DisconnectCause,
    },
    Hangup {
        call_id: SipCallId,
        cause: DisconnectCause,
    },
    HangupAll,
    SendDtmf {
        call_id: SipCallId,
        digit: char,
    },
}

/// Thread-safe in-memory [`SipBackend`] fake for deterministic unit testing.
pub struct InMemorySipBackend {
    tx: broadcast::Sender<SipEvent>,
    commands: Mutex<Vec<RecordedSipCommand>>,
    next_id: Mutex<u64>,
    fail_inbound_place: Mutex<bool>,
}

impl Default for InMemorySipBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemorySipBackend {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(128);
        Self {
            tx,
            commands: Mutex::new(Vec::new()),
            next_id: Mutex::new(1),
            fail_inbound_place: Mutex::new(false),
        }
    }

    pub fn emit(&self, event: SipEvent) {
        let _ = self.tx.send(event);
    }

    pub fn commands(&self) -> Vec<RecordedSipCommand> {
        self.commands.lock().unwrap().clone()
    }

    pub fn set_fail_inbound_place(&self, fail: bool) {
        *self.fail_inbound_place.lock().unwrap() = fail;
    }
}

#[async_trait]
impl SipBackend for InMemorySipBackend {
    async fn place_inbound_call(&self, caller_id: &str) -> Result<SipCallId, GatewayError> {
        if *self.fail_inbound_place.lock().unwrap() {
            return Err(GatewayError::Sip("simulated dial error".into()));
        }
        let mut seq = self.next_id.lock().unwrap();
        let call_id = SipCallId(format!("in-sip-{}", *seq));
        *seq += 1;
        self.commands
            .lock()
            .unwrap()
            .push(RecordedSipCommand::PlaceInboundCall {
                caller_id: caller_id.to_string(),
                call_id: call_id.clone(),
            });
        Ok(call_id)
    }

    async fn answer(&self, call_id: &SipCallId) -> Result<(), GatewayError> {
        self.commands
            .lock()
            .unwrap()
            .push(RecordedSipCommand::Answer {
                call_id: call_id.clone(),
            });
        Ok(())
    }

    async fn reject(
        &self,
        call_id: &SipCallId,
        cause: DisconnectCause,
    ) -> Result<(), GatewayError> {
        self.commands
            .lock()
            .unwrap()
            .push(RecordedSipCommand::Reject {
                call_id: call_id.clone(),
                cause,
            });
        Ok(())
    }

    async fn hangup(
        &self,
        call_id: &SipCallId,
        cause: DisconnectCause,
    ) -> Result<(), GatewayError> {
        self.commands
            .lock()
            .unwrap()
            .push(RecordedSipCommand::Hangup {
                call_id: call_id.clone(),
                cause,
            });
        Ok(())
    }

    async fn hangup_all(&self) -> Result<(), GatewayError> {
        self.commands
            .lock()
            .unwrap()
            .push(RecordedSipCommand::HangupAll);
        Ok(())
    }

    async fn send_dtmf(&self, call_id: &SipCallId, digit: char) -> Result<(), GatewayError> {
        self.commands
            .lock()
            .unwrap()
            .push(RecordedSipCommand::SendDtmf {
                call_id: call_id.clone(),
                digit,
            });
        Ok(())
    }

    fn subscribe(&self) -> broadcast::Receiver<SipEvent> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cellular::CellularCallId;

    struct InMemoryCellularBackend {
        tx: broadcast::Sender<CellularEvent>,
        dialed: Mutex<Vec<String>>,
        hangup_count: Mutex<usize>,
    }

    impl InMemoryCellularBackend {
        fn new() -> Self {
            let (tx, _) = broadcast::channel(128);
            Self {
                tx,
                dialed: Mutex::new(Vec::new()),
                hangup_count: Mutex::new(0),
            }
        }

        fn emit(&self, ev: CellularEvent) {
            let _ = self.tx.send(ev);
        }
    }

    #[async_trait]
    impl CellularBackend for InMemoryCellularBackend {
        async fn dial(&self, number: &str) -> Result<CellularCallId, GatewayError> {
            self.dialed.lock().unwrap().push(number.to_string());
            Ok(CellularCallId("cell-1".into()))
        }

        async fn answer(&self, _id: &CellularCallId) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn hangup(&self, _id: Option<&CellularCallId>) -> Result<(), GatewayError> {
            *self.hangup_count.lock().unwrap() += 1;
            Ok(())
        }

        async fn hangup_all(&self) -> Result<(), GatewayError> {
            *self.hangup_count.lock().unwrap() += 1;
            Ok(())
        }

        async fn send_dtmf(&self, _digits: &str) -> Result<(), GatewayError> {
            Ok(())
        }

        fn subscribe(&self) -> broadcast::Receiver<CellularEvent> {
            self.tx.subscribe()
        }
    }

    #[tokio::test]
    async fn engine_handles_outbound_and_hangup_timeout() {
        let sip = Arc::new(InMemorySipBackend::new());
        let cell = Arc::new(InMemoryCellularBackend::new());
        let (engine, mut status_rx) =
            GatewayEngine::new(sip.clone(), cell.clone(), Duration::from_millis(50));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let handle = tokio::spawn(engine.run(shutdown_rx));
        tokio::task::yield_now().await;

        sip.emit(SipEvent::IncomingInvite {
            call_id: SipCallId("sip-1".into()),
            dialed_number: "+15551234".into(),
            from_uri: "sip:proxy@registrar".into(),
        });

        status_rx
            .wait_for(|s| s.state == "outbound_dialing")
            .await
            .unwrap();
        assert_eq!(cell.dialed.lock().unwrap().as_slice(), &["+15551234"]);

        cell.emit(CellularEvent::Active {
            id: CellularCallId("cell-1".into()),
        });
        status_rx.wait_for(|s| s.state == "active").await.unwrap();

        // Trigger SIP close, never emit Cellular::Disconnected -> HangupTimeout must recover to idle
        sip.emit(SipEvent::Closed {
            call_id: SipCallId("sip-1".into()),
            reason: "Normal".into(),
        });
        status_rx.wait_for(|s| s.state == "idle").await.unwrap();

        let _ = shutdown_tx.send(true);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn engine_handles_sip_dial_failure_on_inbound() {
        let sip = Arc::new(InMemorySipBackend::new());
        sip.set_fail_inbound_place(true);
        let cell = Arc::new(InMemoryCellularBackend::new());
        let (engine, mut status_rx) =
            GatewayEngine::new(sip.clone(), cell.clone(), Duration::from_millis(50));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let handle = tokio::spawn(engine.run(shutdown_rx));
        tokio::task::yield_now().await;

        sip.emit(SipEvent::Registered {
            aor: "sip:trunk@registrar".into(),
        });
        status_rx.wait_for(|s| s.sip_registered).await.unwrap();

        cell.emit(CellularEvent::IncomingCall {
            id: CellularCallId("c-in".into()),
            caller_id: "+14155550000".into(),
        });
        status_rx
            .wait_for(|s| s.state == "hanging_up")
            .await
            .unwrap();
        status_rx.wait_for(|s| s.state == "idle").await.unwrap();
        assert!(*cell.hangup_count.lock().unwrap() >= 1);

        let _ = shutdown_tx.send(true);
        handle.await.unwrap();
    }
}
