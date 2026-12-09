pub const XX: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
pub const IK: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";

const MAX_MSG: usize = 65535;

pub struct Handshake(snow::HandshakeState);
pub struct Session(snow::TransportState);

type Result<T> = std::result::Result<T, snow::Error>;

impl Handshake {
    pub fn xx_initiator(local_priv: &[u8]) -> Result<Self> {
        Ok(Self(
            snow::Builder::new(XX.parse()?)
                .local_private_key(local_priv)?
                .build_initiator()?,
        ))
    }
    pub fn xx_responder(local_priv: &[u8]) -> Result<Self> {
        Ok(Self(
            snow::Builder::new(XX.parse()?)
                .local_private_key(local_priv)?
                .build_responder()?,
        ))
    }
    pub fn ik_initiator(local_priv: &[u8], remote_pub: &[u8]) -> Result<Self> {
        Ok(Self(
            snow::Builder::new(IK.parse()?)
                .local_private_key(local_priv)?
                .remote_public_key(remote_pub)?
                .build_initiator()?,
        ))
    }
    pub fn ik_responder(local_priv: &[u8]) -> Result<Self> {
        Ok(Self(
            snow::Builder::new(IK.parse()?)
                .local_private_key(local_priv)?
                .build_responder()?,
        ))
    }

    pub fn write_payload(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; MAX_MSG];
        let n = self.0.write_message(payload, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }
    pub fn read_payload(&mut self, msg: &[u8]) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; MAX_MSG];
        let n = self.0.read_message(msg, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }
    pub fn write(&mut self) -> Result<Vec<u8>> {
        self.write_payload(&[])
    }
    pub fn read(&mut self, msg: &[u8]) -> Result<()> {
        self.read_payload(msg).map(|_| ())
    }
    pub fn handshake_hash(&self) -> Vec<u8> {
        self.0.get_handshake_hash().to_vec()
    }
    pub fn is_finished(&self) -> bool {
        self.0.is_handshake_finished()
    }
    pub fn remote_static(&self) -> Option<Vec<u8>> {
        self.0.get_remote_static().map(|s| s.to_vec())
    }
    pub fn into_session(self) -> Result<Session> {
        Ok(Session(self.0.into_transport_mode()?))
    }
}

impl Session {
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; plaintext.len() + 16];
        let n = self.0.write_message(plaintext, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }
    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; ciphertext.len()];
        let n = self.0.read_message(ciphertext, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }
}
