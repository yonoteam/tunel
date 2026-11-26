//! Dictation uses a separate duplex link so audio cannot delay ordered
//! controls on `cp.sock`. Apply the configured control-plane peer check.
use crate::dictation::DictationIngressStore;
use proto::dictation::*;
use std::io;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;

pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    crate::app::widen_socket_to_link_group(path, "dictation");
    Ok(listener)
}

pub async fn run(
    store: DictationIngressStore,
    listener: Option<UnixListener>,
    peer_check: Option<String>,
    cgroup_reader: impl Fn(i32) -> io::Result<String>,
) {
    let Some(listener) = listener else {
        std::future::pending::<()>().await;
        return;
    };
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        if let Some(unit) = peer_check.as_deref() {
            let verified = crate::cplink::peer_cred(&stream).ok().is_some_and(|peer| {
                crate::cplink::check_cp_peer(peer.pid, unit, &cgroup_reader).is_ok()
            });
            if !verified {
                tracing::warn!(outcome = "peer_refused", "dictation peer refused");
                continue;
            }
        }
        let Some(mut relay) = store.install() else {
            continue;
        };
        tracing::info!("dictation relay connected");
        let generation = relay.generation;
        let (mut read, mut write) = stream.into_split();
        let reader = async {
            while let Ok(DictationEgress::Terminal { ingress_id }) = read_terminal(&mut read).await
            {
                store.terminal(generation, &ingress_id);
            }
        };
        let writer = async {
            while let Some(packet) = relay.rx.recv().await {
                let mut bytes = Vec::new();
                write_packet(&mut bytes, &packet.header, &packet.body)?;
                write.write_all(&bytes).await?;
            }
            Ok::<(), io::Error>(())
        };
        let expiry = async {
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(100));
            loop {
                tick.tick().await;
                store.expire();
            }
        };
        tokio::select! {
            _ = reader => {},
            _ = writer => {},
            _ = &mut relay.closed => {},
            () = expiry => {},
        }
        // Release both socket halves and the relay before accepting another peer.
        tracing::debug!(outcome = "disconnected", "dictation relay ended");
    }
}

/// A terminal packet has no body. Bound the envelope before allocation
/// and validate it with the shared codec rather than a separate parser.
async fn read_terminal(read: &mut tokio::net::unix::OwnedReadHalf) -> io::Result<DictationEgress> {
    let len = read.read_u32().await? as usize;
    if len == 0 || len > DICTATION_MAX_HEADER_BYTES {
        return Err(io::Error::other("invalid dictation header length"));
    }
    let mut bytes = vec![0; len + 4];
    bytes[..4].copy_from_slice(&(len as u32).to_be_bytes());
    read.read_exact(&mut bytes[4..]).await?;
    let (header, _) = read_packet(&mut bytes.as_slice(), DICTATION_MAX_HEADER_BYTES, 0)?;
    Ok(header)
}
