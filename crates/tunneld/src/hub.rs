use proto::frame::{now_ms, Frame, MAX_FRAME_BYTES, PROTO_V};
use proto::replay::{ChannelLog, Replay};
use std::collections::HashMap;
use tokio::sync::broadcast;

pub struct Hub {
    replay_cap: usize,
    logs: HashMap<String, ChannelLog>,
    tx: broadcast::Sender<Frame>,
}

impl Hub {
    pub fn new(replay_cap: usize) -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self {
            replay_cap,
            logs: HashMap::new(),
            tx,
        }
    }

    pub fn ingest(&mut self, mut f: Frame) -> Frame {
        if f.v > PROTO_V {
            tracing::warn!(channel = %f.channel, v = f.v, "frame has unsupported protocol version; dropping");
            return f;
        }
        let byte_len = serde_json::to_vec(&f)
            .map(|v| v.len())
            .unwrap_or(usize::MAX);
        // Dropping here consumes no sequence number and produces no detectable
        // gap or user notification. Producers must replace oversized frames
        // with their own marker before ingestion, as control-plane `publish` does.
        if byte_len > MAX_FRAME_BYTES {
            tracing::warn!(channel = %f.channel, "frame exceeds MAX_FRAME_BYTES; dropping");
            return f;
        }
        if f.ts == 0 {
            f.ts = now_ms();
        }
        let log = self
            .logs
            .entry(f.channel.clone())
            .or_insert_with(|| ChannelLog::new(self.replay_cap));
        let appended = log.append(f.clone());
        f.seq = appended.seq;
        // Split-record frames can share a sequence number, so sequence advances
        // cannot identify new frames. Broadcast only frames `append` stored,
        // or live and replayed views would diverge at that sequence.
        if appended.stored {
            let _ = self.tx.send(f.clone());
        }
        f
    }

    /// The `tail` limit counts records, with zero requesting all history.
    /// Report truncated history as missing rather than silently dropping it.
    pub fn replay(&self, channel: &str, after: u64, tail: u64) -> Replay {
        match self.logs.get(channel) {
            Some(log) => log.replay_tail(after, tail as usize),
            None => Replay::Complete(Vec::new()),
        }
    }

    pub fn latest(&self, channel: &str, kind: &str) -> Option<Frame> {
        self.logs.get(channel)?.latest_of_kind(kind).cloned()
    }

    /// Return every piece of a split activity map in order.
    pub fn latest_map(&self, channel: &str) -> Vec<Frame> {
        self.logs
            .get(channel)
            .map(|log| log.latest_map().to_vec())
            .unwrap_or_default()
    }

    pub fn subscribe_live(&self) -> broadcast::Receiver<Frame> {
        self.tx.subscribe()
    }
}
