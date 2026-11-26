//! The `tunel-resident sudo -- <argv...>` subcommand asks the root updater to
//! run one command and waits for the phone's answer.
//!
//! The request is one JSON line on the updater's staging socket. The updater
//! treats a hang-up on that connection as the caller withdrawing, so this
//! client never shuts its write half: a half-close would withdraw the request
//! before the operator could answer it. There is no client-side deadline
//! either. The card on the phone expires by itself, and the harness's tool
//! timeout ends this process if it runs out first.

use base64::Engine as _;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

const OLD_UPDATER: &str = "This computer's updater does not take root requests yet.";
const DECLINED: &str = "Declined on the phone.";
const EXPIRED: &str = "No answer from the phone. The operator is away.";
const WITHDRAWN: &str = "The session stopped waiting. Nothing ran.";
const BUSY: &str = "Another root request is waiting on the phone.";
const TIME_LIMIT: &str = "Stopped at the time limit.";
const CUT: &str = "(output cut)";
const NOT_TEXT: &str = "The command must be plain text.";
const STOPPED: &str = "The updater stopped before answering.";

const HELP: &str = "tunel-resident sudo [--] <command> [args...]\n\
Ask the operator's phone to approve running one command as root.\n\
The command runs as root on this computer only after the operator approves it.\n\
The command's stdin is closed, so pass -y or the equivalent to anything that would prompt.\n\
Waiting for the phone can take minutes. Run this with the harness's longest tool timeout or in the background.";

/// Only a debug build may override the socket, through `STAGE_SOCKET`, as
/// `scripts/tunel-stage.sh` does.
pub fn stage_socket() -> std::path::PathBuf {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("STAGE_SOCKET") {
        return path.into();
    }
    tunel_cp::app::supervisor::UPDATER_STAGE_SOCKET.into()
}

/// Runs the subcommand. The slice `args` is everything after the word `sudo`. Returns
/// the exit status for this process.
pub fn run(args: &[OsString]) -> i32 {
    let mut rest = args;
    if rest.first().is_some_and(|a| a == "--help") {
        println!("{HELP}");
        return 0;
    }
    if rest.first().is_some_and(|a| a == "--") {
        rest = &rest[1..];
    }
    let mut argv = Vec::with_capacity(rest.len());
    for arg in rest {
        match arg.to_str() {
            Some(text) => argv.push(text.to_string()),
            None => {
                eprintln!("{NOT_TEXT}");
                return 1;
            }
        }
    }
    let cwd = match std::env::current_dir() {
        Ok(dir) => match folder_text(&dir) {
            Some(text) => text,
            None => {
                eprintln!("{NOT_TEXT}");
                return 1;
            }
        },
        Err(_) => String::new(),
    };
    run_against(
        &stage_socket(),
        &argv,
        &cwd,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

/// Returns the working folder as the text the phone shows and the updater
/// runs the command in. A folder name that is not UTF-8 is refused rather than
/// shown altered, because an approval must name exactly the folder the command
/// runs in.
pub fn folder_text(dir: &std::path::Path) -> Option<String> {
    dir.to_str().map(str::to_string)
}

/// Runs the whole exchange against `socket`, with the output streams injected
/// so tests can capture them.
pub fn run_against(
    socket: &std::path::Path,
    argv: &[String],
    cwd: &str,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(_) => return say(err, OLD_UPDATER),
    };
    let request = serde_json::json!({"verb": "root", "argv": argv, "cwd": cwd});
    let mut line = request.to_string();
    line.push('\n');
    if stream
        .write_all(line.as_bytes())
        .and_then(|_| stream.flush())
        .is_err()
    {
        return say(err, OLD_UPDATER);
    }
    // The write half stays open until this function returns, because the
    // updater reads a half-close as a withdrawal.
    let mut answer = String::new();
    match BufReader::new(&stream).read_line(&mut answer) {
        Ok(n) if n > 0 => {}
        // The request was written and the connection ended with no answer
        // line. An updater without the root verb still sends a line (an error
        // with no outcome), so an empty read means the updater stopped.
        _ => return say(err, STOPPED),
    }
    report(&answer, out, err)
}

fn say(err: &mut impl Write, sentence: &str) -> i32 {
    let _ = writeln!(err, "{sentence}");
    1
}

fn report(answer: &str, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(answer.trim()) else {
        return say(err, OLD_UPDATER);
    };
    // An updater without the root verb answers with an error line that has
    // no outcome.
    let Some(outcome) = value.get("outcome").and_then(|o| o.as_str()) else {
        return say(err, OLD_UPDATER);
    };
    let error = value.get("error").and_then(|e| e.as_str());
    match outcome {
        "ran" => {
            let b64 = base64::engine::general_purpose::STANDARD;
            let decode = |key: &str| {
                value
                    .get(key)
                    .and_then(|v| v.as_str())
                    .and_then(|s| b64.decode(s).ok())
                    .unwrap_or_default()
            };
            let _ = out.write_all(&decode("stdout_b64"));
            let _ = out.flush();
            let _ = err.write_all(&decode("stderr_b64"));
            if value.get("timed_out").and_then(|v| v.as_bool()) == Some(true) {
                let _ = writeln!(err, "{TIME_LIMIT}");
            }
            if value.get("truncated").and_then(|v| v.as_bool()) == Some(true) {
                let _ = writeln!(err, "{CUT}");
            }
            let _ = err.flush();
            value
                .get("exit_code")
                .and_then(|c| c.as_i64())
                .map_or(1, |c| c as i32)
        }
        "declined" => say(err, DECLINED),
        "expired" => say(err, EXPIRED),
        "withdrawn" => say(err, WITHDRAWN),
        "busy" => say(err, error.unwrap_or(BUSY)),
        "refused" => say(err, error.unwrap_or(OLD_UPDATER)),
        _ => say(err, OLD_UPDATER),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::testing::{wait, window, WAIT};
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;
    use std::thread;

    /// The two answers of an updater without the root verb, copied from its
    /// header reader: an unknown field, and a line over the header size limit.
    const OLD_UNKNOWN_FIELD: &str = r#"{"ok":false,"error":"header line is not valid JSON: unknown field `argv`, expected one of `verb`, `provenance` at line 1 column 30"}"#;
    const OLD_TOO_LONG: &str = r#"{"ok":false,"error":"header line exceeds 256 bytes"}"#;

    /// A fake stage.sock that records the request line and answers `reply`
    /// after the check `during` has run against the still-open connection.
    fn serve(
        dir: &std::path::Path,
        reply: String,
        during: impl FnOnce(&mut UnixStream) + Send + 'static,
    ) -> (std::path::PathBuf, mpsc::Receiver<String>) {
        let path = dir.join("stage.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            tx.send(line).unwrap();
            during(&mut conn);
            conn.write_all(reply.as_bytes()).unwrap();
            conn.write_all(b"\n").unwrap();
        });
        (path, rx)
    }

    struct Ran {
        code: i32,
        out: Vec<u8>,
        err: String,
        request: serde_json::Value,
    }

    fn ask(reply: &str, argv: &[&str]) -> Ran {
        let dir = tempfile::tempdir().unwrap();
        let (path, rx) = serve(dir.path(), reply.to_string(), |_| {});
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_against(&path, &argv, "/work", &mut out, &mut err);
        let request = wait("the request line", || Ok(rx.try_recv().ok()));
        Ran {
            code,
            out,
            err: String::from_utf8(err).unwrap(),
            request: serde_json::from_str(&request).unwrap(),
        }
    }

    fn b64(text: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    #[test]
    fn a_ran_answer_prints_both_streams_and_exits_with_its_status() {
        let reply = format!(
            r#"{{"ok":true,"outcome":"ran","exit_code":3,"stdout_b64":"{}","stderr_b64":"{}","truncated":false,"timed_out":false}}"#,
            b64("hello\n"),
            b64("warn\n")
        );
        let ran = ask(&reply, &["ls", "-l"]);
        assert_eq!(ran.code, 3);
        assert_eq!(ran.out, b"hello\n");
        assert_eq!(ran.err, "warn\n");
        assert_eq!(ran.request["verb"], "root");
        assert_eq!(ran.request["cwd"], "/work");
    }

    #[test]
    fn a_ran_answer_without_an_exit_code_exits_one_and_notes_cuts_and_limits() {
        let reply = format!(
            r#"{{"ok":true,"outcome":"ran","stdout_b64":"{}","stderr_b64":"","truncated":true,"timed_out":true}}"#,
            b64("x")
        );
        let ran = ask(&reply, &["sleep", "9"]);
        assert_eq!(ran.code, 1);
        assert_eq!(ran.err, "Stopped at the time limit.\n(output cut)\n");
    }

    #[test]
    fn each_outcome_word_prints_its_sentence_and_exits_one() {
        for (reply, sentence) in [
            (
                r#"{"ok":false,"outcome":"declined"}"#,
                "Declined on the phone.",
            ),
            (
                r#"{"ok":false,"outcome":"expired"}"#,
                "No answer from the phone. The operator is away.",
            ),
            (
                r#"{"ok":false,"outcome":"withdrawn"}"#,
                "The session stopped waiting. Nothing ran.",
            ),
            (
                r#"{"ok":false,"outcome":"busy","error":"Another root request is waiting on the phone."}"#,
                "Another root request is waiting on the phone.",
            ),
            (
                r#"{"ok":false,"outcome":"refused","error":"Only a resident session can ask for root."}"#,
                "Only a resident session can ask for root.",
            ),
            (
                r#"{"ok":false,"outcome":"refused","error":"The command or its folder is missing."}"#,
                "The command or its folder is missing.",
            ),
        ] {
            let ran = ask(reply, &["id"]);
            assert_eq!(ran.code, 1, "{reply}");
            assert_eq!(ran.err, format!("{sentence}\n"), "{reply}");
            assert!(ran.out.is_empty());
        }
    }

    #[test]
    fn both_lines_the_released_updater_answers_read_as_no_root_support() {
        for reply in [OLD_UNKNOWN_FIELD, OLD_TOO_LONG] {
            let ran = ask(reply, &["id"]);
            assert_eq!(ran.code, 1);
            assert_eq!(
                ran.err,
                "This computer's updater does not take root requests yet.\n"
            );
        }
    }

    /// Rule: a connection that ends after the request was written, with no
    /// answer line, reads as the updater having stopped, not as an older
    /// updater.
    ///
    /// Mutation: answer `OLD_UPDATER` on an empty read. Run: the sentence
    /// assertion fails.
    #[test]
    fn an_updater_that_closes_without_answering_reads_as_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stage.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            drop(conn);
        });
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_against(&path, &["id".into()], "/", &mut out, &mut err);
        server.join().unwrap();
        assert_eq!(code, 1);
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "The updater stopped before answering.\n"
        );
    }

    /// Rule: a folder whose name is not UTF-8 is refused, never shown in an
    /// altered form.
    ///
    /// Mutation: use `to_string_lossy`. Run: a replacement character comes
    /// back and the `None` assertion fails.
    #[test]
    fn a_folder_that_is_not_text_is_refused() {
        use std::os::unix::ffi::OsStrExt as _;
        let odd = std::path::Path::new(std::ffi::OsStr::from_bytes(b"/srv/a\xffb"));
        assert_eq!(folder_text(odd), None);
        assert_eq!(
            folder_text(std::path::Path::new("/srv/héllo")).as_deref(),
            Some("/srv/héllo")
        );
    }

    #[test]
    fn a_rate_limited_answer_prints_the_updaters_sentence() {
        let ran = ask(
            r#"{"ok":false,"outcome":"busy","error":"Too many root requests. Wait a moment and try again."}"#,
            &["id"],
        );
        assert_eq!(ran.code, 1);
        assert_eq!(
            ran.err,
            "Too many root requests. Wait a moment and try again.\n"
        );
    }

    #[test]
    fn no_socket_reads_as_no_root_support() {
        let dir = tempfile::tempdir().unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_against(
            &dir.path().join("none.sock"),
            &["id".into()],
            "/",
            &mut out,
            &mut err,
        );
        assert_eq!(code, 1);
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "This computer's updater does not take root requests yet.\n"
        );
    }

    #[test]
    fn argv_travels_intact() {
        let odd = ["sh", "-c", "echo \"a b\" 'c' $HOME `x`", "", "héllo ✓"];
        let ran = ask(r#"{"ok":false,"outcome":"declined"}"#, &odd);
        let sent: Vec<&str> = ran.request["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(sent, odd);
    }

    #[test]
    fn the_write_half_is_still_open_while_the_answer_is_awaited() {
        let dir = tempfile::tempdir().unwrap();
        let (seen_tx, seen_rx) = mpsc::channel();
        let (path, _rx) = serve(
            dir.path(),
            r#"{"ok":false,"outcome":"declined"}"#.into(),
            move |conn| {
                window(
                    WAIT / 20,
                    "a half-close, if the client made one, arrives now",
                );
                conn.set_nonblocking(true).unwrap();
                let mut byte = [0u8; 1];
                let verdict = match conn.read(&mut byte) {
                    Ok(0) => "eof",
                    Ok(_) => "data",
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => "open",
                    Err(_) => "error",
                };
                conn.set_nonblocking(false).unwrap();
                seen_tx.send(verdict).unwrap();
            },
        );
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run_against(&path, &["id".into()], "/", &mut out, &mut err);
        assert_eq!(seen_rx.recv().unwrap(), "open");
    }
}
