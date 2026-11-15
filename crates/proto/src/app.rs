//! The vocabulary of apps: a resident's web app opened from the phone in a
//! cross-origin frame.
//!
//! Only words live here. What starts, probes and relays an app is the two
//! daemons' business; this module is what they and the phone agree on.

use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

/// The public ports an app may be given, on the tunnel address. A compiled
/// constant and never a config key: it is a security boundary the frame
/// sandbox and `tunneld`'s listeners both check against.
pub const APP_PORTS: RangeInclusive<u16> = 8600..=8799;

/// What is added to a public port to get the loopback port the app itself
/// listens on. Both ranges sit below the kernel's ephemeral range.
pub const APP_LOOPBACK_OFFSET: u16 = 10000;

/// A debug-build override of [`APP_PORTS`], `"<lo>-<hi>"`, so tests never touch
/// the compiled range. A release build never reads it.
pub const TEST_ONLY_APP_PORTS_ENV: &str = "TUNEL_TEST_APP_PORTS";

/// The range in force: [`APP_PORTS`], or under `debug_assertions` the range
/// [`TEST_ONLY_APP_PORTS_ENV`] names. An override that does not parse is
/// ignored rather than widening anything.
pub fn app_ports() -> RangeInclusive<u16> {
    if cfg!(debug_assertions) {
        if let Some(range) = std::env::var(TEST_ONLY_APP_PORTS_ENV)
            .ok()
            .and_then(|text| parse_range(&text))
        {
            return range;
        }
    }
    APP_PORTS
}

fn parse_range(text: &str) -> Option<RangeInclusive<u16>> {
    let (lo, hi) = text.split_once('-')?;
    let (lo, hi) = (
        lo.trim().parse::<u16>().ok()?,
        hi.trim().parse::<u16>().ok()?,
    );
    (lo <= hi).then_some(lo..=hi)
}

/// The loopback port of an app whose public port is `public`.
pub fn loopback_port(public: u16) -> u16 {
    public + APP_LOOPBACK_OFFSET
}

/// An app's origin: the scheme and host of `tunel_origin` with the app's
/// public port. `None` when `tunel_origin` names no host.
pub fn app_origin(tunel_origin: &str, public: u16) -> Option<String> {
    let rest = tunel_origin.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if authority.starts_with('[') {
        let end = authority.find(']')?;
        &authority[..=end]
    } else {
        authority.split(':').next()?
    };
    if host.is_empty() || host == "[]" {
        return None;
    }
    Some(format!("https://{host}:{public}"))
}

/// Why an app did not open. Closed, like
/// [`RefusalReason`](crate::link::RefusalReason): the phone holds a sentence
/// for every word but `superseded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppRefusal {
    NotAnApp,
    BadManifest,
    StartFailed,
    ResourceSafetyUnavailable,
    DiskEmergency,
    DiskSafetyUnavailable,
    Exited,
    NotReady,
    EntryFailed,
    ListensBeyondLoopback,
    RefusesFraming,
    PortUnavailable,
    NoFreePort,
    /// A newer open from the same screen replaced this one, so the phone has
    /// already moved on. Never drawn.
    Superseded,
}

impl AppRefusal {
    /// Every word, pinned by `the_refusal_vocabularies_are_closed_lists`
    /// (`proto/tests/vectors.rs`), whose match has no catch-all arm.
    pub const ALL: [AppRefusal; 14] = [
        AppRefusal::NotAnApp,
        AppRefusal::BadManifest,
        AppRefusal::StartFailed,
        AppRefusal::ResourceSafetyUnavailable,
        AppRefusal::DiskEmergency,
        AppRefusal::DiskSafetyUnavailable,
        AppRefusal::Exited,
        AppRefusal::NotReady,
        AppRefusal::EntryFailed,
        AppRefusal::ListensBeyondLoopback,
        AppRefusal::RefusesFraming,
        AppRefusal::PortUnavailable,
        AppRefusal::NoFreePort,
        AppRefusal::Superseded,
    ];

    /// The word on the wire, written out so a rename of a variant cannot move
    /// it.
    pub fn as_wire(&self) -> &'static str {
        match self {
            AppRefusal::NotAnApp => "not-an-app",
            AppRefusal::BadManifest => "bad-manifest",
            AppRefusal::StartFailed => "start-failed",
            AppRefusal::ResourceSafetyUnavailable => "resource-safety-unavailable",
            AppRefusal::DiskEmergency => "disk-emergency",
            AppRefusal::DiskSafetyUnavailable => "disk-safety-unavailable",
            AppRefusal::Exited => "exited",
            AppRefusal::NotReady => "not-ready",
            AppRefusal::EntryFailed => "entry-failed",
            AppRefusal::ListensBeyondLoopback => "listens-beyond-loopback",
            AppRefusal::RefusesFraming => "refuses-framing",
            AppRefusal::PortUnavailable => "port-unavailable",
            AppRefusal::NoFreePort => "no-free-port",
            AppRefusal::Superseded => "superseded",
        }
    }
}
