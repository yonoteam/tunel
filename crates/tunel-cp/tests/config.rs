//! What the control plane accepts as a configuration file.
//!
//! Every subcommand of `tunel-cp` — the daemon's `serve` and each one-shot
//! operator command — builds its `Cp` from this one decode, so a value that
//! gets through here is a value the whole control plane runs on. Three of the
//! fields decide something that fails silently rather than loudly when it is
//! wrong: the heartbeat is the phone's only evidence that the kill switch is
//! reachable, `claude_bin` is the binary a resident actually becomes, and
//! `browse_root` is what gates browsing and launching from a phone.

use tunel_cp::daemon::{CpConfig, HEARTBEAT_MAX_MS, HEARTBEAT_MIN_MS};

/// The five fields with no default, spelled absolutely.
const REQUIRED: [(&str, &str); 5] = [
    ("registry_path", "/srv/tunel/registry.json"),
    ("store_dir", "/srv/tunel/traces"),
    ("adapter_socket", "/srv/tunel/adapter.sock"),
    ("tunnel_socket", "/srv/tunel/cp.sock"),
    ("resident_bin", "/usr/local/bin/tunel-resident"),
];

/// A valid file, with whatever extra lines a case needs appended. Written as a
/// helper because every case below is about one field and would otherwise bury
/// it in five lines of scaffolding.
fn config_with(extra: &str) -> String {
    let mut text = String::new();
    for (key, value) in REQUIRED {
        text.push_str(&format!("{key} = \"{value}\"\n"));
    }
    text.push_str(extra);
    text.push('\n');
    text
}

/// The same file with one line written differently — a duplicate key is a TOML
/// error, so a case about a required field cannot simply append its own.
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

/// Renders `deploy/cp.toml.example` the way `install.sh` does: the same
/// substitutions, in the same order. The example is a template, so pinning its
/// literal bytes would pin something nothing ever runs; what has to parse is
/// what the installer writes out of it.
///
/// `__PREVIEW_SOCKET__` is a placeholder rather than a `__PREFIX__`-derived
/// literal because `install.sh` holds that path in one shell variable and
/// substitutes it into `tunneld.toml` too — the daemon that binds the socket
/// and the one that dials it cannot be allowed to drift apart. Rendered here
/// with the value that installer chooses.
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

/// A negative `heartbeat_ms` used to pass an `as_integer()` check and then be
/// cast to `u64`, wrapping to about 1.8e19 milliseconds — some six hundred
/// million years between beats. The phone reports the kill switch may be down
/// after eight seconds of silence, so the symptom is a permanent warning
/// misattributing a config typo to an unreachable control plane.
#[test]
fn a_negative_heartbeat_is_refused_rather_than_wrapping_to_never() {
    let msg = err(&config_with("heartbeat_ms = -1"));
    assert!(
        msg.contains("heartbeat_ms"),
        "the refusal should name the field: {msg}"
    );
}

/// Zero is worse than negative. `beat()` publishes a heartbeat frame
/// unconditionally at the top of its loop and parks afterwards, and every
/// published frame is appended to the store — so a zero interval is a loop
/// that stores frames as fast as the thread can run, in a channel nothing
/// rotates.
#[test]
fn a_zero_heartbeat_is_refused_rather_than_spinning_the_store() {
    let msg = err(&config_with("heartbeat_ms = 0"));
    assert!(
        msg.contains("heartbeat_ms"),
        "the refusal should name the field: {msg}"
    );
}

/// The phone declares "kill switch may be down" after eight seconds without a
/// beat. An interval at or beyond that is a warning that is on more often than
/// off, saying the one thing about the control plane that must never be said
/// wrongly.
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

/// A beat faster than the floor buys no evidence the phone can use and costs a
/// stored frame each time.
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

/// Both bounds are inclusive, and this is what says so — without it, a range
/// narrowed by one at either end would go unnoticed.
#[test]
fn both_ends_of_the_heartbeat_range_are_themselves_accepted() {
    for ms in [HEARTBEAT_MIN_MS, HEARTBEAT_MAX_MS] {
        let cfg = CpConfig::from_toml_str(&config_with(&format!("heartbeat_ms = {ms}")))
            .unwrap_or_else(|e| panic!("{ms} ms is inside the range and was refused: {e:#}"));
        assert_eq!(cfg.heartbeat_ms, ms);
    }
}

/// The walkthrough and the pairing integration test both write
/// `heartbeat_ms = 200` so a story does not wait seconds for a tick, and
/// `smoke-resident.sh` writes 500. The floor sits below all three on purpose:
/// a validation that rewrites what the repository's own harnesses chose would
/// be discovered as a broken suite, not as a validation.
#[test]
fn the_intervals_this_repositorys_own_harnesses_write_are_accepted() {
    for ms in [200, 500, 5_000] {
        let cfg = CpConfig::from_toml_str(&config_with(&format!("heartbeat_ms = {ms}")))
            .unwrap_or_else(|e| panic!("a harness in this repository writes {ms}: {e:#}"));
        assert_eq!(cfg.heartbeat_ms, ms);
    }
}

/// A wrong-typed `claude_bin` was swallowed by `unwrap_or_else` and silently
/// replaced with the bare name `claude`, which does not resolve inside a
/// systemd user unit — so the launch succeeds and the resident dies at once,
/// with nothing anywhere naming the config as the cause.
#[test]
fn a_wrong_typed_claude_bin_is_refused_rather_than_silently_replaced() {
    let msg = err(&config_with("claude_bin = 42"));
    assert!(
        msg.contains("claude_bin"),
        "the refusal should name the field: {msg}"
    );
}

/// Absence is a different thing from a wrong type, and it keeps its default —
/// declared here rather than buried in an error the old decode discarded. The
/// installer rewrites this to an absolute path; the shipped example leaves the
/// bare name.
#[test]
fn an_absent_claude_bin_keeps_its_declared_default() {
    let cfg = CpConfig::from_toml_str(&config_with("")).expect("claude_bin is optional");
    assert_eq!(cfg.claude_bin, "claude");
}

/// An empty harness name is a launch that fails inside a transient unit, where
/// the only account of it is a resident that was there for a moment.
#[test]
fn an_empty_claude_bin_is_refused() {
    let msg = err(&config_with("claude_bin = \"  \""));
    assert!(
        msg.contains("claude_bin"),
        "the refusal should name the field: {msg}"
    );
}

/// The same three rules `claude_bin` is held to, for the second harness. A
/// deployment that has never named a Codex binary is the ordinary one, so the
/// default has to be declared; the other two are the failures the declaration
/// would otherwise hide.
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

/// A server that has never heard of ceilings still launches residents under
/// them. The values are generous on purpose — the sizing case is a release
/// build and a large `npm install`, not a hello-world — so the default has to
/// be declared somewhere a test can read it, or a deployment silently gets
/// whichever number the last edit left in the struct.
#[test]
fn an_absent_set_of_ceilings_keeps_the_declared_defaults() {
    let cfg = CpConfig::from_toml_str(&config_with("")).expect("the ceilings are optional");
    assert_eq!(cfg.memory_max, "8G");
    assert_eq!(cfg.tasks_max, 4096);
    assert_eq!(cfg.cpu_weight, 50);
}

/// And a file that names them is obeyed: this is the only way a deployment can
/// hold a resident to something tighter than the shipped numbers, and the
/// smoke script drives the whole ceiling path through exactly this key.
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

/// A blank binary name is a resident that cannot start, discovered at launch
/// instead of at load — and a Codex launch is asked for from a phone, where
/// the account of why nothing happened is whatever the trace says.
#[test]
fn an_empty_codex_bin_is_refused() {
    let msg = err(&config_with("codex_bin = \"  \""));
    assert!(
        msg.contains("codex_bin"),
        "the refusal should name the field: {msg}"
    );
}

/// `browse_root` decides whether a phone may browse or launch at all. A
/// wrong-typed value became `None`, which reads as "no root chosen" — so a
/// typo turned the feature off rather than failing.
#[test]
fn a_wrong_typed_browse_root_is_refused_rather_than_disabling_launch() {
    let msg = err(&config_with("browse_root = true"));
    assert!(
        msg.contains("browse_root"),
        "the refusal should name the field: {msg}"
    );
}

/// The other half of the same property, and a security one: with no value at
/// all, both the `browse` and `launch` frame kinds refuse. Absence must stay
/// absence — never a default root.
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

/// A relative path in this file means different files to different readers:
/// the daemon runs as a systemd user unit from one working directory and the
/// operator's one-shot commands run from wherever a terminal happens to be, so
/// `store_dir = "traces"` would give the two processes separate stores while
/// both believed they shared one.
#[test]
fn a_relative_path_is_refused_because_two_processes_read_this_file() {
    let msg = err(&config_replacing("store_dir", "store_dir = \"traces\""));
    assert!(
        msg.contains("store_dir"),
        "the refusal should name the field: {msg}"
    );
}

/// Every path field, not merely the one a case happened to pick.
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

/// One run of the daemon reports everything wrong with the file, rather than
/// one fault per restart. An operator fixing a config over a phone link does
/// not get to iterate cheaply.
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

/// A missing required field names itself, which the hand decode did do and is
/// the one part of it that behaved.
#[test]
fn a_missing_required_field_names_itself() {
    let msg = err(&config_replacing("registry_path", ""));
    assert!(
        msg.contains("registry_path"),
        "the refusal should name the missing field: {msg}"
    );
}

/// The config the docs recommend and `install.sh` writes. A shipped example
/// the binary rejects is worse than no example at all.
#[test]
fn the_shipped_example_config_parses_as_the_installer_renders_it() {
    let cfg = CpConfig::from_toml_str(&render_example("/etc/tunel", "/usr/bin/claude", None))
        .expect("the shipped example must parse");
    assert_eq!(
        cfg.registry_path,
        std::path::PathBuf::from("/etc/tunel/state-cp/registry-residents.json")
    );
    assert_eq!(cfg.claude_bin, "/usr/bin/claude");
    // The preview handoff socket the installer substitutes. It names tunneld's
    // own state/ because tunneld binds it and that is the only directory
    // tunneld.service may write.
    //
    // Asserted on the rendered text as well as on the parse, and the text is
    // the load-bearing half: an absent key now derives the sibling of
    // `tunnel_socket`, which for this example is byte-identical to the value
    // being substituted. So the parse alone would hold for an installer that
    // had quietly stopped writing the key at all — the same trap `codex_bin`
    // below already documents, arrived at from the other direction.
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
    // A key the daemon accepts but the shipped example never mentions is a key
    // nobody discovers. Asserted on the rendered text as well as on the parse:
    // `codex_bin` defaults to exactly this string, so the parsed value alone
    // would hold for an example that never named the key at all.
    assert!(
        render_example("/etc/tunel", "/usr/bin/claude", None)
            .lines()
            .any(|l| l.starts_with("codex_bin = ")),
        "the shipped example never mentions codex_bin"
    );
    assert_eq!(cfg.codex_bin, "codex");
    assert_eq!(cfg.heartbeat_ms, 5_000);
    // The example's `browse_root` ships commented out, and that default is
    // itself the property: an installation that has not chosen a root cannot
    // be launched into from a phone.
    assert_eq!(cfg.browse_root, None);
}

/// `install.sh` uncomments the same line when `BROWSE_ROOT` is set.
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

/// An in-place update appends `browse_root` to an existing deployed file rather
/// than editing the commented line, so the deployed shape is the rendered
/// example with one key on the end.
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

/// An operator may temporarily rewrite the deployed config's `claude_bin`
/// line, leaving a trailing comment behind the value. This tests the TOML
/// shape without depending on any particular operator-only harness script.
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

/// An unrecognised key is most often a misspelling of a recognised one, and
/// the field it would most quietly break is `browse_root`, whose absence turns
/// browsing and launching off. It is reported, and it is not fatal: this file
/// is deployed and cannot be read from a development checkout, so a refusal
/// here would be a control plane that will not start over a key nothing can
/// inspect.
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

/// The complement, and the assertion that actually has teeth: nothing the
/// config really carries is reported as unrecognised. A list built from a
/// stale set of field names would say the file is full of typos.
#[test]
fn no_field_the_example_carries_is_reported_as_unrecognised() {
    let text = render_example("/etc/tunel", "/usr/bin/claude", Some("/home/op/Programs"));
    let unknown = tunel_cp::daemon::unrecognised_config_keys(&text);
    assert!(
        unknown.is_empty(),
        "the shipped example's own keys were called unrecognised: {unknown:?}"
    );
    // Every field, including the two the example leaves out of its rendered
    // form, so the set is checked against the struct rather than against one
    // sample file.
    let all = config_with(
        "claude_bin = \"claude\"\ncodex_bin = \"codex\"\nallowed_tools = \"Bash\"\nheartbeat_ms = 5000\nbrowse_root = \"/tmp\"\npreview_socket = \"/run/tunel/preview.sock\"\nmemory_max = \"8G\"\ntasks_max = 4096\ncpu_weight = 50",
    );
    assert!(
        tunel_cp::daemon::unrecognised_config_keys(&all).is_empty(),
        "a field the config really carries was called unrecognised: {:?}",
        tunel_cp::daemon::unrecognised_config_keys(&all)
    );
}

/// A config that names no `preview_socket` gets one beside the control-plane
/// socket it already names, rather than leaving the preview off.
///
/// This is what makes the feature reachable from a phone. A deploy bundle
/// carries binaries and static assets and deliberately can never carry a
/// config file, so an operator who deploys from their phone would otherwise
/// receive every preview binary and never the one key that switches them on —
/// and the symptom is a ten-second silence, because a refused preview says
/// nothing on the wire.
///
/// Derived from `tunnel_socket` and from nothing else. That is the path this
/// daemon and `tunneld` must already agree on or neither is talking to the
/// other, so it is the one directory both know without being told.
/// `adapter_socket` is a different socket in a different directory and would
/// name a path `tunneld.service` may not even write.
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

    // The installer's real layout, where the two sockets are in different
    // directories on purpose: state-cp/ is the operator's, state/ is the
    // daemon's and is the only one `tunneld.service` may write.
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

/// The key is an override, not a suggestion. An operator who has moved the
/// socket keeps it where they put it.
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
