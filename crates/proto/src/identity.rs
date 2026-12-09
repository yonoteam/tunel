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

/// A fresh Ed25519 signing key: a 32-byte seed from the operating system's
/// random source ([`rand::rngs::OsRng`], never the thread RNG), used as the
/// key's seed form through [`SigningKey::from_bytes`]. The seed is what
/// `Keys::save` writes as `sign_priv` and `Keys::load` reads back, so a key
/// made here round-trips through the keys file unchanged.
///
/// It exists because `ed25519-dalek` 3's `SigningKey::generate` takes an RNG
/// from `rand_core` 0.10, which this workspace's `rand` 0.8 does not provide;
/// `generate` itself only fills a seed and calls `from_bytes`, so this is the
/// same construction over the RNG the rest of the workspace already uses for
/// secrets. Every freshly generated signing key comes from here. Keys read
/// back from a keys file and fixed-seed test keys do not.
pub fn new_signing_key() -> SigningKey {
    use rand::RngCore;
    let mut seed = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut seed);
    SigningKey::from_bytes(&seed)
}

impl Keys {
    pub fn generate() -> Self {
        let noise = snow::Builder::new(crate::noise::XX.parse().expect("params"))
            .generate_keypair()
            .expect("keygen");
        Self {
            noise_priv: noise.private,
            noise_pub: noise.public,
            sign: new_signing_key(),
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
        write_secret(path, &serde_json::to_vec_pretty(&file)?)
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

pub fn write_secret(path: &Path, data: &[u8]) -> std::io::Result<()> {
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
        f.write_all(data)?;
        // An existing file keeps its old mode, so set 0600 explicitly.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, data)?;
    Ok(())
}

/// Returns `{"payload": "<exact JSON string>", "sig": "<base64 ed25519 signature over those bytes>"}`.
pub fn signed_body(keys: &Keys, payload: &serde_json::Value) -> serde_json::Value {
    let s = payload.to_string();
    let sig = keys.sign.sign(s.as_bytes());
    serde_json::json!({ "payload": s, "sig": B64.encode(sig.to_bytes()) })
}

/// Device signatures use the non-strict [`Verifier::verify`], not
/// [`VerifyingKey::verify_strict`]. Enrolment does not reject a weak
/// (small-order) device key, so a strict check here would refuse a device
/// that enrolment accepted. Making device signatures strict, or refusing weak
/// keys at enrolment, is a separate decision. Deploy, root and revoke
/// approvals stay strict in `tunel-updated` and `tunel-wg-helper`.
/// [`verify_pop`] keeps the same policy.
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

/// Non-strict [`Verifier::verify`], for the reason [`verify_body`] gives: a
/// device whose enrolled key is weak must still prove possession of it.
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
