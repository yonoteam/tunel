use serde::{Deserialize, Serialize};

/// Bump for wire changes that previous clients cannot interpret safely.
/// The greeting (`wire::Hello`) must name exactly this version or the handshake
/// refuses it and requests a reload. There is no grace period: admitting one
/// schema keeps a single device-command validation path.
pub const PROTO_V: u16 = 2;

/// The frame size limit leaves space below Noise's 65535-byte transport limit
/// for framing and encryption overhead so every stored frame remains deliverable.
/// Both daemons use this shared limit: separate values could let the control
/// plane build frames that the tunnel drops.
pub const MAX_FRAME_BYTES: usize = 56 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported protocol version {0} (max {PROTO_V})")]
    Version(u16),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub v: u16,
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default)]
    pub seq: u64,
    pub ts: u64,
    #[serde(rename = "type")]
    pub kind: String,
    pub content_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_ref: Option<String>,
    /// A zero-based part index and total part count. Both absent means a whole
    /// record that fits within the delivery limit.
    ///
    /// Splitting changes delivery only. The store holds one record, and all parts
    /// share its sequence number. History pagination must use `(seq, part)` to
    /// distinguish pieces at that sequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<u32>,
}

impl Frame {
    /// A whole JSON frame stamped now with sequence zero: an answer that holds
    /// no position in a channel log.
    pub fn unsequenced(
        channel: &str,
        kind: &str,
        model_id: Option<String>,
        body: Option<serde_json::Value>,
    ) -> Frame {
        Frame {
            v: PROTO_V,
            channel: channel.to_string(),
            model_id,
            seq: 0,
            ts: now_ms(),
            kind: kind.to_string(),
            content_type: "application/json".to_string(),
            body,
            blob_ref: None,
            part: None,
            parts: None,
        }
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock before epoch")
        .as_millis() as u64
}

pub fn encode(f: &Frame) -> Result<Vec<u8>, ProtoError> {
    Ok(serde_json::to_vec(f)?)
}

pub fn decode(bytes: &[u8]) -> Result<Frame, ProtoError> {
    let f: Frame = serde_json::from_slice(bytes)?;
    if f.v > PROTO_V {
        return Err(ProtoError::Version(f.v));
    }
    Ok(f)
}
