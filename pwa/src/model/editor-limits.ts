/** The ceilings of a whole-file save. Both mirror `crates/proto/src/write.rs`,
 * and a test compares the two copies. */

/** The largest text the editor takes, in UTF-8 bytes. A larger file opens in
 * the reader. */
export const EDIT_MAX_BYTES = 4 * 1024 * 1024;

/** The largest serialized signed frame one part of a save may be. */
export const WRITE_PART_FRAME_BYTES = 48 * 1024;
