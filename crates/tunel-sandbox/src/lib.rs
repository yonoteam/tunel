//! The policy half of `tunel-sandbox`, shared with `tunel-cp`.
//!
//! The binary (`src/bin/tunel-sandbox`) applies mounts. This library defines
//! the policy format so `tunel-cp` renders the exact text the sandbox parses,
//! without depending on mount code.

pub mod policy;
