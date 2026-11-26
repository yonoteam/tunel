//! Supplementary groups are fixed when a process starts. A user manager started before
//! group installation lacks `tunel-link`, as do its children. The control plane can report
//! `ActiveState=active` while retrying `cp.sock` forever. Inspect the running process’s
//! groups to detect that condition.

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

/// The test uses a supplementary group, as `tunel-link` is. The kernel lists the
/// primary group separately, so testing it would depend on whether this host also lists
/// it as supplementary.
#[test]
fn a_group_the_process_holds_is_found() {
    let pid = std::process::id().to_string();
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).expect("read own status");
    let Some(line) = status.lines().find(|l| l.starts_with("Groups:")) else {
        panic!("no Groups: line in /proc/{pid}/status");
    };
    let Some(gid) = line.trim_start_matches("Groups:").split_whitespace().next() else {
        return; // No supplementary group is available to test.
    };
    assert!(
        has_group(&pid, gid),
        "supplementary group {gid} is held and should be found"
    );
}

#[test]
fn a_group_the_process_does_not_hold_is_missing() {
    // Choose a value within 32-bit `gid_t` but above the range normally allocated by
    // `groupadd`.
    let pid = std::process::id().to_string();
    assert!(!has_group(&pid, "4294967200"));
}

/// Matching group 100 inside 1000 would falsely report that the required supplementary
/// group is present.
#[test]
fn a_gid_that_is_only_a_substring_is_not_a_match() {
    let out = Command::new("id").arg("-G").output().expect("id -G");
    let groups: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let pid = std::process::id().to_string();
    let victim = groups
        .iter()
        .find(|g| g.len() > 1 && !groups.contains(&g[..g.len() - 1].to_string()));
    let Some(full) = victim else {
        return; // No held group has a suitable absent prefix.
    };
    let prefix = &full[..full.len() - 1];
    assert!(
        !has_group(&pid, prefix),
        "gid {prefix} is only a prefix of {full} and must not match"
    );
}

/// An unreadable or absent process cannot establish group membership.
#[test]
fn a_process_that_does_not_exist_is_not_reported_as_holding_the_group() {
    assert!(!has_group("2147483646", "0"));
}
