//! The folder-to-port map, persisted as `<store_dir>/apps.json`.
//!
//! An app's port is its origin: the phone's storage for that origin is keyed
//! on it. A manifest folder keeps its port for good. An implicit `.html`
//! folder keeps its port until the range is full and it is the least recently
//! opened one, when its port is reclaimed for the folder being opened, which
//! is marked `reassigned` until an open of it succeeds (the static server
//! then clears the origin's storage). The running app's port is never
//! reclaimed.
//!
//! Version 2 of the file:
//! `{ "version": 2, "next_seq": n, "folders": { "<folder>": { "port", "manifest", "seq", "reassigned" } } }`.
//! `seq` is an open sequence number, not a clock: it increases on every open
//! and survives a restart. Version 1 (`{ "<folder>": port }`) is migrated
//! when read. A file that cannot be read never refuses opens. The map starts
//! empty, and every fresh or reclaimed port it hands out is `reassigned`,
//! because the previous holder of the port is unknown.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::manifest::MANIFEST_FILE;
use crate::lockfile;

const VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assigned {
    pub port: u16,
    /// The port was held by another folder before, so its origin's storage
    /// is not this folder's.
    pub reassigned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    port: u16,
    manifest: bool,
    seq: u64,
    reassigned: bool,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    next_seq: u64,
    folders: BTreeMap<String, Entry>,
}

pub struct PortMap {
    path: PathBuf,
    range: RangeInclusive<u16>,
    next_seq: u64,
    folders: BTreeMap<String, Entry>,
    /// Set when the file could not be read, so fresh ports are marked
    /// `reassigned`.
    recovered: bool,
}

pub fn open(store_dir: &Path, range: RangeInclusive<u16>) -> PortMap {
    PortMap::open(store_dir, range)
}

impl PortMap {
    pub fn open(store_dir: &Path, range: RangeInclusive<u16>) -> PortMap {
        let path = store_dir.join("apps.json");
        let mut map = PortMap {
            path,
            range,
            next_seq: 1,
            folders: BTreeMap::new(),
            recovered: false,
        };
        match std::fs::read_to_string(&map.path) {
            Ok(text) => match parse(&text) {
                Ok((next_seq, folders)) => {
                    map.next_seq = next_seq;
                    map.folders = folders;
                }
                Err(e) => map.recover(&e),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => map.recover(&e.to_string()),
        }
        map
    }

    fn recover(&mut self, why: &str) {
        tracing::warn!(
            path = %self.path.display(),
            error = why,
            "the app port map could not be read; starting it empty, and every port it hands out clears its origin's storage"
        );
        self.recovered = true;
    }

    /// The folder's recorded port, else the lowest unrecorded port other than
    /// `running_port`, else the port of the least recently opened implicit
    /// folder other than the running app's, reclaimed. `None` when every port
    /// is held by a manifest folder or the running app. A failed save is
    /// logged and the assignment still stands, in memory.
    ///
    /// A reclaim happens before the open is known to succeed, and tunel-cp
    /// clears the `reassigned` mark when the open succeeds, before the phone's
    /// first load. So a failed or superseded open can take a page's port, and
    /// an open the phone never loads leaves that origin's old storage
    /// uncleared. Both are accepted residuals.
    pub fn port_for(
        &mut self,
        folder: &Path,
        manifest: bool,
        running_port: Option<u16>,
    ) -> Option<Assigned> {
        let key = folder.to_str()?;
        let seq = self.next_seq;
        let assigned = if let Some(entry) = self.folders.get_mut(key) {
            entry.manifest |= manifest;
            entry.seq = seq;
            Assigned {
                port: entry.port,
                reassigned: entry.reassigned,
            }
        } else {
            let free = self
                .range
                .clone()
                .find(|p| Some(*p) != running_port && !self.folders.values().any(|e| e.port == *p));
            let assigned = match free {
                Some(port) => Assigned {
                    port,
                    reassigned: self.recovered,
                },
                None => {
                    let (oldest, port) = self
                        .folders
                        .iter()
                        .filter(|(_, e)| !e.manifest && Some(e.port) != running_port)
                        .min_by_key(|(_, e)| e.seq)
                        .map(|(k, e)| (k.clone(), e.port))?;
                    self.folders.remove(&oldest);
                    tracing::info!(port, from = oldest, to = key, "an app port was reclaimed");
                    Assigned {
                        port,
                        reassigned: true,
                    }
                }
            };
            self.folders.insert(
                key.to_string(),
                Entry {
                    port: assigned.port,
                    manifest,
                    seq,
                    reassigned: assigned.reassigned,
                },
            );
            assigned
        };
        self.next_seq += 1;
        self.save_or_log();
        Some(assigned)
    }

    /// Called after an open of the folder succeeds. The origin's storage then
    /// belongs to this folder.
    pub fn clear_reassigned(&mut self, folder: &Path) {
        let Some(entry) = folder.to_str().and_then(|k| self.folders.get_mut(k)) else {
            return;
        };
        if entry.reassigned {
            entry.reassigned = false;
            self.save_or_log();
        }
    }

    fn save_or_log(&self) {
        if let Err(e) = self.save() {
            tracing::warn!(error = %e, path = %self.path.display(), "the app port map could not be saved");
        }
    }

    fn save(&self) -> anyhow::Result<()> {
        let saved = Saved {
            version: VERSION,
            next_seq: self.next_seq,
            folders: self.folders.clone(),
        };
        let text = serde_json::to_string_pretty(&saved)?;
        lockfile::write_replacing(&self.path, &text)?;
        Ok(())
    }
}

/// Version 2, or version 1 migrated: each folder `seq: 0`, not reassigned,
/// and `manifest` if it holds a manifest now.
fn parse(text: &str) -> Result<(u64, BTreeMap<String, Entry>), String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if value.get("version").is_some() {
        let saved: Saved = serde_json::from_value(value).map_err(|e| e.to_string())?;
        if saved.version != VERSION {
            return Err(format!("unknown version {}", saved.version));
        }
        return Ok((saved.next_seq, saved.folders));
    }
    let v1: BTreeMap<String, u16> = serde_json::from_value(value)
        .map_err(|e| format!("neither version 2 nor a folder-to-port map: {e}"))?;
    let folders = v1
        .into_iter()
        .map(|(folder, port)| {
            let manifest = Path::new(&folder).join(MANIFEST_FILE).is_file();
            let entry = Entry {
                port,
                manifest,
                seq: 0,
                reassigned: false,
            };
            (folder, entry)
        })
        .collect();
    Ok((1, folders))
}
