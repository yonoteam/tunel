use anyhow::Context;
use clap::Parser;
use proto::frame::{now_ms, Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::wire::{ClientMsg, ServerMsg};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "tunnel-cli")]
enum Cli {
    Pair {
        #[arg(long)]
        url: String,
        #[arg(long)]
        token: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        server_pub: String,
        #[arg(long)]
        state: PathBuf,
    },
    Tail {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        channel: String,
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
    Stop {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        model: String,
    },
}

#[derive(Serialize, Deserialize)]
struct ServerInfo {
    url: String,
    server_pub: String,
    device_id: String,
}

fn load_state(state: &Path) -> anyhow::Result<(Keys, ServerInfo)> {
    let keys_path = state.join("keys.json");
    let keys = Keys::load(&keys_path).with_context(|| {
        format!(
            "no pairing state at {} — run `tunnel-cli pair` first",
            keys_path.display()
        )
    })?;
    let info_path = state.join("server.json");
    let raw = std::fs::read(&info_path).with_context(|| {
        format!(
            "missing {} — run `tunnel-cli pair` first",
            info_path.display()
        )
    })?;
    let info: ServerInfo =
        serde_json::from_slice(&raw).with_context(|| format!("corrupt {}", info_path.display()))?;
    Ok((keys, info))
}

async fn resume(state: &Path) -> anyhow::Result<client_core::Client> {
    let (keys, info) = load_state(state)?;
    client_core::resume(&info.url, &keys, &hex::decode(&info.server_pub)?).await
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse() {
        Cli::Pair {
            url,
            token,
            name,
            server_pub,
            state,
        } => {
            std::fs::create_dir_all(&state)?;
            let keys = Keys::generate();
            let server_pub_bytes = hex::decode(&server_pub)?;
            // Held until the pairing state is persisted, then dropped: the
            // pair session carries nothing further now that the tunnel is
            // provisioned out-of-band by `tunneld wg-enroll`.
            let _client = client_core::pair(&url, &token, &name, &keys, &server_pub_bytes).await?;
            keys.save(&state.join("keys.json"))?;
            let info = ServerInfo {
                url,
                server_pub,
                device_id: keys.device_id(),
            };
            std::fs::write(state.join("server.json"), serde_json::to_vec_pretty(&info)?)?;
            println!("paired as {}", info.device_id);
        }
        Cli::Tail {
            state,
            channel,
            after,
        } => {
            let mut client = resume(&state).await?;
            client
                .send(&ClientMsg::Subscribe {
                    channel,
                    after_seq: after,
                    // A diagnostic client wants the whole channel; the phone
                    // is the one that asks for the end of it.
                    tail: 0,
                })
                .await?;
            while let Some(msg) = client.recv().await? {
                println!("{}", serde_json::to_string(&msg)?);
            }
        }
        Cli::Stop { state, model } => {
            let (keys, _) = load_state(&state)?;
            let mut client = resume(&state).await?;
            // live-only subscription to control: u64::MAX replays nothing
            client
                .send(&ClientMsg::Subscribe {
                    channel: "control".into(),
                    after_seq: u64::MAX,
                    tail: 0,
                })
                .await?;
            let mut nonce_raw = [0u8; 8];
            rand::rngs::OsRng.fill_bytes(&mut nonce_raw);
            let nonce = hex::encode(nonce_raw);
            let body = stop_body(&keys, &model, &nonce);
            let frame = Frame {
                v: PROTO_V,
                channel: "control".into(),
                model_id: Some(model.clone()),
                seq: 0,
                ts: now_ms(),
                kind: "stop".into(),
                content_type: "application/json".into(),
                body: Some(body),
                blob_ref: None,
                part: None,
                parts: None,
            };
            client.send(&ClientMsg::SendFrame { frame }).await?;
            let deadline = std::time::Duration::from_secs(5);
            let ack = tokio::time::timeout(deadline, async {
                while let Some(msg) = client.recv().await? {
                    if let ServerMsg::Frame { frame } = &msg {
                        if frame.kind == "stop_ack"
                            && frame
                                .body
                                .as_ref()
                                .and_then(|b| b.get("nonce"))
                                .and_then(|x| x.as_str())
                                == Some(nonce.as_str())
                        {
                            return Ok::<_, anyhow::Error>(msg);
                        }
                    }
                }
                anyhow::bail!("connection closed before ack")
            })
            .await;
            match ack {
                Ok(Ok(msg)) => println!("{}", serde_json::to_string(&msg)?),
                Ok(Err(e)) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
                Err(_) => {
                    eprintln!("no stop_ack within 5s");
                    std::process::exit(1);
                }
            }
        }
    }
    Ok(())
}

/// The signed body a `stop` from this tool carries.
///
/// Its own function so the bytes this tool signs can be read back by the same
/// reader the boundary uses; the `Stop` arm above has no other reason to be
/// split up.
///
/// `issued_at` is stamped here, as the app stamps every command it signs. A
/// payload that says nothing about when it was signed is refused as stale by
/// both daemons, so an unstamped stop from this tool would reach no resident at
/// all.
fn stop_body(keys: &Keys, model: &str, nonce: &str) -> serde_json::Value {
    signed_body(
        keys,
        &serde_json::json!({
            "action": "stop", "model_id": model, "nonce": nonce, "issued_at": now_ms(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::action::SignedAction;

    #[test]
    fn cli_parses() {
        use clap::CommandFactory;
        super::Cli::command().debug_assert();
    }

    /// Read exactly as the boundary reads it — parsed out of the signed body by
    /// `SignedAction::from_signed_body` and judged by the same freshness check —
    /// rather than by looking for a field in the JSON, which would pass while
    /// the value was one no server would accept.
    #[test]
    fn the_stop_this_tool_signs_is_fresh_where_the_boundary_judges_it() {
        let keys = Keys::generate();
        let body = stop_body(&keys, "m1", "n1");
        let action = SignedAction::from_signed_body(&body).expect("the boundary reads the payload");
        assert_eq!(action.name(), "stop");
        assert!(
            proto::freshness::check_issued_at(action.issued_at(), now_ms()).is_ok(),
            "a stop from this tool is refused as stale: issued_at was {}",
            action.issued_at()
        );
    }
}
