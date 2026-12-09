//! The root-owned updater. It is outside the deploy set it installs, so a
//! phone bundle cannot replace it.
//!
//! A build is staged into quarantine, hashed, and offered to the phone as a
//! card. The updater verifies the phone's signature over that hash before it
//! installs anything. None of the binaries it installs runs as root, and
//! `crates/tunel-updated/src/bundle.rs` defines the closed layout a staged
//! bundle must have.

pub mod admin;
pub mod bundle;
pub mod card;
pub mod ceremony;
pub mod install;
pub mod root;
pub mod stage;
pub mod store;
pub mod verify;
pub mod watchdog;

pub(crate) fn lock_recover<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
