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

/// A probe that could not read the unit must move nothing: a momentary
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

// -- Exhaustive tables -------------------------------------------------
//
// Every `next` cell is asserted here by full `Step` value (target state
// and reason together), and every `verdict` cell by exact `Verdict` value,
// so a table edit that changes a cell's outcome or its reason fails here.
// These tables list the states by hand; the two property tests that
// iterate `ResidentState::ALL` are what notice a new state.

#[test]
fn next_on_harness_spoke_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::To(S::Running, None)),
        (S::Running, Step::Stay),
        // The handoff half of the stop-that-was-undone rule, in the table
        // itself.
        //
        // `HandingOff` is a kill in flight that somebody declared, and a
        // harness speaking inside that window is the process about to be
        // killed. Holding there cannot strand a record, because every
        // exit from `HandingOff` carries its own evidence — a confirmed
        // kill, a failed one, or a sweep. The other down states keep
        // their promotion, and deliberately: a connection refused before
        // its model could be verified writes `Stopped` with no kill at
        // all, and the shim's reconnect is what rescues it.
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
        // A launch only ever comes from a record the verdict cleared, and
        // must not silently restart one that is already up.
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

/// `HandoffDeclared` is the only producer of `HandingOff`, the state the
/// whole round of design centered on, and it had no test at all before
/// this one — every other test that touches `HandingOff` starts a case
/// from it rather than reaching it through this event.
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
        // Stopping a handed-off record is the phone's exit from it.
        (S::HandedOff, Step::To(S::Stopped, None)),
        (S::Stopped, Step::Stay),
        (S::Unreachable, Step::To(S::Stopped, None)),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::KillConfirmed), expected, "{from:?}");
    }
}

/// A resident the machine stopped at one of its ceilings, and the one
/// sentence the operator gets for it.
///
/// `Stopped` moves no state, because the record is already where the kill
/// would put it — but it takes the sentence, because it is the state the
/// ordinary path arrives in with none. `HandingOff` and `HandedOff` stay
/// because a session a terminal is taking over is not a session the
/// machine ended.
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

/// The captions the operator approved word for word, read off the
/// transitions that write them rather than off the constants alone.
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

/// The sentence itself, pinned where it is read rather than only where it
/// is written: it is the whole of what the operator is told about a
/// resident the machine stopped, and it reaches the activity map and the
/// trace unchanged.
#[test]
fn a_ceiling_kill_says_so_in_the_operators_own_words() {
    assert_eq!(REASON_MEMORY_LIMIT, "stopped at a memory limit");
    let Step::To(_, Some(reason)) = next(S::Running, &E::KilledAtLimit) else {
        panic!("a ceiling kill moved nothing");
    };
    assert_eq!(reason, "stopped at a memory limit");
}

/// The path the operator actually met, as a sequence rather than a single
/// transition.
///
/// A ceiling kill empties the cgroup the shim runs in, so the connection
/// closes and the launcher can already see the unit gone. That reaches
/// `Stopped` with no reason at all, in the same instant as the kill and
/// long before any sweep runs. If the sweep's later verdict is then read
/// as "nothing to say", the row says a session stopped and never says why
/// — which is what happened on 7 September 2026.
///
/// Asserted through `next` twice in order, because either step alone looks
/// correct: the first is exactly what a clean stop does, and the second is
/// only wrong in the state the first leaves behind.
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

/// The guards this table absorbed from the exit handler, which used to
/// hold its own copy of them where nothing checked it against here. The
/// three live-state `Stay`s are the load-bearing cells: generalising them
/// to "any live state moves to `Stopped`" reverses a guard on purpose and
/// would have a replacement launch, and both halves of a handoff, written
/// off by their predecessor's exit.
#[test]
fn next_on_harness_exited_is_exact_for_every_state() {
    let cases = [
        (S::Starting, Step::Stay),
        (S::Running, Step::To(S::Stopped, None)),
        (S::HandingOff, Step::Stay),
        (S::HandedOff, Step::Stay),
        // A second exit notice for a record already `Stopped` writes
        // nothing — which is also what suppresses a second announcement
        // of one end, since the handler publishes on what the machine
        // wrote rather than on a guard of its own.
        (S::Stopped, Step::Stay),
        (S::Unreachable, Step::To(S::Stopped, None)),
    ];
    for (from, expected) in cases {
        assert_eq!(next(from, &E::HarnessExited), expected, "{from:?}");
    }
}

/// The reason is asserted by value, not merely by presence: it is the only
/// account the operator gets of a connection that was refused, and no
/// event's own reason says it.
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
        // A shim that cannot be confirmed dead is `Unreachable`, never
        // `Stopped`. Writing `Stopped` here is what authorized resume and
        // removal on a resident that might still have been writing. A
        // unit that is *visibly* alive is a third case again: it may
        // reconnect, and calling it unreachable would have the next sweep
        // flip it straight back.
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
        // The startup deadline may not read "cannot tell" as death.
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

/// Before this test, `Swept { Alive }` was entirely unasserted (three
/// cells that raise a record back to `Running`), and `Swept { Gone }` was
/// only checked from `HandingOff`. Deleting the `Starting`/`Running` gone
/// cells, or the `Unreachable` gone cell, or any of the three alive
/// cells, left the suite green before this table existed.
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
        // A handoff nothing came back to settles down rather than
        // sitting there forever, which is what left two records
        // unreachable by every sweep.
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
