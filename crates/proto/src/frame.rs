use serde::{Deserialize, Serialize};

/// The schema both sides of the link speak.
///
/// Bumped when the shapes on the wire change in a way a client of the previous
/// version cannot be trusted to have got right. There is no grace period: the
/// greeting states a version (`wire::Hello`) and a client that does not state
/// this one is refused at the handshake and told to reload, because the single
/// match arm that decides what a device may send admits one schema only — two
/// would be two paths through the one place this system checks anything.
pub const PROTO_V: u16 = 2;

/// The largest frame the tunnel will carry.
///
/// Noise transport messages cap at 65535 bytes; leave headroom for framing
/// and encryption overhead so a stored frame can always be delivered. Lives
/// here rather than in the tunnel because the control plane has to build
/// frames the tunnel will accept: two copies of this number would drift, and
/// the side that drifted low would be dropping frames the other side thought
/// were fine.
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
    /// Which piece of a split record this is, 0-based, and how many pieces the
    /// record was split into. Both absent means a whole record, which is every
    /// frame under the delivery ceiling.
    ///
    /// A split is a delivery concern only: the store holds one record at one
    /// sequence, and every piece of it carries that same sequence. What
    /// distinguishes them is `part`, which is why a reader that walks history
    /// has to carry `(seq, part)` rather than `seq` alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<u32>,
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
