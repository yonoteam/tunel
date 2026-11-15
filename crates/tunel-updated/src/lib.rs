//! The root-owned updater, deliberately outside the deploy set it installs.
//!
//! A build is staged into quarantine, hashed, and offered to the phone as a
//! card; a tap's signature over that hash is verified before anything is
//! installed. Nothing this daemon installs runs as root — see
//! `crates/tunel-updated/src/bundle.rs` for the closed layout a staged
//! bundle is required to hold.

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
