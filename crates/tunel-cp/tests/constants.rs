//! The control plane's constants the app's tests compare against, written to
//! `tests/constants.json` so those tests read a file Rust generates instead of
//! reading Rust source as text. Durations are whole milliseconds.

use std::fs;
use std::path::Path;
use std::time::Duration;

use tunel_cp::app::launch::{
    APP_STOP_GRACE, INTERFACE_DEADLINE, QUERY_DEADLINE, START_DEADLINE, STOP_MARGIN,
};
use tunel_cp::app::probe::{APP_PROBE_TIMEOUT, MAX_REDIRECTS, READY_POLL};
use tunel_cp::app::supervisor::APP_READY_DEADLINE;
use tunel_cp::daemon::MAX_GLOBAL_RUNNING_RESIDENTS;
use tunel_cp::ollama::{OLLAMA_CATALOG_TIMEOUT, OLLAMA_TIMEOUT};
use tunel_cp::sandbox_policy::PRIVATE_TMP_QUERY_DEADLINE;
use tunel_cp::usage::DEADLINE_MS;

const REGENERATE: &str = "TUNEL_UPDATE_CONSTANTS=1 cargo test -p tunel-cp --test constants";

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).expect("a deadline fits in u64 milliseconds")
}

fn rendered() -> String {
    let constants = serde_json::json!({
        "generator": "crates/tunel-cp/tests/constants.rs",
        "regenerate": REGENERATE,
        "app_stop_grace_ms": ms(APP_STOP_GRACE),
        "app_stop_margin_ms": ms(STOP_MARGIN),
        "app_query_deadline_ms": ms(QUERY_DEADLINE),
        "app_start_deadline_ms": ms(START_DEADLINE),
        "app_interface_deadline_ms": ms(INTERFACE_DEADLINE),
        "private_tmp_query_deadline_ms": ms(PRIVATE_TMP_QUERY_DEADLINE),
        "app_ready_deadline_ms": ms(APP_READY_DEADLINE),
        "app_probe_timeout_ms": ms(APP_PROBE_TIMEOUT),
        "app_ready_poll_ms": ms(READY_POLL),
        "app_max_redirects": MAX_REDIRECTS,
        "usage_deadline_ms": DEADLINE_MS,
        "ollama_timeout_ms": ms(OLLAMA_TIMEOUT),
        "ollama_catalog_timeout_ms": ms(OLLAMA_CATALOG_TIMEOUT),
        "max_global_running_residents": MAX_GLOBAL_RUNNING_RESIDENTS,
    });
    serde_json::to_string_pretty(&constants).expect("the constants render") + "\n"
}

/// The drift check: the checked-in file is an output of the code, so the
/// app's tests never compare against a hand-kept copy.
#[test]
fn the_checked_in_constants_are_what_the_code_says() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/constants.json");
    let want = rendered();
    if std::env::var_os("TUNEL_UPDATE_CONSTANTS").is_some() {
        fs::write(&path, &want).expect("the constants file can be written");
        return;
    }
    match fs::read_to_string(&path) {
        Ok(found) => assert!(
            found == want,
            "{} differs from what the code says.\nRegenerate with `{REGENERATE}`, then read the diff.",
            path.display(),
        ),
        Err(err) => panic!(
            "{} could not be read: {err}\nRegenerate with `{REGENERATE}`, then read the diff.",
            path.display(),
        ),
    }
}
