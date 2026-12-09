//! Serialize decisions for the staged card across device connections.
use proto::update::TunToUpdater;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Mutex as AsyncMutex};

pub const DECLINE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Only the updater can name a staged request. Retain its gate across duplicate
/// cards and results, until a different stage arrives. This bounds retained
/// state without forgetting that an approval was forwarded for this request.
#[derive(Default)]
pub struct DeployDecisions {
    current: Mutex<Option<(String, Arc<AsyncMutex<bool>>)>>,
    stage_socket: Option<PathBuf>,
}

impl DeployDecisions {
    pub fn new(card_socket: Option<&Path>) -> Self {
        Self {
            stage_socket: card_socket
                .and_then(Path::parent)
                .map(|p| p.join("stage.sock")),
            ..Self::default()
        }
    }

    pub fn note_card(&self, request_id: &str) {
        let mut current = self.current.lock().unwrap();
        if current.as_ref().is_some_and(|(id, _)| id == request_id) {
            return;
        }
        *current = Some((request_id.to_owned(), Arc::new(AsyncMutex::new(false))));
    }

    fn gate(&self, request_id: &str) -> Option<Arc<AsyncMutex<bool>>> {
        self.current
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(id, _)| id == request_id)
            .map(|(_, gate)| gate.clone())
    }

    pub async fn forward(
        &self,
        tx: &mpsc::Sender<TunToUpdater>,
        msg: TunToUpdater,
    ) -> Result<(), mpsc::error::SendError<TunToUpdater>> {
        let gate = match &msg {
            TunToUpdater::Response { payload, .. } => payload
                .get("request_id")
                .and_then(serde_json::Value::as_str)
                .and_then(|id| self.gate(id)),
            _ => None,
        };
        let mut forwarded = match &gate {
            Some(gate) => Some(gate.lock().await),
            None => None,
        };
        tx.send(msg).await?;
        if let Some(forwarded) = forwarded.as_mut() {
            **forwarded = true;
        }
        Ok(())
    }

    pub async fn decline(&self, request_id: &str) -> bool {
        // Include queueing behind approval forwarding in the existing deadline.
        // The phone independently owns its answer deadline.
        tokio::time::timeout(DECLINE_TIMEOUT, async {
            let Some(gate) = self.gate(request_id) else {
                return false;
            };
            let forwarded = gate.lock().await;
            if *forwarded {
                return false;
            }
            let Some(path) = &self.stage_socket else {
                return false;
            };
            cancel(path, request_id).await
        })
        .await
        .unwrap_or(false)
    }
}

async fn cancel(path: &Path, request_id: &str) -> bool {
    async fn exchange(path: &Path, request_id: &str) -> anyhow::Result<bool> {
        let mut stream = tokio::net::UnixStream::connect(path).await?;
        let mut request =
            serde_json::to_vec(&serde_json::json!({ "verb": "cancel", "request_id": request_id }))?;
        request.push(b'\n');
        stream.write_all(&request).await?;
        let mut answer = Vec::new();
        // Stage acknowledgements are small. Bound a broken peer's response.
        BufReader::new(stream)
            .take(4096)
            .read_until(b'\n', &mut answer)
            .await?;
        if answer.last() != Some(&b'\n') {
            return Ok(false);
        }
        let value: serde_json::Value = serde_json::from_slice(&answer)?;
        Ok(value["ok"] == true && value["cleared"] == true)
    }
    exchange(path, request_id).await.unwrap_or(false)
}
