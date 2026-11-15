//! Finding Claude Code processes among a unit's processes, against real
//! processes in the real `/proc`.
//!
//! Operator, 2026-10-25: "the resident isatools has launched several Claude
//! Code processes … they are not detected by tunel."
//!
//! Every process here is `sleep 300` at most, in a process group of its own,
//! and the whole group is killed when its guard drops, whatever the test did.

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use tunel_cp::found::{
    found_in_unit, start_time, FoundProcess, TranscriptMode, MAX_PROC_LIST_BYTES,
};

/// No process these tests spawn has pid 1 as its parent: they are children of
/// the test binary or of each other. Standing in for the unit's main process
/// where the test is not about it.
const UNRELATED_MAIN_PID: i32 = 1;

const PINNED: &str = "/x/isatoks/origs/claude-code/2.1.226";

/// One spawned process group, killed and reaped on drop.
struct Group {
    leader: Child,
}

impl Group {
    fn spawn(script: &str, configure: impl FnOnce(&mut Command)) -> Group {
        let mut cmd = Command::new("bash");
        cmd.arg("-c")
            .arg(script)
            .stdout(Stdio::piped())
            .process_group(0);
        configure(&mut cmd);
        Group {
            leader: cmd.spawn().expect("failed to spawn bash"),
        }
    }

    fn pid(&self) -> i32 {
        self.leader.id() as i32
    }

    /// The pid the script printed on its first line of output.
    fn printed_pid(&mut self) -> i32 {
        let out = self.leader.stdout.take().expect("stdout is piped");
        let mut line = String::new();
        BufReader::new(out)
            .read_line(&mut line)
            .expect("reading the printed pid");
        line.trim()
            .parse()
            .unwrap_or_else(|_| panic!("the script printed {line:?}, not a pid"))
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: kill(2) on our own process group; no memory is touched.
        unsafe { libc::kill(-self.pid(), libc::SIGKILL) };
        let _ = self.leader.wait();
    }
}

fn argv0(pid: i32) -> Result<Option<String>, String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).map_err(|e| e.to_string())?;
    let first = raw.split(|&b| b == 0).next().unwrap_or_default();
    Ok(Some(String::from_utf8_lossy(first).into_owned()))
}

/// Waits until `/proc` shows `pid` running under the name `name`, rather than
/// the bash that has not exec'd yet.
#[track_caller]
fn wait_named(pid: i32, name: &str) {
    proto::testing::wait_past(
        proto::testing::PROCESS_START,
        &format!("pid {pid} to show argv[0] {name}"),
        || Ok(argv0(pid)?.filter(|a| a == name).map(|_| ())),
    )
}

fn stat_field_22(pid: i32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let after = &stat[stat.rfind(')').unwrap() + 1..];
    after
        .split_whitespace()
        .nth(22 - 3)
        .unwrap()
        .parse()
        .unwrap()
}

fn proc_root() -> &'static Path {
    Path::new("/proc")
}

// Operator, 2026-10-25: "the resident isatools has launched several Claude
// Code processes … they are not detected by tunel." Quantity: the pids found,
// and the start time each is identified by.
#[test]
fn a_claude_shaped_process_in_the_unit_is_found() {
    let claude = Group::spawn(&format!("exec -a {PINNED} sleep 300"), |_| {});
    let node = Group::spawn("exec -a /x/node sleep 300", |_| {});
    wait_named(claude.pid(), PINNED);
    wait_named(node.pid(), "/x/node");

    let found = found_in_unit(proc_root(), &[claude.pid(), node.pid()], UNRELATED_MAIN_PID);

    let pids: Vec<i32> = found.iter().map(|p| p.pid).collect();
    assert_eq!(pids, vec![claude.pid()], "{found:?}");
    assert_eq!(found[0].start_time, stat_field_22(claude.pid()));
    assert_eq!(
        start_time(proc_root(), claude.pid()),
        Some(found[0].start_time)
    );
    assert_eq!(found[0].session_uuid, None);
}

// Operator, 2026-10-25: "the resident isatools has launched several Claude
// Code processes … they are not detected by tunel." Quantity: the pids found
// when the only Claude is the unit's own harness.
#[test]
fn the_residents_own_harness_is_not_found() {
    // The leader stands in for the shim, the unit's main process; its child is
    // the harness the resident row already shows.
    let mut unit = Group::spawn(
        &format!("(exec -a {PINNED} sleep 300) & echo $!; wait"),
        |_| {},
    );
    let harness = unit.printed_pid();
    wait_named(harness, PINNED);
    let pids = [unit.pid(), harness];

    assert_eq!(found_in_unit(proc_root(), &pids, unit.pid()), vec![]);
    // The same process tree with a different main pid is found, so the
    // exclusion above is the main pid's doing.
    let elsewhere = found_in_unit(proc_root(), &pids, UNRELATED_MAIN_PID);
    assert_eq!(
        elsewhere.iter().map(|p| p.pid).collect::<Vec<_>>(),
        vec![harness]
    );
}

// Operator, 2026-10-25: "the resident isatools has launched several Claude
// Code processes … they are not detected by tunel." Quantity: how many rows a
// Claude with a Claude-shaped child of its own produces.
#[test]
fn a_claude_started_by_claude_is_not_found_twice() {
    let child_name = "/x/claude-code/helper";
    let mut parent = Group::spawn(
        &format!("exec -a {PINNED} bash -c '(exec -a {child_name} sleep 300) & echo $!; wait'"),
        |_| {},
    );
    let child = parent.printed_pid();
    wait_named(parent.pid(), PINNED);
    wait_named(child, child_name);

    let found = found_in_unit(proc_root(), &[parent.pid(), child], UNRELATED_MAIN_PID);

    assert_eq!(
        found.iter().map(|p| p.pid).collect::<Vec<_>>(),
        vec![parent.pid()],
        "{found:?}"
    );
}

// Operator, 2026-10-25: "the resident isatools has launched several Claude
// Code processes … they are not detected by tunel." Quantity: what a pid that
// no longer exists contributes to the list.
#[test]
fn a_pid_that_has_exited_is_skipped() {
    let mut gone = Command::new("true").spawn().expect("failed to spawn true");
    let pid = gone.id() as i32;
    gone.wait().expect("reaping true");

    assert_eq!(
        found_in_unit(proc_root(), &[pid], UNRELATED_MAIN_PID),
        vec![]
    );
    assert_eq!(start_time(proc_root(), pid), None);
}

// Operator, 2026-10-25: "the resident isatools has launched several Claude
// Code processes … they are not detected by tunel." Quantity: the working
// directory and transcript mode read back for a found process.
#[test]
fn the_working_directory_and_environment_are_read_from_proc() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    let uuid = "0f8e2c4a-91b7-4d3e-a5c6-7b8d9e0f1a2b";
    // `sleep` would refuse the flags, so a bash carries them; two commands
    // keep it from exec'ing `sleep` in its place.
    let claude = Group::spawn(
        &format!("exec -a {PINNED} bash -c 'sleep 300 & wait' --session-id {uuid}"),
        |cmd| {
            cmd.current_dir(&canonical).env("CLAUDE_CONFIG_DIR", "x");
        },
    );
    wait_named(claude.pid(), PINNED);

    let found = found_in_unit(proc_root(), &[claude.pid()], UNRELATED_MAIN_PID);

    assert_eq!(
        found,
        vec![FoundProcess {
            pid: claude.pid(),
            start_time: stat_field_22(claude.pid()),
            session_uuid: Some(uuid.to_owned()),
            cwd: Some(canonical),
            mode: TranscriptMode::CustomConfigDir,
        }]
    );
}

/// A `/proc` written by hand, for what a live process cannot be made to show:
/// an environment that cannot be read, a command line past the cap, bytes
/// that are not UTF-8.
struct FakeProc {
    root: tempfile::TempDir,
}

/// The fake process's parent, which the fake `/proc` does not contain.
const FAKE_PPID: i32 = 77;
const FAKE_PID: i32 = 4242;
const FAKE_START: u64 = 31_337;

impl FakeProc {
    /// One process, `FAKE_PID`, with this cmdline and (if `Some`) environ.
    fn with(cmdline: &[u8], environ: Option<&[u8]>) -> FakeProc {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(FAKE_PID.to_string());
        std::fs::create_dir(&dir).unwrap();
        // Fields 3 to 21 are filler; 4 is the ppid and 22 the start time.
        let mut fields: Vec<String> = (3..=21).map(|_| "0".to_owned()).collect();
        fields[0] = "S".to_owned();
        fields[4 - 3] = FAKE_PPID.to_string();
        fields.push(FAKE_START.to_string());
        fields.push("0".to_owned());
        let stat = format!("{FAKE_PID} (2.1.226) {}\n", fields.join(" "));
        std::fs::write(dir.join("stat"), stat).unwrap();
        std::fs::write(dir.join("cmdline"), cmdline).unwrap();
        if let Some(environ) = environ {
            std::fs::write(dir.join("environ"), environ).unwrap();
        }
        FakeProc { root }
    }

    fn found(&self) -> Vec<FoundProcess> {
        found_in_unit(self.root.path(), &[FAKE_PID], UNRELATED_MAIN_PID)
    }
}

fn nul_joined(args: &[&[u8]]) -> Vec<u8> {
    args.iter()
        .flat_map(|a| a.iter().copied().chain([0]))
        .collect()
}

// Quantity: the mode of a process whose environment cannot be read, and that
// its row is still produced.
#[test]
fn an_environment_that_cannot_be_read_is_not_the_default_directory() {
    let cmdline = nul_joined(&[PINNED.as_bytes()]);
    let fake = FakeProc::with(&cmdline, None);

    let found = fake.found();

    assert_eq!(found.len(), 1, "the row must still be produced: {found:?}");
    assert_eq!(found[0].mode, TranscriptMode::CustomConfigDir);
    assert_eq!(found[0].start_time, FAKE_START);
    // The control: the same process with an empty, readable environment.
    assert_eq!(
        FakeProc::with(&cmdline, Some(b"")).found()[0].mode,
        TranscriptMode::Default
    );
}

// Quantity: whether a command line past the cap is judged, and the mode an
// environment past the cap reads as.
#[test]
fn a_command_line_or_environment_past_the_cap_is_not_trusted() {
    let cap = MAX_PROC_LIST_BYTES as usize;
    let padding = vec![b'a'; cap];
    let long = nul_joined(&[PINNED.as_bytes(), &padding]);
    assert!(long.len() > cap);
    assert_eq!(FakeProc::with(&long, Some(b"")).found(), vec![]);

    let cmdline = nul_joined(&[PINNED.as_bytes()]);
    let mut environ = b"HOME=/h\0".to_vec();
    environ.resize(cap + 1, b'a');
    let found = FakeProc::with(&cmdline, Some(&environ)).found();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].mode, TranscriptMode::CustomConfigDir);
}

// Quantity: the session id read from a command line whose id is not UTF-8.
#[test]
fn a_session_id_that_is_not_utf8_is_no_session_id() {
    let uuid = b"0f8e2c4a-91b7-4d3e-a5c6-7b8d9e0f1a2b";
    for bad in [0xffu8, 0xe9, 0x80] {
        let mut id = uuid.to_vec();
        id[3] = bad;
        let cmdline = nul_joined(&[PINNED.as_bytes(), b"--session-id", &id]);
        let found = FakeProc::with(&cmdline, Some(b"")).found();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].session_uuid, None, "byte {bad:#x}");
    }
    // The control: the same command line with the id intact.
    let cmdline = nul_joined(&[PINNED.as_bytes(), b"--session-id", uuid]);
    assert_eq!(
        FakeProc::with(&cmdline, Some(b"")).found()[0]
            .session_uuid
            .as_deref(),
        Some(std::str::from_utf8(uuid).unwrap())
    );
}
