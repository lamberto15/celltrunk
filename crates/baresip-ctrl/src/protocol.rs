//! `baresip` `ctrl_tcp` JSON message types and SIP URI/response helpers.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Outbound JSON command sent to `baresip` over `ctrl_tcp`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CtrlCommand {
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// Response returned by `baresip` for a [`CtrlCommand`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CtrlResponse {
    pub response: bool,
    pub ok: bool,
    #[serde(default)]
    pub data: String,
    #[serde(default)]
    pub token: Option<String>,
}

/// Asynchronous event emitted by `baresip` over `ctrl_tcp`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CtrlEvent {
    pub event: bool,
    #[serde(default)]
    pub class: Option<String>,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub accountaor: Option<String>,
    #[serde(default)]
    pub cuser: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub peeruri: Option<String>,
    #[serde(default)]
    pub contacturi: Option<String>,
    #[serde(default)]
    pub localuri: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub param: Option<String>,
}

/// Either a command response or an asynchronous event decoded from a `ctrl_tcp` netstring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtrlMessage {
    Response(CtrlResponse),
    Event(CtrlEvent),
}

impl CtrlMessage {
    pub fn parse_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let value: Value = serde_json::from_slice(bytes)?;
        if value.get("response").and_then(Value::as_bool) == Some(true) {
            let resp: CtrlResponse = serde_json::from_value(value)?;
            Ok(Self::Response(resp))
        } else {
            let ev: CtrlEvent = serde_json::from_value(value)?;
            Ok(Self::Event(ev))
        }
    }
}

/// Extract the SIP user part from a URI such as `sip:+15550001111@192.0.2.10:5070;transport=udp`
/// or `<sip:alice@example.com>`.
pub fn extract_sip_user(uri: &str) -> Option<String> {
    let trimmed = uri.trim().trim_start_matches('<').trim_end_matches('>');
    let after_scheme = trimmed
        .strip_prefix("sip:")
        .or_else(|| trimmed.strip_prefix("sips:"))
        .unwrap_or(trimmed);
    let user_part = after_scheme.split('@').next()?.trim();
    let user_no_params = user_part.split(';').next()?.trim();
    if user_no_params.is_empty() {
        None
    } else {
        Some(user_no_params.to_string())
    }
}

/// Sanitize a cellular caller ID string into a safe SIP URI userinfo string.
pub fn sanitize_sip_user(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_' | '.'))
        .collect();
    if cleaned.is_empty() {
        "anonymous".to_string()
    } else {
        cleaned
    }
}

/// Parse the call ID printed by `baresip`'s `/dial` command (`"call id: <id>\n"`).
pub fn parse_dial_call_id(data: &str) -> Option<String> {
    for line in data.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("call id:") {
            let id = rest.trim();
            if !id.is_empty() {
                // Preserve original casing from the line.
                let orig = line.trim();
                let orig_rest = orig.split_once(':').map(|(_, r)| r.trim()).unwrap_or(id);
                return Some(orig_rest.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_baresip_v4_14_messages() {
        let incoming = br#"{"event":true,"class":"call","type":"CALL_INCOMING","accountaor":"sip:g00000000000000000000000000000001@192.0.2.10:54902","cuser":"g00000000000000000000000000000001","direction":"incoming","peeruri":"sip:proxy@192.0.2.10:54902","contacturi":"sip:kam@192.0.2.10:54902","localuri":"sip:+15550001111@192.0.2.10:62467","id":"test-call-1@192.0.2.10","param":"sip:proxy@192.0.2.10:54902"}"#;
        match CtrlMessage::parse_json(incoming).unwrap() {
            CtrlMessage::Event(ev) => {
                assert_eq!(ev.event_type, "CALL_INCOMING");
                assert_eq!(ev.id.as_deref(), Some("test-call-1@192.0.2.10"));
                assert_eq!(
                    extract_sip_user(ev.localuri.as_deref().unwrap()).as_deref(),
                    Some("+15550001111")
                );
            }
            other => panic!("unexpected: {other:?}"),
        }

        let resp = br#"{"response":true,"ok":true,"data":"call uri: sip:did100@192.0.2.10:54902\ncall id: 9196deeb3a399a32\n","token":"d1"}"#;
        match CtrlMessage::parse_json(resp).unwrap() {
            CtrlMessage::Response(r) => {
                assert!(r.ok);
                assert_eq!(r.token.as_deref(), Some("d1"));
                assert_eq!(
                    parse_dial_call_id(&r.data).as_deref(),
                    Some("9196deeb3a399a32")
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn sanitizes_caller_id_for_sip_uri() {
        assert_eq!(sanitize_sip_user("+1 (415) 555-1234"), "+1415555-1234");
        assert_eq!(sanitize_sip_user("   "), "anonymous");
    }
}
