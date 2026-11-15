use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairingBundle {
    pub token: String,
    pub server_pub_hex: String,
    /// The CA fingerprint the QR used to carry, and no longer does.
    ///
    /// **Nothing ever checked it.** The app never recomputed it, and what
    /// actually authenticates a pairing is the pinned server Noise static key
    /// in `server_pub_hex`, verified before msg3. A value printed in a QR that
    /// no code compares against anything is worse than no value: it reads as a
    /// verification step to anyone auditing the flow, and it is one more thing
    /// in the payload a phone has to scan.
    ///
    /// Kept as an ignored `Option` for one release so a QR printed before this
    /// change still parses. `skip_serializing` unconditionally, not
    /// `skip_serializing_if`: the difference is whether a value that arrived
    /// from an old bundle is echoed back out again. It must not be. This field
    /// is accepted and discarded, and a round trip that quietly reproduced it
    /// would put the fingerprint back into circulation in any payload this
    /// binary re-emits.
    #[serde(default, skip_serializing)]
    pub ca_fingerprint: Option<String>,
    pub ws_url: String,
    pub wg_endpoint: String,
    pub wg_subnet_base: String,
}

impl PairingBundle {
    pub fn to_qr_payload(&self) -> String {
        serde_json::to_string(self).expect("bundle serializes")
    }
    pub fn from_qr_payload(s: &str) -> anyhow::Result<Self> {
        Ok(serde_json::from_str(s)?)
    }
    /// Render the bundle as a terminal QR (Unicode blocks).
    pub fn to_terminal_qr(&self) -> anyhow::Result<String> {
        let code = qrcode::QrCode::new(self.to_qr_payload().as_bytes())?;
        Ok(code
            .render::<qrcode::render::unicode::Dense1x2>()
            .quiet_zone(true)
            .build())
    }
}

/// SHA-256 over the DER bytes of the (first) PEM cert, lowercase hex.
///
/// **No longer carried in the pairing bundle.** It was, and nothing ever
/// compared it to anything: the iOS flow installs the CA by hand through
/// Safari, and what authenticates a pairing is the pinned server Noise static
/// key checked against `server_pub_hex` before msg3. A fingerprint in the QR
/// that no code verifies is a step that looks like a check and is not one.
///
/// The function stays because it is a genuine utility for comparing two
/// certificates by value — `tests/serve.rs` uses it to check that the CA the
/// daemon serves is the CA on disk. If automated pre-trust verification is
/// ever built, this is what it would use, and it would need the fingerprint
/// to travel over a channel the QR is not.
pub fn sha256_fingerprint(cert_pem: &[u8]) -> String {
    let der = pem_to_der(cert_pem).unwrap_or_else(|| cert_pem.to_vec());
    let mut h = Sha256::new();
    h.update(&der);
    hex::encode(h.finalize())
}

fn pem_to_der(pem: &[u8]) -> Option<Vec<u8>> {
    openssl::x509::X509::from_pem(pem).ok()?.to_der().ok()
}
