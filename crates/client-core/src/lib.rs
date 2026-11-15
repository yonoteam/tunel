use futures_util::{SinkExt, StreamExt};
use proto::identity::{sign_pop, Keys};
use proto::noise::{Handshake, Session};
use proto::wire::{ClientMsg, Hello, PairPayload, ServerMsg};
use tokio_tungstenite::tungstenite::Message;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub struct Client {
    ws: Ws,
    session: Session,
}

// Manual impl: `Ws` and `Session` don't derive `Debug`, but tests want to
// `.unwrap_err()` a `Result<Client, _>` without dragging session secrets
// into the panic message.
impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

async fn next_binary(ws: &mut Ws) -> anyhow::Result<Option<Vec<u8>>> {
    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Binary(b) => return Ok(Some(b)),
            Message::Close(_) => return Ok(None),
            _ => continue,
        }
    }
    Ok(None)
}

async fn expect_binary(ws: &mut Ws) -> anyhow::Result<Vec<u8>> {
    next_binary(ws)
        .await?
        .ok_or_else(|| anyhow::anyhow!("connection closed mid-handshake"))
}

/// Pure: build the encrypted msg-3 payload (token + identity + PoP over the hash).
pub fn build_pair_payload(
    keys: &Keys,
    token: &str,
    name: &str,
    handshake_hash: &[u8],
) -> PairPayload {
    PairPayload {
        token: token.to_string(),
        name: name.to_string(),
        sign_pub: keys.device_id(),
        pop: sign_pop(keys, handshake_hash),
    }
}

pub async fn pair(
    url: &str,
    token: &str,
    name: &str,
    keys: &Keys,
    expected_server_pub: &[u8],
) -> anyhow::Result<Client> {
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await?;
    // Plaintext hello carries no secrets — just the intent to pair, and the
    // schema this client speaks. A server on a different one refuses here.
    ws.send(Message::Text(serde_json::to_string(&Hello::Pair {
        v: proto::frame::PROTO_V,
    })?))
    .await?;
    let mut hs = Handshake::xx_initiator(&keys.noise_priv)?;
    // msg1
    ws.send(Message::Binary(hs.write_payload(&[])?)).await?;
    // msg2
    let m2 = expect_binary(&mut ws).await?;
    hs.read_payload(&m2)?;
    // Pin the server static key from the QR; abort on mismatch (no TOFU).
    let server_pub = hs
        .remote_static()
        .ok_or_else(|| anyhow::anyhow!("server sent no static key"))?;
    if server_pub != expected_server_pub {
        anyhow::bail!("server key mismatch: pinned key from QR does not match responder");
    }
    // Bind PoP to the session via the post-msg2 handshake hash.
    let payload = build_pair_payload(keys, token, name, &hs.handshake_hash());
    // msg3 carries the encrypted enrollment payload.
    ws.send(Message::Binary(
        hs.write_payload(&serde_json::to_vec(&payload)?)?,
    ))
    .await?;
    let session = hs.into_session()?;
    let mut client = Client { ws, session };
    match client.recv().await? {
        Some(ServerMsg::Paired { .. }) => Ok(client),
        Some(ServerMsg::Error { message }) => anyhow::bail!("pairing rejected: {message}"),
        other => anyhow::bail!("expected Paired, got {other:?}"),
    }
}

pub async fn resume(url: &str, keys: &Keys, server_pub: &[u8]) -> anyhow::Result<Client> {
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await?;
    ws.send(Message::Text(serde_json::to_string(&Hello::Resume {
        v: proto::frame::PROTO_V,
    })?))
    .await?;
    let mut hs = Handshake::ik_initiator(&keys.noise_priv, server_pub)?;
    ws.send(Message::Binary(hs.write()?)).await?;
    let m2 = expect_binary(&mut ws).await?;
    hs.read(&m2)?;
    Ok(Client {
        ws,
        session: hs.into_session()?,
    })
}

impl Client {
    pub async fn send(&mut self, msg: &ClientMsg) -> anyhow::Result<()> {
        let ct = self.session.encrypt(&serde_json::to_vec(msg)?)?;
        self.ws.send(Message::Binary(ct)).await?;
        Ok(())
    }

    pub async fn recv(&mut self) -> anyhow::Result<Option<ServerMsg>> {
        match next_binary(&mut self.ws).await? {
            None => Ok(None),
            Some(ct) => Ok(Some(serde_json::from_slice(&self.session.decrypt(&ct)?)?)),
        }
    }
}
