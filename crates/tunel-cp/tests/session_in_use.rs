//! Prevent a second transcript writer without treating unrelated processes
//! mentioning a session id as holders. Processes whose command lines omit
//! the session id may evade the id-based check.

#[path = "support/group.rs"]
mod owned_group;
use owned_group::Group;
use std::path::{Path, PathBuf};
use std::process::Child;
use tunel_cp::daemon::{session_in_use, HolderRule};

/// Wait until `/proc` shows the requested argv suffix after exec, rather
/// than the forked test binary's command line.
#[track_caller]
fn exec_shown(child: &Child, tail: &[&str]) {
    let path = format!("/proc/{}/cmdline", child.id());
    let shown: String = tail.iter().map(|a| format!("\0{a}")).collect::<String>() + "\0";
    proto::testing::wait(&format!("{tail:?} to show in {path}"), || {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id()))
            .map_err(|error| error.to_string())?;
        if stat
            .rsplit_once(')')
            .is_some_and(|(_, tail)| tail.trim_start().starts_with('Z'))
        {
            return Err("the holder exited before its expected command line".into());
        }
        let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        Ok(raw.ends_with(&shown).then_some(()))
    })
}

fn fake_harness() -> PathBuf {
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh").into()
}

/// A grep, editor or log reader can mention a session id without owning
/// its transcript. Such mentions must not block pick-up.
#[test]
fn a_process_that_merely_mentions_the_session_is_not_holding_it() {
    let session_id = "mentions-only-9c41-not-a-harness";
    let mentioner = Group::spawn(
        std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5 & wait")
            .arg("mentioner")
            .arg(session_id),
    );
    exec_shown(&mentioner, &[session_id]);

    let held = session_in_use(session_id, &fake_harness(), HolderRule::IdNamed);

    drop(mentioner);
    assert!(
        !held,
        "a process that only names the session was read as holding it"
    );
}

#[test]
fn the_harness_resumed_onto_a_session_is_holding_it() {
    let session_id = "harness-holds-4b7e-this-session";
    let harness = fake_harness();
    let held_by = Group::spawn(
        std::process::Command::new(&harness)
            .arg("--resume")
            .arg(session_id)
            .arg("--hold-open"),
    );
    // The fixture's `env` execs its interpreter in a second exec. Argv
    // alone is insufficient readiness, so wait for the holder scan to match.
    let held = proto::testing::try_wait("the scan to see the harness holding it", || {
        Ok(session_in_use(session_id, &harness, HolderRule::IdNamed).then_some(()))
    })
    .is_ok();

    drop(held_by);
    assert!(held, "the harness holding the session was not detected");
}

/// Substring matching would let one session's terminal block pick-up
/// of another session with a shorter id.
#[test]
fn a_session_whose_id_is_a_prefix_of_another_is_not_confused_with_it() {
    let held_id = "prefix-8ad2-long-form-of-the-id";
    let asked_id = "prefix-8ad2";
    let harness = fake_harness();
    let holder = Group::spawn(
        std::process::Command::new(&harness)
            .arg("--resume")
            .arg(held_id)
            .arg("--hold-open"),
    );
    // First establish the full id as held so the prefix assertion cannot
    // pass merely because the harness has not finished starting.
    proto::testing::wait("the scan to see the harness holding its own id", || {
        Ok(session_in_use(held_id, &harness, HolderRule::IdNamed).then_some(()))
    });

    let held = session_in_use(asked_id, &harness, HolderRule::IdNamed);

    drop(holder);
    assert!(
        !held,
        "a longer id was matched as though it were the one asked about"
    );
}

#[test]
fn a_session_no_process_names_is_free() {
    assert!(!session_in_use(
        "free-session-0e13-nobody-has-this",
        &fake_harness(),
        HolderRule::IdNamed
    ));
}

/// Matching arbitrary binaries would let unrelated tools block pick-up.
#[test]
fn a_different_binary_resumed_onto_the_session_is_not_the_harness() {
    let session_id = "other-binary-71fc-holds-this";
    let other = Group::spawn(
        std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 5 & wait")
            .arg("sh")
            .arg("--resume")
            .arg(session_id),
    );
    exec_shown(&other, &[session_id]);

    let held = session_in_use(
        session_id,
        Path::new("/usr/bin/claude"),
        HolderRule::IdNamed,
    );

    drop(other);
    assert!(!held, "an unrelated binary was read as the harness");
}

// Codex picker resumes and `codex resume --last` omit the thread id from
// argv. Only forget uses `IdNamedOrUntargetedResume`, which treats these
// processes in the resident's directory as possible holders to prevent
// irreversible deletion. Pick-up retains the narrower `IdNamed` rule.

/// The scan reads only the binary's filename, so no Codex installation
/// is required by this fixture.
fn codex_harness() -> PathBuf {
    PathBuf::from("/usr/local/bin/codex")
}

/// The helper uses the 8-4-4-4-12 thread-id shape measured on 24 August 2026.
/// The scan reads all of `/proc`, so distinct tags isolate tests and the pid
/// isolates this run from other processes using the fixture.
fn thread_id(tag: &str) -> String {
    assert_eq!(tag.len(), 4, "a UUID's second group is four hex digits");
    format!("01a030e8-{tag}-7932-93a2-{:012x}", std::process::id())
}

/// Run a script named after the subcommand so argv contains `resume` or
/// `app-server` where Codex places it. Set `arg0` to the harness name without
/// adding `-c` or script text that could alter the scan's result.
fn spawn_command(dir: &Path, arg0: &str, verb: &str, args: &[&str]) -> Group {
    use std::os::unix::process::CommandExt as _;
    std::fs::write(dir.join(verb), "sleep 30\n").expect("write the stand-in subcommand");
    let child = Group::spawn(
        std::process::Command::new("sh")
            .arg0(arg0)
            .arg(verb)
            .args(args)
            .current_dir(dir),
    );
    let shown: Vec<&str> = std::iter::once(verb).chain(args.iter().copied()).collect();
    exec_shown(&child, &shown);
    child
}

fn reap(child: Group) {
    drop(child);
}

/// Tunel starts `codex app-server` in the resident's directory and resumes
/// threads by RPC. Treating every Codex process there as a keyboard holder
/// would incorrectly block pick-up and forget of Tunel's own residents.
#[test]
fn the_tunnels_own_codex_resident_is_not_a_holder() {
    let session_id = thread_id("0aa0");
    let dir = tempfile::tempdir().unwrap();
    let resident = spawn_command(dir.path(), "codex", "app-server", &[]);

    let held = session_in_use(
        &session_id,
        &codex_harness(),
        HolderRule::IdNamedOrUntargetedResume {
            harness: proto::harness::Harness::Codex,
            dir: dir.path(),
        },
    );

    reap(resident);
    assert!(
        !held,
        "the control plane's own `codex app-server` was read as a second writer; \
         every Codex pick-up and every Codex forget would be refused"
    );
}

#[test]
fn a_codex_resume_with_last_holds_the_session_under_the_forget_rule() {
    let session_id = thread_id("0bb0");
    let dir = tempfile::tempdir().unwrap();
    let keyboard = spawn_command(dir.path(), "codex", "resume", &["--last"]);

    let under_forget = session_in_use(
        &session_id,
        &codex_harness(),
        HolderRule::IdNamedOrUntargetedResume {
            harness: proto::harness::Harness::Codex,
            dir: dir.path(),
        },
    );
    let under_pickup = session_in_use(&session_id, &codex_harness(), HolderRule::IdNamed);

    reap(keyboard);
    assert!(
        under_forget,
        "`codex resume --last` in the resident's own directory was not read as a holder, \
         so an irreversible deletion would have gone ahead"
    );
    assert!(
        !under_pickup,
        "the pick-up rule inherited the wider clause; a pick-up would be refused for a \
         `codex resume` that may be holding nothing at all"
    );
}

#[test]
fn a_bare_codex_resume_holds_the_session_under_the_forget_rule() {
    let session_id = thread_id("0cc0");
    let dir = tempfile::tempdir().unwrap();
    let picker = spawn_command(dir.path(), "codex", "resume", &[]);

    let under_forget = session_in_use(
        &session_id,
        &codex_harness(),
        HolderRule::IdNamedOrUntargetedResume {
            harness: proto::harness::Harness::Codex,
            dir: dir.path(),
        },
    );
    let under_pickup = session_in_use(&session_id, &codex_harness(), HolderRule::IdNamed);

    reap(picker);
    assert!(
        under_forget,
        "`codex resume` with its picker open in the resident's own directory was not read \
         as a holder"
    );
    assert!(!under_pickup, "the pick-up rule inherited the wider clause");
}

/// An explicitly named different thread must not block forget of this one.
#[test]
fn a_codex_resume_on_a_different_thread_is_not_a_holder() {
    let session_id = thread_id("0dd0");
    let another_thread_id = thread_id("0dd1");
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = spawn_command(dir.path(), "codex", "resume", &[&another_thread_id]);

    let held = session_in_use(
        &session_id,
        &codex_harness(),
        HolderRule::IdNamedOrUntargetedResume {
            harness: proto::harness::Harness::Codex,
            dir: dir.path(),
        },
    );

    reap(elsewhere);
    assert!(
        !held,
        "a resume that named another thread was read as holding this session"
    );
}

/// An untargeted resume in an unrelated directory must not block this
/// resident's forget.
#[test]
fn a_codex_resume_in_another_directory_is_not_a_holder() {
    let session_id = thread_id("0ee0");
    let resident_dir = tempfile::tempdir().unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    let elsewhere = spawn_command(other_dir.path(), "codex", "resume", &["--last"]);

    let held = session_in_use(
        &session_id,
        &codex_harness(),
        HolderRule::IdNamedOrUntargetedResume {
            harness: proto::harness::Harness::Codex,
            dir: resident_dir.path(),
        },
    );

    reap(elsewhere);
    assert!(
        !held,
        "a Codex session in an unrelated directory was read as holding this one"
    );
}

/// The untargeted-resume grammar applies only to Codex. Claude's explicit
/// `--resume <id>` is covered by `IdNamed`, and another tool's `resume`
/// argument must not count as a Codex holder.
#[test]
fn the_untargeted_resume_clause_does_not_apply_to_claude() {
    let session_id = thread_id("0ff0");
    let dir = tempfile::tempdir().unwrap();
    let claude = spawn_command(dir.path(), "fake-claude.sh", "resume", &["--last"]);

    let under_claudes_own_rule = session_in_use(
        &session_id,
        &fake_harness(),
        HolderRule::IdNamedOrUntargetedResume {
            harness: proto::harness::Harness::ClaudeCode,
            dir: dir.path(),
        },
    );
    let under_the_codex_rule = session_in_use(
        &session_id,
        &codex_harness(),
        HolderRule::IdNamedOrUntargetedResume {
            harness: proto::harness::Harness::Codex,
            dir: dir.path(),
        },
    );

    reap(claude);
    assert!(
        !under_claudes_own_rule,
        "the untargeted-resume clause was applied to a Claude resident, whose keyboard \
         holder always names the session id"
    );
    assert!(
        !under_the_codex_rule,
        "a binary that is not the configured harness was read as the harness"
    );
}

/// A UUID argument disables the untargeted-resume clause but must still
/// match the named-id clause under both holder rules.
#[test]
fn a_codex_resume_that_names_this_session_is_a_holder_under_either_rule() {
    let session_id = thread_id("0ab0");
    let dir = tempfile::tempdir().unwrap();
    let keyboard = spawn_command(dir.path(), "codex", "resume", &[&session_id]);

    let under_forget = session_in_use(
        &session_id,
        &codex_harness(),
        HolderRule::IdNamedOrUntargetedResume {
            harness: proto::harness::Harness::Codex,
            dir: dir.path(),
        },
    );
    let under_pickup = session_in_use(&session_id, &codex_harness(), HolderRule::IdNamed);

    reap(keyboard);
    assert!(under_forget, "a named thread id stopped being a holder");
    assert!(
        under_pickup,
        "the pick-up rule stopped seeing a thread id typed out in full"
    );
}

#[test]
fn owned_holder_group_is_reaped_when_an_assertion_panics() {
    let group = Group::spawn(std::process::Command::new(fake_harness()).arg("--hold-open"));
    let leader = group.id();
    let child = proto::testing::wait_past(
        proto::testing::PROCESS_START,
        "the holder's sleeping child",
        || {
            let children =
                std::fs::read_to_string(format!("/proc/{leader}/task/{leader}/children"))
                    .map_err(|error| error.to_string())?;
            Ok(children.split_whitespace().find_map(|pid| {
                (std::fs::read_to_string(format!("/proc/{pid}/comm"))
                    .ok()?
                    .trim()
                    == "sleep")
                    .then(|| pid.parse::<u32>().unwrap())
            }))
        },
    );
    let failed = std::panic::catch_unwind(move || {
        let _owned = group;
        panic!("exercise fixture cleanup on assertion failure");
    });
    assert!(failed.is_err());
    assert!(
        !std::path::Path::new(&format!("/proc/{leader}")).exists(),
        "leader was not reaped"
    );
    proto::testing::wait("the owned descendant to stop", || {
        let stat = std::fs::read_to_string(format!("/proc/{child}/stat")).unwrap_or_default();
        let state = stat
            .rsplit_once(')')
            .map(|(_, tail)| tail.trim_start().chars().next());
        Ok((stat.is_empty() || state == Some(Some('Z'))).then_some(()))
    });
}
