//! Claude Code processes a resident started by itself.
//!
//! A resident can run Claude Code with an ordinary shell command. That process
//! runs inside the resident's own unit, but no shim tunel launched is attached
//! to it, so without this module the phone would not show it. This module
//! reads `/proc` for a list of a unit's pids and reports which of them are
//! Claude Code sessions to show. It only reads `/proc`. The launcher supplies
//! the pids.
//!
//! The classifier is a heuristic on the command line, measured against the
//! builds observed running:
//!
//! - the installed build: `argv[0]` is `~/.local/bin/claude`, and the
//!   executable is under `~/.local/share/claude/versions/<version>`;
//! - a pinned build copied elsewhere: `argv[0]` is
//!   `.../claude-code/<version>`, and `comm` is the version number, so `comm`
//!   cannot identify the program;
//! - an npm install run through `node` or `bun`, where the script path is
//!   `argv[1]`.
//!
//! The environment a resident passes down (`CLAUDECODE=1`,
//! `CLAUDE_CODE_ENTRYPOINT`) is inherited by every child of a Claude process,
//! shells and greps included, so it cannot identify Claude either and is not
//! read for classification.

use std::path::{Path, PathBuf};

/// Every found row id starts with this. A resident's own id never contains a
/// `/`, so a found id cannot be mistaken for one.
pub const FOUND_ID_PREFIX: &str = "found/";

/// The most of a process's `cmdline` or `environ` that is read. The resident
/// controls the size of both, and the scan runs inside the daemon. A normally
/// started process fits, because exec's default limit on argv and environment
/// together is this size. A longer command line is not classified as Claude,
/// and a longer environment is treated as unreadable
/// ([`TranscriptMode::CustomConfigDir`]).
pub const MAX_PROC_LIST_BYTES: u64 = 2 * 1024 * 1024;

/// Reads `path`, or returns `None` if it cannot be read or is longer than
/// [`MAX_PROC_LIST_BYTES`].
fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_PROC_LIST_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    (raw.len() as u64 <= MAX_PROC_LIST_BYTES).then_some(raw)
}

/// Where a found process writes its conversation, as stated by its command
/// line and environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptMode {
    /// The default projects directory under the operator's home.
    Default,
    /// `CLAUDE_CONFIG_DIR` names another directory, which tunel does not
    /// follow. An environment that could not be read also maps here, because
    /// the default directory would then be a guess, and tunel does not read a
    /// transcript from a guessed directory.
    CustomConfigDir,
    /// `--no-session-persistence`: the process writes no transcript.
    NotPersisted,
}

/// One Claude Code process found among a unit's processes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundProcess {
    pub pid: i32,
    /// `/proc/<pid>/stat` field 22. Together with the pid it identifies this
    /// process and no later process that reuses the pid.
    pub start_time: u64,
    pub session_uuid: Option<String>,
    pub cwd: Option<PathBuf>,
    pub mode: TranscriptMode,
}

/// Whether a command line is a Claude Code session.
///
/// `argv[0]` matches when its basename is `claude` or its path has a
/// `claude-code/` or `claude/versions/` segment. `argv[1]` is tested the same
/// way only when `argv[0]` is `node` or `bun`, so `grep claude notes.txt` is
/// not a session. A `--version` or `--help` run is not a session either.
pub fn looks_like_claude(argv: &[String]) -> bool {
    let Some(first) = argv.first() else {
        return false;
    };
    let named = names_claude(first)
        || (matches!(basename(first), "node" | "bun")
            && argv.get(1).is_some_and(|a| names_claude(a)));
    named && !argv.iter().any(|a| a == "--version" || a == "--help")
}

fn basename(arg: &str) -> &str {
    arg.rsplit('/').next().unwrap_or(arg)
}

fn names_claude(arg: &str) -> bool {
    if basename(arg) == "claude" {
        return true;
    }
    // Prefixing `/` lets the segment match also apply to a relative path's
    // first segment.
    let rooted = format!("/{arg}");
    rooted.contains("/claude-code/") || rooted.contains("/claude/versions/")
}

/// The session a command line names, from `--session-id` or `--resume`, in
/// either the two-argument or the `=` spelling. Only a canonical lowercase
/// uuid is accepted, because the value later becomes a file name. Any other
/// value is treated as no session id.
pub fn session_uuid(argv: &[String]) -> Option<String> {
    let mut args = argv.iter().skip(1);
    while let Some(arg) = args.next() {
        let value = match arg.as_str() {
            "--session-id" | "--resume" => args.next().map(String::as_str),
            other => other
                .strip_prefix("--session-id=")
                .or_else(|| other.strip_prefix("--resume=")),
        };
        if let Some(value) = value.filter(|v| is_canonical_uuid(v)) {
            return Some(value.to_owned());
        }
    }
    None
}

fn is_canonical_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, &b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// [`TranscriptMode::CustomConfigDir`] when `environ` (NUL-separated, as in
/// `/proc/<pid>/environ`) sets a non-empty `CLAUDE_CONFIG_DIR`;
/// [`TranscriptMode::NotPersisted`] when argv has `--no-session-persistence`.
/// The caller handles an environment that could not be read: the scan maps it
/// to [`TranscriptMode::CustomConfigDir`], never `Default`.
pub fn transcript_mode(argv: &[String], environ: &[u8]) -> TranscriptMode {
    let custom = environ
        .split(|&b| b == 0)
        .filter_map(|entry| entry.strip_prefix(b"CLAUDE_CONFIG_DIR="))
        .any(|value| !value.is_empty());
    if custom {
        TranscriptMode::CustomConfigDir
    } else if argv.iter().any(|a| a == "--no-session-persistence") {
        TranscriptMode::NotPersisted
    } else {
        TranscriptMode::Default
    }
}

/// `(ppid, starttime)` from `/proc/<pid>/stat`: fields 4 and 22, counted after
/// the last `)` because `comm` may itself contain spaces and parentheses.
fn stat_fields(proc_root: &Path, pid: i32) -> Option<(i32, u64)> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let after_comm = &stat[stat.rfind(')')? + 1..];
    // `after_comm` starts at field 3 (state).
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    let ppid = fields.get(4 - 3)?.parse().ok()?;
    let start = fields.get(22 - 3)?.parse().ok()?;
    Some((ppid, start))
}

/// `/proc/<pid>/stat` field 22, or `None` if the process no longer exists.
pub fn start_time(proc_root: &Path, pid: i32) -> Option<u64> {
    stat_fields(proc_root, pid).map(|(_, start)| start)
}

fn argv_of(proc_root: &Path, pid: i32) -> Option<Vec<String>> {
    let raw = read_bounded(&proc_root.join(pid.to_string()).join("cmdline"))?;
    let raw = raw.strip_suffix(&[0]).unwrap_or(&raw);
    if raw.is_empty() {
        // A zombie or a kernel thread has an empty command line.
        return None;
    }
    Some(
        raw.split(|&b| b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect(),
    )
}

/// Every pid among `pids` (the unit's processes) whose command line looks like
/// Claude, with two exclusions. The unit's main process and its direct
/// children are excluded, because that is the resident's own harness, already
/// shown as the resident. A process whose parent also looks like Claude is
/// excluded, because it is a session's helper and would otherwise be shown
/// twice. A process that exits during the read is skipped, not an error.
pub fn found_in_unit(proc_root: &Path, pids: &[i32], main_pid: i32) -> Vec<FoundProcess> {
    pids.iter()
        .filter(|&&pid| pid != main_pid)
        .filter_map(|&pid| found_one(proc_root, pid, main_pid))
        .collect()
}

fn found_one(proc_root: &Path, pid: i32, main_pid: i32) -> Option<FoundProcess> {
    let (ppid, start) = stat_fields(proc_root, pid)?;
    if ppid == main_pid {
        return None;
    }
    let argv = argv_of(proc_root, pid)?;
    if !looks_like_claude(&argv) {
        return None;
    }
    // An unreadable parent is not evidence that the parent is Claude, so the
    // process is shown.
    if argv_of(proc_root, ppid).is_some_and(|parent| looks_like_claude(&parent)) {
        return None;
    }
    let dir = proc_root.join(pid.to_string());
    let cwd = std::fs::read_link(dir.join("cwd")).ok();
    // An empty environment is a valid reading. One that cannot be read, or
    // is over the cap, must not be treated as the default directory.
    let mode = match read_bounded(&dir.join("environ")) {
        Some(environ) => transcript_mode(&argv, &environ),
        None => TranscriptMode::CustomConfigDir,
    };
    // The reads above went to whichever process held this pid at the time. If
    // the start time changed, the pid was reused and the reads describe a
    // different process.
    if start_time(proc_root, pid)? != start {
        return None;
    }
    Some(FoundProcess {
        pid,
        start_time: start,
        session_uuid: session_uuid(&argv),
        cwd,
        mode,
    })
}

/// Builds `found/<owner>/<pid>-<start_time>`.
pub fn found_id(owner: &str, p: &FoundProcess) -> String {
    format!("{FOUND_ID_PREFIX}{owner}/{}-{}", p.pid, p.start_time)
}

/// The inverse of [`found_id`]: `(owner, pid, start_time)`. Only the exact
/// form that `found_id` produces is accepted, so leading zeros and signs are
/// refused.
pub fn parse_found_id(id: &str) -> Option<(&str, i32, u64)> {
    let rest = id.strip_prefix(FOUND_ID_PREFIX)?;
    let (owner, tail) = rest.split_once('/')?;
    let (pid, start) = tail.split_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if owner.is_empty() || !digits(pid) || !digits(start) {
        return None;
    }
    let pid: i32 = pid.parse().ok()?;
    let start: u64 = start.parse().ok()?;
    let canonical = format!("{FOUND_ID_PREFIX}{owner}/{pid}-{start}");
    (pid > 0 && canonical == id).then_some((owner, pid, start))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    const U: &str = "0f8e2c4a-91b7-4d3e-a5c6-7b8d9e0f1a2b";

    // Several Claude Code processes launched by a resident were not detected by tunel.
    // The installed executable path must identify a Claude session.
    // Regression: Claude Code processes a resident started from a shell were
    // not detected. Each argv in these tests is one measured on a running
    // build.
    #[test]
    fn the_installed_claude_looks_like_claude() {
        assert!(looks_like_claude(&argv(&["/home/u/.local/bin/claude"])));
    }

    // Several Claude Code processes launched by a resident were not detected by tunel. A
    // versioned installed executable path must identify a Claude session.
    #[test]
    fn a_versioned_build_looks_like_claude() {
        assert!(looks_like_claude(&argv(&[
            "/home/u/.local/share/claude/versions/2.1.304"
        ])));
    }

    // Several Claude Code processes launched by a resident were not detected by tunel. A
    // pinned build copied outside the install directory must identify a Claude session.
    #[test]
    fn the_isatools_pinned_build_looks_like_claude() {
        assert!(looks_like_claude(&argv(&[
            "/x/isatoks/origs/claude-code/2.1.226",
            "--session-id",
            U
        ])));
    }

    // Several Claude Code processes launched by a resident were not detected by tunel. A
    // Claude CLI script launched through Node or Bun must identify a Claude session.
    #[test]
    fn a_node_launched_cli_looks_like_claude() {
        let cli = "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js";
        assert!(looks_like_claude(&argv(&["node", cli])));
        assert!(looks_like_claude(&argv(&["bun", cli])));
        assert!(looks_like_claude(&argv(&[
            "/usr/bin/node",
            cli,
            "-p",
            "hi"
        ])));
    }

    // Several Claude Code processes launched by a resident were not detected by tunel. A
    // Claude path in an argument must identify a session only after Node or Bun.
    // A program that takes `claude` as its first argument is not a session.
    #[test]
    fn a_second_argument_counts_only_after_node_or_bun() {
        assert!(!looks_like_claude(&argv(&["grep", "claude", "f"])));
        assert!(!looks_like_claude(&argv(&["man", "claude"])));
        assert!(!looks_like_claude(&argv(&[
            "less",
            "/x/claude-code/2.1.226"
        ])));
    }

    // Several Claude Code processes launched by a resident were not detected by tunel.
    // Version and help commands must be excluded from found sessions.
    #[test]
    fn version_and_help_runs_are_not_found() {
        assert!(!looks_like_claude(&argv(&["claude", "--version"])));
        assert!(!looks_like_claude(&argv(&["claude", "--help"])));
    }

    // Several Claude Code processes launched by a resident were not detected by tunel.
    // Other programs and an empty command line must be excluded from found sessions.
    #[test]
    fn other_programs_are_not_claude() {
        assert!(!looks_like_claude(&argv(&["/x/node", "sleep"])));
        assert!(!looks_like_claude(&argv(&["tunel-resident"])));
        assert!(!looks_like_claude(&argv(&["vim", "CLAUDE.md"])));
        assert!(!looks_like_claude(&argv(&["claudette"])));
        assert!(!looks_like_claude(&[]));
    }

    #[test]
    fn session_uuid_reads_both_spellings_of_both_flags() {
        let claude = "/home/u/.local/bin/claude";
        for args in [
            vec![claude, "--session-id", U],
            vec![claude, &format!("--session-id={U}")],
            vec![claude, "--resume", U],
            vec![claude, &format!("--resume={U}")],
            vec![claude, "-p", "hi", "--session-id", U, "--verbose"],
        ] {
            assert_eq!(session_uuid(&argv(&args)), Some(U.to_owned()), "{args:?}");
        }
        assert_eq!(session_uuid(&argv(&[claude, "-p", "hi"])), None);
    }

    // The session id becomes a file name, so a path or a non-canonical uuid
    // must be rejected.
    #[test]
    fn a_session_id_that_is_not_a_uuid_is_none() {
        let claude = "/home/u/.local/bin/claude";
        let upper_with_junk = "0F8E2C4A-91B7-4D3E-A5C6-7B8D9E0F1A2B!";
        for value in [
            "../../etc/passwd",
            "",
            &U[..35],
            upper_with_junk,
            &U.to_uppercase(),
            "0f8e2c4a091b7-4d3e-a5c6-7b8d9e0f1a2b",
            "0f8e2c4a-91b7-4d3e-a5c6-7b8d9e0f1a2g",
        ] {
            assert_eq!(
                session_uuid(&argv(&[claude, "--session-id", value])),
                None,
                "{value:?}"
            );
            assert_eq!(
                session_uuid(&argv(&[claude, &format!("--resume={value}")])),
                None,
                "{value:?}"
            );
        }
        assert_eq!(session_uuid(&argv(&[claude, "--resume"])), None);
    }

    #[test]
    fn a_custom_config_dir_and_no_persistence_are_told_apart() {
        let claude = argv(&["/home/u/.local/bin/claude"]);
        assert_eq!(
            transcript_mode(&claude, b"HOME=/h\0CLAUDE_CONFIG_DIR=/x\0"),
            TranscriptMode::CustomConfigDir
        );
        assert_eq!(
            transcript_mode(&claude, b"CLAUDE_CONFIG_DIR=\0"),
            TranscriptMode::Default
        );
        assert_eq!(
            transcript_mode(&claude, b"MY_CLAUDE_CONFIG_DIR=/x\0"),
            TranscriptMode::Default
        );
        assert_eq!(transcript_mode(&claude, b""), TranscriptMode::Default);
        assert_eq!(
            transcript_mode(
                &argv(&["/home/u/.local/bin/claude", "--no-session-persistence"]),
                b""
            ),
            TranscriptMode::NotPersisted
        );
    }

    #[test]
    fn found_ids_round_trip() {
        let p = FoundProcess {
            pid: 4242,
            start_time: 987_654_321,
            session_uuid: None,
            cwd: None,
            mode: TranscriptMode::Default,
        };
        let id = found_id("isatools", &p);
        assert_eq!(id, "found/isatools/4242-987654321");
        assert_eq!(parse_found_id(&id), Some(("isatools", 4242, 987_654_321)));
        for bad in [
            "isatools",
            "found/",
            "found//1-2",
            "found/a/b/1-2",
            "found/a/1",
            "found/a/-2",
            "found/a/1-",
            "found/a/+1-2",
            "found/a/01-2",
            "found/a/0-2",
            "found/a/1-2x",
            "found/a/99999999999-2",
        ] {
            assert_eq!(parse_found_id(bad), None, "{bad:?}");
        }
    }
}
