//! Bounded, non-durable dictation messages. Send PCM in packet bodies on
//! dedicated sockets to keep it off the ordered control link.
//!
//! The field `request_id` correlates the phone UI only. After ingress admission,
//! all server and service operations use the server-generated `ingress_id`.
//! The control plane retains the immutable device/request/resident binding
//! from `Start`.

use crate::frame::Frame;
use crate::payload::ServerPayload;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub const DICTATION_PCM_SAMPLE_RATE_HZ: usize = 16_000;
pub const DICTATION_PCM_CHANNELS: usize = 1;
pub const DICTATION_PCM_SAMPLE_BYTES: usize = 2;
pub const DICTATION_MAX_SECONDS: usize = 120;
pub const DICTATION_MAX_PCM_BYTES: usize = DICTATION_PCM_SAMPLE_RATE_HZ
    * DICTATION_PCM_CHANNELS
    * DICTATION_PCM_SAMPLE_BYTES
    * DICTATION_MAX_SECONDS;
/// Limit the serialized envelope, including both `header` and `body_len`.
pub const DICTATION_MAX_HEADER_BYTES: usize = 49_152;
pub const DICTATION_MAX_BODY_BYTES: usize = 65_536;
pub const DICTATION_CHUNK_MS: u64 = 500;
pub const DICTATION_PARTIAL_MIN_NEW_MS: u64 = 2_000;
pub const DICTATION_FINAL_DEADLINE_MS: u64 = 30_000;
pub const DICTATION_CAPABILITY_TTL_MS: u64 = 180_000;
pub const DICTATION_RELAY_CAPACITY: usize = 64;
pub const DICTATION_MAX_ACTIVE_CAPABILITIES: usize = 4;
pub const DICTATION_CONTEXT_MAX_BYTES: usize = 4_096;
pub const DICTATION_VOCABULARY_MAX_TERMS: usize = 128;
pub const DICTATION_VOCABULARY_TERM_MAX_BYTES: usize = 128;
pub const DICTATION_VOCABULARY_MAX_BYTES: usize = 8_192;

pub const DICTATION_READY: &str = "dictation_ready";
pub const DICTATION_PARTIAL: &str = "dictation_partial";
pub const DICTATION_FINAL: &str = "dictation_final";
pub const DICTATION_FAILED: &str = "dictation_failed";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DictationAudioFormat {
    #[serde(rename = "pcm_s16le_16khz_mono")]
    PcmS16le16khzMono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationLanguage {
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationFailureStage {
    Admission,
    Upload,
    Partial,
    Final,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationFailureReason {
    Busy,
    Unavailable,
    Expired,
    Refused,
    TooLarge,
    Timeout,
    NoSpeech,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DictationIngress {
    Start {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
        #[serde(deserialize_with = "nonempty")]
        device_id: String,
        #[serde(deserialize_with = "nonempty")]
        request_id: String,
        /// The frame holds the original signed bytes for the control plane's
        /// independent verification and nonce spending. Never select the resident
        /// from the unsigned outer frame.
        frame: Box<Frame>,
    },
    Chunk {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
        chunk_seq: u32,
    },
    Finish {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
        chunk_seq: u32,
    },
    Cancel {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
    },
}

/// Cleanup acknowledgements return on the duplex ingress socket, keeping
/// terminal capability reclamation independent of the control link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DictationEgress {
    Terminal {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AsrCommand {
    Start {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
        audio_format: DictationAudioFormat,
        language: DictationLanguage,
        left_context: String,
        right_context: String,
        vocabulary: Vec<String>,
    },
    Append {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
        chunk_seq: u32,
    },
    Finish {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
    },
    Cancel {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AsrEvent {
    Partial {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
        revision: u64,
        text: String,
        audio_through_ms: u64,
    },
    Final {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
        revision: u64,
        text: String,
    },
    Failed {
        #[serde(deserialize_with = "nonempty")]
        ingress_id: String,
        stage: DictationFailureStage,
        reason: DictationFailureReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictationReady {
    #[serde(deserialize_with = "nonempty")]
    pub model_id: String,
    #[serde(deserialize_with = "nonempty")]
    pub request_id: String,
    #[serde(deserialize_with = "nonempty")]
    pub token: String,
}

impl ServerPayload for DictationReady {
    const KINDS: &'static [&'static str] = &[DICTATION_READY];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictationPartial {
    #[serde(deserialize_with = "nonempty")]
    pub model_id: String,
    #[serde(deserialize_with = "nonempty")]
    pub request_id: String,
    pub revision: u64,
    pub text: String,
    pub audio_through_ms: u64,
}

impl ServerPayload for DictationPartial {
    const KINDS: &'static [&'static str] = &[DICTATION_PARTIAL];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictationFinal {
    #[serde(deserialize_with = "nonempty")]
    pub model_id: String,
    #[serde(deserialize_with = "nonempty")]
    pub request_id: String,
    pub revision: u64,
    pub text: String,
}

impl ServerPayload for DictationFinal {
    const KINDS: &'static [&'static str] = &[DICTATION_FINAL];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictationFailed {
    #[serde(deserialize_with = "nonempty")]
    pub model_id: String,
    #[serde(deserialize_with = "nonempty")]
    pub request_id: String,
    pub stage: DictationFailureStage,
    pub reason: DictationFailureReason,
}

impl ServerPayload for DictationFailed {
    const KINDS: &'static [&'static str] = &[DICTATION_FAILED];
}

pub fn dictation_ingress_socket_beside(cp_socket: &Path) -> PathBuf {
    cp_socket.with_file_name("dictation.sock")
}

pub fn asr_socket_under(store_dir: &Path) -> PathBuf {
    store_dir.join("asr.sock")
}

#[derive(Serialize, Deserialize)]
struct PacketHeader<H> {
    header: H,
    body_len: usize,
}

fn invalid_packet(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Derive the declared length from the body so callers cannot supply a
/// conflicting length. Validate bounds before writing any bytes.
pub fn write_packet<W: Write, H: Serialize>(
    writer: &mut W,
    header: &H,
    body: &[u8],
) -> io::Result<()> {
    if body.len() > DICTATION_MAX_BODY_BYTES {
        return Err(invalid_packet("dictation packet body exceeds its ceiling"));
    }
    let json = serde_json::to_vec(&PacketHeader {
        header,
        body_len: body.len(),
    })
    .map_err(|_| invalid_packet("dictation packet header cannot be serialized"))?;
    if json.len() > DICTATION_MAX_HEADER_BYTES {
        return Err(invalid_packet(
            "dictation packet header exceeds its ceiling",
        ));
    }
    writer.write_all(&(json.len() as u32).to_be_bytes())?;
    writer.write_all(&json)?;
    writer.write_all(body)
}

/// The function rejects declared lengths before allocating buffers. Truncation
/// returns `UnexpectedEof`. Invalid or oversized input returns `InvalidData`. Errors
/// contain fixed metadata, never context or transcript.
pub fn read_packet<R: Read, H: DeserializeOwned>(
    reader: &mut R,
    max_header: usize,
    max_body: usize,
) -> io::Result<(H, Vec<u8>)> {
    let mut prefix = [0; 4];
    reader.read_exact(&mut prefix)?;
    let header_len = u32::from_be_bytes(prefix) as usize;
    if header_len == 0 || header_len > max_header {
        return Err(invalid_packet("dictation packet header length is invalid"));
    }
    let mut json = vec![0; header_len];
    reader.read_exact(&mut json)?;
    let packet: PacketHeader<H> = serde_json::from_slice(&json)
        .map_err(|_| invalid_packet("dictation packet header is malformed"))?;
    if packet.body_len > max_body {
        return Err(invalid_packet("dictation packet body exceeds its ceiling"));
    }
    let mut body = vec![0; packet.body_len];
    reader.read_exact(&mut body)?;
    Ok((packet.header, body))
}

pub(crate) fn nonempty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value.is_empty() {
        return Err(serde::de::Error::custom("identifier must not be empty"));
    }
    Ok(value)
}

pub(crate) fn context<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value.len() > DICTATION_CONTEXT_MAX_BYTES {
        return Err(serde::de::Error::custom(
            "dictation context exceeds its ceiling",
        ));
    }
    Ok(value)
}
