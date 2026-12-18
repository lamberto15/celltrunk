//! DJB Netstring encoder and streaming decoder used by `baresip` `ctrl_tcp`.

use bytes::{Buf, BytesMut};
use thiserror::Error;

const DEFAULT_MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum NetstringError {
    #[error("invalid netstring length prefix")]
    InvalidLength,
    #[error("netstring frame exceeds maximum allowed size ({0} bytes)")]
    FrameTooLarge(usize),
    #[error("missing trailing comma after netstring payload")]
    MissingComma,
}

/// Encode `payload` as `<len>:<payload>,`.
pub fn encode_netstring(payload: &[u8]) -> Vec<u8> {
    let header = format!("{}:", payload.len());
    let mut out = Vec::with_capacity(header.len() + payload.len() + 1);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(payload);
    out.push(b',');
    out
}

/// Incremental netstring stream decoder handling partial reads and concatenated frames.
#[derive(Debug)]
pub struct NetstringDecoder {
    buf: BytesMut,
    max_frame_bytes: usize,
}

impl Default for NetstringDecoder {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_FRAME_BYTES)
    }
}

impl NetstringDecoder {
    pub fn new(max_frame_bytes: usize) -> Self {
        Self {
            buf: BytesMut::with_capacity(4096),
            max_frame_bytes,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    /// Attempt to decode the next complete frame from the internal buffer.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, NetstringError> {
        if self.buf.is_empty() {
            return Ok(None);
        }

        let Some(colon_idx) = self.buf.iter().position(|&b| b == b':') else {
            // Validate digits seen so far so malformed garbage fails immediately.
            if self.buf.len() > 16 || !self.buf.iter().all(|b| b.is_ascii_digit()) {
                return Err(NetstringError::InvalidLength);
            }
            return Ok(None);
        };

        if colon_idx == 0 || !self.buf[..colon_idx].iter().all(|b| b.is_ascii_digit()) {
            return Err(NetstringError::InvalidLength);
        }

        let len_str = std::str::from_utf8(&self.buf[..colon_idx])
            .map_err(|_| NetstringError::InvalidLength)?;
        let len: usize = len_str.parse().map_err(|_| NetstringError::InvalidLength)?;

        if len > self.max_frame_bytes {
            return Err(NetstringError::FrameTooLarge(self.max_frame_bytes));
        }

        let total_needed = colon_idx + 1 + len + 1;
        if self.buf.len() < total_needed {
            return Ok(None);
        }

        if self.buf[colon_idx + 1 + len] != b',' {
            return Err(NetstringError::MissingComma);
        }

        self.buf.advance(colon_idx + 1);
        let payload = self.buf.split_to(len).to_vec();
        self.buf.advance(1); // trailing ','
        Ok(Some(payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_single_and_concatenated_frames() {
        let mut dec = NetstringDecoder::default();
        let a = encode_netstring(br#"{"ok":true}"#);
        let b = encode_netstring(br#"{"event":true}"#);
        let mut combined = Vec::new();
        combined.extend_from_slice(&a);
        combined.extend_from_slice(&b);

        // Feed byte-by-byte to stress chunk boundary handling.
        let mut out = Vec::new();
        for byte in combined {
            dec.push(&[byte]);
            while let Some(frame) = dec.next_frame().unwrap() {
                out.push(frame);
            }
        }
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], br#"{"ok":true}"#);
        assert_eq!(out[1], br#"{"event":true}"#);
    }

    #[test]
    fn rejects_missing_comma_and_invalid_length() {
        let mut dec = NetstringDecoder::default();
        dec.push(b"3:abc!");
        assert_eq!(dec.next_frame(), Err(NetstringError::MissingComma));

        let mut dec2 = NetstringDecoder::default();
        dec2.push(b"12x:abc,");
        assert_eq!(dec2.next_frame(), Err(NetstringError::InvalidLength));
    }

    #[test]
    fn rejects_oversized_frame() {
        let mut dec = NetstringDecoder::new(8);
        dec.push(b"9:123456789,");
        assert_eq!(dec.next_frame(), Err(NetstringError::FrameTooLarge(8)));
    }
}
