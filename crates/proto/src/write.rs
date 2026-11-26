//! The ceilings of a whole-file save from a device (`write_file`).
//!
//! A device saves a text file it edited by sending the whole text, cut into
//! parts, each part its own signed command. The control plane buffers the
//! parts of one upload and writes the file once, after the last part, only if
//! the file on disk still has the hash the device loaded.
//!
//! Both constants are defined here, in `proto`, because the phone mirrors them
//! (`pwa/src/model/editor-limits.ts`) and a test compares the two copies.

/// The largest text a device may save, in UTF-8 bytes.
///
/// It bounds what the control plane holds in memory for one unfinished upload
/// and what one save may write. The phone opens a larger file in the reader
/// rather than the editor, so a save of a larger file is never prepared, and
/// one that arrives anyway is refused `too_large`.
pub const EDIT_MAX_BYTES: usize = 4 * 1024 * 1024;

/// The largest serialized signed frame one part of a save may be.
///
/// The phone measures each part's whole signed frame against this before it
/// sends it. It is below [`crate::frame::MAX_FRAME_BYTES`] so a part is never
/// a frame the link would drop, and it measures the frame rather than the
/// text because JSON escaping makes the text's share of a frame vary.
pub const WRITE_PART_FRAME_BYTES: usize = 48 * 1024;

const _: () = assert!(WRITE_PART_FRAME_BYTES < crate::frame::MAX_FRAME_BYTES);
