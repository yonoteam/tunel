use crate::daemon::launch_refusal::{FAILED, SANDBOX};
use crate::daemon::StopMode;
use crate::launcher::Liveness;
use crate::lifecycle::Event;

pub(super) struct StopPlan<'a> {
    pub(super) declare: Option<Event>,
    /// Only a confirmed Stopped outcome may use this session.
    pub(super) relaunch: Option<&'a str>,
}

pub(super) fn stop_plan(
    mode: StopMode,
    supplied: Option<Event>,
    session: Option<&str>,
) -> StopPlan<'_> {
    let relaunch = match mode {
        StopMode::Stop => None,
        StopMode::Interrupt => session,
    };
    // Without a session, a relaunch would start unrelated work.
    let declare = supplied.or_else(|| relaunch.map(|_| Event::RestartDeclared));
    StopPlan { declare, relaunch }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Recovery {
    Restore(&'static str),
    Deadline(Liveness),
}

pub(super) fn pick_up_failure(sandbox: bool, observed: Liveness) -> (&'static str, Recovery) {
    let (word, reason) = if sandbox {
        ("sandbox-unavailable", SANDBOX)
    } else {
        ("failed", FAILED)
    };
    let recovery = match observed {
        Liveness::Gone => Recovery::Restore(reason),
        Liveness::Alive | Liveness::Unknown(_) => Recovery::Deadline(observed),
    };
    (word, recovery)
}

#[test]
fn stop_plan_preserves_handoff_and_requires_a_session_for_restart() {
    let session = Some("session");
    for (mode, id, declaration, relaunch) in [
        (StopMode::Stop, None, None, None),
        (StopMode::Stop, session, None, None),
        (StopMode::Interrupt, None, None, None),
        (
            StopMode::Interrupt,
            session,
            Some(Event::RestartDeclared),
            session,
        ),
    ] {
        let plan = stop_plan(mode, None, id);
        assert_eq!(plan.declare, declaration, "{mode:?} {id:?}");
        assert_eq!(plan.relaunch, relaunch, "{mode:?} {id:?}");
        let handoff = stop_plan(mode, Some(Event::HandoffDeclared), id);
        assert_eq!(handoff.declare, Some(Event::HandoffDeclared));
        assert_eq!(handoff.relaunch, relaunch, "{mode:?} {id:?}");
    }
}

#[test]
fn pick_up_failure_preserves_the_observation_and_acknowledgement() {
    let unknown = Liveness::Unknown("probe refused".into());
    for (sandbox, observed, word, recovery) in [
        (false, Liveness::Gone, "failed", Recovery::Restore(FAILED)),
        (
            true,
            Liveness::Gone,
            "sandbox-unavailable",
            Recovery::Restore(SANDBOX),
        ),
        (
            false,
            Liveness::Alive,
            "failed",
            Recovery::Deadline(Liveness::Alive),
        ),
        (
            true,
            Liveness::Alive,
            "sandbox-unavailable",
            Recovery::Deadline(Liveness::Alive),
        ),
        (
            false,
            unknown.clone(),
            "failed",
            Recovery::Deadline(unknown.clone()),
        ),
        (
            true,
            unknown.clone(),
            "sandbox-unavailable",
            Recovery::Deadline(unknown),
        ),
    ] {
        assert_eq!(pick_up_failure(sandbox, observed), (word, recovery));
    }
}
