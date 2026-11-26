use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::path::Path;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

pub struct Keys {
    pub noise_priv: Vec<u8>,
    pub noise_pub: Vec<u8>,
    pub sign: SigningKey,
}

#[derive(Serialize, Deserialize)]
struct KeysFile {
    noise_priv: String,
    noise_pub: String,
    sign_priv: String,
}

impl Keys {
    pub fn generate() -> Self {
        let noise = snow::Builder::new(crate::noise::XX.parse().expect("params"))
            .generate_keypair()
            .expect("keygen");
        Self {
            noise_priv: noise.private,
            noise_pub: noise.public,
            sign: SigningKey::generate(&mut rand::rngs::OsRng),
        }
    }

    pub fn device_id(&self) -> String {
        hex::encode(self.sign.verifying_key().as_bytes())
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let file = KeysFile {
            noise_priv: hex::encode(&self.noise_priv),
            noise_pub: hex::encode(&self.noise_pub),
            sign_priv: hex::encode(self.sign.to_bytes()),
        };
        let data = serde_json::to_vec_pretty(&file)?;
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600) // applies only when the file is created
                .open(path)?;
            f.write_all(&data)?;
            // An existing file keeps its old mode, so set 0600 explicitly.
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        #[cfg(not(unix))]
        std::fs::write(path, data)?;
        Ok(())
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let file: KeysFile = serde_json::from_slice(&std::fs::read(path)?)?;
        let sign_bytes: [u8; 32] = hex::decode(&file.sign_priv)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("bad sign key length"))?;
        Ok(Self {
            noise_priv: hex::decode(&file.noise_priv)?,
            noise_pub: hex::decode(&file.noise_pub)?,
            sign: SigningKey::from_bytes(&sign_bytes),
        })
    }
}

/// Returns `{"payload": "<exact JSON string>", "sig": "<base64 ed25519 signature over those bytes>"}`.
pub fn signed_body(keys: &Keys, payload: &serde_json::Value) -> serde_json::Value {
    let s = payload.to_string();
    let sig = keys.sign.sign(s.as_bytes());
    serde_json::json!({ "payload": s, "sig": B64.encode(sig.to_bytes()) })
}

/// Returns the parsed payload iff the signature verifies for `sign_pub_hex`.
pub fn verify_body(sign_pub_hex: &str, body: &serde_json::Value) -> Option<serde_json::Value> {
    let payload = body.get("payload")?.as_str()?;
    let sig_bytes: [u8; 64] = B64
        .decode(body.get("sig")?.as_str()?)
        .ok()?
        .try_into()
        .ok()?;
    let pub_bytes: [u8; 32] = hex::decode(sign_pub_hex).ok()?.try_into().ok()?;
    let key = VerifyingKey::from_bytes(&pub_bytes).ok()?;
    key.verify(payload.as_bytes(), &Signature::from_bytes(&sig_bytes))
        .ok()?;
    serde_json::from_str(payload).ok()
}

/// `Some(lowercased)` iff `s` is exactly 64 hex chars; else `None`.
pub fn normalize_sign_pub(s: &str) -> Option<String> {
    if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(s.to_ascii_lowercase())
    } else {
        None
    }
}

/// Base64 ed25519 signature over the Noise handshake hash (proof of possession).
pub fn sign_pop(keys: &Keys, handshake_hash: &[u8]) -> String {
    B64.encode(keys.sign.sign(handshake_hash).to_bytes())
}

/// True iff `pop_b64` is a valid ed25519 signature by `sign_pub_hex` over `handshake_hash`.
pub fn verify_pop(sign_pub_hex: &str, handshake_hash: &[u8], pop_b64: &str) -> bool {
    let Some(pub_hex) = normalize_sign_pub(sign_pub_hex) else {
        return false;
    };
    let Ok(pub_vec) = hex::decode(&pub_hex) else {
        return false;
    };
    let Ok(pub_bytes): Result<[u8; 32], _> = pub_vec.try_into() else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_bytes(&pub_bytes) else {
        return false;
    };
    let Ok(sig_vec) = B64.decode(pop_b64) else {
        return false;
    };
    let Ok(sig_bytes): Result<[u8; 64], _> = sig_vec.try_into() else {
        return false;
    };
    key.verify(handshake_hash, &Signature::from_bytes(&sig_bytes))
        .is_ok()
}
