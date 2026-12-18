//! oFono Bluetooth HFP fallback backend (`org.ofono`) over system D-Bus.

use crate::OfonoConfig;
use async_trait::async_trait;
use futures_util::StreamExt;
use gateway_core::{CellularBackend, CellularCallId, CellularEvent, DisconnectCause, GatewayError};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};
use tracing::{debug, info, warn};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

#[zbus::proxy(
    interface = "org.ofono.Manager",
    default_service = "org.ofono",
    default_path = "/"
)]
trait OfonoManager {
    fn get_modems(&self) -> zbus::Result<Vec<(OwnedObjectPath, HashMap<String, OwnedValue>)>>;
    #[zbus(signal)]
    fn modem_added(
        &self,
        path: OwnedObjectPath,
        properties: HashMap<String, OwnedValue>,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    fn modem_removed(&self, path: OwnedObjectPath) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.ofono.VoiceCallManager",
    default_service = "org.ofono"
)]
trait VoiceCallManager {
    fn dial(&self, number: &str, hide_callerid: &str) -> zbus::Result<OwnedObjectPath>;
    fn hangup_all(&self) -> zbus::Result<()>;
    fn send_tones(&self, tones: &str) -> zbus::Result<()>;
    fn get_calls(&self) -> zbus::Result<Vec<(OwnedObjectPath, HashMap<String, OwnedValue>)>>;
    #[zbus(signal)]
    fn call_added(
        &self,
        path: OwnedObjectPath,
        properties: HashMap<String, OwnedValue>,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    fn call_removed(&self, path: OwnedObjectPath) -> zbus::Result<()>;
}

#[zbus::proxy(interface = "org.ofono.VoiceCall", default_service = "org.ofono")]
trait VoiceCall {
    fn answer(&self) -> zbus::Result<()>;
    fn hangup(&self) -> zbus::Result<()>;
    #[zbus(signal)]
    fn property_changed(&self, name: String, value: OwnedValue) -> zbus::Result<()>;
    #[zbus(signal)]
    fn disconnect_reason(&self, reason: String) -> zbus::Result<()>;
}

struct SharedOfono {
    conn: zbus::Connection,
    cfg: OfonoConfig,
    modem_path: Mutex<Option<OwnedObjectPath>>,
    active_calls: Mutex<HashSet<String>>,
    last_reasons: Mutex<HashMap<String, DisconnectCause>>,
    events_tx: broadcast::Sender<CellularEvent>,
}

pub struct OfonoCellularBackend {
    shared: Arc<SharedOfono>,
    watcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl OfonoCellularBackend {
    pub async fn connect(cfg: OfonoConfig) -> Result<Self, GatewayError> {
        let conn = zbus::Connection::system().await.map_err(|e| {
            GatewayError::Cellular(format!("failed to connect to system D-Bus: {e}"))
        })?;
        let (events_tx, _) = broadcast::channel(128);
        let shared = Arc::new(SharedOfono {
            conn,
            cfg,
            modem_path: Mutex::new(None),
            active_calls: Mutex::new(HashSet::new()),
            last_reasons: Mutex::new(HashMap::new()),
            events_tx,
        });

        discover_modem(&shared).await?;

        let watcher_shared = Arc::clone(&shared);
        let watcher = tokio::spawn(async move {
            if let Err(err) = watch_ofono(watcher_shared).await {
                warn!(%err, "oFono D-Bus watcher exited");
            }
        });

        Ok(Self {
            shared,
            watcher: Mutex::new(Some(watcher)),
        })
    }

    async fn current_vcm(&self) -> Result<VoiceCallManagerProxy<'_>, GatewayError> {
        let path = self
            .shared
            .modem_path
            .lock()
            .await
            .clone()
            .ok_or_else(|| GatewayError::NotReady("no active oFono HFP modem".into()))?;
        VoiceCallManagerProxy::builder(&self.shared.conn)
            .path(path)
            .map_err(|e| GatewayError::Cellular(format!("invalid oFono modem path: {e}")))?
            .build()
            .await
            .map_err(|e| GatewayError::Cellular(format!("VoiceCallManager proxy error: {e}")))
    }
}

impl Drop for OfonoCellularBackend {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.watcher.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

fn val_str(v: &OwnedValue) -> Option<String> {
    match &**v {
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

fn modem_matches(cfg: &OfonoConfig, path: &str, props: &HashMap<String, OwnedValue>) -> bool {
    if let Some(explicit) = cfg.modem_path.as_deref().filter(|s| !s.trim().is_empty()) {
        return path == explicit.trim();
    }
    let is_hfp = props
        .get("Type")
        .and_then(val_str)
        .map(|t| t == "hfp")
        .unwrap_or(false);
    if !is_hfp {
        return false;
    }
    if let Some(bt) = cfg
        .bluetooth_address
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let normalized = bt.trim().replace(':', "_").to_ascii_uppercase();
        return path.to_ascii_uppercase().contains(&normalized);
    }
    true
}

async fn discover_modem(shared: &Arc<SharedOfono>) -> Result<(), GatewayError> {
    let mgr = OfonoManagerProxy::new(&shared.conn)
        .await
        .map_err(|e| GatewayError::Cellular(format!("oFono Manager proxy error: {e}")))?;
    let modems = mgr
        .get_modems()
        .await
        .map_err(|e| GatewayError::NotReady(format!("org.ofono unavailable: {e}")))?;

    for (path, props) in modems {
        if modem_matches(&shared.cfg, path.as_str(), &props) {
            info!(%path, "discovered oFono HFP modem");
            *shared.modem_path.lock().await = Some(path.clone());
            let _ = shared.events_tx.send(CellularEvent::BackendReady);
            spawn_vcm_watcher(Arc::clone(shared), path).await;
            break;
        }
    }
    Ok(())
}

async fn watch_ofono(shared: Arc<SharedOfono>) -> Result<(), zbus::Error> {
    let mgr = OfonoManagerProxy::new(&shared.conn).await?;
    let mut added = mgr.receive_modem_added().await?;
    let mut removed = mgr.receive_modem_removed().await?;

    loop {
        tokio::select! {
            Some(sig) = added.next() => {
                if let Ok(args) = sig.args() {
                    if modem_matches(&shared.cfg, args.path.as_str(), &args.properties)
                        && shared.modem_path.lock().await.is_none()
                    {
                        info!(path = %args.path, "oFono HFP modem added");
                        *shared.modem_path.lock().await = Some(args.path.clone());
                        let _ = shared.events_tx.send(CellularEvent::BackendReady);
                        spawn_vcm_watcher(Arc::clone(&shared), args.path).await;
                    }
                }
            }
            Some(sig) = removed.next() => {
                if let Ok(args) = sig.args() {
                    let mut mp = shared.modem_path.lock().await;
                    if mp.as_ref().map(|p| p.as_str()) == Some(args.path.as_str()) {
                        *mp = None;
                        warn!(path = %args.path, "oFono HFP modem removed");
                        let _ = shared.events_tx.send(CellularEvent::BackendLost {
                            reason: format!("oFono modem {} removed", args.path),
                        });
                    }
                }
            }
            else => break,
        }
    }
    Ok(())
}

async fn spawn_vcm_watcher(shared: Arc<SharedOfono>, modem_path: OwnedObjectPath) {
    tokio::spawn(async move {
        let Ok(builder) = VoiceCallManagerProxy::builder(&shared.conn).path(modem_path.clone())
        else {
            return;
        };
        let Ok(vcm) = builder.build().await else {
            return;
        };

        if let Ok(existing) = vcm.get_calls().await {
            for (call_path, props) in existing {
                handle_call_added(&shared, call_path, &props).await;
            }
        }

        let Ok(mut added) = vcm.receive_call_added().await else {
            return;
        };
        let Ok(mut removed) = vcm.receive_call_removed().await else {
            return;
        };

        loop {
            tokio::select! {
                Some(sig) = added.next() => {
                    if let Ok(args) = sig.args() {
                        handle_call_added(&shared, args.path, &args.properties).await;
                    }
                }
                Some(sig) = removed.next() => {
                    if let Ok(args) = sig.args() {
                        let path_str = args.path.as_str().to_string();
                        if shared.active_calls.lock().await.remove(&path_str) {
                            let cause = shared
                                .last_reasons
                                .lock()
                                .await
                                .remove(&path_str)
                                .unwrap_or(DisconnectCause::NormalClearing);
                            let _ = shared.events_tx.send(CellularEvent::Disconnected {
                                id: CellularCallId(path_str),
                                cause,
                            });
                        }
                    }
                }
                else => break,
            }
        }
    });
}

async fn handle_call_added(
    shared: &Arc<SharedOfono>,
    call_path: OwnedObjectPath,
    props: &HashMap<String, OwnedValue>,
) {
    let state = props.get("State").and_then(val_str).unwrap_or_default();
    let caller = props
        .get("LineIdentification")
        .and_then(val_str)
        .unwrap_or_default();
    emit_ofono_state(shared, call_path.as_str(), &state, &caller).await;

    let shared_clone = Arc::clone(shared);
    tokio::spawn(async move {
        let path_str = call_path.as_str().to_string();
        let Ok(builder) = VoiceCallProxy::builder(&shared_clone.conn).path(call_path) else {
            return;
        };
        let Ok(vc) = builder.build().await else {
            return;
        };
        let Ok(mut prop_stream) = vc.receive_property_changed().await else {
            return;
        };
        let Ok(mut reason_stream) = vc.receive_disconnect_reason().await else {
            return;
        };

        loop {
            tokio::select! {
                Some(sig) = reason_stream.next() => {
                    if let Ok(args) = sig.args() {
                        let cause = DisconnectCause::from_str_lossy(&args.reason);
                        shared_clone
                            .last_reasons
                            .lock()
                            .await
                            .insert(path_str.clone(), cause);
                    }
                }
                Some(sig) = prop_stream.next() => {
                    if let Ok(args) = sig.args() {
                        if args.name == "State" {
                            if let Some(st) = val_str(&args.value) {
                                debug!(%path_str, state = %st, "oFono VoiceCall state changed");
                                emit_ofono_state(&shared_clone, &path_str, &st, "").await;
                            }
                        }
                    }
                }
                else => break,
            }
        }
    });
}

async fn emit_ofono_state(shared: &Arc<SharedOfono>, path_str: &str, state: &str, caller: &str) {
    let id = CellularCallId(path_str.to_string());
    shared
        .active_calls
        .lock()
        .await
        .insert(path_str.to_string());
    let ev = match state {
        "incoming" | "waiting" => Some(CellularEvent::IncomingCall {
            id,
            caller_id: caller.to_string(),
        }),
        "dialing" => Some(CellularEvent::Dialing { id }),
        "alerting" => Some(CellularEvent::Alerting { id }),
        "active" => {
            let _ = shared.events_tx.send(CellularEvent::Active { id });
            let _ = shared.events_tx.send(CellularEvent::AudioReady);
            None
        }
        "disconnected" => {
            shared.active_calls.lock().await.remove(path_str);
            let cause = shared
                .last_reasons
                .lock()
                .await
                .remove(path_str)
                .unwrap_or(DisconnectCause::NormalClearing);
            Some(CellularEvent::Disconnected { id, cause })
        }
        _ => None,
    };
    if let Some(event) = ev {
        let _ = shared.events_tx.send(event);
    }
}

#[async_trait]
impl CellularBackend for OfonoCellularBackend {
    async fn dial(&self, number: &str) -> Result<CellularCallId, GatewayError> {
        let vcm = self.current_vcm().await?;
        let call_path = vcm
            .dial(number, "default")
            .await
            .map_err(|e| GatewayError::Cellular(format!("oFono Dial({number}) failed: {e}")))?;
        let path_str = call_path.as_str().to_string();
        self.shared
            .active_calls
            .lock()
            .await
            .insert(path_str.clone());
        Ok(CellularCallId(path_str))
    }

    async fn answer(&self, id: &CellularCallId) -> Result<(), GatewayError> {
        let vc = VoiceCallProxy::builder(&self.shared.conn)
            .path(id.0.as_str())
            .map_err(|e| GatewayError::InvalidArgument(format!("invalid call path {}: {e}", id)))?
            .build()
            .await
            .map_err(|e| GatewayError::Cellular(format!("VoiceCall proxy error: {e}")))?;
        vc.answer()
            .await
            .map_err(|e| GatewayError::Cellular(format!("oFono Answer failed: {e}")))?;
        Ok(())
    }

    async fn hangup(&self, id: Option<&CellularCallId>) -> Result<(), GatewayError> {
        match id {
            Some(target) => {
                let vc = VoiceCallProxy::builder(&self.shared.conn)
                    .path(target.0.as_str())
                    .map_err(|e| {
                        GatewayError::InvalidArgument(format!("invalid call path {}: {e}", target))
                    })?
                    .build()
                    .await
                    .map_err(|e| GatewayError::Cellular(format!("VoiceCall proxy error: {e}")))?;
                vc.hangup()
                    .await
                    .map_err(|e| GatewayError::Cellular(format!("oFono Hangup failed: {e}")))?;
                Ok(())
            }
            None => self.hangup_all().await,
        }
    }

    async fn hangup_all(&self) -> Result<(), GatewayError> {
        let vcm = self.current_vcm().await?;
        vcm.hangup_all()
            .await
            .map_err(|e| GatewayError::Cellular(format!("oFono HangupAll failed: {e}")))?;
        Ok(())
    }

    async fn send_dtmf(&self, digits: &str) -> Result<(), GatewayError> {
        let vcm = self.current_vcm().await?;
        vcm.send_tones(digits)
            .await
            .map_err(|e| GatewayError::Cellular(format!("oFono SendTones failed: {e}")))?;
        Ok(())
    }

    fn subscribe(&self) -> broadcast::Receiver<CellularEvent> {
        self.shared.events_tx.subscribe()
    }
}
