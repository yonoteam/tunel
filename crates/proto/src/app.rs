//! Shared wire vocabulary for resident web apps framed on their own origins.
//! The daemons launch, probe, and relay apps. This module defines their contract
//! with the phone.

use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

/// Public app ports on the tunnel address. Keep this range compiled rather
/// than configurable: the frame sandbox and `tunneld` listeners both use it as
/// a security boundary.
pub const APP_PORTS: RangeInclusive<u16> = 8600..=8799;

/// Offset from the public port to the app's loopback listener. Both compiled
/// ranges are below the kernel's ephemeral range.
pub const APP_LOOPBACK_OFFSET: u16 = 10000;

/// Debug builds accept `"<lo>-<hi>"` to let tests isolate their port range.
/// Release builds never read this override.
pub const TEST_ONLY_APP_PORTS_ENV: &str = "TUNEL_TEST_APP_PORTS";

/// Debug builds may override [`APP_PORTS`] through [`TEST_ONLY_APP_PORTS_ENV`].
/// Ignore invalid overrides so they cannot widen the range.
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

pub fn loopback_port(public: u16) -> u16 {
    public + APP_LOOPBACK_OFFSET
}

/// The app origin uses the tunnel's HTTPS host with the app's public port.
/// The result is `None` for a non-HTTPS origin or a missing host.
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

/// The phone maps each refusal to a sentence, except `superseded`, which is
/// not displayed. Keep the vocabulary closed, as for
/// [`RefusalReason`](crate::link::RefusalReason).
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
    /// A newer open from the same screen replaced this request. Do not display
    /// this refusal because that screen no longer awaits the earlier result.
    Superseded,
}

impl AppRefusal {
    /// An exhaustive match in `the_refusal_vocabularies_are_closed_lists`
    /// (`proto/tests/vectors.rs`) checks this list.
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

    /// Explicit wire words keep variant renames from changing the protocol.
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
