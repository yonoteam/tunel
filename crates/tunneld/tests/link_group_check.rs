//! The check that a running process actually carries the `tunel-link` group.
//!
//! Supplementary groups are fixed when a process starts. A user manager that
//! was already running when the installer added the group never gains it, and
//! everything it launches inherits the gap — including the control plane, which
//! then starts perfectly and retries forever, unable to open `cp.sock`.
//!
//! `ActiveState=active` cannot see any of that. This can.

use std::process::Command;

fn script() -> String {
    format!(
        "{}/../../deploy/proc-has-group.sh",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn has_group(pid: &str, gid: &str) -> bool {
    Command::new("bash")
        .arg(script())
        .arg(pid)
        .arg(gid)
        .status()
        .expect("run proc-has-group.sh")
        .success()
}

/// A group this test's own process really does hold is reported as held.
///
/// Deliberately a *supplementary* group, which is the kind `tunel-link` is:
/// the kernel lists the primary group separately, so asserting on that would
/// pass or fail according to whether this host happens to repeat it.
#[test]
fn a_group_the_process_holds_is_found() {
    let pid = std::process::id().to_string();
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).expect("read own status");
    let Some(line) = status.lines().find(|l| l.starts_with("Groups:")) else {
        panic!("no Groups: line in /proc/{pid}/status");
    };
    let Some(gid) = line.trim_start_matches("Groups:").split_whitespace().next() else {
        return; // this process holds no supplementary groups; nothing to assert
    };
    assert!(
        has_group(&pid, gid),
        "supplementary group {gid} is held and should be found"
    );
}

/// A group it does not hold is reported as missing — the case that matters,
/// since this check exists to catch an absent group.
#[test]
fn a_group_the_process_does_not_hold_is_missing() {
    // No real group has this id; `gid_t` is 32-bit and this is inside it, but
    // it is far above anything `groupadd` allocates.
    let pid = std::process::id().to_string();
    assert!(!has_group(&pid, "4294967200"));
}

/// A gid that merely appears as a substring of a held one is not a match. A
/// process in group 1000 is not thereby in group 100, and a check that said so
/// would report the boundary intact when it is not.
#[test]
fn a_gid_that_is_only_a_substring_is_not_a_match() {
    let out = Command::new("id").arg("-G").output().expect("id -G");
    let groups: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let pid = std::process::id().to_string();
    // Build a gid that is a strict prefix of one this process holds, and is
    // itself not held.
    let victim = groups
        .iter()
        .find(|g| g.len() > 1 && !groups.contains(&g[..g.len() - 1].to_string()));
    let Some(full) = victim else {
        return; // no suitable group on this host; nothing to assert
    };
    let prefix = &full[..full.len() - 1];
    assert!(
        !has_group(&pid, prefix),
        "gid {prefix} is only a prefix of {full} and must not match"
    );
}

/// A pid that does not exist cannot be shown to hold the group, and must not
/// be reported as holding it — an unreadable process is unknown, not clean.
#[test]
fn a_process_that_does_not_exist_is_not_reported_as_holding_the_group() {
    assert!(!has_group("2147483646", "0"));
}
