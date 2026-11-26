//! A device's whole-file save, sent in parts (`write_file`).
//!
//! A save is one upload: the whole text, cut into parts because a text of up
//! to [`EDIT_MAX_BYTES`] does not fit one frame. Each part is its own signed
//! command with its own nonce, and each is answered, to the asking device
//! alone and never stored, as `read` is answered: the control log is kept and
//! broadcast to every device, and neither a file's text nor what a save did
//! to it belongs there.
//!
//! Parts before the last are held here, in memory, one upload per device. The
//! last part takes the whole text out and writes it with
//! [`crate::write::write_whole`] on a worker, because writing and syncing a
//! file must not hold up the link reader and the stop path behind it.
//!
//! Things that are deliberate:
//!
//! - **One upload per device, and a new one replaces the old.** A device saves
//!   one file at a time, and an upload left unfinished (the link dropped
//!   halfway) is dropped by the device's next one. So no timer is needed and
//!   memory is bounded by `EDIT_MAX_BYTES` per enrolled device.
//! - **Parts arrive in order or the upload is dropped.** `tunneld` forwards a
//!   connection's frames in order and this reader handles them in order, so a
//!   part out of place means a part was lost. Nothing of that upload is ever
//!   written, and the device is told `incomplete`.
//! - **Nothing held survives a restart.** A part after a restart finds no
//!   upload and is answered `incomplete`. The device still holds the text.
//! - **The held map is a leaf lock.** It is taken on the reader thread and
//!   nothing else is taken while it is held.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use proto::action::WriteFile;
use proto::link::CpToTun;
use proto::payload::{self, FileWrite, ServerPayload, WriteOutcome, WriteRefusal as Word};
use proto::write::EDIT_MAX_BYTES;

use super::{frame, Cp, MAX_INBOUND_WORKERS};
use crate::write::{write_whole, WriteRefusal};

/// The unfinished uploads, one per device.
#[derive(Default)]
pub(crate) struct Uploads {
    held: Mutex<HashMap<String, Upload>>,
}

/// The parts of one upload received so far, and what every later part must
/// agree with.
struct Upload {
    upload_id: String,
    model_id: String,
    path: String,
    base_sha256: String,
    parts: u32,
    /// The part expected next.
    next: u32,
    text: String,
}

impl Upload {
    fn continued_by(&self, part: &WriteFile) -> bool {
        self.upload_id == part.upload_id
            && self.model_id == part.model_id
            && self.path == part.path
            && self.base_sha256 == part.base_sha256
            && self.parts == part.parts
            && self.next == part.part
    }
}

/// What the reader decided for one part.
enum Step {
    Answer(WriteOutcome, Option<Word>),
    /// The last part arrived. The whole text, to be written on a worker.
    Write(String),
}

/// Handles one part, on the reader thread. Every part is answered.
pub(crate) fn receive(cp: &Arc<Cp>, device_id: String, part: WriteFile) {
    let step = cp.write_uploads.take_part(&device_id, &part);
    let text = match step {
        Step::Answer(outcome, reason) => {
            answer(cp, device_id, &part, outcome, None, reason);
            return;
        }
        Step::Write(text) => text,
    };
    let Some(slot) = cp.take_worker_slot() else {
        tracing::warn!(
            model_id = part.model_id,
            in_flight = MAX_INBOUND_WORKERS,
            "too many inbound frames are already being handled; a save was not written"
        );
        answer(
            cp,
            device_id,
            &part,
            WriteOutcome::Refused,
            None,
            Some(Word::Busy),
        );
        return;
    };
    let me = cp.clone();
    std::thread::spawn(move || {
        let _slot = slot;
        let written = me
            .session_file_root(&part.model_id)
            .and_then(|access| crate::read::session_root(&access.root));
        let result = match written {
            Ok(root) => write_whole(&root, &part.path, &part.base_sha256, &text),
            Err(err) => {
                // Which failure it was goes to the operator's log only, as for
                // a read: the device is told the file could not be reached.
                tracing::warn!(
                    model_id = part.model_id,
                    error = %err,
                    "a device saved a file in a session whose directory could not be resolved"
                );
                Err(WriteRefusal::Unreadable)
            }
        };
        let (outcome, sha256, reason) = match result {
            Ok(sha256) => (WriteOutcome::Saved, Some(sha256), None),
            Err(WriteRefusal::Changed { disk_sha256 }) => {
                (WriteOutcome::Changed, Some(disk_sha256), None)
            }
            Err(WriteRefusal::TooLarge) => (WriteOutcome::Refused, None, Some(Word::TooLarge)),
            Err(WriteRefusal::NotAFile) => (WriteOutcome::Refused, None, Some(Word::NotAFile)),
            Err(WriteRefusal::Outside) => (WriteOutcome::Refused, None, Some(Word::Outside)),
            Err(WriteRefusal::Unreadable) => (WriteOutcome::Refused, None, Some(Word::Unreadable)),
            Err(WriteRefusal::ReadOnly) => (WriteOutcome::Refused, None, Some(Word::ReadOnly)),
        };
        answer(&me, device_id, &part, outcome, sha256, reason);
    });
}

impl Uploads {
    fn take_part(&self, device_id: &str, part: &WriteFile) -> Step {
        let mut held = self.held.lock().unwrap_or_else(|p| p.into_inner());
        let upload = if part.part == 0 {
            // A first part starts an upload, and replaces whatever this
            // device left unfinished.
            held.remove(device_id);
            Upload {
                upload_id: part.upload_id.clone(),
                model_id: part.model_id.clone(),
                path: part.path.clone(),
                base_sha256: part.base_sha256.clone(),
                parts: part.parts,
                next: 0,
                text: String::new(),
            }
        } else {
            match held.remove(device_id) {
                Some(upload) if upload.continued_by(part) => upload,
                Some(upload) if upload.upload_id != part.upload_id => {
                    // A part of an upload this one replaced. The newer upload
                    // is kept.
                    held.insert(device_id.to_string(), upload);
                    return Step::Answer(WriteOutcome::Refused, Some(Word::Incomplete));
                }
                // The held upload's own part, out of place: a part was lost,
                // so the upload can never be whole and is dropped.
                Some(_) | None => {
                    return Step::Answer(WriteOutcome::Refused, Some(Word::Incomplete))
                }
            }
        };
        let mut upload = upload;
        if upload.text.len() + part.text.len() > EDIT_MAX_BYTES {
            return Step::Answer(WriteOutcome::Refused, Some(Word::TooLarge));
        }
        upload.text.push_str(&part.text);
        upload.next += 1;
        if upload.next == upload.parts {
            return Step::Write(upload.text);
        }
        held.insert(device_id.to_string(), upload);
        Step::Answer(WriteOutcome::Received, None)
    }
}

/// The longest path an answer echoes. A device names a file by a path the
/// filesystem accepts, so a longer one names nothing, and echoing it whole
/// could make an answer larger than the frame the request arrived in once
/// its own fields are added. The nonce correlates the answer either way.
const MAX_ECHOED_PATH_BYTES: usize = libc::PATH_MAX as usize;

fn answer(
    cp: &Cp,
    device_id: String,
    part: &WriteFile,
    outcome: WriteOutcome,
    sha256: Option<String>,
    reason: Option<Word>,
) {
    let path = if part.path.len() <= MAX_ECHOED_PATH_BYTES {
        part.path.clone()
    } else {
        String::new()
    };
    let body = FileWrite {
        model_id: part.model_id.clone(),
        path,
        upload_id: part.upload_id.clone(),
        part: part.part,
        outcome,
        sha256,
        reason,
        nonce: part.nonce.clone(),
    }
    .to_body();
    // `seq: 0` and no envelope resident, as every direct answer: it is never
    // stored, so it has no position in any channel.
    cp.queue(CpToTun::Direct {
        device_id,
        frame: frame("control", None, payload::FILE_WRITE, body),
    });
}
