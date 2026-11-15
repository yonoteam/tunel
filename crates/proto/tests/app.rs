//! The ports and origins an app is given.

use proto::app::{app_origin, app_ports, loopback_port, AppRefusal, APP_PORTS};

#[test]
fn the_loopback_port_is_the_public_port_plus_the_offset() {
    assert_eq!(loopback_port(8601), 18601);
}

#[test]
fn an_app_origin_is_the_hosts_origin_with_the_apps_port() {
    assert_eq!(
        app_origin("https://10.7.0.1:8443", 8601).as_deref(),
        Some("https://10.7.0.1:8601")
    );
    assert_eq!(
        app_origin("https://tunel.home:8443/", 8700).as_deref(),
        Some("https://tunel.home:8700")
    );
    assert_eq!(
        app_origin("https://[fd00::1]:8443", 8601).as_deref(),
        Some("https://[fd00::1]:8601")
    );
}

#[test]
fn an_origin_with_no_host_has_no_app_origin() {
    assert_eq!(app_origin("https://", 8601), None);
    assert_eq!(app_origin("https://:8443", 8601), None);
    assert_eq!(app_origin("", 8601), None);
}

#[test]
fn the_compiled_range_is_in_force_when_the_override_is_unset() {
    // The override is read only in a debug build and no test here sets it.
    if std::env::var_os(proto::app::TEST_ONLY_APP_PORTS_ENV).is_none() {
        assert_eq!(app_ports(), APP_PORTS);
    }
}

#[test]
fn both_port_ranges_are_below_the_ephemeral_range() {
    assert!(loopback_port(*APP_PORTS.end()) < 32768);
}

#[test]
fn the_wire_words_are_kebab_case_and_round_trip() {
    assert_eq!(AppRefusal::DiskEmergency.as_wire(), "disk-emergency");
    assert_eq!(
        AppRefusal::DiskSafetyUnavailable.as_wire(),
        "disk-safety-unavailable"
    );
    assert_eq!(
        AppRefusal::ResourceSafetyUnavailable.as_wire(),
        "resource-safety-unavailable"
    );
    for reason in AppRefusal::ALL {
        let text = serde_json::to_string(&reason).unwrap();
        assert_eq!(text, format!("\"{}\"", reason.as_wire()));
        assert_eq!(serde_json::from_str::<AppRefusal>(&text).unwrap(), reason);
    }
}
