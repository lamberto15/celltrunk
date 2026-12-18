//! `baresip` `ctrl_tcp` async client implementing [`gateway_core::SipBackend`].

use crate::netstring::{encode_netstring, NetstringDecoder};
use crate::protocol::{
    extract_sip_user, parse_dial_call_id, sanitize_sip_user, CtrlCommand, CtrlEvent, CtrlMessage,
    CtrlResponse,
};
use async_trait::async_trait;
use gateway_core::{DisconnectCause, GatewayError, SipBackend, SipCallId, SipEvent};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex, Notify};
use tracing::{debug, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct BaresipClientConfig {
    pub ctrl_addr: SocketAddr,
    pub registrar_host: String,
    pub registrar_port: u16,
    pub register_username: String,
    pub inbound_did: String,
    pub reconnect_initial: Duration,
    pub reconnect_max: Duration,
    pub command_timeout: Duration,
}

struct SharedState {
    outbound_tx: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    pending: Mutex<HashMap<String, oneshot::Sender<CtrlResponse>>>,
    cmd_lock: Mutex<()>,
    ephemeral_uas: Mutex<HashMap<String, String>>,
    pending_ephemeral_ua: Mutex<Option<String>>,
    last_outgoing_call_id: Mutex<Option<String>>,
    outgoing_id_notify: Notify,
    events_tx: broadcast::Sender<SipEvent>,
    cfg: BaresipClientConfig,
}

impl SharedState {
    fn primary_aor(&self) -> String {
        format!(
            "sip:{}@{}:{}",
            self.cfg.register_username, self.cfg.registrar_host, self.cfg.registrar_port
        )
    }

    async fn send_command(
        &self,
        command: &str,
        params: Option<String>,
    ) -> Result<CtrlResponse, GatewayError> {
        let tx = {
            let guard = self.outbound_tx.lock().await;
            guard
                .as_ref()
                .cloned()
                .ok_or_else(|| GatewayError::NotReady("baresip ctrl_tcp not connected".into()))?
        };

        let token = Uuid::new_v4().to_string();
        let cmd = CtrlCommand {
            command: command.to_string(),
            params,
            token: Some(token.clone()),
        };
        let json = serde_json::to_vec(&cmd)
            .map_err(|e| GatewayError::Sip(format!("failed to serialize ctrl_tcp cmd: {e}")))?;
        let frame = encode_netstring(&json);

        let (resp_tx, resp_rx) = oneshot::channel();
        self.pending.lock().await.insert(token.clone(), resp_tx);

        if tx.send(frame).await.is_err() {
            self.pending.lock().await.remove(&token);
            return Err(GatewayError::NotReady(
                "baresip ctrl_tcp writer closed".into(),
            ));
        }

        match tokio::time::timeout(self.cfg.command_timeout, resp_rx).await {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(_)) => Err(GatewayError::Sip(format!(
                "baresip ctrl_tcp disconnected while awaiting response for {command}"
            ))),
            Err(_) => {
                self.pending.lock().await.remove(&token);
                Err(GatewayError::Timeout(format!(
                    "baresip ctrl_tcp timed out awaiting {command}"
                )))
            }
        }
    }

    async fn select_call(&self, call_id: &SipCallId) -> Result<(), GatewayError> {
        let resp = self
            .send_command("callfind", Some(call_id.0.clone()))
            .await?;
        if !resp.ok {
            // Older baresip (e.g. Debian/Ubuntu v1.1.0) lacks /callfind; single-channel calls already use current call.
            debug!(
                %call_id,
                data = %resp.data.trim(),
                "callfind unavailable or failed; falling back to current call"
            );
        }
        Ok(())
    }

    async fn cleanup_ephemeral_ua(&self, bare_aor: &str) {
        let _guard = self.cmd_lock.lock().await;
        if let Err(err) = self.send_command("uadel", Some(bare_aor.to_string())).await {
            debug!(%bare_aor, %err, "uadel cleanup failed");
        }
        let primary = self.primary_aor();
        if let Err(err) = self.send_command("uafind", Some(primary)).await {
            debug!(%err, "failed to re-select primary UA after uadel");
        }
    }
}

/// Persistent `ctrl_tcp` client with automatic reconnection and single-channel command serialization.
pub struct BaresipClient {
    shared: Arc<SharedState>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl BaresipClient {
    /// Connect in the background to `cfg.ctrl_addr` and begin streaming `SipEvent`s.
    pub fn start(cfg: BaresipClientConfig) -> Self {
        let (events_tx, _) = broadcast::channel(128);
        let shared = Arc::new(SharedState {
            outbound_tx: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            cmd_lock: Mutex::new(()),
            ephemeral_uas: Mutex::new(HashMap::new()),
            pending_ephemeral_ua: Mutex::new(None),
            last_outgoing_call_id: Mutex::new(None),
            outgoing_id_notify: Notify::new(),
            events_tx,
            cfg,
        });

        let runner_shared = Arc::clone(&shared);
        let handle = tokio::spawn(async move {
            run_connection_loop(runner_shared).await;
        });

        Self {
            shared,
            task: Mutex::new(Some(handle)),
        }
    }

    /// Query `baresip` `/reginfo` (useful for diagnostics).
    pub async fn reginfo(&self) -> Result<String, GatewayError> {
        let _guard = self.shared.cmd_lock.lock().await;
        let resp = self.shared.send_command("reginfo", None).await?;
        Ok(resp.data)
    }

    pub async fn stop(&self) {
        if let Some(handle) = self.task.lock().await.take() {
            handle.abort();
        }
    }
}

impl Drop for BaresipClient {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.task.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

async fn run_connection_loop(shared: Arc<SharedState>) {
    let mut backoff = shared.cfg.reconnect_initial;

    loop {
        match TcpStream::connect(shared.cfg.ctrl_addr).await {
            Ok(stream) => {
                info!(addr = %shared.cfg.ctrl_addr, "connected to baresip ctrl_tcp");
                backoff = shared.cfg.reconnect_initial;

                let reason = handle_connected_stream(Arc::clone(&shared), stream).await;
                warn!(%reason, "baresip ctrl_tcp disconnected");

                *shared.outbound_tx.lock().await = None;
                shared.pending.lock().await.clear();
                let _ = shared.events_tx.send(SipEvent::Disconnected { reason });
            }
            Err(err) => {
                debug!(addr = %shared.cfg.ctrl_addr, %err, "waiting for baresip ctrl_tcp");
            }
        }

        tokio::time::sleep(backoff).await;
        backoff = std::cmp::min(backoff * 2, shared.cfg.reconnect_max);
    }
}

async fn handle_connected_stream(shared: Arc<SharedState>, stream: TcpStream) -> String {
    let (mut reader, mut writer) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    *shared.outbound_tx.lock().await = Some(out_tx);
    let _ = shared.events_tx.send(SipEvent::Reconnected);

    let sync_shared = Arc::clone(&shared);
    tokio::spawn(async move {
        let _guard = sync_shared.cmd_lock.lock().await;
        if let Ok(resp) = sync_shared.send_command("reginfo", None).await {
            if resp.ok
                && is_user_registered_in_reginfo(&resp.data, &sync_shared.cfg.register_username)
            {
                let _ = sync_shared.events_tx.send(SipEvent::Registered {
                    aor: sync_shared.primary_aor(),
                });
            }
        }
    });

    let write_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if writer.write_all(&frame).await.is_err() {
                break;
            }
        }
    });

    let mut decoder = NetstringDecoder::default();
    let mut buf = [0u8; 8192];
    let disconnect_reason;

    loop {
        match reader.read(&mut buf).await {
            Ok(0) => {
                disconnect_reason = "EOF from baresip ctrl_tcp".to_string();
                break;
            }
            Ok(n) => {
                decoder.push(&buf[..n]);
                loop {
                    match decoder.next_frame() {
                        Ok(Some(frame)) => match CtrlMessage::parse_json(&frame) {
                            Ok(CtrlMessage::Response(resp)) => {
                                if let Some(tok) = resp.token.as_ref() {
                                    if let Some(tx) = shared.pending.lock().await.remove(tok) {
                                        let _ = tx.send(resp);
                                    }
                                }
                            }
                            Ok(CtrlMessage::Event(ev)) => {
                                handle_ctrl_event(&shared, ev).await;
                            }
                            Err(err) => {
                                warn!(%err, payload = %String::from_utf8_lossy(&frame), "failed to parse baresip ctrl_tcp JSON");
                            }
                        },
                        Ok(None) => break,
                        Err(err) => {
                            disconnect_reason = format!("netstring framing error: {err}");
                            write_task.abort();
                            return disconnect_reason;
                        }
                    }
                }
            }
            Err(err) => {
                disconnect_reason = format!("socket read error: {err}");
                break;
            }
        }
    }

    write_task.abort();
    disconnect_reason
}

async fn handle_ctrl_event(shared: &Arc<SharedState>, ev: CtrlEvent) {
    debug!(
        event_type = %ev.event_type,
        id = ?ev.id,
        direction = ?ev.direction,
        accountaor = ?ev.accountaor,
        param = ?ev.param,
        "baresip event"
    );
    if matches!(
        ev.event_type.as_str(),
        "CALL_OUTGOING" | "CALL_PROGRESS" | "CALL_RINGING" | "CALL_ANSWERED" | "CALL_ESTABLISHED"
    ) && ev.direction.as_deref() != Some("incoming")
    {
        if let Some(id) = ev.id.as_ref() {
            *shared.last_outgoing_call_id.lock().await = Some(id.clone());
            if let Some(aor) = shared.pending_ephemeral_ua.lock().await.take() {
                shared.ephemeral_uas.lock().await.insert(id.clone(), aor);
            }
            shared.outgoing_id_notify.notify_waiters();
        }
    }

    let mapped = match ev.event_type.as_str() {
        "REGISTER_OK" => Some(SipEvent::Registered {
            aor: ev.accountaor.unwrap_or_default(),
        }),
        "REGISTER_FAIL" => Some(SipEvent::RegisterFailed {
            aor: ev.accountaor.unwrap_or_default(),
            reason: ev.param.unwrap_or_else(|| "register failed".into()),
        }),
        "CALL_INCOMING" => {
            let call_id = SipCallId(ev.id.unwrap_or_default());
            let dialed_number = ev
                .localuri
                .as_deref()
                .and_then(extract_sip_user)
                .unwrap_or_default();
            Some(SipEvent::IncomingInvite {
                call_id,
                dialed_number,
                from_uri: ev.peeruri.unwrap_or_default(),
            })
        }
        "CALL_OUTGOING" => ev.id.map(|id| SipEvent::OutgoingCreated {
            call_id: SipCallId(id),
        }),
        "CALL_RINGING" | "CALL_PROGRESS" => ev.id.map(|id| SipEvent::Ringing {
            call_id: SipCallId(id),
        }),
        "CALL_ESTABLISHED" => ev.id.map(|id| SipEvent::Established {
            call_id: SipCallId(id),
        }),
        // baresip v1.1.0 emits CALL_ANSWERED on 200 OK for outgoing calls without a separate CALL_ESTABLISHED.
        "CALL_ANSWERED" if ev.direction.as_deref() != Some("incoming") => {
            ev.id.map(|id| SipEvent::Established {
                call_id: SipCallId(id),
            })
        }
        "CALL_CLOSED" => {
            let call_id_str = ev.id.unwrap_or_default();
            let cleanup_aor = {
                let mut map = shared.ephemeral_uas.lock().await;
                map.remove(&call_id_str)
            }
            .or_else(|| {
                shared
                    .pending_ephemeral_ua
                    .try_lock()
                    .ok()
                    .and_then(|mut g| g.take())
            });
            if let Some(ephemeral_aor) = cleanup_aor {
                let s = Arc::clone(shared);
                tokio::spawn(async move {
                    s.cleanup_ephemeral_ua(&ephemeral_aor).await;
                });
            }
            Some(SipEvent::Closed {
                call_id: SipCallId(call_id_str),
                reason: ev.param.unwrap_or_default(),
            })
        }
        "CALL_DTMF_START" => {
            let digit = ev.param.as_deref().and_then(|p| p.chars().next());
            match (ev.id, digit) {
                (Some(id), Some(d)) => Some(SipEvent::DtmfReceived {
                    call_id: SipCallId(id),
                    digit: d,
                }),
                _ => None,
            }
        }
        _ => None,
    };

    if let Some(sip_ev) = mapped {
        let _ = shared.events_tx.send(sip_ev);
    }
}

#[async_trait]
impl SipBackend for BaresipClient {
    async fn place_inbound_call(&self, caller_id: &str) -> Result<SipCallId, GatewayError> {
        let _guard = self.shared.cmd_lock.lock().await;
        let user = sanitize_sip_user(caller_id);
        let bare_aor = format!(
            "sip:{}@{}:{}",
            user, self.shared.cfg.registrar_host, self.shared.cfg.registrar_port
        );
        let account_spec = format!(
            "<sip:{}@{}:{};transport=udp>;regint=0;audio_codecs=PCMA/8000/1,PCMU/8000/1;dtmfmode=rtpevent",
            user, self.shared.cfg.registrar_host, self.shared.cfg.registrar_port
        );

        *self.shared.last_outgoing_call_id.lock().await = None;
        *self.shared.pending_ephemeral_ua.lock().await = Some(bare_aor.clone());

        let ua_resp = match self.shared.send_command("uanew", Some(account_spec)).await {
            Ok(r) => r,
            Err(e) => {
                *self.shared.pending_ephemeral_ua.lock().await = None;
                return Err(e);
            }
        };
        debug!(ok = ua_resp.ok, data = %ua_resp.data.trim(), "uanew response");
        if !ua_resp.ok {
            *self.shared.pending_ephemeral_ua.lock().await = None;
            return Err(GatewayError::Sip(format!(
                "uanew failed for {bare_aor}: {}",
                ua_resp.data.trim()
            )));
        }

        // Select the newly created ephemeral UA (required for baresip v1.1.0 whose /dialdir lacks cuser=).
        if let Ok(find_resp) = self
            .shared
            .send_command("uafind", Some(bare_aor.clone()))
            .await
        {
            debug!(ok = find_resp.ok, data = %find_resp.data.trim(), "uafind response");
        }

        let dest_uri = format!(
            "sip:{}@{}:{}",
            self.shared.cfg.inbound_did,
            self.shared.cfg.registrar_host,
            self.shared.cfg.registrar_port
        );
        let dial_params = format!("{dest_uri} audio=sendrecv video=inactive cuser={user}");
        let dial_resp = match self.shared.send_command("dialdir", Some(dial_params)).await {
            Ok(resp) if !resp.ok => {
                debug!(data = %resp.data.trim(), "dialdir with cuser failed; falling back to dial");
                self.shared.send_command("dial", Some(dest_uri)).await
            }
            other => other,
        };

        match dial_resp {
            Ok(resp) if resp.ok => {
                debug!(data = %resp.data.trim(), "dial response ok");
                if let Some(call_id) = parse_dial_call_id(&resp.data) {
                    *self.shared.pending_ephemeral_ua.lock().await = None;
                    self.shared
                        .ephemeral_uas
                        .lock()
                        .await
                        .insert(call_id.clone(), bare_aor);
                    return Ok(SipCallId(call_id));
                }

                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                loop {
                    let notified = self.shared.outgoing_id_notify.notified();
                    if let Some(call_id) = self.shared.last_outgoing_call_id.lock().await.take() {
                        *self.shared.pending_ephemeral_ua.lock().await = None;
                        self.shared
                            .ephemeral_uas
                            .lock()
                            .await
                            .insert(call_id.clone(), bare_aor);
                        return Ok(SipCallId(call_id));
                    }
                    if tokio::time::timeout_at(deadline, notified).await.is_err() {
                        break;
                    }
                }

                // Do NOT run uadel rollback since dial succeeded (SIP INVITE is in flight).
                Err(GatewayError::Timeout(
                    "dial succeeded but no outgoing call event arrived within 2s".into(),
                ))
            }
            Ok(resp) => {
                *self.shared.pending_ephemeral_ua.lock().await = None;
                let _ = self
                    .shared
                    .send_command("uadel", Some(bare_aor.clone()))
                    .await;
                let _ = self
                    .shared
                    .send_command("uafind", Some(self.shared.primary_aor()))
                    .await;
                Err(GatewayError::Sip(format!(
                    "dial failed: {}",
                    resp.data.trim()
                )))
            }
            Err(err) => {
                *self.shared.pending_ephemeral_ua.lock().await = None;
                let _ = self
                    .shared
                    .send_command("uadel", Some(bare_aor.clone()))
                    .await;
                let _ = self
                    .shared
                    .send_command("uafind", Some(self.shared.primary_aor()))
                    .await;
                Err(err)
            }
        }
    }

    async fn answer(&self, call_id: &SipCallId) -> Result<(), GatewayError> {
        let _guard = self.shared.cmd_lock.lock().await;
        self.shared.select_call(call_id).await?;
        let resp = self.shared.send_command("accept", None).await?;
        if !resp.ok {
            return Err(GatewayError::Sip(format!(
                "accept failed for {}: {}",
                call_id,
                resp.data.trim()
            )));
        }
        Ok(())
    }

    async fn reject(
        &self,
        call_id: &SipCallId,
        cause: DisconnectCause,
    ) -> Result<(), GatewayError> {
        let _guard = self.shared.cmd_lock.lock().await;
        info!(
            %call_id,
            q850_reason = %cause.q850_reason_header(),
            sip_code = cause.sip_reject_code(),
            "rejecting SIP INVITE"
        );
        self.shared.select_call(call_id).await?;
        let params = format_reject_params(cause);
        let resp = match self.shared.send_command("hangup", Some(params)).await {
            Ok(r) if !r.ok => {
                debug!(data = %r.data.trim(), "hangup scode= failed; falling back to plain hangup");
                self.shared.send_command("hangup", None).await?
            }
            other => other?,
        };
        if !resp.ok {
            return Err(GatewayError::Sip(format!(
                "reject hangup failed for {}: {}",
                call_id,
                resp.data.trim()
            )));
        }
        Ok(())
    }

    async fn hangup(
        &self,
        call_id: &SipCallId,
        cause: DisconnectCause,
    ) -> Result<(), GatewayError> {
        let _guard = self.shared.cmd_lock.lock().await;
        info!(
            %call_id,
            q850_reason = %cause.q850_reason_header(),
            "hanging up SIP call"
        );
        self.shared.select_call(call_id).await?;
        let resp = self.shared.send_command("hangup", None).await?;
        if !resp.ok {
            return Err(GatewayError::Sip(format!(
                "hangup failed for {}: {}",
                call_id,
                resp.data.trim()
            )));
        }
        Ok(())
    }

    async fn hangup_all(&self) -> Result<(), GatewayError> {
        let _guard = self.shared.cmd_lock.lock().await;
        let _ = self
            .shared
            .send_command("hangupall", Some("dir=all".into()))
            .await;

        let uas: Vec<String> = self
            .shared
            .ephemeral_uas
            .lock()
            .await
            .drain()
            .map(|(_, v)| v)
            .collect();
        for aor in uas {
            let _ = self.shared.send_command("uadel", Some(aor)).await;
        }
        let _ = self
            .shared
            .send_command("uafind", Some(self.shared.primary_aor()))
            .await;
        Ok(())
    }

    async fn send_dtmf(&self, call_id: &SipCallId, digit: char) -> Result<(), GatewayError> {
        let _guard = self.shared.cmd_lock.lock().await;
        self.shared.select_call(call_id).await?;
        let resp = self
            .shared
            .send_command("sndcode", Some(digit.to_string()))
            .await?;
        if !resp.ok {
            return Err(GatewayError::Sip(format!(
                "sndcode failed for {}: {}",
                call_id,
                resp.data.trim()
            )));
        }
        Ok(())
    }

    fn subscribe(&self) -> broadcast::Receiver<SipEvent> {
        self.shared.events_tx.subscribe()
    }
}

/// Format `/hangup` parameters for [`BaresipClient::reject`].
///
/// `baresip` parses `reason=` with a space delimiter (`fmt_param_sep_get(..., "reason", ' ', ...)`)
/// and defaults to `"Busy Here"` when omitted (`call.c`), so non-486 status codes must supply
/// a single-token reason phrase matching their status code.
pub fn format_reject_params(cause: DisconnectCause) -> String {
    match cause.sip_reject_code() {
        486 => "scode=486".to_string(),
        603 => "scode=603 reason=Decline".to_string(),
        404 => "scode=404 reason=NotFound".to_string(),
        480 => "scode=480 reason=Unavailable".to_string(),
        503 => "scode=503 reason=Unavailable".to_string(),
        500 => "scode=500 reason=Error".to_string(),
        code => format!("scode={code}"),
    }
}

fn strip_ansi_csi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for nc in chars.by_ref() {
                if nc.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Check whether `register_username` is already registered in `baresip` `/reginfo` output.
pub fn is_user_registered_in_reginfo(data: &str, register_username: &str) -> bool {
    for raw_line in data.lines() {
        let line = strip_ansi_csi(raw_line);
        if let Some(pos) = line.find(register_username) {
            let tail = &line[pos + register_username.len()..];
            if tail.split_whitespace().any(|tok| tok == "OK") {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_registered_vs_unregistered_in_reginfo() {
        let unreg = "\n--- User Agents (1) ---\n0 - sip:g00000000000000000000000000000001@127.0.0.1:59999\n\n";
        assert!(!is_user_registered_in_reginfo(
            unreg,
            "g00000000000000000000000000000001"
        ));

        let reg = "\n--- User Agents (1) ---\n0 - sip:g00000000000000000000000000000001@192.0.2.20:5060  \x1b[32mOK \x1b[;m\n\n";
        assert!(is_user_registered_in_reginfo(
            reg,
            "g00000000000000000000000000000001"
        ));
    }

    #[test]
    fn formats_reject_params_per_cause() {
        assert_eq!(format_reject_params(DisconnectCause::UserBusy), "scode=486");
        assert_eq!(
            format_reject_params(DisconnectCause::CallRejected),
            "scode=603 reason=Decline"
        );
        assert_eq!(
            format_reject_params(DisconnectCause::InvalidNumber),
            "scode=404 reason=NotFound"
        );
        assert_eq!(
            format_reject_params(DisconnectCause::NoAnswer),
            "scode=480 reason=Unavailable"
        );
        assert_eq!(
            format_reject_params(DisconnectCause::NormalClearing),
            "scode=480 reason=Unavailable"
        );
        assert_eq!(
            format_reject_params(DisconnectCause::CircuitCongestion),
            "scode=503 reason=Unavailable"
        );
        assert_eq!(
            format_reject_params(DisconnectCause::TemporaryFailure),
            "scode=503 reason=Unavailable"
        );
        assert_eq!(
            format_reject_params(DisconnectCause::Unspecified),
            "scode=500 reason=Error"
        );
    }
}
