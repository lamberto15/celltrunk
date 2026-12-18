//! Q.850 / SIP disconnect cause mapping.

use serde::{Deserialize, Serialize};

/// Canonical call disconnect / rejection causes mapped between GSM/HFP and SIP/Q.850.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisconnectCause {
    /// Q.850 cause 1: Unallocated / invalid number (SIP 404 Not Found).
    InvalidNumber,
    /// Q.850 cause 16: Normal call clearing.
    NormalClearing,
    /// Q.850 cause 17: User busy (SIP 486 Busy Here).
    UserBusy,
    /// Q.850 cause 19: No answer from user (SIP 480 Temporarily Unavailable).
    NoAnswer,
    /// Q.850 cause 21: Call rejected (SIP 603 Decline).
    CallRejected,
    /// Q.850 cause 34: No circuit/channel available (SIP 503 Service Unavailable).
    CircuitCongestion,
    /// Q.850 cause 41: Temporary failure / Bluetooth link lost (SIP 503 Service Unavailable).
    TemporaryFailure,
    /// Q.850 cause 31: Normal, unspecified (SIP 500 Server Internal Error).
    Unspecified,
}

impl DisconnectCause {
    /// ITU-T Q.850 numeric cause code.
    pub fn q850_code(self) -> u16 {
        match self {
            Self::InvalidNumber => 1,
            Self::NormalClearing => 16,
            Self::UserBusy => 17,
            Self::NoAnswer => 19,
            Self::CallRejected => 21,
            Self::CircuitCongestion => 34,
            Self::TemporaryFailure => 41,
            Self::Unspecified => 31,
        }
    }

    /// Q.850 text label used in RFC 3326 `Reason` headers.
    pub fn q850_text(self) -> &'static str {
        match self {
            Self::InvalidNumber => "UNALLOCATED_NUMBER",
            Self::NormalClearing => "NORMAL_CLEARING",
            Self::UserBusy => "USER_BUSY",
            Self::NoAnswer => "NO_ANSWER",
            Self::CallRejected => "CALL_REJECTED",
            Self::CircuitCongestion => "NORMAL_CIRCUIT_CONGESTION",
            Self::TemporaryFailure => "TEMPORARY_FAILURE",
            Self::Unspecified => "NORMAL_UNSPECIFIED",
        }
    }

    /// Formatted RFC 3326 Q.850 `Reason` header value.
    pub fn q850_reason_header(self) -> String {
        format!(
            "Q.850;cause={};text=\"{}\"",
            self.q850_code(),
            self.q850_text()
        )
    }

    /// SIP status code when rejecting an unanswered `INVITE`.
    pub fn sip_reject_code(self) -> u16 {
        match self {
            Self::InvalidNumber => 404,
            Self::NormalClearing => 480,
            Self::UserBusy => 486,
            Self::NoAnswer => 480,
            Self::CallRejected => 603,
            Self::CircuitCongestion | Self::TemporaryFailure => 503,
            Self::Unspecified => 500,
        }
    }

    /// Standard SIP reason phrase matching [`Self::sip_reject_code`].
    pub fn sip_reason_phrase(self) -> &'static str {
        match self {
            Self::InvalidNumber => "Not Found",
            Self::NormalClearing | Self::NoAnswer => "Temporarily Unavailable",
            Self::UserBusy => "Busy Here",
            Self::CallRejected => "Decline",
            Self::CircuitCongestion | Self::TemporaryFailure => "Service Unavailable",
            Self::Unspecified => "Server Internal Error",
        }
    }

    /// Parse a cause hint from CLI/HTTP/baresip strings into a [`DisconnectCause`].
    pub fn from_str_lossy(raw: &str) -> Self {
        let s = raw.trim().to_ascii_lowercase();
        if s.contains("busy") || s.contains("486") || s.contains("cause=17") {
            Self::UserBusy
        } else if s.contains("no_answer")
            || s.contains("no answer")
            || s.contains("timeout")
            || s.contains("480")
            || s.contains("cause=19")
        {
            Self::NoAnswer
        } else if s.contains("reject")
            || s.contains("decline")
            || s.contains("603")
            || s.contains("cause=21")
        {
            Self::CallRejected
        } else if s.contains("congestion") || s.contains("cause=34") {
            Self::CircuitCongestion
        } else if s.contains("unavailable")
            || s.contains("temporary")
            || s.contains("503")
            || s.contains("network")
            || s.contains("bluetooth")
            || s.contains("cause=41")
        {
            Self::TemporaryFailure
        } else if s.contains("invalid")
            || s.contains("unallocated")
            || s.contains("404")
            || s.contains("cause=1")
        {
            Self::InvalidNumber
        } else if s.contains("normal")
            || s.contains("remote")
            || s.contains("local")
            || s.contains("cancel")
            || s.contains("bye")
            || s.contains("cause=16")
            || s.is_empty()
        {
            Self::NormalClearing
        } else {
            Self::Unspecified
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DisconnectCause;

    #[test]
    fn maps_q850_and_sip_codes() {
        assert_eq!(DisconnectCause::InvalidNumber.q850_code(), 1);
        assert_eq!(DisconnectCause::InvalidNumber.sip_reject_code(), 404);
        assert_eq!(DisconnectCause::NormalClearing.q850_code(), 16);
        assert_eq!(
            DisconnectCause::NormalClearing.q850_reason_header(),
            "Q.850;cause=16;text=\"NORMAL_CLEARING\""
        );
        assert_eq!(DisconnectCause::UserBusy.q850_code(), 17);
        assert_eq!(DisconnectCause::UserBusy.sip_reject_code(), 486);
        assert_eq!(DisconnectCause::NoAnswer.q850_code(), 19);
        assert_eq!(DisconnectCause::NoAnswer.sip_reject_code(), 480);
        assert_eq!(DisconnectCause::CallRejected.q850_code(), 21);
        assert_eq!(DisconnectCause::CallRejected.sip_reject_code(), 603);
    }

    #[test]
    fn parses_lossy_strings() {
        assert_eq!(
            DisconnectCause::from_str_lossy("busy"),
            DisconnectCause::UserBusy
        );
        assert_eq!(
            DisconnectCause::from_str_lossy("486 Busy Here"),
            DisconnectCause::UserBusy
        );
        assert_eq!(
            DisconnectCause::from_str_lossy("no_answer"),
            DisconnectCause::NoAnswer
        );
        assert_eq!(
            DisconnectCause::from_str_lossy("603 Decline"),
            DisconnectCause::CallRejected
        );
        assert_eq!(
            DisconnectCause::from_str_lossy("503 Service Unavailable"),
            DisconnectCause::TemporaryFailure
        );
        assert_eq!(
            DisconnectCause::from_str_lossy("404 Not Found"),
            DisconnectCause::InvalidNumber
        );
        assert_eq!(
            DisconnectCause::from_str_lossy("normal"),
            DisconnectCause::NormalClearing
        );
    }
}
