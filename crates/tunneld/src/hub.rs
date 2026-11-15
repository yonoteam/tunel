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
        // The last line of defence, not the place that handles this: a frame
        // dropped here consumes no sequence number, so it leaves no gap for
        // the phone to notice and the user is never told. The producer
        // substitutes a marker of its own before the frame gets this far (see
        // the control plane's `publish`), and this guard is what makes it
        // safe to assume nothing legitimate arrives oversized.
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
        // append reports directly whether this call is what stored the
        // frame, rather than leaving the caller to infer it from the
        // sequence: a split record deliberately repeats its seq across
        // several frames, so "the sequence advanced" is not the same
        // question as "this frame is new" once a record can span more than
        // one. A frame append did not store must not reach live subscribers
        // either, or live and replayed views would diverge at that seq.
        if appended.stored {
            let _ = self.tx.send(f.clone());
        }
        f
    }

    /// `tail` bounds how many records of history come back; 0 means all of
    /// them. Anything cut is reported as missing rather than dropped.
    pub fn replay(&self, channel: &str, after: u64, tail: u64) -> Replay {
        match self.logs.get(channel) {
            Some(log) => log.replay_tail(after, tail as usize),
            None => Replay::Complete(Vec::new()),
        }
    }

    /// The newest frame of a kind still held for a channel.
    pub fn latest(&self, channel: &str, kind: &str) -> Option<Frame> {
        self.logs.get(channel)?.latest_of_kind(kind).cloned()
    }

    /// The latest complete activity map on a channel: one frame, or every
    /// piece of a split one in order.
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
