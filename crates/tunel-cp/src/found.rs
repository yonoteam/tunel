//! Claude Code processes a resident started by itself.
//!
//! A resident can run Claude Code with an ordinary shell command. That process
//! lives inside the resident's own unit, but nothing tunel launched is
//! attached to it, so it was invisible. This module reads `/proc` for a list
//! of a unit's pids and says which of them are Claude Code sessions worth
//! showing. It only reads; where the pids come from is the launcher's
//! business.
//!
//! The classifier is a heuristic on the command line, measured against the
//! builds actually seen running:
//!
//! - the installed build: `argv[0]` is `~/.local/bin/claude`, and the
//!   executable is under `~/.local/share/claude/versions/<version>`;
//! - a pinned build copied elsewhere: `argv[0]` is
//!   `.../claude-code/<version>`, and `comm` is the version number, so `comm`
//!   identifies nothing;
//! - an npm install run through `node` or `bun`, where the script path is
//!   `argv[1]`.
//!
//! The environment a resident passes down (`CLAUDECODE=1`,
//! `CLAUDE_CODE_ENTRYPOINT`) is inherited by every child of a Claude process,
//! shells and greps included, so it identifies nothing either and is not read
//! for classification.

use std::path::{Path, PathBuf};

/// Every found row id starts with this. A resident's own id never contains a
/// `/`, so a found id cannot be mistaken for one.
pub const FOUND_ID_PREFIX: &str = "found/";

/// The most of a process's `cmdline` or `environ` that is read. The process
/// belongs to a resident, which decides how large both are, and the scan runs
/// inside the daemon. A normally started process fits: exec's own limit on
/// argv and environment together defaults to this size. Past it, a command
/// line is not judged to be Claude and an environment is not trusted to name
/// the default directory.
pub const MAX_PROC_LIST_BYTES: u64 = 2 * 1024 * 1024;

/// Up to [`MAX_PROC_LIST_BYTES`] of `path`, or `None` if it cannot be read or
/// is longer than that.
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

/// Where a found process keeps its conversation, as far as its command line
/// and environment say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptMode {
    /// The default projects directory under the operator's home.
    Default,
    /// `CLAUDE_CONFIG_DIR` points somewhere else; tunel does not follow it.
    /// Also what an environment that could not be read means: the default
    /// directory is then a guess, and a guess is not where a transcript is
    /// read from.
    CustomConfigDir,
    /// `--no-session-persistence`: nothing is written at all.
    NotPersisted,
}

/// One Claude Code process found among a unit's processes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundProcess {
    pub pid: i32,
    /// `/proc/<pid>/stat` field 22. Together with the pid it names this
    /// process and no later one that reuses the number.
    pub start_time: u64,
    pub session_uuid: Option<String>,
    pub cwd: Option<PathBuf>,
    pub mode: TranscriptMode,
}

/// Whether a command line is a Claude Code session.
///
/// `argv[0]` counts when its basename is `claude` or its path has a
/// `claude-code/` or `claude/versions/` segment. `argv[1]` is judged the same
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
    // A leading `/` makes a relative path's first segment a segment too.
    let rooted = format!("/{arg}");
    rooted.contains("/claude-code/") || rooted.contains("/claude/versions/")
}

/// The session a command line names, from `--session-id` or `--resume`, in
/// either the two-argument or the `=` spelling. Only a canonical lowercase
/// uuid is accepted: the value later becomes a file name, and anything else
/// is "no session id".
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
/// An environment that could not be read is not this function's input: the
/// scan answers [`TranscriptMode::CustomConfigDir`] for it, never `Default`.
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

/// `/proc/<pid>/stat` field 22, or None if the pid is gone.
pub fn start_time(proc_root: &Path, pid: i32) -> Option<u64> {
    stat_fields(proc_root, pid).map(|(_, start)| start)
}

fn argv_of(proc_root: &Path, pid: i32) -> Option<Vec<String>> {
    let raw = read_bounded(&proc_root.join(pid.to_string()).join("cmdline"))?;
    let raw = raw.strip_suffix(&[0]).unwrap_or(&raw);
    if raw.is_empty() {
        // A zombie or a kernel thread: no command line to judge.
        return None;
    }
    Some(
        raw.split(|&b| b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect(),
    )
}

/// Every Claude-looking pid among `pids` (the unit's processes), minus the
/// exclusions: the unit's main process and its direct children (that is the
/// resident's own harness, already shown as the resident), and any process
/// whose parent itself looks like Claude (a session's own helpers, which
/// would otherwise be shown twice). A pid gone mid-read is skipped, not an
/// error.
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
    // An unreadable parent is not evidence that it is Claude: show the row.
    if argv_of(proc_root, ppid).is_some_and(|parent| looks_like_claude(&parent)) {
        return None;
    }
    let dir = proc_root.join(pid.to_string());
    let cwd = std::fs::read_link(dir.join("cwd")).ok();
    // An empty environment is a real answer; one that cannot be read (or is
    // past the cap) is not, and must not read as the default directory.
    let mode = match read_bounded(&dir.join("environ")) {
        Some(environ) => transcript_mode(&argv, &environ),
        None => TranscriptMode::CustomConfigDir,
    };
    // Everything above was read from whatever process held this number; if
    // it is not the one first seen, none of it describes `start`.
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

/// `found/<owner>/<pid>-<start_time>`.
pub fn found_id(owner: &str, p: &FoundProcess) -> String {
    format!("{FOUND_ID_PREFIX}{owner}/{}-{}", p.pid, p.start_time)
}

/// The inverse of [`found_id`]: `(owner, pid, start_time)`. Only the exact
/// spelling `found_id` produces is accepted.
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

    // Operator, 2026-10-25: "the resident isatools has launched several Claude
    // Code processes … they are not detected by tunel." Quantity: the
    // classifier's verdict per measured argv.
    #[test]
    fn the_installed_claude_looks_like_claude() {
        assert!(looks_like_claude(&argv(&["/home/u/.local/bin/claude"])));
    }

    // Operator, 2026-10-25: "the resident isatools has launched several Claude
    // Code processes … they are not detected by tunel." Quantity: the
    // classifier's verdict per measured argv.
    #[test]
    fn a_versioned_build_looks_like_claude() {
        assert!(looks_like_claude(&argv(&[
            "/home/u/.local/share/claude/versions/2.1.304"
        ])));
    }

    // Operator, 2026-10-25: "the resident isatools has launched several Claude
    // Code processes … they are not detected by tunel." Quantity: the
    // classifier's verdict per measured argv.
    #[test]
    fn the_isatools_pinned_build_looks_like_claude() {
        assert!(looks_like_claude(&argv(&[
            "/x/isatoks/origs/claude-code/2.1.226",
            "--session-id",
            U
        ])));
    }

    // Operator, 2026-10-25: "the resident isatools has launched several Claude
    // Code processes … they are not detected by tunel." Quantity: the
    // classifier's verdict per measured argv.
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

    // Operator, 2026-10-25: "the resident isatools has launched several Claude
    // Code processes … they are not detected by tunel." Quantity: the
    // classifier's verdict for a program that merely names Claude second.
    #[test]
    fn a_second_argument_counts_only_after_node_or_bun() {
        assert!(!looks_like_claude(&argv(&["grep", "claude", "f"])));
        assert!(!looks_like_claude(&argv(&["man", "claude"])));
        assert!(!looks_like_claude(&argv(&[
            "less",
            "/x/claude-code/2.1.226"
        ])));
    }

    // Operator, 2026-10-25: "the resident isatools has launched several Claude
    // Code processes … they are not detected by tunel." Quantity: the
    // classifier's verdict for a run that is not a session.
    #[test]
    fn version_and_help_runs_are_not_found() {
        assert!(!looks_like_claude(&argv(&["claude", "--version"])));
        assert!(!looks_like_claude(&argv(&["claude", "--help"])));
    }

    // Operator, 2026-10-25: "the resident isatools has launched several Claude
    // Code processes … they are not detected by tunel." Quantity: the
    // classifier's verdict for programs that are not Claude.
    #[test]
    fn other_programs_are_not_claude() {
        assert!(!looks_like_claude(&argv(&["/x/node", "sleep"])));
        assert!(!looks_like_claude(&argv(&["tunel-resident"])));
        assert!(!looks_like_claude(&argv(&["vim", "CLAUDE.md"])));
        assert!(!looks_like_claude(&argv(&["claudette"])));
        assert!(!looks_like_claude(&[]));
    }

    // Quantity: the session id read off each accepted spelling.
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

    // Quantity: whether a value that is not a canonical uuid is accepted.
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

    // Quantity: the mode read from each environment and command line.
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

    // Quantity: the parts read back from a minted id.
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
