use proto::frame::{decode, encode, Frame, PROTO_V};

fn sample() -> Frame {
    Frame {
        v: PROTO_V,
        channel: "trace/m1".into(),
        model_id: Some("m1".into()),
        seq: 42,
        ts: 1_700_000_000_000,
        kind: "trace".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({"event": "tool_call"})),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

#[test]
fn roundtrip() {
    let f = sample();
    assert_eq!(decode(&encode(&f).unwrap()).unwrap(), f);
}

#[test]
fn json_uses_type_key_and_omits_none() {
    let v: serde_json::Value = serde_json::from_slice(&encode(&sample()).unwrap()).unwrap();
    assert_eq!(v["type"], "trace");
    assert!(v.get("blob_ref").is_none());
}

#[test]
fn rejects_newer_version() {
    let mut f = sample();
    f.v = PROTO_V + 1;
    assert!(decode(&serde_json::to_vec(&f).unwrap()).is_err());
}

#[test]
fn tolerates_unknown_fields() {
    let mut v = serde_json::to_value(sample()).unwrap();
    v["future_field"] = serde_json::json!("x");
    assert_eq!(decode(&serde_json::to_vec(&v).unwrap()).unwrap(), sample());
}
