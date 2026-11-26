use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairingBundle {
    pub token: String,
    pub server_pub_hex: String,
    /// The bundle accepts legacy QR payloads containing this ignored field, but
    /// never serializes it, including when re-emitting a parsed bundle. The app
    /// does not verify this fingerprint. Pairing authenticates the pinned Noise
    /// static key in `server_pub_hex` before message 3.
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
    pub fn to_terminal_qr(&self) -> anyhow::Result<String> {
        let code = qrcode::QrCode::new(self.to_qr_payload().as_bytes())?;
        Ok(code
            .render::<qrcode::render::unicode::Dense1x2>()
            .quiet_zone(true)
            .build())
    }
}

/// Hash the first PEM certificate's DER bytes as lowercase SHA-256 hex.
/// If PEM parsing fails, hash the input bytes instead.
///
/// This supports certificate comparisons, including the served CA against
/// the on-disk CA in `tests/serve.rs`. It does not authenticate pairing:
/// the app pins the Noise static key before message 3 and installs the
/// CA manually through Safari. Automated pre-trust verification would
/// need a fingerprint delivered over an independent trusted channel.
pub fn sha256_fingerprint(cert_pem: &[u8]) -> String {
    let der = pem_to_der(cert_pem).unwrap_or_else(|| cert_pem.to_vec());
    let mut h = Sha256::new();
    h.update(&der);
    hex::encode(h.finalize())
}

fn pem_to_der(pem: &[u8]) -> Option<Vec<u8>> {
    openssl::x509::X509::from_pem(pem).ok()?.to_der().ok()
}
