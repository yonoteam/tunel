use super::*;

/// A harness message corrects ordinary down records, but cannot settle a
/// reconfiguration whose old and replacement generations are unresolved.
#[test]
fn a_harness_message_corrects_every_down_state() {
    for s in ResidentState::ALL {
        let expected = match s {
            ResidentState::Running | ResidentState::HandingOff | ResidentState::Reconfiguring => {
                None
            }
            _ => Some(ResidentState::Running),
        };
        assert_eq!(to(next(s, &Event::HarnessSpoke)), expected, "{s:?}");
    }
}

/// A probe that could not read the unit must move no record: a transient
/// `systemctl` failure is not evidence about a resident.
#[test]
fn an_unreadable_sweep_moves_no_record() {
    for s in ResidentState::ALL {
        assert_eq!(
            to(next(
                s,
                &Event::Swept {
                    liveness: Liveness::Unknown("unreadable".into())
                }
            )),
            None,
            "{s:?}"
        );
    }
}

// The tables below assert `next` cells by full `Step` value (target state and
// reason together), so a table edit that changes a cell's outcome or its
// reason fails here. They list by hand the six states other than
// `Reconfiguring`, whose cells `reconfiguring.rs` asserts. The two property
// tests above iterate `ResidentState::ALL` and so detect a new state.

#[test]
fn next_on_harness_spoke_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::To(S::Running, None)),
        (S::Running, Step::Stay),
        // The state `HandingOff` is a declared kill in flight, and a harness message
        // in that window comes from the process about to be killed. Staying
        // cannot leave a record stuck, because every exit from `HandingOff`
        // has its own event: a confirmed kill, a failed one, or a sweep.
        // The other down states move to `Running` deliberately: a
        // connection refused before its model could be verified writes
        // `Stopped` with no kill at all, and the shim's reconnect is the
        // only way back.
        (S::HandingOff, Step::Stay),
        (S::HandedOff, Step::To(S::Running, None)),
        (S::Stopped, Step::To(S::Running, None)),
        (S::Unreachable, Step::To(S::Running, None)),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::HarnessSpoke), expected, "{from:?}");
    }
}

#[test]
fn next_on_launched_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::Stay),
        // A launch is raised only for a record the verdict permitted, and
        // must not restart a record that is already running.
        (S::Running, Step::Stay),
        (S::HandingOff, Step::Stay),
        (S::HandedOff, Step::To(S::Starting, None)),
        (S::Stopped, Step::To(S::Starting, None)),
        (S::Unreachable, Step::Stay),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::Launched), expected, "{from:?}");
    }
}

/// The `HandoffDeclared` event is the only one that produces `HandingOff`. Every
/// other test that involves `HandingOff` starts from it rather than reaching
/// it through this event.
#[test]
fn next_on_handoff_declared_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::To(S::HandingOff, None)),
        (S::Running, Step::To(S::HandingOff, None)),
        (S::HandingOff, Step::Stay),
        (S::HandedOff, Step::Stay),
        (S::Stopped, Step::Stay),
        (S::Unreachable, Step::Stay),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::HandoffDeclared), expected, "{from:?}");
    }
}

#[test]
fn next_on_restart_declared_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::Stay),
        // An interrupt declares its relaunch so a concurrent shim close
        // cannot overwrite the intent with an exit.
        (S::Running, Step::To(S::Starting, None)),
        (S::HandingOff, Step::Stay),
        (S::HandedOff, Step::Stay),
        (S::Stopped, Step::Stay),
        (S::Unreachable, Step::Stay),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::RestartDeclared), expected, "{from:?}");
    }
}

#[test]
fn next_on_kill_confirmed_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::To(S::Stopped, None)),
        (S::Running, Step::To(S::Stopped, None)),
        // A handoff completes only on a confirmed kill.
        (S::HandingOff, Step::To(S::HandedOff, None)),
        // A stop from the phone is how a handed-off record reaches `Stopped`.
        (S::HandedOff, Step::To(S::Stopped, None)),
        (S::Stopped, Step::Stay),
        (S::Unreachable, Step::To(S::Stopped, None)),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::KillConfirmed), expected, "{from:?}");
    }
}

/// A resident stopped at one of its ceilings, and the one sentence the
/// operator receives for it.
///
/// From `Stopped` the state does not change, because the record is already
/// the destination, but the record receives the sentence, because the
/// ordinary path reaches `Stopped` with no reason. The two handoff states
/// stay because a session a terminal is taking over was not ended
/// by the ceiling.
#[test]
fn next_on_killed_at_limit_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::To(S::Stopped, Some(REASON_MEMORY_LIMIT))),
        (S::Running, Step::To(S::Stopped, Some(REASON_MEMORY_LIMIT))),
        (S::HandingOff, Step::Stay),
        (S::HandedOff, Step::Stay),
        (S::Stopped, Step::Explain(REASON_MEMORY_LIMIT)),
        (
            S::Unreachable,
            Step::To(S::Stopped, Some(REASON_MEMORY_LIMIT)),
        ),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::KilledAtLimit), expected, "{from:?}");
    }
}

/// The captions the operator approved word for word, read from the
/// transitions that write them rather than from the constants alone.
#[test]
fn the_approved_captions_ride_the_transitions_that_write_them() {
    let unknown = || Liveness::Unknown("systemctl said nothing".into());
    let caption = |from: S, event: E| match next(from, &event) {
        Step::To(_, Some(reason)) => reason,
        other => panic!("{from:?} + {event:?} wrote no caption: {other:?}"),
    };
    assert_eq!(
        caption(
            S::Running,
            E::ShimLost {
                liveness: unknown()
            }
        ),
        "Lost contact — may still be running"
    );
    assert_eq!(
        caption(
            S::Stopped,
            E::Swept {
                liveness: Liveness::Alive
            }
        ),
        "Still running"
    );
    assert_eq!(
        caption(
            S::HandingOff,
            E::Swept {
                liveness: Liveness::Gone
            }
        ),
        "Handoff unconfirmed — stopped"
    );
    assert_eq!(
        caption(
            S::Starting,
            E::StartupDeadlinePassed {
                liveness: unknown()
            }
        ),
        "Never started"
    );
}

/// The sentence is asserted on the transition that writes it as well as on
/// the constant. It is all the operator is told about a resident stopped at
/// its ceiling, and it reaches the activity map and the trace unchanged.
#[test]
fn a_ceiling_kill_says_so_in_the_operators_own_words() {
    assert_eq!(REASON_MEMORY_LIMIT, "stopped at a memory limit");
    let Step::To(_, Some(reason)) = next(S::Running, &E::KilledAtLimit) else {
        panic!("a ceiling kill moved nothing");
    };
    assert_eq!(reason, "stopped at a memory limit");
}

/// The sequence observed on a live resident, as two transitions rather than
/// one.
///
/// A ceiling kill empties the cgroup the shim runs in, so the connection
/// closes and the launcher already reports the unit gone. That reaches
/// `Stopped` with no reason, at the moment of the kill and long before any
/// sweep runs. If the sweep's later `KilledAtLimit` then answers `Stay`, the
/// row says a session stopped and never says why, as observed on
/// 7 September 2026.
///
/// It calls `next` twice in order, because each step alone looks correct:
/// the first is what a clean stop does, and the second is wrong only in the
/// state the first leaves.
#[test]
fn a_ceiling_kill_that_closed_the_connection_first_still_explains_itself() {
    let first = next(
        S::Running,
        &E::ShimLost {
            liveness: Liveness::Gone,
        },
    );
    assert_eq!(
        first,
        Step::To(S::Stopped, None),
        "the connection closing is what reaches Stopped, and it knows no reason"
    );

    assert_eq!(
        next(S::Stopped, &E::KilledAtLimit),
        Step::Explain(REASON_MEMORY_LIMIT),
        "a resident stopped at its wall was left with no account of it"
    );
}

#[test]
fn next_on_kill_failed_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::Stay),
        (S::Running, Step::Stay),
        (
            S::HandingOff,
            Step::To(S::Running, Some(REASON_KILL_FAILED)),
        ),
        (S::HandedOff, Step::Stay),
        (S::Stopped, Step::Stay),
        (S::Unreachable, Step::Stay),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::KillFailed), expected, "{from:?}");
    }
}

/// The three `Stay`s on live states are guards. Generalising them to "any
/// live state moves to `Stopped`" would let a predecessor's exit mark a
/// replacement launch, or either handoff state, stopped.
#[test]
fn next_on_harness_exited_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::Stay),
        (S::Running, Step::To(S::Stopped, None)),
        (S::HandingOff, Step::Stay),
        (S::HandedOff, Step::Stay),
        // A second exit notice for a record already `Stopped` writes
        // nothing. That also prevents a second mark for one ending, since
        // the handler publishes only what the transition wrote and has no
        // guard of its own.
        (S::Stopped, Step::Stay),
        (S::Unreachable, Step::To(S::Stopped, None)),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::HarnessExited), expected, "{from:?}");
    }
}

/// The reason is asserted by value, not only by presence: it is the only
/// account the operator receives of a refused connection, and no other
/// reason states it.
#[test]
fn next_on_connection_refused_is_exact_for_every_state() {
    let cases = [
        (
            S::Starting,
            Step::To(S::Stopped, Some(REASON_CONNECTION_REFUSED)),
        ),
        (S::Running, Step::Stay),
        (S::HandingOff, Step::Stay),
        (S::HandedOff, Step::Stay),
        (S::Stopped, Step::Stay),
        (S::Unreachable, Step::Stay),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::ConnectionRefused), expected, "{from:?}");
    }
}

#[test]
fn next_on_shim_lost_is_exact_for_every_state_and_liveness() {
    let unknown = || Liveness::Unknown("systemctl said nothing".into());
    let cases = [
        (S::Starting, Liveness::Alive, Step::Stay),
        (S::Starting, Liveness::Gone, Step::Stay),
        (S::Starting, unknown(), Step::Stay),
        // A lost shim whose unit cannot be confirmed dead is `Unreachable`,
        // never `Stopped`, because `Stopped` authorizes resume and removal
        // on a resident that may still be writing. A unit probed alive is a
        // third case: it may reconnect, and marking it unreachable would
        // make the next sweep move it straight back to `Running`.
        (S::Running, Liveness::Alive, Step::Stay),
        (S::Running, Liveness::Gone, Step::To(S::Stopped, None)),
        (
            S::Running,
            unknown(),
            Step::To(S::Unreachable, Some(REASON_UNREACHABLE)),
        ),
        (S::HandingOff, Liveness::Alive, Step::Stay),
        (S::HandingOff, Liveness::Gone, Step::Stay),
        (S::HandingOff, unknown(), Step::Stay),
        (S::HandedOff, Liveness::Alive, Step::Stay),
        (S::HandedOff, Liveness::Gone, Step::Stay),
        (S::HandedOff, unknown(), Step::Stay),
        (S::Stopped, Liveness::Alive, Step::Stay),
        (S::Stopped, Liveness::Gone, Step::Stay),
        (S::Stopped, unknown(), Step::Stay),
        (S::Unreachable, Liveness::Alive, Step::Stay),
        (S::Unreachable, Liveness::Gone, Step::Stay),
        (S::Unreachable, unknown(), Step::Stay),
    ];
    for (from, liveness, expected) in cases {
        let ev = E::ShimLost {
            liveness: liveness.clone(),
        };
        assert_eq!(next(from, &ev), expected, "{from:?} + {liveness:?}");
    }
}

#[test]
fn next_on_startup_deadline_passed_is_exact_for_every_state_and_liveness() {
    let unknown = || Liveness::Unknown("systemctl said nothing".into());
    let cases = [
        // At the startup deadline, an unreadable probe must not be treated
        // as a stop.
        (S::Starting, Liveness::Alive, Step::Stay),
        (
            S::Starting,
            Liveness::Gone,
            Step::To(S::Stopped, Some(REASON_NEVER_ARRIVED)),
        ),
        (
            S::Starting,
            unknown(),
            Step::To(S::Unreachable, Some(REASON_NEVER_ARRIVED_UNKNOWN)),
        ),
        (S::Running, Liveness::Alive, Step::Stay),
        (S::Running, Liveness::Gone, Step::Stay),
        (S::Running, unknown(), Step::Stay),
        (S::HandingOff, Liveness::Alive, Step::Stay),
        (S::HandingOff, Liveness::Gone, Step::Stay),
        (S::HandingOff, unknown(), Step::Stay),
        (S::HandedOff, Liveness::Alive, Step::Stay),
        (S::HandedOff, Liveness::Gone, Step::Stay),
        (S::HandedOff, unknown(), Step::Stay),
        (S::Stopped, Liveness::Alive, Step::Stay),
        (S::Stopped, Liveness::Gone, Step::Stay),
        (S::Stopped, unknown(), Step::Stay),
        (S::Unreachable, Liveness::Alive, Step::Stay),
        (S::Unreachable, Liveness::Gone, Step::Stay),
        (S::Unreachable, unknown(), Step::Stay),
    ];
    for (from, liveness, expected) in cases {
        let ev = E::StartupDeadlinePassed {
            liveness: liveness.clone(),
        };
        assert_eq!(next(from, &ev), expected, "{from:?} + {liveness:?}");
    }
}

/// Asserts every `Swept` cell, including the three `Swept { Alive }` cells
/// that move a record back to `Running`.
#[test]
fn next_on_swept_is_exact_for_every_state_and_liveness() {
    let unknown = || Liveness::Unknown("unreadable".into());
    let cases = [
        (
            S::Starting,
            Liveness::Gone,
            Step::To(S::Stopped, Some(REASON_SWEPT_GONE)),
        ),
        (S::Starting, Liveness::Alive, Step::Stay),
        (S::Starting, unknown(), Step::Stay),
        (
            S::Running,
            Liveness::Gone,
            Step::To(S::Stopped, Some(REASON_SWEPT_GONE)),
        ),
        (S::Running, Liveness::Alive, Step::Stay),
        (S::Running, unknown(), Step::Stay),
        // A handoff with no confirmation leaves `HandingOff` on a sweep.
        // Without this cell a record stays in `HandingOff` and no later
        // sweep moves it.
        (
            S::HandingOff,
            Liveness::Gone,
            Step::To(S::Stopped, Some(REASON_HANDOFF_ABANDONED)),
        ),
        (
            S::HandingOff,
            Liveness::Alive,
            Step::To(S::Running, Some(REASON_SWEPT_ALIVE)),
        ),
        (S::HandingOff, unknown(), Step::Stay),
        (S::HandedOff, Liveness::Gone, Step::Stay),
        (S::HandedOff, Liveness::Alive, Step::Stay),
        (S::HandedOff, unknown(), Step::Stay),
        (S::Stopped, Liveness::Gone, Step::Stay),
        (
            S::Stopped,
            Liveness::Alive,
            Step::To(S::Running, Some(REASON_SWEPT_ALIVE)),
        ),
        (S::Stopped, unknown(), Step::Stay),
        (
            S::Unreachable,
            Liveness::Gone,
            Step::To(S::Stopped, Some(REASON_SWEPT_GONE)),
        ),
        (
            S::Unreachable,
            Liveness::Alive,
            Step::To(S::Running, Some(REASON_SWEPT_ALIVE)),
        ),
        (S::Unreachable, unknown(), Step::Stay),
    ];
    for (from, liveness, expected) in cases {
        let ev = E::Swept {
            liveness: liveness.clone(),
        };
        assert_eq!(next(from, &ev), expected, "{from:?} + {liveness:?}");
    }
}
