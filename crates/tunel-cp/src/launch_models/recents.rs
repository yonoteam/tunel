//! The models each harness row was last used with, newest first.
//!
//! A model is recorded on a successful launch and on an in-session switch the
//! harness accepted. The lists belong to the server, not to a device, so every
//! device reads the same lists. They are kept in one small file in the control
//! plane's store directory.
//!
//! There are two locks on purpose. `state` guards the in-memory lists and is
//! held only to change or copy them. `write` serialises the file writes, each
//! of which ends in a `sync_all`. A reader takes `state` alone, so answering a
//! list never waits on a disk write. A writer takes `write` first and copies
//! the lists while holding it, so two records reach the disk in the order they
//! were made.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::LaunchRow;

/// The maximum number of models kept for one row.
pub const RECENT_LIMIT: usize = 5;

/// The file name, inside the store directory.
pub const RECENTS_FILE: &str = "launch-recents.json";

/// The file's format version. A file with any other version reads as empty.
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct OnDisk {
    version: u32,
    rows: BTreeMap<String, Vec<String>>,
}

/// The rows' recent models, in memory and on disk.
pub struct RecentModels {
    path: PathBuf,
    state: Mutex<BTreeMap<String, Vec<String>>>,
    write: Mutex<()>,
    #[cfg(feature = "testing")]
    hold: Mutex<Option<WriteHoldInner>>,
}

impl RecentModels {
    /// Loads the lists from the file in `store_dir`. An absent file reads as
    /// empty. A file that cannot be read or parsed, or has another version,
    /// also reads as empty, is logged, and is replaced by the next record.
    pub fn open(store_dir: &Path) -> Self {
        let path = store_dir.join(RECENTS_FILE);
        let rows = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<OnDisk>(&text) {
                Ok(file) if file.version == VERSION => file.rows,
                Ok(file) => {
                    tracing::warn!(path = %path.display(), version = file.version,
                        "recent models file names a version this build does not read; starting empty");
                    BTreeMap::new()
                }
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error,
                        "recent models file could not be parsed; starting empty");
                    BTreeMap::new()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error,
                    "recent models file could not be read; starting empty");
                BTreeMap::new()
            }
        };
        Self {
            path,
            state: Mutex::new(rows),
            write: Mutex::new(()),
            #[cfg(feature = "testing")]
            hold: Mutex::new(None),
        }
    }

    /// `row`'s recent models, newest first. Never waits on a file write.
    pub fn list(&self, row: LaunchRow) -> Vec<String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.get(&row.key()).cloned().unwrap_or_default()
    }

    /// Puts `harness_model` at the front of `row`'s list, once, keeping at
    /// most [`RECENT_LIMIT`], then writes the lists. A failed write is logged
    /// and the change stays in memory.
    pub fn record(&self, row: LaunchRow, harness_model: &str) {
        let _writing = self.write.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let list = state.entry(row.key()).or_default();
            list.retain(|id| id != harness_model);
            list.insert(0, harness_model.to_string());
            list.truncate(RECENT_LIMIT);
            OnDisk {
                version: VERSION,
                rows: state.clone(),
            }
        };
        #[cfg(feature = "testing")]
        self.wait_if_held();
        let text = match serde_json::to_string(&snapshot) {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(%error, "recent models could not be serialised");
                return;
            }
        };
        if let Err(error) = crate::lockfile::write_replacing(&self.path, &text) {
            tracing::warn!(path = %self.path.display(), %error,
                "recent models could not be written; kept in memory");
        }
    }
}

#[cfg(feature = "testing")]
struct WriteHoldInner {
    arrived: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

/// A held write: `arrived` fires once the next record has changed memory and
/// is about to write the file, and the write waits for `release`.
#[cfg(feature = "testing")]
pub struct WriteHold {
    pub arrived: std::sync::mpsc::Receiver<()>,
    pub release: std::sync::mpsc::Sender<()>,
}

#[cfg(feature = "testing")]
impl RecentModels {
    /// Holds the next file write until the returned `release` is sent on or
    /// dropped.
    pub fn hold_next_write(&self) -> WriteHold {
        let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *self.hold.lock().unwrap_or_else(|e| e.into_inner()) = Some(WriteHoldInner {
            arrived: arrived_tx,
            release: release_rx,
        });
        WriteHold {
            arrived: arrived_rx,
            release: release_tx,
        }
    }

    fn wait_if_held(&self) {
        let held = self.hold.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(hold) = held {
            let _ = hold.arrived.send(());
            let _ = hold.release.recv();
        }
    }
}
