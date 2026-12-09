//! Validated, re-serialized storage of the phone's diagnostics pieces.
//!
//! What is stored is what this module parsed and wrote again, never the bytes
//! that arrived, so a stored line holds only declared fields and words.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use proto::diagnostics::{Event, PhoneDropped, Piece, DIAG_PIECE_FRAME_BYTES, DIAG_SCHEMA};
use serde::Serialize;

const FILE_TAG: &str = "tunel-diagnostics";
const DEVICE_HEX_LEN: usize = 64;
const RECORDING_HEX_LEN: usize = 32;
const CAPPED_PREFIX: &str = "{\"capped\":true";

/// The directory beside the trace store, so it needs no setting of its own.
pub fn diagnostics_dir(store_dir: &Path) -> Option<PathBuf> {
    store_dir.parent().map(|parent| parent.join("diagnostics"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    pub segment_bytes: u64,
    pub store_bytes: u64,
    pub files: usize,
}

impl Caps {
    pub const SHIPPED: Caps = Caps {
        segment_bytes: 16 * 1024 * 1024,
        store_bytes: 128 * 1024 * 1024,
        files: 256,
    };
}

/// What one device lost on the server side since its previous stored piece.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ServerDropped {
    pub pieces: u32,
    pub invalid_pieces: u32,
    pub invalid_events: u32,
}

impl ServerDropped {
    fn add(&mut self, other: ServerDropped) {
        self.pieces = self.pieces.saturating_add(other.pieces);
        self.invalid_pieces = self.invalid_pieces.saturating_add(other.invalid_pieces);
        self.invalid_events = self.invalid_events.saturating_add(other.invalid_events);
    }
}

#[derive(Debug)]
pub enum Written {
    Stored,
    Capped,
    Invalid,
    Failed(io::Error),
}

#[derive(Serialize)]
struct Header<'a> {
    file: &'static str,
    schema: u16,
    device: &'a str,
    recording: &'a str,
    segment: u32,
    created_s: u64,
}

#[derive(Serialize)]
struct StoredPiece {
    piece: u32,
    received_s: u64,
    last: bool,
    dropped: PhoneDropped,
    server: ServerDropped,
    events: Vec<Event>,
}

#[derive(Serialize)]
struct CappedLine {
    capped: bool,
    at_bytes: u64,
}

struct Entry {
    bytes: u64,
    mtime: SystemTime,
    capped: bool,
}

pub struct DiagnosticsStore {
    dir: PathBuf,
    caps: Caps,
    index: BTreeMap<String, Entry>,
    owed: HashMap<String, ServerDropped>,
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn file_name(device: &str, recording: &str, segment: u32) -> String {
    format!("{device}.{recording}.{segment}.jsonl")
}

/// `<device>.<recording>` of a file the store wrote, and nothing else.
fn recording_of(name: &str) -> Option<&str> {
    let stem = name.strip_suffix(".jsonl")?;
    let (recording_key, segment) = stem.rsplit_once('.')?;
    let (device, recording) = recording_key.split_once('.')?;
    let segment: u32 = segment.parse().ok()?;
    (is_hex(device, DEVICE_HEX_LEN)
        && is_hex(recording, RECORDING_HEX_LEN)
        && name == file_name(device, recording, segment))
    .then_some(recording_key)
}

fn ends_capped(path: &Path) -> io::Result<bool> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(128)))?;
    let mut tail = Vec::new();
    file.take(128).read_to_end(&mut tail)?;
    Ok(String::from_utf8_lossy(&tail)
        .trim_end()
        .rsplit('\n')
        .next()
        .is_some_and(|line| line.starts_with(CAPPED_PREFIX)))
}

fn line_of<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(value).map_err(io::Error::other)?;
    line.push(b'\n');
    Ok(line)
}

impl DiagnosticsStore {
    pub fn open(dir: &Path, caps: Caps) -> io::Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let mut index = BTreeMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if recording_of(&name).is_none() {
                continue;
            }
            let meta = fs::symlink_metadata(entry.path())?;
            if !meta.is_file() {
                continue;
            }
            index.insert(
                name,
                Entry {
                    bytes: meta.len(),
                    mtime: meta.modified()?,
                    capped: ends_capped(&entry.path())?,
                },
            );
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            caps,
            index,
            owed: HashMap::new(),
        })
    }

    pub fn write(
        &mut self,
        device: &str,
        body: &serde_json::Value,
        owed: ServerDropped,
        now_s: u64,
    ) -> Written {
        if !is_hex(device, DEVICE_HEX_LEN) {
            return Written::Invalid;
        }
        let pending = self.owed.entry(device.to_owned()).or_default();
        pending.add(owed);
        let piece = serde_json::to_vec(body)
            .ok()
            .filter(|bytes| bytes.len() <= DIAG_PIECE_FRAME_BYTES)
            .and_then(|_| Piece::parse(body));
        let Some(piece) = piece else {
            pending.invalid_pieces = pending.invalid_pieces.saturating_add(1);
            return Written::Invalid;
        };
        let mut server = *pending;
        let sent = piece.events.len();
        let events: Vec<Event> = piece.events.iter().filter_map(Event::parse).collect();
        server.invalid_events = server
            .invalid_events
            .saturating_add((sent - events.len()) as u32);
        let stored = StoredPiece {
            piece: piece.piece,
            received_s: now_s,
            last: piece.last,
            dropped: piece.dropped.clone(),
            server,
            events,
        };
        let outcome = self.append(device, &piece, &stored, now_s);
        let pending = self.owed.entry(device.to_owned()).or_default();
        match &outcome {
            Written::Stored => {
                self.owed.remove(device);
            }
            _ => {
                pending.pieces = pending.pieces.saturating_add(1);
                pending.invalid_events = server.invalid_events;
            }
        }
        outcome
    }

    fn append(&mut self, device: &str, piece: &Piece, stored: &StoredPiece, now_s: u64) -> Written {
        let name = file_name(device, &piece.recording, piece.segment);
        let active = format!("{device}.{}", piece.recording);
        match self.try_append(&name, &active, device, piece, stored, now_s) {
            Ok(written) => written,
            Err(e) => Written::Failed(e),
        }
    }

    fn try_append(
        &mut self,
        name: &str,
        active: &str,
        device: &str,
        piece: &Piece,
        stored: &StoredPiece,
        now_s: u64,
    ) -> io::Result<Written> {
        let existing = self.index.get(name);
        if existing.is_some_and(|e| e.capped) {
            return Ok(Written::Capped);
        }
        let is_new = existing.is_none();
        if is_new {
            while self.index.len() + 1 > self.caps.files {
                if !self.evict_oldest_except(active)? {
                    return Ok(Written::Capped);
                }
            }
        }
        let mut bytes = if is_new {
            line_of(&Header {
                file: FILE_TAG,
                schema: DIAG_SCHEMA,
                device,
                recording: &piece.recording,
                segment: piece.segment,
                created_s: now_s,
            })?
        } else {
            Vec::new()
        };
        bytes.extend(line_of(stored)?);
        let current = self.index.get(name).map_or(0, |e| e.bytes);
        let need = bytes.len() as u64;
        if current + need > self.caps.segment_bytes {
            return self.cap(name, device, piece, now_s);
        }
        while self.total_bytes() + need > self.caps.store_bytes {
            if !self.evict_oldest_except(active)? {
                return self.cap(name, device, piece, now_s);
            }
        }
        self.append_bytes(name, &bytes, false)?;
        Ok(Written::Stored)
    }

    fn cap(&mut self, name: &str, device: &str, piece: &Piece, now_s: u64) -> io::Result<Written> {
        let mut bytes = Vec::new();
        let at_bytes = match self.index.get(name) {
            Some(e) => e.bytes,
            None => {
                bytes.extend(line_of(&Header {
                    file: FILE_TAG,
                    schema: DIAG_SCHEMA,
                    device,
                    recording: &piece.recording,
                    segment: piece.segment,
                    created_s: now_s,
                })?);
                bytes.len() as u64
            }
        };
        bytes.extend(line_of(&CappedLine {
            capped: true,
            at_bytes,
        })?);
        self.append_bytes(name, &bytes, true)?;
        Ok(Written::Capped)
    }

    fn append_bytes(&mut self, name: &str, bytes: &[u8], capped: bool) -> io::Result<()> {
        let path = self.dir.join(name);
        let before = self.index.get(name).map_or(0, |e| e.bytes);
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        if let Err(e) = file.write_all(bytes) {
            let _ = file.set_len(before);
            return Err(e);
        }
        let meta = file.metadata()?;
        self.index.insert(
            name.to_owned(),
            Entry {
                bytes: meta.len(),
                mtime: meta.modified()?,
                capped,
            },
        );
        Ok(())
    }

    fn total_bytes(&self) -> u64 {
        self.index.values().map(|e| e.bytes).sum()
    }

    /// Removes the recording whose earliest file is oldest, all of its files
    /// together. `false` when only `active` remains.
    fn evict_oldest_except(&mut self, active: &str) -> io::Result<bool> {
        let mut earliest: BTreeMap<&str, (SystemTime, &str)> = BTreeMap::new();
        for (name, entry) in &self.index {
            let Some(key) = recording_of(name) else {
                continue;
            };
            if key == active {
                continue;
            }
            let slot = earliest.entry(key).or_insert((entry.mtime, name));
            if entry.mtime < slot.0 {
                *slot = (entry.mtime, name);
            }
        }
        let Some(victim) = earliest
            .into_iter()
            .min_by_key(|(key, (mtime, _))| (*mtime, *key))
            .map(|(key, _)| key.to_owned())
        else {
            return Ok(false);
        };
        let names: Vec<String> = self
            .index
            .keys()
            .filter(|name| recording_of(name) == Some(victim.as_str()))
            .cloned()
            .collect();
        for name in names {
            match fs::remove_file(self.dir.join(&name)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            self.index.remove(&name);
        }
        Ok(true)
    }
}
