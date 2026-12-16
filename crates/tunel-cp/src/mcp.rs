//! The fixed set of MCP methods and tools a resident may use through its
//! private shim relay.

use crate::adapter::{CpToShim, McpRequest, McpResponse};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const NEWEST_PROTOCOL_VERSION: &str = "2025-11-25";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18"];
pub const RELAY_SOCKET_ENV: &str = "TUNEL_MCP_RELAY_SOCKET";
pub const RELAY_SOCKET_PATH: &str = "/tmp/tunel-mcp-relay.sock";
const UNIX_SOCKET_PATH_MAX: usize = 107;
/// Debug-only walkthrough switch that lets fake clients use the real MCP
/// relay under `ChildLauncher`, which otherwise removes the host socket path.
pub const TEST_ONLY_MCP_RELAY_ENV: &str = "TUNEL_TEST_MCP_RELAY";
/// A per-launch suffix for the synthetic relay socket only. `ChildLauncher`
/// sets it for each debug walkthrough start, so a socket file left by a
/// stopped process cannot block a replacement launch of the same resident.
pub const TEST_ONLY_MCP_RELAY_INSTANCE_ENV: &str = "TUNEL_TEST_MCP_RELAY_INSTANCE";
/// Debug-only stand-in for the `ChildLauncher` filesystem boundary in fake
/// walkthroughs. It applies no kernel confinement, so a walkthrough using it
/// does not show that production enforces filesystem limits.
pub const TEST_ONLY_SYNTHETIC_AUTHORITY_ENV: &str = "TUNEL_TEST_SYNTHETIC_AUTHORITY";
pub const RELAY_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum request line, including its newline delimiter.
pub const MCP_RELAY_MAX_REQUEST_BYTES: usize = 48 * 1024;
/// Maximum response line, including its newline delimiter.
pub const MCP_RELAY_MAX_RESPONSE_BYTES: usize = 48 * 1024;
/// Maximum concurrent relay clients. A client past it is refused before a
/// handler thread is created.
pub const MAX_MCP_RELAY_CLIENTS: usize = 32;
/// The `instructions` string of the `initialize` result (an optional field of
/// the MCP spec's `InitializeResult`). It is kept to two sentences because the
/// harness reads it at every session start.
pub const ROOT_INSTRUCTIONS: &str = "To run one command as root, run `tunel-resident sudo -- <command> [args...]`: the operator approves it on the phone, and stdin is closed, so the command must not wait for input (use `apt-get -y`). The call blocks until the operator answers, so give it your harness's longest tool timeout or run it in the background.";

/// Claude 2.1.296's `initialize` and `tools/list` exchange, without a turn,
/// was measured with stdin kept open. The envelope (`initialize` at
/// `2025-11-25`, `tools/call` params) was measured identical on 2.1.304. The
/// transport is still enabled only when the version probe finds a binary
/// that names itself Claude Code (`claude_mcp_supported`), whatever its
/// version.
pub const CLAUDE_MCP_ADOPTION_ENABLED: bool = true;
/// Codex 0.157.0, run with an isolated home, was observed to initialize MCP
/// servers and list their tools while the seeded config and auth bytes stayed
/// unchanged. The envelope (`initialize` at `2025-06-18`, `tools/call`
/// metadata) was measured identical on 0.163.0. The transport is still
/// enabled only when the version probe finds a binary that names itself
/// `codex-cli` (`codex_mcp_supported`), whatever its version.
pub const CODEX_MCP_ADOPTION_ENABLED: bool = true;
/// Claude versions whose correlated transcript echo has been measured.
///
/// 2.1.312 was recorded with `--replay-user-messages`, an exact UUID and
/// payload match, and a marker-only negative control. 2.1.332 was recorded
/// echoing every input line as a `type:"user"` record with `isReplay: true`
/// and the same content. A message to a version not named here settles at the
/// transport outcome. A binary naming itself Claude Code does not show that it
/// echoes messages this way.
const CLAUDE_CORRELATED_ECHO_ACCEPTANCE_VERSIONS: &[&str] = &["2.1.312", "2.1.332"];
/// Names the fake Claude fixture for the debug-only end-to-end composition
/// story. Release builds ignore this variable.
pub const TEST_ONLY_CLAUDE_ECHO_FIXTURE_ENV: &str = "TUNEL_TEST_CLAUDE_CORRELATED_ECHO_FIXTURE";

pub fn claude_correlated_echo_acceptance_enabled(version: Option<&str>) -> bool {
    version.is_some_and(|version| CLAUDE_CORRELATED_ECHO_ACCEPTANCE_VERSIONS.contains(&version))
}

/// Lets the fake Claude composition story use the accepted-echo adapter path,
/// only in debug builds, with the synthetic relay already enabled, and when
/// both paths resolve to this repository's walkthrough fixture.
pub fn synthetic_claude_correlated_echo_acceptance_enabled(
    harness_bin: &Path,
    opted_fixture: Option<&Path>,
    synthetic_relay_enabled: bool,
) -> bool {
    if !cfg!(debug_assertions) || !synthetic_relay_enabled {
        return false;
    }
    let exact_fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../pwa/test/walkthrough/fixtures/fake-harness.sh");
    let Ok(exact_fixture) = std::fs::canonicalize(exact_fixture) else {
        return false;
    };
    let Some(opted_fixture) = opted_fixture.and_then(|path| std::fs::canonicalize(path).ok())
    else {
        return false;
    };
    let Ok(harness_bin) = std::fs::canonicalize(harness_bin) else {
        return false;
    };
    opted_fixture == exact_fixture && harness_bin == exact_fixture
}

/// A resident launch requested by the model is a separate capability from
/// the MCP transport. No passing result has been recorded for a launch the
/// model chose that raised no approval card, so production keeps this false
/// even for a Codex version whose MCP transport is supported.
pub const MCP_LAUNCH_RESIDENT_COMPATIBILITY_ENABLED: bool = false;
/// Lets local debug walkthroughs use the authenticated launch path with a
/// fake harness. Release builds ignore it, and a walkthrough using it says
/// nothing about a real model's launches.
pub const TEST_ONLY_MCP_LAUNCH_RESIDENT_ENV: &str = "TUNEL_TEST_MCP_LAUNCH_RESIDENT";
const CODEX_VERSION_OUTPUT_MAX_BYTES: usize = 128;

pub fn launch_resident_delegation_enabled() -> bool {
    MCP_LAUNCH_RESIDENT_COMPATIBILITY_ENABLED
        || (cfg!(debug_assertions)
            && std::env::var_os(TEST_ONLY_MCP_LAUNCH_RESIDENT_ENV)
                .is_some_and(|value| value == "1"))
}

/// Enables the real private MCP relay only for an explicit fake-harness
/// walkthrough.
pub fn synthetic_mcp_relay_enabled() -> bool {
    cfg!(debug_assertions)
        && std::env::var_os(TEST_ONLY_MCP_RELAY_ENV).is_some_and(|value| value == "1")
}

/// A deterministic socket path for a fake-harness walkthrough using the
/// non-systemd `ChildLauncher`. It must stay below one of the authorized
/// project scratch roots, `tmp/t/<root>` (the directory scripts/run.sh empties),
/// and within Linux `sockaddr_un.sun_path`'s 108-byte
/// buffer (including its terminating NUL). Production uses the unit-private
/// path.
pub fn synthetic_relay_socket_path(
    adapter_socket: &Path,
    model_id: &str,
) -> anyhow::Result<PathBuf> {
    synthetic_relay_socket_path_for_instance(adapter_socket, model_id, "")
}

/// A per-launch synthetic socket path for one resident. A Unix socket file is
/// not removed when its process is killed with SIGKILL, so the test-only
/// plain-child launcher must not reuse one across a stop and relaunch.
pub fn synthetic_relay_socket_path_for_instance(
    adapter_socket: &Path,
    model_id: &str,
    instance: &str,
) -> anyhow::Result<PathBuf> {
    let components = adapter_socket.components().collect::<Vec<_>>();
    let scratch_index = components.windows(3).position(|window| {
        let root = window[2].as_os_str().to_string_lossy();
        window[0].as_os_str() == "tmp"
            && window[1].as_os_str() == "t"
            && (matches!(root.as_ref(), "multi-resident-workspaces" | "walkthrough")
                || root
                    .strip_prefix("walkthrough-")
                    .or_else(|| root.strip_prefix("device-"))
                    .is_some_and(|suffix| {
                        suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
                    }))
    });
    let Some(scratch_index) = scratch_index else {
        anyhow::bail!(
            "synthetic MCP relay requires an absolute path below an authorized project scratch root"
        );
    };
    if !adapter_socket.is_absolute() {
        anyhow::bail!(
            "synthetic MCP relay requires an absolute path below an authorized project scratch root"
        );
    }

    let mut scratch_root = PathBuf::new();
    for component in components.iter().take(scratch_index + 3) {
        scratch_root.push(component.as_os_str());
    }

    let mut identity = adapter_socket.as_os_str().as_bytes().to_vec();
    identity.push(0);
    identity.extend_from_slice(model_id.as_bytes());
    identity.push(0);
    identity.extend_from_slice(instance.as_bytes());
    let digest = Sha256::digest(identity);
    let socket = scratch_root.join(format!(".r-{}.sock", hex::encode(&digest[..10])));
    if socket.as_os_str().as_bytes().len() > UNIX_SOCKET_PATH_MAX {
        anyhow::bail!(
            "synthetic MCP relay socket path is too long for AF_UNIX: {} bytes",
            socket.as_os_str().as_bytes().len()
        );
    }
    Ok(socket)
}

pub fn harness_mcp_enabled(
    harness: proto::harness::Harness,
    codex_version_supported: bool,
) -> bool {
    match harness {
        proto::harness::Harness::ClaudeCode => {
            CLAUDE_MCP_ADOPTION_ENABLED && codex_version_supported
        }
        proto::harness::Harness::Codex => CODEX_MCP_ADOPTION_ENABLED && codex_version_supported,
    }
}

/// The single compatibility decision used by both coordinator admission and
/// the resident's MCP surface. The synthetic opt-in is debug-only and exists
/// for the fake-harness walkthrough. It never changes a release build.
pub fn resident_mcp_enabled(
    harness: proto::harness::Harness,
    codex_version_supported: bool,
    synthetic_fake_harness_opt_in: bool,
) -> bool {
    harness_mcp_enabled(harness, codex_version_supported)
        || (cfg!(debug_assertions)
            && harness == proto::harness::Harness::ClaudeCode
            && synthetic_fake_harness_opt_in)
}

/// Runs only Codex's `--version`, which starts no turn, in a sanitized
/// environment. The isolated home keeps the probe from reading the operator's
/// config and credentials, the run time is bounded, and only a bounded prefix
/// of the output is kept. The binary is admitted when it answers in time and
/// the first line names Codex (`codex-cli <version>`), whatever the version
/// and whatever follows that line. The tool surface is not the security
/// boundary, the authenticated relay is, so a harness update must not remove
/// a resident's tools without notice. A binary that hangs, fails, gives no
/// complete first line within the bound, or names something else is
/// refused.
pub fn codex_mcp_supported(harness_bin: &str) -> bool {
    codex_mcp_supported_with_timeout(harness_bin, RELAY_TIMEOUT)
}

/// Uses no turn, no credentials and no operator configuration. Admitted on the
/// same rule as Codex: the first line of the `--version` answer names Claude
/// Code (`<version> (Claude Code)`), whatever the version.
pub fn claude_mcp_supported(harness_bin: &str) -> bool {
    claude_version(harness_bin).is_some()
}

/// The exact version, from the same bounded, private probe used for Claude
/// MCP admission. Returning it lets behaviour measured on specific versions
/// stay gated on those versions without a second, unsandboxed probe.
pub fn claude_version(harness_bin: &str) -> Option<String> {
    let Ok(home) = PrivateCodexHome::create_at(Path::new("/tmp")) else {
        return None;
    };
    // A resident must still start promptly when an unknown binary ignores
    // `--version`. MCP is optional, so this probe gets two seconds, not the
    // 30-second `RELAY_TIMEOUT`.
    let version = run_version_probe(
        harness_bin,
        Duration::from_secs(2),
        home.path(),
        home.path(),
        true,
    );
    home.cleanup().ok().and(version)
}

pub fn codex_mcp_supported_with_timeout(harness_bin: &str, timeout: Duration) -> bool {
    codex_mcp_supported_with_directories(
        harness_bin,
        timeout,
        Path::new("/tmp"),
        Path::new("/dev/shm"),
    )
}

/// Takes the parent directory of the private home, for compatibility tests
/// and runtime probes.
pub fn codex_mcp_supported_with_home_parent(
    harness_bin: &str,
    timeout: Duration,
    parent: &Path,
) -> bool {
    codex_mcp_supported_with_directories(harness_bin, timeout, parent, parent)
}

fn codex_mcp_supported_with_directories(
    harness_bin: &str,
    timeout: Duration,
    home_parent: &Path,
    temp_parent: &Path,
) -> bool {
    let Ok(home) = PrivateCodexHome::create_at(home_parent) else {
        return false;
    };
    let Ok(temp) = PrivateCodexHome::create_at(temp_parent) else {
        return false;
    };
    let supported = run_codex_version_probe(harness_bin, timeout, home.path(), temp.path());
    let temp_clean = temp.cleanup().is_ok();
    let home_clean = home.cleanup().is_ok();
    supported && temp_clean && home_clean
}

fn run_codex_version_probe(
    harness_bin: &str,
    timeout: Duration,
    codex_home: &Path,
    temp_dir: &Path,
) -> bool {
    run_version_probe(harness_bin, timeout, codex_home, temp_dir, false).is_some()
}

fn run_version_probe(
    harness_bin: &str,
    timeout: Duration,
    codex_home: &Path,
    temp_dir: &Path,
    claude: bool,
) -> Option<String> {
    let mut command = Command::new("/bin/sh");
    command
        .args([
            "-c",
            "exec \"$1\" --version 2>&1",
            "tunel-codex-version",
            harness_bin,
        ])
        .env_clear()
        .env("CODEX_HOME", codex_home)
        .env("CLAUDE_CONFIG_DIR", codex_home)
        // Codex 0.157.0 refuses PATH aliases when its temp root is under
        // `/tmp`, so the alias workspace is kept apart from its isolated home.
        .env("TMPDIR", temp_dir)
        .env("HOME", "/nonexistent")
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command.process_group(0);
    let Ok(mut child) = command.spawn() else {
        return None;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = kill_probe_group(child.id());
        let _ = child.wait();
        return None;
    };
    let (output_tx, output_rx) = std::sync::mpsc::sync_channel(1);
    let reader = thread::spawn(move || {
        let mut stdout = stdout;
        let mut output = Vec::with_capacity(CODEX_VERSION_OUTPUT_MAX_BYTES + 1);
        let result = (&mut stdout)
            .take((CODEX_VERSION_OUTPUT_MAX_BYTES + 1) as u64)
            .read_to_end(&mut output)
            // Output past the bound is read and discarded rather than left
            // unread. A harness still writing merged stderr would otherwise
            // block on a full pipe or die of SIGPIPE, and be refused for a
            // failure the probe caused. The probe's deadline still bounds how
            // long the discard can take.
            .and_then(|_| io::copy(&mut stdout, &mut io::sink()));
        let _ = output_tx.send(result.map(|_| output));
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => break None,
        }
        if Instant::now() >= deadline {
            break None;
        }
    };
    if status.is_none() {
        let _ = kill_probe_group(child.id());
        let _ = child.wait();
        let _ = reader.join();
        return None;
    }
    let Some(status) = status else { unreachable!() };
    if !status.success() {
        let _ = kill_probe_group(child.id());
        let _ = reader.join();
        return None;
    }
    let output = loop {
        match output_rx.try_recv() {
            Ok(output) => break output,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return None,
            Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                let _ = kill_probe_group(child.id());
                let _ = reader.join();
                return None;
            }
        }
    };
    let _ = reader.join();
    let Ok(output) = output else {
        return None;
    };
    if claude {
        claude_version_from_output(&output).map(str::to_string)
    } else {
        codex_version_from_output(&output).map(str::to_string)
    }
}

/// The first line of a `--version` answer, trimmed. Only that line is read,
/// because stderr is merged into the same output and a harness that prints a
/// warning of any length after its version must keep its tools. A warning
/// *before* the version makes the first line something else, and is refused.
///
/// `output` holds at most one byte more than `CODEX_VERSION_OUTPUT_MAX_BYTES`.
/// The first line must be complete inside that bound: ended by a newline
/// within it, or by the end of an answer no longer than it. Anything else is
/// refused, as is a first line that is not UTF-8.
fn first_version_line(output: &[u8]) -> Option<&str> {
    let line = match output.iter().position(|byte| *byte == b'\n') {
        Some(end) if end < CODEX_VERSION_OUTPUT_MAX_BYTES => &output[..end],
        None if output.len() <= CODEX_VERSION_OUTPUT_MAX_BYTES => output,
        _ => return None,
    };
    Some(std::str::from_utf8(line).ok()?.trim())
}

/// `codex-cli <version>`: exactly two words, the first naming Codex.
fn codex_version_from_output(output: &[u8]) -> Option<&str> {
    match first_version_line(output)?
        .split_whitespace()
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["codex-cli", version] => Some(version),
        _ => None,
    }
}

/// `<version> (Claude Code)`: one word, then the name.
fn claude_version_from_output(output: &[u8]) -> Option<&str> {
    first_version_line(output)
        .and_then(|line| line.strip_suffix(" (Claude Code)"))
        .filter(|version| !version.is_empty() && !version.contains(char::is_whitespace))
}

struct PrivateCodexHome {
    path: Option<PathBuf>,
}

impl PrivateCodexHome {
    fn create_at(parent: &Path) -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;

        for _ in 0..8 {
            let path = parent.join(format!(
                "tunel-codex-version-{}-{:016x}",
                std::process::id(),
                rand::random::<u64>()
            ));
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&path) {
                Ok(()) => {
                    return Ok(Self { path: Some(path) });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique private Codex version home",
        ))
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("private Codex home is present")
    }

    fn cleanup(mut self) -> io::Result<()> {
        let path = self.path.as_ref().expect("private Codex home is present");
        std::fs::remove_dir_all(path)?;
        self.path.take();
        Ok(())
    }
}

impl Drop for PrivateCodexHome {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

fn kill_probe_group(pid: u32) -> io::Result<()> {
    // The probe runs in its own process group, so the whole group is killed
    // and a wrapper's child cannot keep stdout open after the parent exits.
    let result = unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Codex `-c` overrides, for this process only, that register
/// `tunel-resident --mcp-bridge` as the `tunel` MCP server.
pub fn codex_process_config_args(resident_bin: &Path, enabled: bool) -> Vec<String> {
    if !enabled {
        return Vec::new();
    }
    let quote = |value: &str| serde_json::to_string(value).expect("TOML string quoting");
    vec![
        "-c".into(),
        format!(
            "mcp_servers.tunel.command={}",
            quote(&resident_bin.display().to_string())
        ),
        "-c".into(),
        "mcp_servers.tunel.args=[\"--mcp-bridge\"]".into(),
        "-c".into(),
        format!(
            "mcp_servers.tunel.env.TUNEL_MCP_RELAY_SOCKET={}",
            quote(RELAY_SOCKET_PATH)
        ),
    ]
}

/// Claude's `--mcp-config`, built inline for this launch and passed without
/// `--strict-mcp-config`, so it adds to the operator's servers. A probe that
/// starts no turn verified that Claude discovers the added server with the
/// global config read-only, as it is in production. A launch the model
/// requests has its own gate.
pub fn claude_process_config_args(resident_bin: &Path) -> Vec<String> {
    let config = json!({
        "mcpServers": {
            "tunel": {
                "command": resident_bin.display().to_string(),
                "args": ["--mcp-bridge"],
                "env": { "TUNEL_MCP_RELAY_SOCKET": RELAY_SOCKET_PATH }
            }
        }
    });
    vec!["--mcp-config".into(), config.to_string()]
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayRequest {
    pub request_id: String,
    pub request: McpRequest,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayReply {
    pub request_id: String,
    pub response: McpResponse,
}

/// Read-only view of durable operations, used by the restricted status tool.
/// The owner comes from the authenticated shim connection, never from MCP
/// params.
pub trait DurableOperationLookup {
    fn get(&self, operation_id: &str) -> Option<(String, Value)>;
}

/// Returns a status only when the durable operation belongs to this
/// authenticated owner. A missing id and another owner's id give the same
/// result.
pub fn operation_status_for_owner(
    store: &impl DurableOperationLookup,
    owner_id: &str,
    operation_id: &str,
) -> Option<McpResponse> {
    let (stored_owner, state) = store.get(operation_id)?;
    if stored_owner != owner_id {
        return None;
    }
    Some(McpResponse::OperationStatus {
        operation_id: operation_id.to_owned(),
        state,
    })
}

pub fn relay_call(path: &Path, request: McpRequest) -> anyhow::Result<McpResponse> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let request_id = format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    relay_call_with_id(path, &request_id, request)
}

pub fn relay_call_with_id(
    path: &Path,
    request_id: &str,
    request: McpRequest,
) -> anyhow::Result<McpResponse> {
    let request_line = bounded_json_line(
        &RelayRequest {
            request_id: request_id.to_owned(),
            request,
        },
        MCP_RELAY_MAX_REQUEST_BYTES,
    )?;
    let mut socket = UnixStream::connect(path)
        .map_err(|err| anyhow::anyhow!("private shim relay unavailable: {err}"))?;
    let deadline = Instant::now() + RELAY_TIMEOUT;
    socket.set_read_timeout(Some(RELAY_TIMEOUT))?;
    socket.set_write_timeout(Some(RELAY_TIMEOUT))?;
    socket.write_all(&request_line)?;
    socket.flush()?;
    let mut reader = BufReader::new(socket);
    let line = read_bounded_line_until(&mut reader, MCP_RELAY_MAX_RESPONSE_BYTES, deadline)?;
    let reply: RelayReply = serde_json::from_slice(&line)
        .map_err(|err| anyhow::anyhow!("invalid private shim relay response: {err}"))?;
    if reply.request_id != request_id {
        anyhow::bail!("private shim relay response correlation mismatch");
    }
    Ok(reply.response)
}

/// Reads one newline-delimited frame without growing the returned buffer past
/// `limit`. The delimiter counts toward the limit. EOF before the delimiter
/// is a truncated frame.
pub fn read_bounded_line(reader: &mut impl BufRead, limit: usize) -> io::Result<Vec<u8>> {
    read_bounded_line_with_hook(reader, limit, || Ok(()))
}

/// Reads a relay line under one absolute deadline, setting the socket's read
/// timeout to the remaining time before each blocking read. A peer sending a
/// byte at a time cannot extend the deadline.
pub fn read_bounded_line_until(
    reader: &mut BufReader<UnixStream>,
    limit: usize,
    deadline: Instant,
) -> io::Result<Vec<u8>> {
    let timeout_socket = reader.get_ref().try_clone()?;
    read_bounded_line_with_hook(reader, limit, || {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "newline-delimited frame exceeded its absolute deadline",
            ));
        }
        timeout_socket.set_read_timeout(Some(remaining))
    })
}

fn read_bounded_line_with_hook(
    reader: &mut impl BufRead,
    limit: usize,
    mut before_read: impl FnMut() -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    if limit == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "delimited line limit must be nonzero",
        ));
    }
    let mut line = Vec::with_capacity(limit.min(4096));
    loop {
        before_read()?;
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                before_read()?;
                continue;
            }
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            let (kind, detail) = if line.is_empty() {
                (io::ErrorKind::UnexpectedEof, "end of input")
            } else {
                (
                    io::ErrorKind::InvalidData,
                    "truncated newline-delimited frame",
                )
            };
            return Err(io::Error::new(kind, detail));
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |index| index + 1);
        if line.len().saturating_add(consumed) > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("newline-delimited frame exceeds {limit} bytes"),
            ));
        }
        line.extend_from_slice(&available[..consumed]);
        reader.consume(consumed);
        if newline.is_some() {
            return Ok(line);
        }
        if line.len() == limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("newline-delimited frame exceeds {limit} bytes"),
            ));
        }
    }
}

pub fn bounded_json_line<T: Serialize>(value: &T, limit: usize) -> anyhow::Result<Vec<u8>> {
    let mut writer = BoundedBuffer {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut writer, value)?;
    writer.write_all(b"\n")?;
    Ok(writer.bytes)
}

struct BoundedBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for BoundedBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("serialized line exceeds {} bytes", self.limit),
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// MCP stdio entry point, run by `tunel-resident --mcp-bridge`.
pub fn run_stdio_bridge() -> anyhow::Result<()> {
    let socket = std::env::var_os(RELAY_SOCKET_ENV)
        .map(std::path::PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("{RELAY_SOCKET_ENV} is not set"))?;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let mut input = stdin.lock();
    loop {
        let line = match read_bounded_line(&mut input, MCP_RELAY_MAX_REQUEST_BYTES) {
            Ok(line) => line,
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        };
        let response = match serde_json::from_slice::<Value>(&line) {
            Ok(message) => bridge_message(&message, &socket),
            Err(err) => Some(rpc_error(
                Value::Null,
                -32700,
                &format!("parse error: {err}"),
            )),
        };
        if let Some(response) = response {
            let line = bounded_json_line(&response, MCP_RELAY_MAX_RESPONSE_BYTES)?;
            output.write_all(&line)?;
            output.flush()?;
        }
    }
    Ok(())
}

fn bridge_message(message: &Value, socket: &Path) -> Option<Value> {
    let method = message.get("method").and_then(Value::as_str);
    if !matches!(method, Some("tools/call" | "tools/list")) {
        return handle_json_rpc(message);
    }
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || id.is_null() {
        return Some(rpc_error(id, -32600, "invalid request"));
    }
    let params_value = message.get("params").cloned().unwrap_or_else(|| json!({}));
    if method == Some("tools/list") {
        if !tools_list_params_are_empty(Some(&params_value)) {
            return Some(rpc_error(id, -32602, "tools/list params must be empty"));
        }
        return match relay_call(socket, McpRequest::ListTools) {
            Ok(McpResponse::ToolDefinitions { tools }) => Some(json!({
                "jsonrpc":"2.0", "id":id, "result":{"tools":tools}
            })),
            Ok(_) => Some(rpc_error(id, -32002, "tool list unavailable")),
            Err(error) => Some(rpc_error(id, -32002, &error.to_string())),
        };
    }
    let Some(params) = params_value.as_object() else {
        return Some(rpc_error(id, -32602, "tools/call params must be an object"));
    };
    if params
        .keys()
        .any(|key| !["name", "arguments", META].contains(&key.as_str()))
        || !meta_is_well_formed(params)
        || params.get("name").and_then(Value::as_str).is_none()
    {
        return Some(rpc_error(id, -32602, "malformed tools/call params"));
    }
    let name = params["name"].as_str().expect("checked above");
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if name == "app_guide" {
        return Some(app_guide_answer(id, &arguments));
    }
    let request = match decode_tool_call(name, arguments) {
        Ok(request) => request,
        Err(err) => return Some(rpc_error(id, -32602, &format!("invalid tool call: {err}"))),
    };
    match relay_call(socket, request) {
        Ok(McpResponse::Unsupported { detail }) => Some(json!({
            "jsonrpc":"2.0",
            "id":id,
            "result":{
                "content":[{"type":"text","text":detail}],
                "isError":true
            }
        })),
        Ok(McpResponse::Pending { operation_id }) => Some(json!({
            "jsonrpc":"2.0",
            "id":id,
            "result":{"content":[{"type":"text","text":format!("pending {operation_id}")}]}
        })),
        Ok(response @ (McpResponse::AlreadyAuthorized { .. } | McpResponse::Refused { .. })) => {
            Some(json!({
                "jsonrpc":"2.0",
                "id":id,
                "result":{"content":[{"type":"text","text":serde_json::to_value(response).expect("typed MCP response serializes").to_string()}]}
            }))
        }
        Ok(McpResponse::OperationStatus {
            operation_id,
            state,
        }) => Some(json!({
            "jsonrpc":"2.0",
            "id":id,
            "result":{"content":[{"type":"text","text":json!({"operation_id":operation_id,"state":state}).to_string()}]}
        })),
        Ok(McpResponse::Residents { residents, next }) => Some(json!({
            "jsonrpc":"2.0", "id":id,
            "result":{"content":[{"type":"text","text":resident_page_text(&residents, next.as_deref())}]}
        })),
        Ok(response @ McpResponse::CoordinatorMessage { .. }) => Some(json!({
            "jsonrpc":"2.0", "id":id,
            "result":{"content":[{"type":"text","text":serde_json::to_string(&response).expect("message response serializes")}]}
        })),
        Ok(McpResponse::ToolDefinitions { tools }) => Some(json!({
            "jsonrpc":"2.0", "id":id, "result":{"tools":tools}
        })),
        Err(err) => Some(rpc_error(id, -32002, &err.to_string())),
    }
}

/// The text of a `list_residents` tool result. A whole list is the bare
/// array it has always been; a page is `{"residents":[...],"next":"..."}`.
/// The control plane measures a list with this same function before it sends
/// it, so the bound it applies is the bound of what the harness receives.
pub fn resident_page_text(
    residents: &[crate::adapter::ResidentSummary],
    next: Option<&str>,
) -> String {
    match next {
        None => serde_json::to_string(residents).expect("resident summaries serialize"),
        Some(next) => json!({ "residents": residents, "next": next }).to_string(),
    }
}

/// The guide a resident reads before building an app. The bridge answers it
/// without the relay, because it is static text and the control plane adds
/// nothing to it.
const APP_GUIDE: &str = include_str!("app_guide.md");

fn app_guide_answer(id: Value, arguments: &Value) -> Value {
    if !arguments
        .as_object()
        .is_some_and(|object| object.is_empty())
    {
        return rpc_error(
            id,
            -32602,
            "invalid tool call: tool arguments do not match the declared schema for app_guide",
        );
    }
    json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":APP_GUIDE}]}})
}

pub fn tool_definitions() -> Vec<Value> {
    tool_definitions_for(true, true, launch_resident_delegation_enabled())
}

pub fn tool_definitions_for(
    can_initiate: bool,
    can_reply: bool,
    can_launch_resident: bool,
) -> Vec<Value> {
    let mut tools = vec![
        json!({"name":"request_access","description":"Request a signed write grant for an exact path.","inputSchema":{"type":"object","properties":{"path":{"type":"string"},"reason":{"type":"string"}},"required":["path","reason"],"additionalProperties":false}}),
        json!({"name":"operation_status","description":"Read the status of an operation owned by this resident.","inputSchema":{"type":"object","properties":{"operation_id":{"type":"string"}},"required":["operation_id"],"additionalProperties":false}}),
        json!({"name":"app_guide","description":"How to build a web app the operator can open from the tunel phone app. Read it before building one.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
    ];
    if can_launch_resident {
        tools.insert(
            0,
            json!({"name":"launch_resident","description":"Launch a resident.","inputSchema":{"type":"object","properties":{"name":{"type":"string"},"harness":{"type":"string","enum":["claude-code","codex"]},"dir":{"type":"string"},"prompt":{"type":"string"}},"required":["name","harness","dir","prompt"],"additionalProperties":false}}),
        );
    }
    if can_initiate {
        tools.splice(0..0, [
            json!({"name":"list_residents","description":"List residents you may address, always in the same order. A list too long for one answer comes in pages: the answer then has \"next\", and calling again with after set to that value returns the following page.","inputSchema":{"type":"object","properties":{"after":{"type":"string","description":"The next value from the previous page. Omit it for the first page."}},"additionalProperties":false}}),
            json!({"name":"send_message","description":"Send a message to a resident by its displayed name.","inputSchema":{"type":"object","properties":{"to":{"type":"string"},"text":{"type":"string"}},"required":["to","text"],"additionalProperties":false}}),
        ]);
    }
    if can_reply {
        let reply_index = if can_initiate {
            2
        } else if can_launch_resident {
            1
        } else {
            0
        };
        tools.splice(
            reply_index..reply_index,
            [json!({"name":"reply_message","description":"Reply to a resident message exchange.","inputSchema":{"type":"object","properties":{"exchange_id":{"type":"string"},"text":{"type":"string"}},"required":["exchange_id","text"],"additionalProperties":false}})],
        );
    }
    tools
}

pub fn decode_tool_call(name: &str, arguments: Value) -> anyhow::Result<McpRequest> {
    // Arguments a tool may omit. Every other declared argument is required.
    let optional: &[&str] = match name {
        "list_residents" => &["after"],
        _ => &[],
    };
    let expected: &[&str] = match name {
        "list_residents" => &[],
        "send_message" => &["to", "text"],
        "reply_message" => &["exchange_id", "text"],
        "launch_resident" => &["name", "harness", "dir", "prompt"],
        "request_access" => &["path", "reason"],
        "operation_status" => &["operation_id"],
        _ => anyhow::bail!("unsupported tool: {name}"),
    };
    let object = arguments
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("tool arguments must be an object"))?;
    if expected.iter().any(|key| !object.contains_key(*key))
        || object
            .keys()
            .any(|key| !expected.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        anyhow::bail!("tool arguments do not match the declared schema for {name}");
    }
    let request = match name {
        "list_residents" => match object.get("after") {
            None => McpRequest::ListResidents,
            Some(_) => McpRequest::ListResidentsAfter {
                after: required_string(&arguments, "after")?,
            },
        },
        "send_message" => McpRequest::SendMessage {
            to: required_string(&arguments, "to")?,
            text: required_string(&arguments, "text")?,
        },
        "reply_message" => McpRequest::ReplyMessage {
            exchange_id: required_string(&arguments, "exchange_id")?,
            text: required_string(&arguments, "text")?,
        },
        "launch_resident" => McpRequest::LaunchResident {
            name: required_string(&arguments, "name")?,
            harness: serde_json::from_value(Value::String(required_string(
                &arguments, "harness",
            )?))?,
            dir: required_string(&arguments, "dir")?,
            prompt: required_string(&arguments, "prompt")?,
        },
        "request_access" => McpRequest::RequestAccess {
            path: required_string(&arguments, "path")?,
            reason: required_string(&arguments, "reason")?,
        },
        "operation_status" => McpRequest::OperationStatus {
            operation_id: required_string(&arguments, "operation_id")?,
        },
        _ => unreachable!("the closed name match above includes every branch"),
    };
    Ok(request)
}

fn required_string(value: &Value, key: &str) -> anyhow::Result<String> {
    value[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("tool argument {key} must be a string"))
}

pub fn response_matches(request_id: &str, message: &CpToShim) -> bool {
    matches!(message, CpToShim::McpResponse { request_id: got, .. } if got == request_id)
}

pub fn validate_json_rpc_response(expected: &str, response: &Value) -> anyhow::Result<()> {
    if response.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || response.get("id").and_then(Value::as_str) != Some(expected)
    {
        anyhow::bail!("JSON-RPC response correlation mismatch");
    }
    Ok(())
}

/// Handles only methods that do not require the authenticated shim relay.
/// `tools/call` is handled by the stdio bridge after strict argument decoding.
pub fn handle_json_rpc(message: &Value) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str);
    let Some(method) = method else {
        return Some(rpc_error(Value::Null, -32600, "invalid request"));
    };
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(rpc_error(
            id.unwrap_or(Value::Null),
            -32600,
            "jsonrpc must be 2.0",
        ));
    }
    if method == "notifications/initialized" {
        if id.is_some() || message.get("params").is_some_and(|p| !p.is_object()) {
            return Some(rpc_error(
                id.unwrap_or(Value::Null),
                -32600,
                "malformed initialized notification",
            ));
        }
        return None;
    }
    let Some(id) = id else {
        return Some(rpc_error(Value::Null, -32600, "request is missing id"));
    };
    let params = message.get("params");
    match method {
        "initialize" => {
            let Some(params) = params.and_then(Value::as_object) else {
                return Some(rpc_error(id, -32602, "initialize params must be an object"));
            };
            if params.keys().any(|key| {
                !["protocolVersion", "capabilities", "clientInfo", META].contains(&key.as_str())
            }) || !meta_is_well_formed(params)
                || params
                    .get("protocolVersion")
                    .is_some_and(|v| !v.is_string())
                || params.get("capabilities").is_some_and(|v| !v.is_object())
                || params.get("clientInfo").is_some_and(|v| !v.is_object())
            {
                return Some(rpc_error(id, -32602, "malformed initialize params"));
            }
            let requested_protocol = params.get("protocolVersion").and_then(Value::as_str);
            let protocol = requested_protocol
                .filter(|requested| SUPPORTED_PROTOCOL_VERSIONS.contains(requested))
                .unwrap_or(NEWEST_PROTOCOL_VERSION);
            Some(json!({
                "jsonrpc":"2.0", "id":id,
                "result": {
                    "protocolVersion":protocol,
                    "capabilities":{"tools":{"listChanged":false}},
                    "serverInfo":{"name":"tunel-resident","version":env!("CARGO_PKG_VERSION")},
                    "instructions":ROOT_INSTRUCTIONS
                }
            }))
        }
        "tools/list" => {
            if !tools_list_params_are_empty(params) {
                return Some(rpc_error(id, -32602, "tools/list params must be empty"));
            }
            Some(rpc_error(
                id,
                -32603,
                "tools/list requires the authenticated private shim relay",
            ))
        }
        "tools/call" => Some(rpc_error(
            id,
            -32603,
            "tool calls require the private shim relay",
        )),
        _ => Some(rpc_error(id, -32601, "unsupported method")),
    }
}

/// The key MCP reserves on every request's and notification's params for
/// client metadata. Both measured harnesses send it (Claude Code and Codex on
/// every `tools/call`, Codex on `tools/list` too), so it is accepted wherever
/// the bridge reads params. Its content is never read and never sent to the
/// relay.
const META: &str = "_meta";

/// `_meta`, when present, is an object, as the MCP schema declares it.
fn meta_is_well_formed(params: &serde_json::Map<String, Value>) -> bool {
    params.get(META).is_none_or(Value::is_object)
}

/// `tools/list` takes no parameters of its own. Absent params, `{}` and
/// params carrying only `_meta` are the same request.
fn tools_list_params_are_empty(params: Option<&Value>) -> bool {
    match params {
        None => true,
        Some(params) => params.as_object().is_some_and(|params| {
            params.keys().all(|key| key == META) && meta_is_well_formed(params)
        }),
    }
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

#[cfg(test)]
mod version_probe_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_probe(root: &Path, script: &str) -> PathBuf {
        let executable = root.join("fake-codex");
        std::fs::write(&executable, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        executable
    }

    #[test]
    fn claude_probe_returns_the_exact_version_for_the_behavior_gate() {
        let root = tempfile::tempdir().unwrap();
        let executable = fake_probe(root.path(), "printf '2.1.312 (Claude Code)\\n'");
        assert_eq!(
            claude_version(executable.to_str().unwrap()).as_deref(),
            Some("2.1.312")
        );
    }

    #[test]
    fn private_home_creation_failure_disables_probe() {
        let root = tempfile::tempdir().unwrap();
        let not_a_directory = root.path().join("file");
        std::fs::write(&not_a_directory, "x").unwrap();
        let executable = fake_probe(root.path(), "printf 'codex-cli 0.157.0\\n'");

        assert!(!codex_mcp_supported_with_home_parent(
            executable.to_str().unwrap(),
            Duration::from_millis(500),
            &not_a_directory,
        ));
    }

    #[test]
    fn private_temp_creation_failure_disables_probe_and_cleans_home() {
        let root = tempfile::tempdir().unwrap();
        let not_a_directory = root.path().join("file");
        std::fs::write(&not_a_directory, "x").unwrap();
        let executable = fake_probe(root.path(), "printf 'codex-cli 0.157.0\\n'");

        assert!(!codex_mcp_supported_with_directories(
            executable.to_str().unwrap(),
            Duration::from_millis(500),
            root.path(),
            &not_a_directory,
        ));
        assert!(root.path().read_dir().unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("tunel-codex-version-")
        }));
    }

    #[test]
    fn private_home_cleanup_failure_disables_probe() {
        let root = tempfile::tempdir().unwrap();
        let executable = fake_probe(
            root.path(),
            "printf x > \"$CODEX_HOME/left-behind\"; printf 'codex-cli 0.157.0\\n'; chmod 000 \"$CODEX_HOME\"",
        );

        assert!(!codex_mcp_supported_with_home_parent(
            executable.to_str().unwrap(),
            Duration::from_millis(500),
            root.path(),
        ));
        let leftover = root
            .path()
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("tunel-codex-version-"))
            })
            .unwrap();
        std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_file(leftover.join("left-behind")).unwrap();
    }

    #[test]
    fn private_temp_cleanup_failure_disables_probe() {
        let root = tempfile::tempdir().unwrap();
        let executable = fake_probe(
            root.path(),
            "printf x > \"$TMPDIR/left-behind\"; printf 'codex-cli 0.157.0\\n'; chmod 000 \"$TMPDIR\"",
        );

        assert!(!codex_mcp_supported_with_home_parent(
            executable.to_str().unwrap(),
            Duration::from_millis(500),
            root.path(),
        ));
        let leftover = root
            .path()
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("tunel-codex-version-"))
                    && std::fs::metadata(path)
                        .is_ok_and(|metadata| metadata.permissions().mode() & 0o777 == 0)
            })
            .unwrap();
        std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_file(leftover.join("left-behind")).unwrap();
    }

    #[test]
    fn installed_codex_version_is_accepted_by_production_probe_with_private_home() {
        if std::env::var_os("TUNEL_VERIFY_INSTALLED_CODEX_MCP").is_none() {
            return;
        }
        assert!(codex_mcp_supported("codex"));
    }
}

#[cfg(test)]
mod bridge_result_tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn synthetic_relay_socket_is_unique_bounded_and_below_task_scratch() {
        let first = synthetic_relay_socket_path(
            Path::new("/repo/tmp/t/multi-resident-workspaces/run-a/stack/adapter.sock"),
            "resident-alpha",
        )
        .unwrap();
        let same = synthetic_relay_socket_path(
            Path::new("/repo/tmp/t/multi-resident-workspaces/run-a/stack/adapter.sock"),
            "resident-alpha",
        )
        .unwrap();
        let other_resident = synthetic_relay_socket_path(
            Path::new("/repo/tmp/t/multi-resident-workspaces/run-a/stack/adapter.sock"),
            "resident-beta",
        )
        .unwrap();
        let other_stack = synthetic_relay_socket_path(
            Path::new("/repo/tmp/t/multi-resident-workspaces/run-b/stack/adapter.sock"),
            "resident-alpha",
        )
        .unwrap();

        assert_eq!(first, same);
        assert_ne!(first, other_resident);
        assert_ne!(first, other_stack);
        assert!(first.starts_with("/repo/tmp/t/multi-resident-workspaces"));
        assert!(first.as_os_str().as_encoded_bytes().len() < 108);
    }

    #[test]
    fn synthetic_relay_socket_changes_for_a_new_launch_of_the_same_resident() {
        let adapter = Path::new("/repo/tmp/t/multi-resident-workspaces/run-a/stack/adapter.sock");
        let first = synthetic_relay_socket_path_for_instance(adapter, "resident-alpha", "launch-1")
            .unwrap();
        let second =
            synthetic_relay_socket_path_for_instance(adapter, "resident-alpha", "launch-2")
                .unwrap();

        assert_ne!(first, second);
        assert!(first.starts_with("/repo/tmp/t/multi-resident-workspaces"));
        assert!(second.starts_with("/repo/tmp/t/multi-resident-workspaces"));
        assert!(first.as_os_str().as_encoded_bytes().len() < 108);
        assert!(second.as_os_str().as_encoded_bytes().len() < 108);
    }

    #[test]
    fn synthetic_relay_socket_accepts_gate_roots_and_keeps_paths_bounded() {
        for gate in ["walkthrough-deadbeef", "device-0123abcd"] {
            let adapter = format!("/repo/tmp/t/{gate}/coordinator/stack/adapter.sock");
            let socket =
                synthetic_relay_socket_path_for_instance(Path::new(&adapter), "owner", "test-run")
                    .unwrap();

            assert!(socket.starts_with(format!("/repo/tmp/t/{gate}")));
            assert!(socket.as_os_str().as_encoded_bytes().len() <= UNIX_SOCKET_PATH_MAX);
        }
    }

    #[test]
    fn synthetic_relay_socket_rejects_paths_outside_authorized_scratch() {
        for adapter in [
            Path::new("/run/tunel/adapter.sock"),
            Path::new("/repo/tmp/unrelated/run/adapter.sock"),
            Path::new("/repo/tmp/t/unrelated/run/adapter.sock"),
            Path::new("/repo/tmp/multi-resident-workspaces/run/adapter.sock"),
            Path::new("/repo/tmp/walkthrough-deadbeef/run/adapter.sock"),
            Path::new("/repo/t/multi-resident-workspaces/run/adapter.sock"),
        ] {
            assert!(synthetic_relay_socket_path(adapter, "alpha").is_err());
        }
    }

    #[test]
    fn synchronous_access_outcomes_are_successful_structured_tool_results() {
        for response in [
            McpResponse::AlreadyAuthorized {
                detail: "already writable".into(),
            },
            McpResponse::Refused {
                reason: crate::adapter::RequestAccessRefusalReason::PermanentExclusion,
                detail: "permanently excluded".into(),
            },
        ] {
            let temp = tempfile::tempdir().unwrap();
            let socket = temp.path().join("relay.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let reply_response = response.clone();
            let peer = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: RelayRequest = serde_json::from_str(&line).unwrap();
                serde_json::to_writer(
                    &mut stream,
                    &RelayReply {
                        request_id: request.request_id,
                        response: reply_response,
                    },
                )
                .unwrap();
                stream.write_all(b"\n").unwrap();
            });

            let bridged = bridge_message(
                &json!({
                    "jsonrpc":"2.0",
                    "id":"access-1",
                    "method":"tools/call",
                    "params":{"name":"request_access","arguments":{"path":"/tmp/x","reason":"test"}}
                }),
                &socket,
            )
            .unwrap();
            assert_eq!(bridged["id"], "access-1");
            assert!(bridged["result"].get("isError").is_none());
            let content: Value =
                serde_json::from_str(bridged["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(content, serde_json::to_value(response).unwrap());
            peer.join().unwrap();
        }
    }
}

#[cfg(test)]
mod envelope_tests {
    use super::*;

    /// Refused because of its params, identified by code -32602. An accepted
    /// `tools/list` with no relay behind it is also an error, with another
    /// code.
    fn refused(answer: Option<Value>) -> bool {
        answer.is_some_and(|answer| answer["error"]["code"] == -32602)
    }

    /// Rule: `initialize` carries the root-command guidance. Mutation: drop
    /// the `instructions` key from the result.
    #[test]
    fn initialize_carries_the_root_command_instructions() {
        let answer = handle_json_rpc(&json!({
            "jsonrpc":"2.0","id":0,"method":"initialize",
            "params":{"protocolVersion":"2025-06-18"}
        }))
        .unwrap();
        assert_eq!(answer["result"]["instructions"], ROOT_INSTRUCTIONS);
        assert_eq!(
            ROOT_INSTRUCTIONS,
            "To run one command as root, run `tunel-resident sudo -- <command> [args...]`: the operator approves it on the phone, and stdin is closed, so the command must not wait for input (use `apt-get -y`). The call blocks until the operator answers, so give it your harness's longest tool timeout or run it in the background."
        );
    }

    #[test]
    fn meta_is_accepted_on_initialize_and_the_initialized_notification() {
        let answer = handle_json_rpc(&json!({
            "jsonrpc":"2.0","id":0,"method":"initialize",
            "params":{"protocolVersion":"2025-06-18","_meta":{"progressToken":0}}
        }))
        .unwrap();
        assert!(answer.get("error").is_none(), "{answer}");
        assert_eq!(
            handle_json_rpc(&json!({
                "jsonrpc":"2.0","method":"notifications/initialized",
                "params":{"_meta":{"progressToken":0}}
            })),
            None
        );
    }

    #[test]
    fn meta_loosens_nothing_else_in_the_envelope() {
        let nowhere = Path::new("/nonexistent/relay.sock");
        for params in [
            json!({"cursor":"x"}),
            json!({"_meta":{}, "cursor":"x"}),
            json!({"_meta":"token"}),
            json!([]),
        ] {
            let message = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":params});
            assert!(
                refused(bridge_message(&message, nowhere)),
                "bridge accepted {params}"
            );
            assert!(
                refused(handle_json_rpc(&message)),
                "handler accepted {params}"
            );
        }
        for params in [
            json!({"name":"list_residents","arguments":{},"_meta":{},"task":{}}),
            json!({"name":"list_residents","arguments":{},"_meta":7}),
            json!({"arguments":{},"_meta":{}}),
        ] {
            let answer = bridge_message(
                &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params}),
                nowhere,
            )
            .unwrap();
            assert_eq!(
                answer["error"]["code"], -32602,
                "accepted {params}: {answer}"
            );
        }
        // `_meta` is not a tool argument: the arguments decoder is unchanged.
        let answer = bridge_message(
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"list_residents","arguments":{"_meta":{}}}}),
            nowhere,
        )
        .unwrap();
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
        for params in [
            json!({"protocolVersion":"2025-06-18","_meta":"x"}),
            json!({"protocolVersion":"2025-06-18","_meta":{},"extra":1}),
        ] {
            assert!(refused(handle_json_rpc(
                &json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":params})
            )));
        }
    }
}
