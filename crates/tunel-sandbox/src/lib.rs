//! The policy half of `tunel-sandbox`, shared with `tunel-cp`.
//!
//! The binary (`src/bin/tunel-sandbox`) builds the view; this library only
//! says what a policy file contains, so `tunel-cp` renders the exact text the
//! sandbox parses. It carries no mount code.

pub mod policy;
