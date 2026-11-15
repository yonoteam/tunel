use proto::dictation::*;
use proto::frame::{Frame, PROTO_V};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{self, Cursor};
use std::path::Path;

fn assert_json_round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(
    value: T,
) -> Value {
    let json = serde_json::to_value(&value).unwrap();
    assert_eq!(serde_json::from_value::<T>(json.clone()).unwrap(), value);
    json
}

fn signed_frame() -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: Some("m1".into()),
        seq: 0,
        ts: 1,
        kind: "dictate_begin".into(),
        content_type: "application/json".into(),
        body: Some(json!({"payload":"original signed bytes", "sig":"signature"})),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

#[test]
fn only_start_knows_the_phone_request_and_every_server_operation_uses_ingress_identity() {
    let start = DictationIngress::Start {
        ingress_id: "server-1".into(),
        device_id: "device-1".into(),
        request_id: "phone-1".into(),
        frame: Box::new(signed_frame()),
    };
    assert_eq!(
        assert_json_round_trip(start),
        json!({"op":"start","ingress_id":"server-1","device_id":"device-1","request_id":"phone-1","frame":signed_frame()})
    );
    for operation in [
        DictationIngress::Chunk {
            ingress_id: "server-1".into(),
            chunk_seq: 0,
        },
        DictationIngress::Finish {
            ingress_id: "server-1".into(),
            chunk_seq: 1,
        },
        DictationIngress::Cancel {
            ingress_id: "server-1".into(),
        },
    ] {
        let value = assert_json_round_trip(operation);
        assert_eq!(value["ingress_id"], "server-1");
        assert!(value.get("request_id").is_none());
        let mut client_keyed = value;
        client_keyed.as_object_mut().unwrap().remove("ingress_id");
        client_keyed["request_id"] = json!("phone-1");
        assert!(serde_json::from_value::<DictationIngress>(client_keyed).is_err());
    }
    assert_eq!(
        assert_json_round_trip(DictationEgress::Terminal {
            ingress_id: "server-1".into()
        }),
        json!({"op":"terminal","ingress_id":"server-1"})
    );
}

#[test]
fn service_commands_and_results_cannot_select_a_phone_or_resident() {
    for operation in [
        AsrCommand::Start {
            ingress_id: "server-1".into(),
            audio_format: DictationAudioFormat::PcmS16le16khzMono,
            language: DictationLanguage::En,
            left_context: "left".into(),
            right_context: "right".into(),
            vocabulary: vec!["Tunnel".into()],
        },
        AsrCommand::Append {
            ingress_id: "server-1".into(),
            chunk_seq: 0,
        },
        AsrCommand::Finish {
            ingress_id: "server-1".into(),
        },
        AsrCommand::Cancel {
            ingress_id: "server-1".into(),
        },
    ] {
        let value = assert_json_round_trip(operation);
        assert_eq!(value["ingress_id"], "server-1");
        assert!(value.get("request_id").is_none());
        let mut client_keyed = value;
        client_keyed.as_object_mut().unwrap().remove("ingress_id");
        client_keyed["request_id"] = json!("phone-1");
        assert!(serde_json::from_value::<AsrCommand>(client_keyed).is_err());
    }
    for event in [
        AsrEvent::Partial {
            ingress_id: "server-1".into(),
            revision: 1,
            text: "first".into(),
            audio_through_ms: 2000,
        },
        AsrEvent::Final {
            ingress_id: "server-1".into(),
            revision: 2,
            text: "final".into(),
        },
        AsrEvent::Failed {
            ingress_id: "server-1".into(),
            stage: DictationFailureStage::Final,
            reason: DictationFailureReason::Timeout,
        },
    ] {
        let value = assert_json_round_trip(event);
        assert_eq!(value["ingress_id"], "server-1");
        assert!(value.get("request_id").is_none());
        assert!(value.get("device_id").is_none());
        assert!(value.get("model_id").is_none());
        let mut client_keyed = value;
        client_keyed.as_object_mut().unwrap().remove("ingress_id");
        client_keyed["request_id"] = json!("phone-1");
        assert!(serde_json::from_value::<AsrEvent>(client_keyed).is_err());
    }
}

#[test]
fn audio_format_language_and_failure_vocabulary_are_closed() {
    assert_eq!(
        assert_json_round_trip(DictationAudioFormat::PcmS16le16khzMono),
        "pcm_s16le_16khz_mono"
    );
    assert_eq!(assert_json_round_trip(DictationLanguage::En), "en");
    assert!(serde_json::from_value::<DictationAudioFormat>(json!("mp3")).is_err());
    assert!(serde_json::from_value::<DictationLanguage>(json!("da")).is_err());
    for word in ["admission", "upload", "partial", "final"] {
        let value = serde_json::from_value::<DictationFailureStage>(json!(word)).unwrap();
        assert_eq!(assert_json_round_trip(value), word);
    }
    for word in [
        "busy",
        "unavailable",
        "expired",
        "refused",
        "too_large",
        "timeout",
        "no_speech",
        "interrupted",
    ] {
        let value = serde_json::from_value::<DictationFailureReason>(json!(word)).unwrap();
        assert_eq!(assert_json_round_trip(value), word);
    }
    assert!(serde_json::from_value::<DictationFailureStage>(json!("future")).is_err());
    assert!(serde_json::from_value::<DictationFailureReason>(json!("future")).is_err());
}

#[test]
fn server_session_identifiers_must_not_be_empty() {
    for op in ["chunk", "finish", "cancel"] {
        assert!(serde_json::from_value::<DictationIngress>(
            json!({"op":op,"ingress_id":"","chunk_seq":0})
        )
        .is_err());
    }
    assert!(
        serde_json::from_value::<DictationEgress>(json!({"op":"terminal","ingress_id":""}))
            .is_err()
    );
    for op in ["append", "finish", "cancel"] {
        assert!(serde_json::from_value::<AsrCommand>(
            json!({"op":op,"ingress_id":"","chunk_seq":0})
        )
        .is_err());
    }
    for op in ["partial", "final", "failed"] {
        assert!(serde_json::from_value::<AsrEvent>(json!({"op":op,"ingress_id":"","revision":1,"text":"","audio_through_ms":0,"stage":"final","reason":"timeout"})).is_err());
    }
}

fn packet(envelope: Value, body: &[u8]) -> Vec<u8> {
    let header = serde_json::to_vec(&envelope).unwrap();
    let mut bytes = (header.len() as u32).to_be_bytes().to_vec();
    bytes.extend(header);
    bytes.extend(body);
    bytes
}

fn read(bytes: &[u8], header_limit: usize, body_limit: usize) -> io::Result<(Value, Vec<u8>)> {
    read_packet(&mut Cursor::new(bytes), header_limit, body_limit)
}

#[test]
fn packet_round_trip_preserves_binary_zeroes_and_stream_boundaries() {
    let header = DictationIngress::Chunk {
        ingress_id: "server-1".into(),
        chunk_seq: 0,
    };
    let body = [0, 255, 0, 128, 1, 0];
    let mut bytes = Vec::new();
    write_packet(&mut bytes, &header, &body).unwrap();
    let header_len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes[4..4 + header_len]).unwrap(),
        json!({"header": header, "body_len": body.len()})
    );
    assert_eq!(&bytes[4 + header_len..], &body);
    let first_len = bytes.len();
    write_packet(
        &mut bytes,
        &DictationIngress::Finish {
            ingress_id: "server-1".into(),
            chunk_seq: 1,
        },
        &[],
    )
    .unwrap();
    let mut reader = Cursor::new(bytes);
    let result: (DictationIngress, Vec<u8>) = read_packet(
        &mut reader,
        DICTATION_MAX_HEADER_BYTES,
        DICTATION_MAX_BODY_BYTES,
    )
    .unwrap();
    assert_eq!(result, (header, body.to_vec()));
    assert_eq!(reader.position(), first_len as u64);
    let (finish, empty): (DictationIngress, Vec<u8>) = read_packet(
        &mut reader,
        DICTATION_MAX_HEADER_BYTES,
        DICTATION_MAX_BODY_BYTES,
    )
    .unwrap();
    assert!(matches!(
        finish,
        DictationIngress::Finish { chunk_seq: 1, .. }
    ));
    assert!(empty.is_empty());
}

#[test]
fn packet_reader_rejects_truncated_length_header_body_and_lying_body_length() {
    let bytes = packet(
        json!({"header":{"op":"chunk"}, "body_len":4}),
        &[0, 1, 0, 2],
    );
    for length in 0..bytes.len() {
        assert_eq!(
            read(&bytes[..length], 1024, 1024).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof,
            "truncated at {length}"
        );
    }
    let lying = packet(json!({"header":{},"body_len":8}), &[0, 1]);
    assert_eq!(
        read(&lying, 1024, 1024).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
}

#[test]
fn packet_reader_checks_limits_before_consuming_or_allocating_body() {
    let bytes = packet(json!({"header":{},"body_len":1000000}), &[]);
    let mut reader = Cursor::new(&bytes);
    let error = read_packet::<_, Value>(&mut reader, 1024, 64).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(reader.position(), bytes.len() as u64);
    let mut oversized = Cursor::new(1000000u32.to_be_bytes());
    assert_eq!(
        read_packet::<_, Value>(&mut oversized, 32, 64)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(oversized.position(), 4);
    assert_eq!(
        read(&0u32.to_be_bytes(), 1024, 1024).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(read(&packet(json!({"header":{}}), &[]), 1024, 1024).is_err());
    assert!(read(&packet(json!({"header":{},"body_len":-1}), &[]), 1024, 1024).is_err());
    let malformed = [0, 0, 0, 1, b'{'];
    assert_eq!(
        read(&malformed, 1024, 1024).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn packet_writer_computes_length_and_enforces_shared_limits_without_partial_output() {
    let mut bytes = Vec::new();
    write_packet(&mut bytes, &json!({}), &vec![0; DICTATION_MAX_BODY_BYTES]).unwrap();
    assert_eq!(
        read(&bytes, DICTATION_MAX_HEADER_BYTES, DICTATION_MAX_BODY_BYTES)
            .unwrap()
            .1
            .len(),
        DICTATION_MAX_BODY_BYTES
    );
    bytes.clear();
    assert!(write_packet(
        &mut bytes,
        &json!({}),
        &vec![0; DICTATION_MAX_BODY_BYTES + 1]
    )
    .is_err());
    assert!(bytes.is_empty());
    assert!(write_packet(&mut bytes, &"x".repeat(DICTATION_MAX_HEADER_BYTES), &[]).is_err());
    assert!(bytes.is_empty());
}

#[test]
fn socket_paths_derive_from_the_existing_shared_roots() {
    assert_eq!(
        dictation_ingress_socket_beside(Path::new("/run/tunel/cp.sock")),
        Path::new("/run/tunel/dictation.sock")
    );
    assert_eq!(
        dictation_ingress_socket_beside(Path::new("cp.sock")),
        Path::new("dictation.sock")
    );
    assert_eq!(
        asr_socket_under(Path::new("/state/store")),
        Path::new("/state/store/asr.sock")
    );
}

#[test]
fn shared_format_and_resource_limits_are_exact_and_pcm_ceiling_is_derived() {
    assert_eq!(DICTATION_PCM_SAMPLE_RATE_HZ, 16_000);
    assert_eq!(DICTATION_PCM_CHANNELS, 1);
    assert_eq!(DICTATION_PCM_SAMPLE_BYTES, 2);
    assert_eq!(DICTATION_MAX_SECONDS, 120);
    assert_eq!(DICTATION_MAX_PCM_BYTES, 3_840_000);
    assert_eq!(
        DICTATION_MAX_PCM_BYTES,
        DICTATION_PCM_SAMPLE_RATE_HZ
            * DICTATION_PCM_CHANNELS
            * DICTATION_PCM_SAMPLE_BYTES
            * DICTATION_MAX_SECONDS
    );
    assert_eq!(DICTATION_MAX_HEADER_BYTES, 49_152);
    assert_eq!(DICTATION_MAX_BODY_BYTES, 65_536);
    assert_eq!(DICTATION_CHUNK_MS, 500);
    assert_eq!(DICTATION_PARTIAL_MIN_NEW_MS, 2_000);
    assert_eq!(DICTATION_FINAL_DEADLINE_MS, 30_000);
    assert_eq!(DICTATION_CAPABILITY_TTL_MS, 180_000);
    assert_eq!(DICTATION_RELAY_CAPACITY, 64);
    assert_eq!(DICTATION_MAX_ACTIVE_CAPABILITIES, 4);
    assert_eq!(DICTATION_CONTEXT_MAX_BYTES, 4_096);
    assert_eq!(DICTATION_VOCABULARY_MAX_TERMS, 128);
    assert_eq!(DICTATION_VOCABULARY_TERM_MAX_BYTES, 128);
    assert_eq!(DICTATION_VOCABULARY_MAX_BYTES, 8_192);
}
