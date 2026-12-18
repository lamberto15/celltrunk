//! PipeWire 1.4+ native Bluetooth HFP telephony backend (`org.pipewire.Telephony`) over D-Bus.

use crate::PipeWireConfig;
use async_trait::async_trait;
use futures_util::StreamExt;
use gateway_core::{CellularBackend, CellularCallId, CellularEvent, DisconnectCause, GatewayError};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, Mutex, Notify};
use tracing::{debug, info, warn};
use zbus::fdo::{ObjectManagerProxy, PropertiesProxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SERVICE: &str = "org.pipewire.Telephony";
const ROOT_PATH: &str = "/org/pipewire/Telephony";
const IFACE_AG: &str = "org.pipewire.Telephony.AudioGateway1";
const IFACE_CALL: &str = "org.pipewire.Telephony.Call1";
const IFACE_TRANSPORT: &str = "org.pipewire.Telephony.AudioGatewayTransport1";

#[zbus::proxy(
    interface = "org.pipewire.Telephony.AudioGateway1",
    default_service = "org.pipewire.Telephony"
)]
trait AudioGateway1 {
    fn dial(&self, number: &str) -> zbus::Result<()>;
    fn hangup_all(&self) -> zbus::Result<()>;
    fn send_tones(&self, tones: &str) -> zbus::Result<()>;
    #[zbus(property)]
    fn address(&self) -> zbus::Result<String>;
}

#[zbus::proxy(
    interface = "org.pipewire.Telephony.Call1",
    default_service = "org.pipewire.Telephony"
)]
trait Call1 {
    fn answer(&self) -> zbus::Result<()>;
    fn hangup(&self) -> zbus::Result<()>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn line_identification(&self) -> zbus::Result<String>;
}

#[zbus::proxy(
    interface = "org.pipewire.Telephony.AudioGatewayTransport1",
    default_service = "org.pipewire.Telephony"
)]
trait AudioGatewayTransport1 {
    fn activate(&self) -> zbus::Result<()>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<String>;
}

#[derive(Debug, Clone)]
struct CallTrack {
    last_state: String,
    started_at: Instant,
    alerting_at: Option<Instant>,
    was_active: bool,
    had_audio: bool,
}

impl CallTrack {
    fn new(state: &str, now: Instant) -> Self {
        Self {
            last_state: state.to_string(),
            started_at: now,
            alerting_at: (state == "alerting").then_some(now),
            was_active: state == "active",
            had_audio: false,
        }
    }
}

/// Infer the best Q.850/SIP disconnect cause from a Bluetooth HFP call's lifecycle.
///
/// `org.pipewire.Telephony.Call1` does not expose GSM cause codes over D-Bus, so we distinguish
/// answered calls (`BYE`), remote quick declines/busy during alerting or post-setup dialing (`486`),
/// long carrier ring timeouts (`480`), and immediate pre-audio drops (`503`).
fn infer_hfp_disconnect_cause(track: &CallTrack, now: Instant) -> DisconnectCause {
    if track.was_active || track.last_state == "incoming" {
        return DisconnectCause::NormalClearing;
    }
    if track.last_state == "alerting" {
        let alerting_elapsed = track
            .alerting_at
            .map(|t| now.saturating_duration_since(t))
            .unwrap_or_else(|| now.saturating_duration_since(track.started_at));
        return if alerting_elapsed < Duration::from_secs(25) {
            DisconnectCause::UserBusy
        } else {
            DisconnectCause::NoAnswer
        };
    }
    if track.last_state == "dialing" {
        let dial_elapsed = now.saturating_duration_since(track.started_at);
        return if !track.had_audio && dial_elapsed < Duration::from_millis(1500) {
            DisconnectCause::TemporaryFailure
        } else {
            DisconnectCause::UserBusy
        };
    }
    DisconnectCause::NormalClearing
}

struct SharedPw {
    conn: zbus::Connection,
    cfg: PipeWireConfig,
    ag_path: Mutex<Option<OwnedObjectPath>>,
    transport_path: Mutex<Option<OwnedObjectPath>>,
    ag_watcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
    call_listeners: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    call_tracks: Mutex<HashMap<String, CallTrack>>,
    last_call_path: Mutex<Option<String>>,
    call_added_notify: Notify,
    events_tx: broadcast::Sender<CellularEvent>,
}

pub struct PipeWireCellularBackend {
    shared: Arc<SharedPw>,
    watcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl PipeWireCellularBackend {
    pub async fn connect(cfg: PipeWireConfig) -> Result<Self, GatewayError> {
        let conn = zbus::Connection::session().await.map_err(|e| {
            GatewayError::Cellular(format!("failed to connect to user session D-Bus: {e}"))
        })?;
        let (events_tx, _) = broadcast::channel(128);
        let shared = Arc::new(SharedPw {
            conn,
            cfg,
            ag_path: Mutex::new(None),
            transport_path: Mutex::new(None),
            ag_watcher: Mutex::new(None),
            call_listeners: Mutex::new(HashMap::new()),
            call_tracks: Mutex::new(HashMap::new()),
            last_call_path: Mutex::new(None),
            call_added_notify: Notify::new(),
            events_tx,
        });

        discover_initial_objects(&shared).await?;

        let watcher_shared = Arc::clone(&shared);
        let watcher = tokio::spawn(async move {
            if let Err(err) = watch_dbus(watcher_shared).await {
                warn!(%err, "PipeWire Telephony D-Bus watcher exited");
            }
        });

        Ok(Self {
            shared,
            watcher: Mutex::new(Some(watcher)),
        })
    }

    async fn current_ag(&self) -> Result<AudioGateway1Proxy<'_>, GatewayError> {
        let path = self.shared.ag_path.lock().await.clone().ok_or_else(|| {
            GatewayError::NotReady("no connected Bluetooth HFP AudioGateway in PipeWire".into())
        })?;
        AudioGateway1Proxy::builder(&self.shared.conn)
            .path(path)
            .map_err(|e| GatewayError::Cellular(format!("invalid AudioGateway1 path: {e}")))?
            .build()
            .await
            .map_err(|e| GatewayError::Cellular(format!("AudioGateway1 proxy error: {e}")))
    }

    async fn activate_transport_best_effort(&self) {
        let path_opt = self.shared.transport_path.lock().await.clone();
        if let Some(path) = path_opt {
            if let Ok(builder) = AudioGatewayTransport1Proxy::builder(&self.shared.conn).path(path)
            {
                if let Ok(proxy) = builder.build().await {
                    let _ = proxy.activate().await;
                }
            }
        }
    }
}

impl Drop for PipeWireCellularBackend {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.watcher.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        if let Ok(mut guard) = self.shared.ag_watcher.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        if let Ok(mut guard) = self.shared.call_listeners.try_lock() {
            for (_, handle) in guard.drain() {
                handle.abort();
            }
        }
    }
}

fn value_as_str(val: &OwnedValue) -> Option<String> {
    match &**val {
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

fn matches_bt_filter(filter: Option<&str>, props: &HashMap<String, OwnedValue>) -> bool {
    let Some(expected) = filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    props
        .get("Address")
        .and_then(value_as_str)
        .map(|addr| addr.eq_ignore_ascii_case(expected))
        .unwrap_or(false)
}

async fn attach_audio_gateway(
    shared: &Arc<SharedPw>,
    ag_path: OwnedObjectPath,
    has_transport: bool,
) {
    *shared.ag_path.lock().await = Some(ag_path.clone());
    if has_transport {
        *shared.transport_path.lock().await = Some(ag_path.clone());
        spawn_transport_watcher(Arc::clone(shared), ag_path.clone()).await;
    }

    if let Some(prev) = shared.ag_watcher.lock().await.take() {
        prev.abort();
    }

    let ag_shared = Arc::clone(shared);
    let ag_for_task = ag_path.clone();
    let handle = tokio::spawn(async move {
        if let Err(err) = watch_ag_calls(ag_shared, ag_for_task).await {
            warn!(%err, "PipeWire AudioGateway call watcher exited");
        }
    });
    *shared.ag_watcher.lock().await = Some(handle);
}

async fn watch_ag_calls(
    shared: Arc<SharedPw>,
    ag_path: OwnedObjectPath,
) -> Result<(), zbus::Error> {
    info!(%ag_path, "watching PipeWire calls on AudioGateway");
    let obj_mgr = ObjectManagerProxy::builder(&shared.conn)
        .destination(SERVICE)?
        .path(ag_path.clone())?
        .build()
        .await?;

    let mut added = obj_mgr.receive_interfaces_added().await?;
    let mut removed = obj_mgr.receive_interfaces_removed().await?;

    if let Ok(objects) = obj_mgr.get_managed_objects().await {
        for (path, ifaces) in objects {
            if let Some(call_props) = ifaces.get(IFACE_CALL) {
                info!(%path, "discovered active PipeWire Call1");
                spawn_call_watcher(Arc::clone(&shared), path, call_props).await;
            }
        }
    }

    loop {
        tokio::select! {
            Some(sig) = added.next() => {
                if let Ok(args) = sig.args() {
                    let path: OwnedObjectPath = args.object_path().to_owned().into();
                    let ifaces = args.interfaces_and_properties();
                    if let Some(call_props) = ifaces.get(IFACE_CALL) {
                        info!(%path, "PipeWire Call1 added");
                        *shared.last_call_path.lock().await = Some(path.as_str().to_string());
                        shared.call_added_notify.notify_waiters();
                        spawn_call_watcher_ref(Arc::clone(&shared), path, call_props).await;
                    }
                }
            }
            Some(sig) = removed.next() => {
                if let Ok(args) = sig.args() {
                    let path_str = args.object_path().as_str().to_string();
                    let ifaces = args.interfaces();
                    if ifaces.iter().any(|i| i.as_str() == IFACE_CALL) {
                        if let Some(handle) = shared.call_listeners.lock().await.remove(&path_str) {
                            handle.abort();
                        }
                        if let Some(track) = shared.call_tracks.lock().await.remove(&path_str) {
                            let cause = infer_hfp_disconnect_cause(&track, Instant::now());
                            info!(
                                %path_str,
                                ?cause,
                                last_state = %track.last_state,
                                was_active = track.was_active,
                                "PipeWire Call1 removed"
                            );
                            let _ = shared.events_tx.send(CellularEvent::Disconnected {
                                id: CellularCallId(path_str),
                                cause,
                            });
                        }
                    }
                }
            }
            else => break,
        }
    }
    Ok(())
}

async fn discover_initial_objects(shared: &Arc<SharedPw>) -> Result<(), GatewayError> {
    let obj_mgr = ObjectManagerProxy::builder(&shared.conn)
        .destination(SERVICE)
        .and_then(|b| b.path(ROOT_PATH))
        .map_err(|e| GatewayError::Cellular(format!("ObjectManager builder error: {e}")))?
        .build()
        .await
        .map_err(|e| GatewayError::Cellular(format!("failed to build ObjectManager: {e}")))?;

    let objects = obj_mgr.get_managed_objects().await.map_err(|e| {
        GatewayError::NotReady(format!(
            "org.pipewire.Telephony unavailable (requires PipeWire >= 1.4): {e}"
        ))
    })?;

    for (path, ifaces) in objects {
        if let Some(ag_props) = ifaces.get(IFACE_AG) {
            if matches_bt_filter(shared.cfg.bluetooth_address.as_deref(), ag_props) {
                info!(%path, "discovered PipeWire HFP AudioGateway");
                let has_transport = ifaces.contains_key(IFACE_TRANSPORT);
                attach_audio_gateway(shared, path.clone(), has_transport).await;
                let _ = shared.events_tx.send(CellularEvent::BackendReady);
            }
        }
        if let Some(call_props) = ifaces.get(IFACE_CALL) {
            spawn_call_watcher(Arc::clone(shared), path, call_props).await;
        }
    }
    Ok(())
}

async fn watch_dbus(shared: Arc<SharedPw>) -> Result<(), zbus::Error> {
    let obj_mgr = ObjectManagerProxy::builder(&shared.conn)
        .destination(SERVICE)?
        .path(ROOT_PATH)?
        .build()
        .await?;

    let mut added = obj_mgr.receive_interfaces_added().await?;
    let mut removed = obj_mgr.receive_interfaces_removed().await?;

    loop {
        tokio::select! {
            Some(sig) = added.next() => {
                if let Ok(args) = sig.args() {
                    let path: OwnedObjectPath = args.object_path().to_owned().into();
                    let ifaces = args.interfaces_and_properties();
                    if let Some(ag_props) = ifaces.get(IFACE_AG) {
                        if matches_bt_filter_ref(shared.cfg.bluetooth_address.as_deref(), ag_props) {
                            info!(%path, "PipeWire HFP AudioGateway connected");
                            let has_transport = ifaces.contains_key(IFACE_TRANSPORT);
                            attach_audio_gateway(&shared, path.clone(), has_transport).await;
                            let _ = shared.events_tx.send(CellularEvent::BackendReady);
                        }
                    } else if ifaces.contains_key(IFACE_TRANSPORT) {
                        *shared.transport_path.lock().await = Some(path.clone());
                        spawn_transport_watcher(Arc::clone(&shared), path.clone()).await;
                    }
                    if ifaces.contains_key(IFACE_CALL) {
                        *shared.last_call_path.lock().await = Some(path.as_str().to_string());
                        shared.call_added_notify.notify_waiters();
                    }
                    if let Some(call_props) = ifaces.get(IFACE_CALL) {
                        spawn_call_watcher_ref(Arc::clone(&shared), path, call_props).await;
                    }
                }
            }
            Some(sig) = removed.next() => {
                if let Ok(args) = sig.args() {
                    let path_str = args.object_path().as_str().to_string();
                    let ifaces = args.interfaces();
                    if ifaces.iter().any(|i| i.as_str() == IFACE_CALL) {
                        if let Some(handle) = shared.call_listeners.lock().await.remove(&path_str) {
                            handle.abort();
                        }
                        if let Some(track) = shared.call_tracks.lock().await.remove(&path_str) {
                            let cause = infer_hfp_disconnect_cause(&track, Instant::now());
                            info!(
                                %path_str,
                                ?cause,
                                last_state = %track.last_state,
                                was_active = track.was_active,
                                "PipeWire Call1 disconnected"
                            );
                            let _ = shared.events_tx.send(CellularEvent::Disconnected {
                                id: CellularCallId(path_str.clone()),
                                cause,
                            });
                        }
                    }
                    if ifaces.iter().any(|i| i.as_str() == IFACE_AG) {
                        let mut ag = shared.ag_path.lock().await;
                        if ag.as_ref().map(|p| p.as_str()) == Some(path_str.as_str()) {
                            *ag = None;
                            *shared.transport_path.lock().await = None;
                            if let Some(prev) = shared.ag_watcher.lock().await.take() {
                                prev.abort();
                            }
                            warn!(%path_str, "PipeWire HFP AudioGateway removed");
                            let _ = shared.events_tx.send(CellularEvent::BackendLost {
                                reason: format!("AudioGateway {path_str} disconnected"),
                            });
                        }
                    }
                    if ifaces.iter().any(|i| i.as_str() == IFACE_TRANSPORT) {
                        let mut tr = shared.transport_path.lock().await;
                        if tr.as_ref().map(|p| p.as_str()) == Some(path_str.as_str()) {
                            *tr = None;
                        }
                    }
                }
            }
            else => break,
        }
    }
    Ok(())
}

fn matches_bt_filter_ref(filter: Option<&str>, props: &HashMap<&str, Value<'_>>) -> bool {
    let Some(expected) = filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    props
        .get("Address")
        .and_then(|v| match v {
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        })
        .map(|addr| addr.eq_ignore_ascii_case(expected))
        .unwrap_or(false)
}

async fn spawn_transport_watcher(shared: Arc<SharedPw>, path: OwnedObjectPath) {
    tokio::spawn(async move {
        let Ok(builder) = PropertiesProxy::builder(&shared.conn).destination(SERVICE) else {
            return;
        };
        let Ok(builder) = builder.path(path) else {
            return;
        };
        let Ok(props) = builder.build().await else {
            return;
        };
        let Ok(mut changes) = props.receive_properties_changed().await else {
            return;
        };
        while let Some(sig) = changes.next().await {
            if let Ok(args) = sig.args() {
                if args.interface_name().as_str() == IFACE_TRANSPORT {
                    if let Some(Value::Str(state)) = args.changed_properties().get("State") {
                        if state.as_str() == "active" {
                            for track in shared.call_tracks.lock().await.values_mut() {
                                track.had_audio = true;
                            }
                            let _ = shared.events_tx.send(CellularEvent::AudioReady);
                        }
                    }
                }
            }
        }
    });
}

async fn spawn_call_watcher(
    shared: Arc<SharedPw>,
    path: OwnedObjectPath,
    props: &HashMap<String, OwnedValue>,
) {
    let state = props
        .get("State")
        .and_then(value_as_str)
        .unwrap_or_default();
    let caller = props
        .get("LineIdentification")
        .and_then(value_as_str)
        .unwrap_or_default();
    emit_call_state(&shared, path.as_str(), &state, &caller).await;
    spawn_call_prop_listener(shared, path).await;
}

async fn spawn_call_watcher_ref(
    shared: Arc<SharedPw>,
    path: OwnedObjectPath,
    props: &HashMap<&str, Value<'_>>,
) {
    let state = props
        .get("State")
        .and_then(|v| match v {
            Value::Str(s) => Some(s.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    let caller = props
        .get("LineIdentification")
        .and_then(|v| match v {
            Value::Str(s) => Some(s.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    emit_call_state(&shared, path.as_str(), &state, &caller).await;
    spawn_call_prop_listener(shared, path).await;
}

async fn emit_call_state(shared: &Arc<SharedPw>, path_str: &str, state: &str, caller: &str) {
    info!(%path_str, %state, %caller, "PipeWire Call1 event");
    let id = CellularCallId(path_str.to_string());
    let now = Instant::now();
    let ev = match state {
        "incoming" | "dialing" | "alerting" | "active" => {
            let mut tracks = shared.call_tracks.lock().await;
            tracks
                .entry(path_str.to_string())
                .and_modify(|track| {
                    track.last_state = state.to_string();
                    if state == "alerting" && track.alerting_at.is_none() {
                        track.alerting_at = Some(now);
                    }
                    if state == "active" {
                        track.was_active = true;
                    }
                })
                .or_insert_with(|| CallTrack::new(state, now));
            match state {
                "incoming" => Some(CellularEvent::IncomingCall {
                    id,
                    caller_id: caller.to_string(),
                }),
                "dialing" => Some(CellularEvent::Dialing { id }),
                "alerting" => Some(CellularEvent::Alerting { id }),
                "active" => Some(CellularEvent::Active { id }),
                _ => None,
            }
        }
        "disconnected" => {
            if let Some(track) = shared.call_tracks.lock().await.remove(path_str) {
                let cause = infer_hfp_disconnect_cause(&track, now);
                info!(
                    %path_str,
                    ?cause,
                    last_state = %track.last_state,
                    was_active = track.was_active,
                    "PipeWire Call1 disconnected"
                );
                Some(CellularEvent::Disconnected { id, cause })
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(event) = ev {
        let _ = shared.events_tx.send(event);
    }
}

async fn spawn_call_prop_listener(shared: Arc<SharedPw>, path: OwnedObjectPath) {
    let key = path.as_str().to_string();
    let listener_shared = Arc::clone(&shared);
    let handle = tokio::spawn(async move {
        let path_str = path.as_str().to_string();
        let Ok(builder) = PropertiesProxy::builder(&listener_shared.conn).destination(SERVICE)
        else {
            return;
        };
        let Ok(builder) = builder.path(path) else {
            return;
        };
        let Ok(props) = builder.build().await else {
            return;
        };
        let Ok(mut changes) = props.receive_properties_changed().await else {
            return;
        };
        while let Some(sig) = changes.next().await {
            if let Ok(args) = sig.args() {
                if args.interface_name().as_str() == IFACE_CALL {
                    if let Some(Value::Str(state)) = args.changed_properties().get("State") {
                        let st = state.as_str();
                        debug!(%path_str, state = %st, "PipeWire Call1 state changed");
                        emit_call_state(&listener_shared, &path_str, st, "").await;
                        if st == "disconnected" {
                            break;
                        }
                    }
                }
            }
        }
    });
    if let Some(prev) = shared.call_listeners.lock().await.insert(key, handle) {
        prev.abort();
    }
}

#[async_trait]
impl CellularBackend for PipeWireCellularBackend {
    async fn dial(&self, number: &str) -> Result<CellularCallId, GatewayError> {
        let ag = self.current_ag().await?;
        *self.shared.last_call_path.lock().await = None;
        ag.dial(number)
            .await
            .map_err(|e| GatewayError::Cellular(format!("PipeWire Dial({number}) failed: {e}")))?;
        self.activate_transport_best_effort().await;

        // PipeWire 1.6 AudioGateway1.Dial returns void; the Call1 path arrives via InterfacesAdded.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let notified = self.shared.call_added_notify.notified();
            if let Some(path_str) = self.shared.last_call_path.lock().await.take() {
                let now = Instant::now();
                self.shared
                    .call_tracks
                    .lock()
                    .await
                    .entry(path_str.clone())
                    .or_insert_with(|| CallTrack::new("dialing", now));
                return Ok(CellularCallId(path_str));
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                break;
            }
        }

        Ok(CellularCallId(String::new()))
    }

    async fn answer(&self, id: &CellularCallId) -> Result<(), GatewayError> {
        let proxy = Call1Proxy::builder(&self.shared.conn)
            .path(id.0.as_str())
            .map_err(|e| GatewayError::InvalidArgument(format!("invalid call path {}: {e}", id)))?
            .build()
            .await
            .map_err(|e| GatewayError::Cellular(format!("Call1 proxy error: {e}")))?;
        proxy
            .answer()
            .await
            .map_err(|e| GatewayError::Cellular(format!("PipeWire Answer failed: {e}")))?;
        self.activate_transport_best_effort().await;
        Ok(())
    }

    async fn hangup(&self, id: Option<&CellularCallId>) -> Result<(), GatewayError> {
        match id {
            Some(target) if target.0.starts_with('/') => {
                let res = async {
                    let proxy = Call1Proxy::builder(&self.shared.conn)
                        .path(target.0.as_str())
                        .map_err(|e| {
                            GatewayError::InvalidArgument(format!(
                                "invalid call path {}: {e}",
                                target
                            ))
                        })?
                        .build()
                        .await
                        .map_err(|e| GatewayError::Cellular(format!("Call1 proxy error: {e}")))?;
                    proxy
                        .hangup()
                        .await
                        .map_err(|e| GatewayError::Cellular(format!("PipeWire Hangup failed: {e}")))
                }
                .await;
                if let Err(err) = res {
                    warn!(%target, %err, "Call1 hangup failed; falling back to HangupAll");
                    self.hangup_all().await
                } else {
                    Ok(())
                }
            }
            _ => self.hangup_all().await,
        }
    }

    async fn hangup_all(&self) -> Result<(), GatewayError> {
        if self.shared.call_tracks.lock().await.is_empty() {
            return Ok(());
        }
        let ag = self.current_ag().await?;
        match tokio::time::timeout(Duration::from_secs(3), ag.hangup_all()).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(GatewayError::Cellular(format!(
                "PipeWire HangupAll failed: {e}"
            ))),
            Err(_) => Err(GatewayError::Timeout("PipeWire HangupAll timed out".into())),
        }
    }

    async fn send_dtmf(&self, digits: &str) -> Result<(), GatewayError> {
        let ag = self.current_ag().await?;
        ag.send_tones(digits)
            .await
            .map_err(|e| GatewayError::Cellular(format!("PipeWire SendTones failed: {e}")))?;
        Ok(())
    }

    fn subscribe(&self) -> broadcast::Receiver<CellularEvent> {
        self.shared.events_tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_hfp_disconnect_causes() {
        let base = Instant::now();

        let answered = CallTrack {
            last_state: "active".into(),
            started_at: base,
            alerting_at: Some(base + Duration::from_secs(1)),
            was_active: true,
            had_audio: true,
        };
        assert_eq!(
            infer_hfp_disconnect_cause(&answered, base + Duration::from_secs(15)),
            DisconnectCause::NormalClearing
        );

        let incoming = CallTrack::new("incoming", base);
        assert_eq!(
            infer_hfp_disconnect_cause(&incoming, base + Duration::from_secs(5)),
            DisconnectCause::NormalClearing
        );

        let alerting_busy = CallTrack {
            last_state: "alerting".into(),
            started_at: base,
            alerting_at: Some(base + Duration::from_secs(1)),
            was_active: false,
            had_audio: true,
        };
        assert_eq!(
            infer_hfp_disconnect_cause(&alerting_busy, base + Duration::from_secs(8)),
            DisconnectCause::UserBusy
        );

        assert_eq!(
            infer_hfp_disconnect_cause(&alerting_busy, base + Duration::from_secs(26)),
            DisconnectCause::NoAnswer
        );

        let dialing_fast_fail = CallTrack {
            last_state: "dialing".into(),
            started_at: base,
            alerting_at: None,
            was_active: false,
            had_audio: false,
        };
        assert_eq!(
            infer_hfp_disconnect_cause(&dialing_fast_fail, base + Duration::from_millis(500)),
            DisconnectCause::TemporaryFailure
        );

        let dialing_busy = CallTrack {
            last_state: "dialing".into(),
            started_at: base,
            alerting_at: None,
            was_active: false,
            had_audio: true,
        };
        assert_eq!(
            infer_hfp_disconnect_cause(&dialing_busy, base + Duration::from_secs(3)),
            DisconnectCause::UserBusy
        );
    }
}
