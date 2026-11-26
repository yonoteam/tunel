//! Daemon and one-shot commands share this config decoder. Heartbeat validation protects the
//! phone's kill-switch status, harness paths select the launched binary, and `browse_root`
//! enables phone browsing and launching.

use tunel_cp::daemon::{CpConfig, HEARTBEAT_MAX_MS, HEARTBEAT_MIN_MS};

/// Required paths use absolute spellings.
const REQUIRED: [(&str, &str); 5] = [
    ("registry_path", "/srv/tunel/registry.json"),
    ("store_dir", "/srv/tunel/traces"),
    ("adapter_socket", "/srv/tunel/adapter.sock"),
    ("tunnel_socket", "/srv/tunel/cp.sock"),
    ("resident_bin", "/usr/local/bin/tunel-resident"),
];

/// The helper supplies the required fields so each validation case specifies only the field it
/// tests.
fn config_with(extra: &str) -> String {
    let mut text = String::new();
    for (key, value) in REQUIRED {
        text.push_str(&format!("{key} = \"{value}\"\n"));
    }
    text.push_str(extra);
    text.push('\n');
    text
}

/// Replace required fields rather than appending duplicate keys, which TOML rejects before
/// validation.
fn config_replacing(field: &str, line: &str) -> String {
    let mut text = String::new();
    let mut replaced = false;
    for (key, value) in REQUIRED {
        if key == field {
            text.push_str(line);
            text.push('\n');
            replaced = true;
        } else {
            text.push_str(&format!("{key} = \"{value}\"\n"));
        }
    }
    if !replaced {
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// The helper applies the installer's substitutions in their original order. The template itself is not
/// valid deployed configuration. The shared `__PREVIEW_SOCKET__` substitution keeps the
/// binding and dialling daemons on the same path.
fn render_example(prefix: &str, claude_bin: &str, browse_root: Option<&str>) -> String {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/cp.toml.example"
    ))
    .expect("the shipped example config");
    text.lines()
        .map(|line| {
            let line = line
                .replace(
                    "__PREVIEW_SOCKET__",
                    &format!("{prefix}/state/preview.sock"),
                )
                .replace("__PREFIX__", prefix);
            if line.starts_with("claude_bin = ") {
                return format!("claude_bin = \"{claude_bin}\"");
            }
            match (line.starts_with("# browse_root = "), browse_root) {
                (true, Some(root)) => format!("browse_root = \"{root}\""),
                _ => line,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn err(text: &str) -> String {
    match CpConfig::from_toml_str(text) {
        Ok(cfg) => panic!("expected a refusal, got {cfg:?}"),
        Err(e) => format!("{e:#}"),
    }
}

/// Casting a negative TOML integer to `u64` would wrap to an interval of about 1.8e19
/// milliseconds, roughly six hundred million years. The phone would continuously warn that the
/// kill switch may be down rather than identify the config error.
#[test]
fn a_negative_heartbeat_is_refused_rather_than_wrapping_to_never() {
    let msg = err(&config_with("heartbeat_ms = -1"));
    assert!(
        msg.contains("heartbeat_ms"),
        "the refusal should name the field: {msg}"
    );
}

/// A zero interval makes `beat()` publish and store heartbeats without pausing, consuming CPU
/// and disk writes even though trace eviction bounds the channel.
#[test]
fn a_zero_heartbeat_is_refused_rather_than_spinning_the_store() {
    let msg = err(&config_with("heartbeat_ms = 0"));
    assert!(
        msg.contains("heartbeat_ms"),
        "the refusal should name the field: {msg}"
    );
}

/// The heartbeat interval must stay below the phone's silence threshold to avoid false
/// kill-switch warnings.
#[test]
fn a_heartbeat_longer_than_the_phone_waits_is_refused() {
    let msg = err(&config_with(&format!(
        "heartbeat_ms = {}",
        HEARTBEAT_MAX_MS + 1
    )));
    assert!(
        msg.contains("heartbeat_ms"),
        "the refusal should name the field: {msg}"
    );
}

/// Faster heartbeats than the minimum add stored frames without improving the phone's
/// reachability evidence.
#[test]
fn a_heartbeat_faster_than_the_floor_is_refused() {
    let msg = err(&config_with(&format!(
        "heartbeat_ms = {}",
        HEARTBEAT_MIN_MS - 1
    )));
    assert!(
        msg.contains("heartbeat_ms"),
        "the refusal should name the field: {msg}"
    );
}

#[test]
fn both_ends_of_the_heartbeat_range_are_themselves_accepted() {
    for ms in [HEARTBEAT_MIN_MS, HEARTBEAT_MAX_MS] {
        let cfg = CpConfig::from_toml_str(&config_with(&format!("heartbeat_ms = {ms}")))
            .unwrap_or_else(|e| panic!("{ms} ms is inside the range and was refused: {e:#}"));
        assert_eq!(cfg.heartbeat_ms, ms);
    }
}

/// The configuration accepts the intervals written by the walkthrough, pairing integration test and resident
/// smoke script without rewriting their configured values.
#[test]
fn the_intervals_this_repositorys_own_harnesses_write_are_accepted() {
    for ms in [200, 500, 5_000] {
        let cfg = CpConfig::from_toml_str(&config_with(&format!("heartbeat_ms = {ms}")))
            .unwrap_or_else(|e| panic!("a harness in this repository writes {ms}: {e:#}"));
        assert_eq!(cfg.heartbeat_ms, ms);
    }
}

/// Replacing a wrong-typed `claude_bin` with the bare default `claude` can defer failure until
/// the transient unit starts, where the config error is no longer apparent.
#[test]
fn a_wrong_typed_claude_bin_is_refused_rather_than_silently_replaced() {
    let msg = err(&config_with("claude_bin = 42"));
    assert!(
        msg.contains("claude_bin"),
        "the refusal should name the field: {msg}"
    );
}

/// The installer substitutes an absolute harness path, while the shipped example uses a bare
/// name. Absence must select that declared default without accepting a wrong type.
#[test]
fn an_absent_claude_bin_keeps_its_declared_default() {
    let cfg = CpConfig::from_toml_str(&config_with("")).expect("claude_bin is optional");
    assert_eq!(cfg.claude_bin, "claude");
}

/// The daemon rejects an empty harness name at config load instead of after starting a transient unit.
#[test]
fn an_empty_claude_bin_is_refused() {
    let msg = err(&config_with("claude_bin = \"  \""));
    assert!(
        msg.contains("claude_bin"),
        "the refusal should name the field: {msg}"
    );
}

/// Codex must have a default for installations that omit the key, while rejecting wrong types
/// and empty names.
#[test]
fn a_wrong_typed_codex_bin_is_refused_rather_than_silently_replaced() {
    let msg = err(&config_with("codex_bin = 42"));
    assert!(
        msg.contains("codex_bin"),
        "the refusal should name the field: {msg}"
    );
}

#[test]
fn an_absent_codex_bin_keeps_its_declared_default() {
    let cfg = CpConfig::from_toml_str(&config_with("")).expect("codex_bin is optional");
    assert_eq!(cfg.codex_bin, "codex");
}

/// The daemon applies default resource ceilings even when the config omits them. The defaults accommodate
/// release builds and large dependency installs.
#[test]
fn an_absent_set_of_ceilings_keeps_the_declared_defaults() {
    let cfg = CpConfig::from_toml_str(&config_with("")).expect("the ceilings are optional");
    assert_eq!(cfg.memory_max, "8G");
    assert_eq!(cfg.tasks_max, 4096);
    assert_eq!(cfg.cpu_weight, 50);
}

/// The resident smoke script sets `memory_max` to exercise a lower ceiling through the
/// deployed config path.
#[test]
fn a_configured_ceiling_wins_over_the_default() {
    let cfg = CpConfig::from_toml_str(&config_with(
        "memory_max = \"64M\"\ntasks_max = 64\ncpu_weight = 10",
    ))
    .expect("the ceilings are configurable");
    assert_eq!(cfg.memory_max, "64M");
    assert_eq!(cfg.tasks_max, 64);
    assert_eq!(cfg.cpu_weight, 10);
}

/// The daemon rejects a blank Codex binary at load so a phone launch does not fail inside a transient
/// unit.
#[test]
fn an_empty_codex_bin_is_refused() {
    let msg = err(&config_with("codex_bin = \"  \""));
    assert!(
        msg.contains("codex_bin"),
        "the refusal should name the field: {msg}"
    );
}

/// A wrong-typed `browse_root` must not become `None`, which disables phone browsing and
/// launch without identifying the typo.
#[test]
fn a_wrong_typed_browse_root_is_refused_rather_than_disabling_launch() {
    let msg = err(&config_with("browse_root = true"));
    assert!(
        msg.contains("browse_root"),
        "the refusal should name the field: {msg}"
    );
}

/// Without an explicit `browse_root`, refuse phone browse and launch requests rather than
/// selecting a default directory.
#[test]
fn an_absent_browse_root_is_still_no_root_at_all() {
    let cfg = CpConfig::from_toml_str(&config_with("")).expect("browse_root is optional");
    assert_eq!(cfg.browse_root, None);
}

#[test]
fn a_wrong_typed_allowed_tools_is_refused_rather_than_becoming_no_tools() {
    let msg = err(&config_with("allowed_tools = 3"));
    assert!(
        msg.contains("allowed_tools"),
        "the refusal should name the field: {msg}"
    );
}

#[test]
fn an_absent_allowed_tools_is_still_none() {
    let cfg = CpConfig::from_toml_str(&config_with("")).expect("allowed_tools is optional");
    assert_eq!(cfg.allowed_tools, None);
}

/// The daemon and one-shot commands can have different working directories. A relative
/// `store_dir` would select separate stores for processes intended to share one.
#[test]
fn a_relative_path_is_refused_because_two_processes_read_this_file() {
    let msg = err(&config_replacing("store_dir", "store_dir = \"traces\""));
    assert!(
        msg.contains("store_dir"),
        "the refusal should name the field: {msg}"
    );
}

#[test]
fn each_path_field_is_required_to_be_absolute() {
    for field in [
        "registry_path",
        "store_dir",
        "adapter_socket",
        "tunnel_socket",
        "resident_bin",
        "browse_root",
    ] {
        let msg = err(&config_replacing(
            field,
            &format!("{field} = \"somewhere/relative\""),
        ));
        assert!(
            msg.contains(field),
            "a relative {field} was refused without naming it: {msg}"
        );
    }
}

/// Configuration loading reports all validation failures together to avoid requiring a separate restart for each
/// config correction over a phone link.
#[test]
fn every_validation_failure_is_reported_at_once() {
    let text = config_replacing("store_dir", "store_dir = \"traces\"").replace(
        "/usr/local/bin/tunel-resident",
        "target/debug/tunel-resident",
    ) + "heartbeat_ms = 0\n";
    let msg = err(&text);
    for expected in ["heartbeat_ms", "store_dir", "resident_bin"] {
        assert!(
            msg.contains(expected),
            "only some of the three faults were reported; {expected} is missing from: {msg}"
        );
    }
}

#[test]
fn a_missing_required_field_names_itself() {
    let msg = err(&config_replacing("registry_path", ""));
    assert!(
        msg.contains("registry_path"),
        "the refusal should name the missing field: {msg}"
    );
}

/// Validate the rendered example because `install.sh` writes it as deployed configuration.
#[test]
fn the_shipped_example_config_parses_as_the_installer_renders_it() {
    let cfg = CpConfig::from_toml_str(&render_example("/etc/tunel", "/usr/bin/claude", None))
        .expect("the shipped example must parse");
    assert_eq!(
        cfg.registry_path,
        std::path::PathBuf::from("/etc/tunel/state-cp/registry-residents.json")
    );
    assert_eq!(cfg.claude_bin, "/usr/bin/claude");
    // The installer places preview under `state/`, the directory `tunneld.service` can write.
    // Check both text and parsed value: omitting `preview_socket` derives the same path, so
    // parsing alone cannot prove the installer writes the key.
    assert!(
        render_example("/etc/tunel", "/usr/bin/claude", None)
            .lines()
            .any(|l| l.starts_with("preview_socket = ")),
        "the shipped example no longer writes preview_socket; the parse below \
         cannot see that, because the derived default is the same path"
    );
    assert_eq!(
        cfg.preview_socket,
        Some(std::path::PathBuf::from("/etc/tunel/state/preview.sock"))
    );
    // Check the rendered text too: the parsed default equals `codex`, so a value assertion
    // alone cannot detect an example that omits the key.
    assert!(
        render_example("/etc/tunel", "/usr/bin/claude", None)
            .lines()
            .any(|l| l.starts_with("codex_bin = ")),
        "the shipped example never mentions codex_bin"
    );
    assert_eq!(cfg.codex_bin, "codex");
    assert_eq!(cfg.heartbeat_ms, 5_000);
    // Keep browsing and phone launch disabled until the operator chooses a root.
    assert_eq!(cfg.browse_root, None);
}

/// The installer uncomments `browse_root` when `BROWSE_ROOT` is set.
#[test]
fn the_example_carries_a_browse_root_when_the_installer_sets_one() {
    let cfg = CpConfig::from_toml_str(&render_example(
        "/etc/tunel",
        "/usr/bin/claude",
        Some("/home/op/Programs"),
    ))
    .expect("the shipped example with a root must parse");
    assert_eq!(
        cfg.browse_root,
        Some(std::path::PathBuf::from("/home/op/Programs"))
    );
}

/// A code update appends `browse_root` instead of editing the commented template line.
#[test]
fn the_shape_a_code_update_appends_still_loads() {
    let text = format!(
        "{}\nbrowse_root = \"/home/op/Programs\"\n",
        render_example("/etc/tunel", "/usr/bin/claude", None)
    );
    let cfg = CpConfig::from_toml_str(&text).expect("an updated deployment must still load");
    assert_eq!(
        cfg.browse_root,
        Some(std::path::PathBuf::from("/home/op/Programs"))
    );
}

/// Configuration loading accepts a trailing TOML comment when an operator substitutes a test harness for
/// `claude_bin`, without depending on an operator-only script.
#[test]
fn the_synthetic_session_fixtures_rewritten_config_still_loads() {
    let deployed = render_example("/etc/tunel", "/usr/bin/claude", Some("/home/op/Programs"));
    let rewritten = deployed
        .lines()
        .map(|l| {
            if l.starts_with("claude_bin = ") {
                "claude_bin = \"/opt/tunel-test/phone-test-harness.sh\"  # test fixture, not claude"
                    .to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let cfg = CpConfig::from_toml_str(&rewritten).expect("the phone-test fixture config");
    assert_eq!(cfg.claude_bin, "/opt/tunel-test/phone-test-harness.sh");
}

/// Configuration loading reports unknown keys because a misspelled `browse_root` disables browse and launch. Keep
/// them nonfatal: the deployed config may not be readable from a development checkout,
/// preventing repair of a daemon that refuses to start.
#[test]
fn an_unrecognised_key_is_reported_without_refusing_the_file() {
    let text = config_with("browse_roots = \"/home/op/Programs\"");
    let cfg = CpConfig::from_toml_str(&text).expect("an unknown key must not refuse the file");
    assert_eq!(cfg.browse_root, None);
    assert_eq!(
        tunel_cp::daemon::unrecognised_config_keys(&text),
        vec!["browse_roots".to_string()]
    );
}

/// Recognised fields must not be reported as typos by an outdated key list.
#[test]
fn no_field_the_example_carries_is_reported_as_unrecognised() {
    let text = render_example("/etc/tunel", "/usr/bin/claude", Some("/home/op/Programs"));
    let unknown = tunel_cp::daemon::unrecognised_config_keys(&text);
    assert!(
        unknown.is_empty(),
        "the shipped example's own keys were called unrecognised: {unknown:?}"
    );
    // Check all struct fields, including fields absent from the rendered example.
    let all = config_with(
        "claude_bin = \"claude\"\ncodex_bin = \"codex\"\nallowed_tools = \"Bash\"\nheartbeat_ms = 5000\nbrowse_root = \"/tmp\"\npreview_socket = \"/run/tunel/preview.sock\"\nmemory_max = \"8G\"\ntasks_max = 4096\ncpu_weight = 50",
    );
    assert!(
        tunel_cp::daemon::unrecognised_config_keys(&all).is_empty(),
        "a field the config really carries was called unrecognised: {:?}",
        tunel_cp::daemon::unrecognised_config_keys(&all)
    );
}

/// Derive the preview path beside `tunnel_socket` so phone deploys, whose bundles exclude
/// config files, can enable preview. Both daemons already share that socket path. Deriving
/// from `adapter_socket` can select a directory `tunneld.service` cannot write. Check the
/// installer's split-directory layout because the flat fixture would also pass with the wrong
/// source path.
///
/// Mutation: derive it from `adapter_socket` — `/srv/tunel/preview.sock` is
/// still produced here only because this fixture flattens both into one
/// directory, which is why the assertion below names the real installer's
/// two-directory layout as well.
#[test]
fn a_config_naming_no_preview_socket_gets_one_beside_the_tunnel_socket() {
    let cfg = CpConfig::from_toml_str(&config_with("")).expect("a valid config");
    assert_eq!(
        cfg.preview_socket,
        Some(std::path::PathBuf::from("/srv/tunel/preview.sock")),
        "an absent preview_socket must default beside tunnel_socket, not stay None"
    );

    // Use the installer's split layout: `state-cp/` belongs to the operator, while `state/` is
    // writable by `tunneld.service`.
    let split = config_replacing(
        "adapter_socket",
        "adapter_socket = \"/etc/tunel/state-cp/adapter.sock\"",
    );
    let split = split.replace(
        "tunnel_socket = \"/srv/tunel/cp.sock\"",
        "tunnel_socket = \"/etc/tunel/state/cp.sock\"",
    );
    let cfg = CpConfig::from_toml_str(&split).expect("a valid config");
    assert_eq!(
        cfg.preview_socket,
        Some(std::path::PathBuf::from("/etc/tunel/state/preview.sock")),
        "the default must be derived from tunnel_socket, not from adapter_socket"
    );
}

#[test]
fn a_configured_preview_socket_wins_over_the_default() {
    let cfg = CpConfig::from_toml_str(&config_with(
        "preview_socket = \"/run/tunel/elsewhere.sock\"",
    ))
    .expect("a valid config");
    assert_eq!(
        cfg.preview_socket,
        Some(std::path::PathBuf::from("/run/tunel/elsewhere.sock"))
    );
}

#[test]
fn dictation_socket_paths_require_no_configuration_keys() {
    let cfg = CpConfig::from_toml_str(&config_with("")).unwrap();
    assert_eq!(
        proto::dictation::dictation_ingress_socket_beside(&cfg.tunnel_socket),
        std::path::PathBuf::from("/srv/tunel/dictation.sock")
    );
    assert_eq!(
        proto::dictation::asr_socket_under(&cfg.store_dir),
        cfg.store_dir.join("asr.sock")
    );
    assert!(tunel_cp::daemon::unrecognised_config_keys(&config_with("")).is_empty());
}
