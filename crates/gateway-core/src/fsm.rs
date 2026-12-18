//! The call state machine for the single line.
//!
//! It does no I/O: it takes an event and returns the actions to run. That keeps the
//! awkward races (a CANCEL while the phone answers, glare, both sides hanging up at
//! once, baresip restarting, Bluetooth dropping mid-call) testable as plain unit tests.

use crate::cause::DisconnectCause;
use crate::cellular::{CellularCallId, CellularEvent};
use crate::sip::{SipCallId, SipEvent};
use serde::{Deserialize, Serialize};

/// Direction of an active call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallDirection {
    /// SIP -> Cellular (the SIP server sent an INVITE).
    Outbound,
    /// Cellular -> SIP (GSM phone rang, gateway sent an INVITE to the SIP server).
    Inbound,
}

/// Where the single line is in a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayState {
    Idle,
    OutboundDialing {
        sip_call_id: SipCallId,
        dialed_number: String,
        cell_call_id: Option<CellularCallId>,
    },
    OutboundAlerting {
        sip_call_id: SipCallId,
        dialed_number: String,
        cell_call_id: Option<CellularCallId>,
    },
    InboundRinging {
        cell_call_id: CellularCallId,
        caller_id: String,
        sip_call_id: Option<SipCallId>,
        sip_dial_pending: bool,
    },
    Active {
        direction: CallDirection,
        sip_call_id: SipCallId,
        cell_call_id: Option<CellularCallId>,
        remote_number: String,
        audio_ready: bool,
    },
    HangingUp {
        sip_call_id: Option<SipCallId>,
        cell_call_id: Option<CellularCallId>,
        cause: DisconnectCause,
        sip_done: bool,
        cell_done: bool,
    },
}

impl GatewayState {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::OutboundDialing { .. } => "outbound_dialing",
            Self::OutboundAlerting { .. } => "outbound_alerting",
            Self::InboundRinging { .. } => "inbound_ringing",
            Self::Active { .. } => "active",
            Self::HangingUp { .. } => "hanging_up",
        }
    }
}

/// Serializable status snapshot exposed via `GET /status` and watch channels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayStatus {
    pub state: String,
    pub sip_connected: bool,
    pub sip_registered: bool,
    pub cellular_ready: bool,
    pub direction: Option<CallDirection>,
    pub sip_call_id: Option<String>,
    pub cellular_call_id: Option<String>,
    pub remote_number: Option<String>,
    pub audio_ready: bool,
}

/// Inputs consumed by [`GatewayFsm::handle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsmInput {
    Sip(SipEvent),
    Cellular(CellularEvent),
    SipDialFailed { reason: String },
    CellularDialFailed { cause: DisconnectCause },
    HangupTimeout,
}

/// Side-effect commands emitted by [`GatewayFsm::handle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsmAction {
    SipPlaceInboundCall {
        caller_id: String,
    },
    SipAnswer {
        call_id: SipCallId,
    },
    SipReject {
        call_id: SipCallId,
        cause: DisconnectCause,
    },
    SipHangup {
        call_id: SipCallId,
        cause: DisconnectCause,
    },
    SipHangupAll,
    SipSendDtmf {
        call_id: SipCallId,
        digit: char,
    },
    CellularDial {
        number: String,
    },
    CellularAnswer {
        id: CellularCallId,
    },
    CellularHangup {
        id: Option<CellularCallId>,
    },
    CellularHangupAll,
    CellularSendDtmf {
        digits: String,
    },
    ArmHangupTimer,
    CancelHangupTimer,
}

/// The state machine. See the module docs.
#[derive(Debug, Clone)]
pub struct GatewayFsm {
    state: GatewayState,
    sip_connected: bool,
    sip_registered: bool,
    cellular_ready: bool,
}

impl Default for GatewayFsm {
    fn default() -> Self {
        Self::new()
    }
}

impl GatewayFsm {
    pub fn new() -> Self {
        Self {
            state: GatewayState::Idle,
            sip_connected: false,
            sip_registered: false,
            cellular_ready: true,
        }
    }

    pub fn state(&self) -> &GatewayState {
        &self.state
    }

    pub fn status(&self) -> GatewayStatus {
        let (direction, sip_call_id, cellular_call_id, remote_number, audio_ready) =
            match &self.state {
                GatewayState::Idle => (None, None, None, None, false),
                GatewayState::OutboundDialing {
                    sip_call_id,
                    dialed_number,
                    cell_call_id,
                }
                | GatewayState::OutboundAlerting {
                    sip_call_id,
                    dialed_number,
                    cell_call_id,
                } => (
                    Some(CallDirection::Outbound),
                    Some(sip_call_id.0.clone()),
                    cell_call_id.as_ref().map(|c| c.0.clone()),
                    Some(dialed_number.clone()),
                    false,
                ),
                GatewayState::InboundRinging {
                    cell_call_id,
                    caller_id,
                    sip_call_id,
                    ..
                } => (
                    Some(CallDirection::Inbound),
                    sip_call_id.as_ref().map(|s| s.0.clone()),
                    Some(cell_call_id.0.clone()),
                    Some(caller_id.clone()),
                    false,
                ),
                GatewayState::Active {
                    direction,
                    sip_call_id,
                    cell_call_id,
                    remote_number,
                    audio_ready,
                } => (
                    Some(*direction),
                    Some(sip_call_id.0.clone()),
                    cell_call_id.as_ref().map(|c| c.0.clone()),
                    Some(remote_number.clone()),
                    *audio_ready,
                ),
                GatewayState::HangingUp {
                    sip_call_id,
                    cell_call_id,
                    ..
                } => (
                    None,
                    sip_call_id.as_ref().map(|s| s.0.clone()),
                    cell_call_id.as_ref().map(|c| c.0.clone()),
                    None,
                    false,
                ),
            };

        GatewayStatus {
            state: self.state.name().to_string(),
            sip_connected: self.sip_connected,
            sip_registered: self.sip_registered,
            cellular_ready: self.cellular_ready,
            direction,
            sip_call_id,
            cellular_call_id,
            remote_number,
            audio_ready,
        }
    }

    /// Process one input event and return the ordered list of actions to execute.
    pub fn handle(&mut self, input: FsmInput) -> Vec<FsmAction> {
        let mut actions = Vec::new();

        match input {
            // --- Global connection/registration status ---
            FsmInput::Sip(SipEvent::Registered { .. }) => {
                self.sip_connected = true;
                self.sip_registered = true;
            }
            FsmInput::Sip(SipEvent::RegisterFailed { .. }) => {
                self.sip_connected = true;
                self.sip_registered = false;
            }
            FsmInput::Sip(SipEvent::Reconnected) => {
                self.sip_connected = true;
                if let GatewayState::HangingUp {
                    sip_done,
                    cell_done,
                    ..
                } = &mut self.state
                {
                    *sip_done = true;
                    if *cell_done {
                        self.state = GatewayState::Idle;
                        actions.push(FsmAction::CancelHangupTimer);
                    }
                }
            }
            FsmInput::Sip(SipEvent::Disconnected { .. }) => {
                self.sip_connected = false;
                self.sip_registered = false;
                self.on_sip_transport_lost(&mut actions);
            }
            FsmInput::Cellular(CellularEvent::BackendReady) => {
                self.cellular_ready = true;
            }
            FsmInput::Cellular(CellularEvent::BackendLost { .. }) => {
                self.cellular_ready = false;
                self.on_cellular_backend_lost(&mut actions);
            }

            // --- SIP call events ---
            FsmInput::Sip(SipEvent::IncomingInvite {
                call_id,
                dialed_number,
                from_uri: _,
            }) => match &self.state {
                GatewayState::Idle => {
                    if !self.cellular_ready {
                        actions.push(FsmAction::SipReject {
                            call_id,
                            cause: DisconnectCause::TemporaryFailure,
                        });
                    } else if dialed_number.is_empty() {
                        actions.push(FsmAction::SipReject {
                            call_id,
                            cause: DisconnectCause::Unspecified,
                        });
                    } else {
                        self.state = GatewayState::OutboundDialing {
                            sip_call_id: call_id,
                            dialed_number: dialed_number.clone(),
                            cell_call_id: None,
                        };
                        actions.push(FsmAction::CellularDial {
                            number: dialed_number,
                        });
                    }
                }
                // Single-channel guarantee: any concurrent outbound INVITE gets 486 Busy Here.
                GatewayState::OutboundDialing { .. }
                | GatewayState::OutboundAlerting { .. }
                | GatewayState::InboundRinging { .. }
                | GatewayState::Active { .. }
                | GatewayState::HangingUp { .. } => {
                    actions.push(FsmAction::SipReject {
                        call_id,
                        cause: DisconnectCause::UserBusy,
                    });
                }
            },

            FsmInput::Sip(SipEvent::OutgoingCreated { call_id }) => match &mut self.state {
                GatewayState::InboundRinging {
                    sip_call_id,
                    sip_dial_pending,
                    ..
                } => {
                    *sip_call_id = Some(call_id);
                    *sip_dial_pending = false;
                }
                GatewayState::HangingUp {
                    sip_call_id,
                    cause,
                    sip_done,
                    ..
                } if !*sip_done => {
                    // Cellular caller hung up while SIP INVITE was in-flight.
                    *sip_call_id = Some(call_id.clone());
                    actions.push(FsmAction::SipHangup {
                        call_id,
                        cause: *cause,
                    });
                }
                _ => {}
            },

            FsmInput::Sip(SipEvent::Ringing { .. }) => {
                // Informational on outbound SIP leg; state stays InboundRinging until 200 OK.
            }

            FsmInput::Sip(SipEvent::Established { call_id }) => {
                let state = std::mem::replace(&mut self.state, GatewayState::Idle);
                match state {
                    GatewayState::InboundRinging {
                        cell_call_id,
                        caller_id,
                        ..
                    } => {
                        self.state = GatewayState::Active {
                            direction: CallDirection::Inbound,
                            sip_call_id: call_id,
                            cell_call_id: Some(cell_call_id.clone()),
                            remote_number: caller_id,
                            audio_ready: false,
                        };
                        actions.push(FsmAction::CellularAnswer { id: cell_call_id });
                    }
                    GatewayState::HangingUp {
                        cause,
                        cell_call_id,
                        cell_done,
                        ..
                    } => {
                        // SIP answered right as cellular disconnected.
                        self.state = GatewayState::HangingUp {
                            sip_call_id: Some(call_id.clone()),
                            cell_call_id,
                            cause,
                            sip_done: false,
                            cell_done,
                        };
                        actions.push(FsmAction::SipHangup { call_id, cause });
                    }
                    other => {
                        self.state = other;
                    }
                }
            }

            FsmInput::Sip(SipEvent::Closed { call_id, reason }) => {
                let cause = DisconnectCause::from_str_lossy(&reason);
                let state = std::mem::replace(&mut self.state, GatewayState::Idle);
                match state {
                    other @ (GatewayState::OutboundDialing { .. }
                    | GatewayState::OutboundAlerting { .. }) => {
                        let (sip_call_id, cell_call_id) = match &other {
                            GatewayState::OutboundDialing {
                                sip_call_id,
                                cell_call_id,
                                ..
                            }
                            | GatewayState::OutboundAlerting {
                                sip_call_id,
                                cell_call_id,
                                ..
                            } => (sip_call_id.clone(), cell_call_id.clone()),
                            _ => unreachable!(),
                        };
                        if call_id == sip_call_id {
                            self.state = GatewayState::HangingUp {
                                sip_call_id: Some(sip_call_id),
                                cell_call_id: cell_call_id.clone(),
                                cause,
                                sip_done: true,
                                cell_done: false,
                            };
                            actions.push(FsmAction::CellularHangup { id: cell_call_id });
                            actions.push(FsmAction::ArmHangupTimer);
                        } else {
                            // Closed event belonged to a rejected concurrent INVITE.
                            self.state = other;
                        }
                    }
                    GatewayState::InboundRinging {
                        cell_call_id,
                        caller_id,
                        sip_call_id,
                        sip_dial_pending,
                    } => {
                        let matches =
                            sip_call_id.as_ref() == Some(&call_id) || sip_call_id.is_none();
                        if matches {
                            self.state = GatewayState::HangingUp {
                                sip_call_id: Some(call_id),
                                cell_call_id: Some(cell_call_id.clone()),
                                cause,
                                sip_done: true,
                                cell_done: false,
                            };
                            actions.push(FsmAction::CellularHangup {
                                id: Some(cell_call_id),
                            });
                            actions.push(FsmAction::ArmHangupTimer);
                        } else {
                            self.state = GatewayState::InboundRinging {
                                cell_call_id,
                                caller_id,
                                sip_call_id,
                                sip_dial_pending,
                            };
                        }
                    }
                    GatewayState::Active {
                        direction,
                        sip_call_id,
                        cell_call_id,
                        remote_number,
                        audio_ready,
                    } => {
                        if call_id == sip_call_id {
                            self.state = GatewayState::HangingUp {
                                sip_call_id: Some(sip_call_id),
                                cell_call_id: cell_call_id.clone(),
                                cause,
                                sip_done: true,
                                cell_done: false,
                            };
                            actions.push(FsmAction::CellularHangup { id: cell_call_id });
                            actions.push(FsmAction::ArmHangupTimer);
                        } else {
                            self.state = GatewayState::Active {
                                direction,
                                sip_call_id,
                                cell_call_id,
                                remote_number,
                                audio_ready,
                            };
                        }
                    }
                    GatewayState::HangingUp {
                        sip_call_id,
                        cell_call_id,
                        cause: existing_cause,
                        sip_done,
                        cell_done,
                    } => {
                        let matches =
                            sip_call_id.as_ref() == Some(&call_id) || sip_call_id.is_none();
                        let new_sip_done = sip_done || matches;
                        if new_sip_done && cell_done {
                            self.state = GatewayState::Idle;
                            actions.push(FsmAction::CancelHangupTimer);
                        } else {
                            self.state = GatewayState::HangingUp {
                                sip_call_id,
                                cell_call_id,
                                cause: existing_cause,
                                sip_done: new_sip_done,
                                cell_done,
                            };
                        }
                    }
                    GatewayState::Idle => {}
                }
            }

            FsmInput::Sip(SipEvent::DtmfReceived { call_id, digit }) => {
                if let GatewayState::Active { sip_call_id, .. } = &self.state {
                    if *sip_call_id == call_id {
                        actions.push(FsmAction::CellularSendDtmf {
                            digits: digit.to_string(),
                        });
                    }
                }
            }

            FsmInput::SipDialFailed { reason: _ } => {
                let state = std::mem::replace(&mut self.state, GatewayState::Idle);
                match state {
                    GatewayState::InboundRinging { cell_call_id, .. } => {
                        self.state = GatewayState::HangingUp {
                            sip_call_id: None,
                            cell_call_id: Some(cell_call_id.clone()),
                            cause: DisconnectCause::TemporaryFailure,
                            sip_done: true,
                            cell_done: false,
                        };
                        actions.push(FsmAction::CellularHangup {
                            id: Some(cell_call_id),
                        });
                        actions.push(FsmAction::ArmHangupTimer);
                    }
                    GatewayState::HangingUp {
                        sip_call_id,
                        cell_call_id,
                        cause,
                        cell_done,
                        ..
                    } => {
                        if cell_done {
                            self.state = GatewayState::Idle;
                            actions.push(FsmAction::CancelHangupTimer);
                        } else {
                            self.state = GatewayState::HangingUp {
                                sip_call_id,
                                cell_call_id,
                                cause,
                                sip_done: true,
                                cell_done,
                            };
                        }
                    }
                    other => {
                        self.state = other;
                    }
                }
            }

            // --- Cellular events ---
            FsmInput::Cellular(CellularEvent::IncomingCall { id, caller_id }) => {
                match &self.state {
                    GatewayState::Idle => {
                        if !self.sip_connected {
                            actions.push(FsmAction::CellularHangup { id: Some(id) });
                        } else {
                            self.state = GatewayState::InboundRinging {
                                cell_call_id: id,
                                caller_id: caller_id.clone(),
                                sip_call_id: None,
                                sip_dial_pending: true,
                            };
                            actions.push(FsmAction::SipPlaceInboundCall { caller_id });
                        }
                    }
                    GatewayState::InboundRinging { cell_call_id, .. } if *cell_call_id == id => {
                        // Duplicate notification for the same ringing call: ignore.
                    }
                    // Glare or call waiting while single channel is busy: reject new cellular call.
                    GatewayState::OutboundDialing { .. }
                    | GatewayState::OutboundAlerting { .. }
                    | GatewayState::InboundRinging { .. }
                    | GatewayState::Active { .. }
                    | GatewayState::HangingUp { .. } => {
                        actions.push(FsmAction::CellularHangup { id: Some(id) });
                    }
                }
            }

            FsmInput::Cellular(CellularEvent::Dialing { id }) => {
                if let GatewayState::OutboundDialing { cell_call_id, .. } = &mut self.state {
                    if cell_call_id.is_none() {
                        *cell_call_id = Some(id);
                    }
                }
            }

            FsmInput::Cellular(CellularEvent::Alerting { id }) => {
                let state = std::mem::replace(&mut self.state, GatewayState::Idle);
                match state {
                    GatewayState::OutboundDialing {
                        sip_call_id,
                        dialed_number,
                        ..
                    } => {
                        self.state = GatewayState::OutboundAlerting {
                            sip_call_id,
                            dialed_number,
                            cell_call_id: Some(id),
                        };
                    }
                    other => {
                        self.state = other;
                    }
                }
            }

            FsmInput::Cellular(CellularEvent::Active { id }) => {
                let state = std::mem::replace(&mut self.state, GatewayState::Idle);
                match state {
                    GatewayState::OutboundDialing {
                        sip_call_id,
                        dialed_number,
                        ..
                    }
                    | GatewayState::OutboundAlerting {
                        sip_call_id,
                        dialed_number,
                        ..
                    } => {
                        self.state = GatewayState::Active {
                            direction: CallDirection::Outbound,
                            sip_call_id: sip_call_id.clone(),
                            cell_call_id: Some(id),
                            remote_number: dialed_number,
                            audio_ready: false,
                        };
                        actions.push(FsmAction::SipAnswer {
                            call_id: sip_call_id,
                        });
                    }
                    GatewayState::HangingUp {
                        sip_call_id,
                        cause,
                        sip_done,
                        cell_done,
                        ..
                    } if !cell_done => {
                        // Race condition: SIP CANCEL arrived right as the cellular party answered.
                        self.state = GatewayState::HangingUp {
                            sip_call_id,
                            cell_call_id: Some(id.clone()),
                            cause,
                            sip_done,
                            cell_done: false,
                        };
                        actions.push(FsmAction::CellularHangup { id: Some(id) });
                    }
                    other => {
                        self.state = other;
                    }
                }
            }

            FsmInput::Cellular(CellularEvent::AudioReady) => {
                if let GatewayState::Active { audio_ready, .. } = &mut self.state {
                    *audio_ready = true;
                }
            }

            FsmInput::Cellular(CellularEvent::DtmfReceived { digit }) => {
                if let GatewayState::Active { sip_call_id, .. } = &self.state {
                    actions.push(FsmAction::SipSendDtmf {
                        call_id: sip_call_id.clone(),
                        digit,
                    });
                }
            }

            FsmInput::Cellular(CellularEvent::Disconnected { id, cause }) => {
                let state = std::mem::replace(&mut self.state, GatewayState::Idle);
                match state {
                    other @ (GatewayState::OutboundDialing { .. }
                    | GatewayState::OutboundAlerting { .. }) => {
                        let (sip_call_id, cell_call_id) = match &other {
                            GatewayState::OutboundDialing {
                                sip_call_id,
                                cell_call_id,
                                ..
                            }
                            | GatewayState::OutboundAlerting {
                                sip_call_id,
                                cell_call_id,
                                ..
                            } => (sip_call_id.clone(), cell_call_id.clone()),
                            _ => unreachable!(),
                        };
                        let matches = cell_call_id.as_ref() == Some(&id) || cell_call_id.is_none();
                        if matches {
                            self.state = GatewayState::HangingUp {
                                sip_call_id: Some(sip_call_id.clone()),
                                cell_call_id: Some(id),
                                cause,
                                sip_done: false,
                                cell_done: true,
                            };
                            actions.push(FsmAction::SipReject {
                                call_id: sip_call_id,
                                cause,
                            });
                            actions.push(FsmAction::ArmHangupTimer);
                        } else {
                            self.state = other;
                        }
                    }
                    GatewayState::InboundRinging {
                        cell_call_id,
                        caller_id,
                        sip_call_id,
                        sip_dial_pending,
                    } => {
                        if id == cell_call_id {
                            if let Some(sid) = sip_call_id {
                                self.state = GatewayState::HangingUp {
                                    sip_call_id: Some(sid.clone()),
                                    cell_call_id: Some(id),
                                    cause,
                                    sip_done: false,
                                    cell_done: true,
                                };
                                actions.push(FsmAction::SipHangup {
                                    call_id: sid,
                                    cause,
                                });
                                actions.push(FsmAction::ArmHangupTimer);
                            } else if sip_dial_pending {
                                self.state = GatewayState::HangingUp {
                                    sip_call_id: None,
                                    cell_call_id: Some(id),
                                    cause,
                                    sip_done: false,
                                    cell_done: true,
                                };
                                actions.push(FsmAction::ArmHangupTimer);
                            } else {
                                self.state = GatewayState::Idle;
                            }
                        } else {
                            self.state = GatewayState::InboundRinging {
                                cell_call_id,
                                caller_id,
                                sip_call_id,
                                sip_dial_pending,
                            };
                        }
                    }
                    GatewayState::Active {
                        direction,
                        sip_call_id,
                        cell_call_id,
                        remote_number,
                        audio_ready,
                    } => {
                        let matches = cell_call_id.as_ref() == Some(&id) || cell_call_id.is_none();
                        if matches {
                            self.state = GatewayState::HangingUp {
                                sip_call_id: Some(sip_call_id.clone()),
                                cell_call_id: Some(id),
                                cause,
                                sip_done: false,
                                cell_done: true,
                            };
                            actions.push(FsmAction::SipHangup {
                                call_id: sip_call_id,
                                cause,
                            });
                            actions.push(FsmAction::ArmHangupTimer);
                        } else {
                            self.state = GatewayState::Active {
                                direction,
                                sip_call_id,
                                cell_call_id,
                                remote_number,
                                audio_ready,
                            };
                        }
                    }
                    GatewayState::HangingUp {
                        sip_call_id,
                        cell_call_id,
                        cause: existing_cause,
                        sip_done,
                        cell_done,
                    } => {
                        let matches = cell_call_id.as_ref() == Some(&id) || cell_call_id.is_none();
                        let new_cell_done = cell_done || matches;
                        if sip_done && new_cell_done {
                            self.state = GatewayState::Idle;
                            actions.push(FsmAction::CancelHangupTimer);
                        } else {
                            self.state = GatewayState::HangingUp {
                                sip_call_id,
                                cell_call_id,
                                cause: existing_cause,
                                sip_done,
                                cell_done: new_cell_done,
                            };
                        }
                    }
                    GatewayState::Idle => {}
                }
            }

            FsmInput::CellularDialFailed { cause } => {
                let state = std::mem::replace(&mut self.state, GatewayState::Idle);
                match state {
                    GatewayState::OutboundDialing { sip_call_id, .. } => {
                        self.state = GatewayState::HangingUp {
                            sip_call_id: Some(sip_call_id.clone()),
                            cell_call_id: None,
                            cause,
                            sip_done: false,
                            cell_done: true,
                        };
                        actions.push(FsmAction::SipReject {
                            call_id: sip_call_id,
                            cause,
                        });
                        actions.push(FsmAction::ArmHangupTimer);
                    }
                    GatewayState::HangingUp {
                        sip_call_id,
                        cell_call_id,
                        cause: existing_cause,
                        sip_done,
                        ..
                    } => {
                        if sip_done {
                            self.state = GatewayState::Idle;
                            actions.push(FsmAction::CancelHangupTimer);
                        } else {
                            self.state = GatewayState::HangingUp {
                                sip_call_id,
                                cell_call_id,
                                cause: existing_cause,
                                sip_done,
                                cell_done: true,
                            };
                        }
                    }
                    other => {
                        self.state = other;
                    }
                }
            }

            FsmInput::HangupTimeout => {
                if matches!(self.state, GatewayState::HangingUp { .. }) {
                    self.state = GatewayState::Idle;
                    actions.push(FsmAction::SipHangupAll);
                    actions.push(FsmAction::CellularHangupAll);
                }
            }
        }

        actions
    }

    fn on_sip_transport_lost(&mut self, actions: &mut Vec<FsmAction>) {
        let state = std::mem::replace(&mut self.state, GatewayState::Idle);
        match state {
            GatewayState::Idle => {}
            GatewayState::OutboundDialing { cell_call_id, .. }
            | GatewayState::OutboundAlerting { cell_call_id, .. } => {
                self.state = GatewayState::HangingUp {
                    sip_call_id: None,
                    cell_call_id,
                    cause: DisconnectCause::TemporaryFailure,
                    sip_done: true,
                    cell_done: false,
                };
                actions.push(FsmAction::CellularHangupAll);
                actions.push(FsmAction::ArmHangupTimer);
            }
            GatewayState::InboundRinging { cell_call_id, .. } => {
                self.state = GatewayState::HangingUp {
                    sip_call_id: None,
                    cell_call_id: Some(cell_call_id),
                    cause: DisconnectCause::TemporaryFailure,
                    sip_done: true,
                    cell_done: false,
                };
                actions.push(FsmAction::CellularHangupAll);
                actions.push(FsmAction::ArmHangupTimer);
            }
            GatewayState::Active { cell_call_id, .. } => {
                self.state = GatewayState::HangingUp {
                    sip_call_id: None,
                    cell_call_id,
                    cause: DisconnectCause::TemporaryFailure,
                    sip_done: true,
                    cell_done: false,
                };
                actions.push(FsmAction::CellularHangupAll);
                actions.push(FsmAction::ArmHangupTimer);
            }
            GatewayState::HangingUp {
                cell_call_id,
                cause,
                cell_done,
                ..
            } => {
                if cell_done {
                    self.state = GatewayState::Idle;
                    actions.push(FsmAction::CancelHangupTimer);
                } else {
                    self.state = GatewayState::HangingUp {
                        sip_call_id: None,
                        cell_call_id,
                        cause,
                        sip_done: true,
                        cell_done,
                    };
                }
            }
        }
    }

    fn on_cellular_backend_lost(&mut self, actions: &mut Vec<FsmAction>) {
        let state = std::mem::replace(&mut self.state, GatewayState::Idle);
        match state {
            GatewayState::Idle => {}
            GatewayState::OutboundDialing { sip_call_id, .. }
            | GatewayState::OutboundAlerting { sip_call_id, .. } => {
                self.state = GatewayState::HangingUp {
                    sip_call_id: Some(sip_call_id.clone()),
                    cell_call_id: None,
                    cause: DisconnectCause::TemporaryFailure,
                    sip_done: false,
                    cell_done: true,
                };
                actions.push(FsmAction::SipReject {
                    call_id: sip_call_id,
                    cause: DisconnectCause::TemporaryFailure,
                });
                actions.push(FsmAction::ArmHangupTimer);
            }
            GatewayState::InboundRinging {
                sip_call_id,
                sip_dial_pending,
                ..
            } => {
                if let Some(sid) = sip_call_id {
                    self.state = GatewayState::HangingUp {
                        sip_call_id: Some(sid.clone()),
                        cell_call_id: None,
                        cause: DisconnectCause::TemporaryFailure,
                        sip_done: false,
                        cell_done: true,
                    };
                    actions.push(FsmAction::SipHangup {
                        call_id: sid,
                        cause: DisconnectCause::TemporaryFailure,
                    });
                    actions.push(FsmAction::ArmHangupTimer);
                } else if sip_dial_pending {
                    self.state = GatewayState::HangingUp {
                        sip_call_id: None,
                        cell_call_id: None,
                        cause: DisconnectCause::TemporaryFailure,
                        sip_done: false,
                        cell_done: true,
                    };
                    actions.push(FsmAction::ArmHangupTimer);
                }
            }
            GatewayState::Active { sip_call_id, .. } => {
                self.state = GatewayState::HangingUp {
                    sip_call_id: Some(sip_call_id.clone()),
                    cell_call_id: None,
                    cause: DisconnectCause::TemporaryFailure,
                    sip_done: false,
                    cell_done: true,
                };
                actions.push(FsmAction::SipHangup {
                    call_id: sip_call_id,
                    cause: DisconnectCause::TemporaryFailure,
                });
                actions.push(FsmAction::ArmHangupTimer);
            }
            GatewayState::HangingUp {
                sip_call_id,
                cause,
                sip_done,
                ..
            } => {
                if sip_done {
                    self.state = GatewayState::Idle;
                    actions.push(FsmAction::CancelHangupTimer);
                } else {
                    self.state = GatewayState::HangingUp {
                        sip_call_id,
                        cell_call_id: None,
                        cause,
                        sip_done,
                        cell_done: true,
                    };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sip_id(s: &str) -> SipCallId {
        SipCallId(s.to_string())
    }

    fn cell_id(s: &str) -> CellularCallId {
        CellularCallId(s.to_string())
    }

    #[test]
    fn outbound_happy_path_and_dtmf_and_hangup() {
        let mut fsm = GatewayFsm::new();
        fsm.handle(FsmInput::Sip(SipEvent::Registered {
            aor: "sip:trunk@registrar:5060".into(),
        }));

        let acts = fsm.handle(FsmInput::Sip(SipEvent::IncomingInvite {
            call_id: sip_id("s1"),
            dialed_number: "+15551234567".into(),
            from_uri: "sip:proxy@registrar".into(),
        }));
        assert_eq!(
            acts,
            vec![FsmAction::CellularDial {
                number: "+15551234567".into()
            }]
        );
        assert_eq!(fsm.state().name(), "outbound_dialing");

        assert!(fsm
            .handle(FsmInput::Cellular(CellularEvent::Dialing {
                id: cell_id("c1")
            }))
            .is_empty());
        assert!(fsm
            .handle(FsmInput::Cellular(CellularEvent::Alerting {
                id: cell_id("c1")
            }))
            .is_empty());
        assert_eq!(fsm.state().name(), "outbound_alerting");

        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::Active {
            id: cell_id("c1"),
        }));
        assert_eq!(
            acts,
            vec![FsmAction::SipAnswer {
                call_id: sip_id("s1")
            }]
        );
        assert_eq!(fsm.state().name(), "active");

        assert_eq!(
            fsm.handle(FsmInput::Sip(SipEvent::DtmfReceived {
                call_id: sip_id("s1"),
                digit: '5'
            })),
            vec![FsmAction::CellularSendDtmf { digits: "5".into() }]
        );

        let acts = fsm.handle(FsmInput::Sip(SipEvent::Closed {
            call_id: sip_id("s1"),
            reason: "Normal".into(),
        }));
        assert_eq!(
            acts,
            vec![
                FsmAction::CellularHangup {
                    id: Some(cell_id("c1"))
                },
                FsmAction::ArmHangupTimer
            ]
        );
        assert_eq!(fsm.state().name(), "hanging_up");

        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::Disconnected {
            id: cell_id("c1"),
            cause: DisconnectCause::NormalClearing,
        }));
        assert_eq!(acts, vec![FsmAction::CancelHangupTimer]);
        assert_eq!(*fsm.state(), GatewayState::Idle);
    }

    #[test]
    fn concurrent_sip_invite_gets_486_busy_here() {
        let mut fsm = GatewayFsm::new();
        fsm.handle(FsmInput::Sip(SipEvent::IncomingInvite {
            call_id: sip_id("s1"),
            dialed_number: "+15551111".into(),
            from_uri: "sip:proxy@registrar".into(),
        }));

        // Concurrent INVITE while OutboundDialing
        let acts = fsm.handle(FsmInput::Sip(SipEvent::IncomingInvite {
            call_id: sip_id("s2"),
            dialed_number: "+15552222".into(),
            from_uri: "sip:proxy@registrar".into(),
        }));
        assert_eq!(
            acts,
            vec![FsmAction::SipReject {
                call_id: sip_id("s2"),
                cause: DisconnectCause::UserBusy,
            }]
        );
        assert_eq!(fsm.state().name(), "outbound_dialing");

        // Rejection triggers a Closed event for s2 — must NOT disturb s1
        let acts = fsm.handle(FsmInput::Sip(SipEvent::Closed {
            call_id: sip_id("s2"),
            reason: "Busy".into(),
        }));
        assert!(acts.is_empty());
        assert_eq!(fsm.state().name(), "outbound_dialing");
    }

    #[test]
    fn race_sip_cancel_right_as_cellular_answers() {
        let mut fsm = GatewayFsm::new();
        fsm.handle(FsmInput::Sip(SipEvent::IncomingInvite {
            call_id: sip_id("s1"),
            dialed_number: "+15551111".into(),
            from_uri: "sip:proxy@registrar".into(),
        }));
        fsm.handle(FsmInput::Cellular(CellularEvent::Alerting {
            id: cell_id("c1"),
        }));

        // Server sends CANCEL -> SIP Closed arrives first
        let acts = fsm.handle(FsmInput::Sip(SipEvent::Closed {
            call_id: sip_id("s1"),
            reason: "Canceled".into(),
        }));
        assert_eq!(
            acts,
            vec![
                FsmAction::CellularHangup {
                    id: Some(cell_id("c1"))
                },
                FsmAction::ArmHangupTimer
            ]
        );

        // Cellular answers in the race window before CellularHangup reaches it
        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::Active {
            id: cell_id("c1"),
        }));
        assert_eq!(
            acts,
            vec![FsmAction::CellularHangup {
                id: Some(cell_id("c1"))
            }]
        );
        assert_eq!(fsm.state().name(), "hanging_up");

        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::Disconnected {
            id: cell_id("c1"),
            cause: DisconnectCause::NormalClearing,
        }));
        assert_eq!(acts, vec![FsmAction::CancelHangupTimer]);
        assert_eq!(*fsm.state(), GatewayState::Idle);
    }

    #[test]
    fn race_glare_inbound_gsm_during_outbound_sip() {
        let mut fsm = GatewayFsm::new();
        fsm.handle(FsmInput::Sip(SipEvent::IncomingInvite {
            call_id: sip_id("s1"),
            dialed_number: "+15551111".into(),
            from_uri: "sip:proxy@registrar".into(),
        }));

        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::IncomingCall {
            id: cell_id("c_glare"),
            caller_id: "+14155550000".into(),
        }));
        assert_eq!(
            acts,
            vec![FsmAction::CellularHangup {
                id: Some(cell_id("c_glare"))
            }]
        );
        assert_eq!(fsm.state().name(), "outbound_dialing");
    }

    #[test]
    fn race_simultaneous_hangup_waits_for_both_legs() {
        let mut fsm = GatewayFsm::new();
        fsm.handle(FsmInput::Sip(SipEvent::IncomingInvite {
            call_id: sip_id("s1"),
            dialed_number: "+15551111".into(),
            from_uri: "sip:proxy@registrar".into(),
        }));
        fsm.handle(FsmInput::Cellular(CellularEvent::Active {
            id: cell_id("c1"),
        }));

        fsm.handle(FsmInput::Sip(SipEvent::Closed {
            call_id: sip_id("s1"),
            reason: "Normal".into(),
        }));
        assert_eq!(fsm.state().name(), "hanging_up");

        // Second Closed shouldn't finish HangingUp while cell leg is still open
        assert!(fsm
            .handle(FsmInput::Sip(SipEvent::Closed {
                call_id: sip_id("s1"),
                reason: "Normal".into(),
            }))
            .is_empty());
        assert_eq!(fsm.state().name(), "hanging_up");

        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::Disconnected {
            id: cell_id("c1"),
            cause: DisconnectCause::NormalClearing,
        }));
        assert_eq!(acts, vec![FsmAction::CancelHangupTimer]);
        assert_eq!(*fsm.state(), GatewayState::Idle);
    }

    #[test]
    fn race_inbound_cellular_disconnect_while_sip_dial_in_flight() {
        let mut fsm = GatewayFsm::new();
        fsm.handle(FsmInput::Sip(SipEvent::Registered {
            aor: "sip:trunk@registrar:5060".into(),
        }));

        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::IncomingCall {
            id: cell_id("c_in"),
            caller_id: "+14155559999".into(),
        }));
        assert_eq!(
            acts,
            vec![FsmAction::SipPlaceInboundCall {
                caller_id: "+14155559999".into()
            }]
        );

        // Caller hangs up before SipBackend::place_inbound_call returns OutgoingCreated
        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::Disconnected {
            id: cell_id("c_in"),
            cause: DisconnectCause::NormalClearing,
        }));
        assert_eq!(acts, vec![FsmAction::ArmHangupTimer]);
        assert_eq!(fsm.state().name(), "hanging_up");

        // Now OutgoingCreated arrives -> must hang up SIP leg immediately
        let acts = fsm.handle(FsmInput::Sip(SipEvent::OutgoingCreated {
            call_id: sip_id("s_in"),
        }));
        assert_eq!(
            acts,
            vec![FsmAction::SipHangup {
                call_id: sip_id("s_in"),
                cause: DisconnectCause::NormalClearing,
            }]
        );

        let acts = fsm.handle(FsmInput::Sip(SipEvent::Closed {
            call_id: sip_id("s_in"),
            reason: "Canceled".into(),
        }));
        assert_eq!(acts, vec![FsmAction::CancelHangupTimer]);
        assert_eq!(*fsm.state(), GatewayState::Idle);
    }

    #[test]
    fn bluetooth_disconnect_mid_call_hangs_up_sip_and_recovers() {
        let mut fsm = GatewayFsm::new();
        fsm.handle(FsmInput::Sip(SipEvent::IncomingInvite {
            call_id: sip_id("s1"),
            dialed_number: "+15551111".into(),
            from_uri: "sip:proxy@registrar".into(),
        }));
        fsm.handle(FsmInput::Cellular(CellularEvent::Active {
            id: cell_id("c1"),
        }));

        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::BackendLost {
            reason: "HFP RFCOMM dropped".into(),
        }));
        assert_eq!(
            acts,
            vec![
                FsmAction::SipHangup {
                    call_id: sip_id("s1"),
                    cause: DisconnectCause::TemporaryFailure
                },
                FsmAction::ArmHangupTimer
            ]
        );
        assert!(!fsm.status().cellular_ready);

        // New SIP INVITE while Bluetooth is disconnected gets 503 TemporaryFailure after HangingUp clears
        fsm.handle(FsmInput::Sip(SipEvent::Closed {
            call_id: sip_id("s1"),
            reason: "Normal".into(),
        }));
        assert_eq!(*fsm.state(), GatewayState::Idle);

        let acts = fsm.handle(FsmInput::Sip(SipEvent::IncomingInvite {
            call_id: sip_id("s2"),
            dialed_number: "+15551111".into(),
            from_uri: "sip:proxy@registrar".into(),
        }));
        assert_eq!(
            acts,
            vec![FsmAction::SipReject {
                call_id: sip_id("s2"),
                cause: DisconnectCause::TemporaryFailure
            }]
        );
    }

    #[test]
    fn baresip_restart_mid_call_hangs_up_cellular_and_recovers() {
        let mut fsm = GatewayFsm::new();
        fsm.handle(FsmInput::Sip(SipEvent::Registered {
            aor: "sip:trunk@registrar".into(),
        }));
        fsm.handle(FsmInput::Cellular(CellularEvent::IncomingCall {
            id: cell_id("c1"),
            caller_id: "+14155551234".into(),
        }));
        fsm.handle(FsmInput::Sip(SipEvent::Established {
            call_id: sip_id("s1"),
        }));

        let acts = fsm.handle(FsmInput::Sip(SipEvent::Disconnected {
            reason: "EOF".into(),
        }));
        assert_eq!(
            acts,
            vec![FsmAction::CellularHangupAll, FsmAction::ArmHangupTimer]
        );

        let acts = fsm.handle(FsmInput::Cellular(CellularEvent::Disconnected {
            id: cell_id("c1"),
            cause: DisconnectCause::NormalClearing,
        }));
        assert_eq!(acts, vec![FsmAction::CancelHangupTimer]);
        assert_eq!(*fsm.state(), GatewayState::Idle);
    }

    #[test]
    fn hangup_timeout_forces_clean_idle_recovery() {
        let mut fsm = GatewayFsm::new();
        fsm.handle(FsmInput::Sip(SipEvent::IncomingInvite {
            call_id: sip_id("s1"),
            dialed_number: "+15551111".into(),
            from_uri: "sip:proxy@registrar".into(),
        }));
        fsm.handle(FsmInput::Sip(SipEvent::Closed {
            call_id: sip_id("s1"),
            reason: "Cancel".into(),
        }));
        assert_eq!(fsm.state().name(), "hanging_up");

        let acts = fsm.handle(FsmInput::HangupTimeout);
        assert_eq!(
            acts,
            vec![FsmAction::SipHangupAll, FsmAction::CellularHangupAll]
        );
        assert_eq!(*fsm.state(), GatewayState::Idle);
    }
}
