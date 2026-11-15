use super::*;

// -- The marks table ---------------------------------------------------

/// Every event the machine can be handed, each liveness included, so a
/// walk over this and `ALL` visits every cell of `next`.
fn every_event() -> Vec<Event> {
    let mut evs = vec![
        E::HarnessSpoke,
        E::Launched,
        E::HandoffDeclared,
        E::RestartDeclared,
        E::ReconfigurationDeclared,
        E::ReconfigurationRegistered,
        E::ReconfigurationGone,
        E::KillConfirmed,
        E::KillFailed,
        E::HarnessExited,
        E::ConnectionRefused,
        E::KilledAtLimit,
    ];
    for liveness in [
        Liveness::Alive,
        Liveness::Gone,
        Liveness::Unknown("systemctl said nothing".into()),
    ] {
        evs.push(E::ShimLost {
            liveness: liveness.clone(),
        });
        evs.push(E::StartupDeadlinePassed {
            liveness: liveness.clone(),
        });
        evs.push(E::Swept { liveness });
    }
    evs
}

fn owes(kind: MarkKind) -> Option<Mark> {
    Some(Mark { kind, reason: None })
}

/// The marks table, cell by cell, walked against `next` itself.
///
/// The rows are written out by hand. A table derived from `mark` would
/// agree with it by construction and check nothing — the failure mode this
/// codebase has paid for more than once.
///
/// Three properties, and each can fail on its own:
///
/// - every `To` cell of `next` owes exactly the mark decided for it,
///   **including the cells that owe nothing** — a row asserting `None` is
///   what stops `HandoffDeclared` or `Swept { Alive }` quietly acquiring a
///   mark, and skipping them is how a cell drifts unnoticed;
/// - a `To` cell the rows do not mention fails the walk, so a new
///   transition cannot appear owing an undecided mark;
/// - a row the walk never reaches fails too, so a row cannot survive the
///   transition it describes being deleted.
#[test]
fn every_transition_that_moves_a_record_owes_exactly_the_mark_decided_for_it() {
    let unknown = || Liveness::Unknown("systemctl said nothing".into());
    let shim_lost = |liveness| E::ShimLost { liveness };
    let deadline = |liveness| E::StartupDeadlinePassed { liveness };
    let swept = |liveness| E::Swept { liveness };

    let rows: Vec<(S, Event, S, Option<Mark>)> = vec![
        // A harness message is liveness and nothing else; the pick-up and
        // resume marks are owed by `Launched`, which still knows what the
        // session was before it.
        (S::Starting, E::HarnessSpoke, S::Running, None),
        (S::HandedOff, E::HarnessSpoke, S::Running, None),
        (S::Stopped, E::HarnessSpoke, S::Running, None),
        (S::Unreachable, E::HarnessSpoke, S::Running, None),
        (
            S::HandedOff,
            E::Launched,
            S::Starting,
            owes(MarkKind::PickedUp),
        ),
        (
            S::Stopped,
            E::Launched,
            S::Starting,
            owes(MarkKind::Resumed),
        ),
        // The mark rides `KillConfirmed`; marking the declaration would
        // need a retraction on `KillFailed`, and a trace has none.
        (S::Starting, E::HandoffDeclared, S::HandingOff, None),
        (S::Running, E::HandoffDeclared, S::HandingOff, None),
        (
            S::Running,
            E::RestartDeclared,
            S::Starting,
            owes(MarkKind::Interrupted),
        ),
        (
            S::Starting,
            E::KillConfirmed,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Running,
            E::KillConfirmed,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::HandingOff,
            E::KillConfirmed,
            S::HandedOff,
            owes(MarkKind::HandedOff),
        ),
        (
            S::HandedOff,
            E::KillConfirmed,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Unreachable,
            E::KillConfirmed,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Reconfiguring,
            E::KillConfirmed,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        // Undoing a declaration is not something that happened to the
        // session. The `interrupted` mark from a `Starting` record stands
        // regardless: `KillFailed` there is a `Stay` and reaches none of
        // this, so these marks say what was ordered, not what completed.
        (S::HandingOff, E::KillFailed, S::Running, None),
        (
            S::Running,
            E::HarnessExited,
            S::Stopped,
            owes(MarkKind::Exited),
        ),
        (
            S::Unreachable,
            E::HarnessExited,
            S::Stopped,
            owes(MarkKind::Exited),
        ),
        // The one mark with a reason, asserted by value: it is the only
        // account of a refusal anywhere, and no state word says it.
        (
            S::Starting,
            E::ConnectionRefused,
            S::Stopped,
            Some(Mark {
                kind: MarkKind::Stopped,
                reason: Some(REASON_CONNECTION_REFUSED),
            }),
        ),
        (
            S::Running,
            shim_lost(Liveness::Gone),
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Running,
            shim_lost(unknown()),
            S::Unreachable,
            owes(MarkKind::Unreachable),
        ),
        (
            S::Starting,
            deadline(Liveness::Gone),
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Starting,
            deadline(unknown()),
            S::Unreachable,
            owes(MarkKind::Unreachable),
        ),
        (
            S::Starting,
            swept(Liveness::Gone),
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Running,
            swept(Liveness::Gone),
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::HandingOff,
            swept(Liveness::Gone),
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Unreachable,
            swept(Liveness::Gone),
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        // A ceiling kill owes the same `stopped` record a confirmed kill
        // does, and carries no reason of its own: `next` writes the
        // sentence onto the record and the queue takes that, so the trace
        // and the activity map cannot come to say different things.
        (
            S::Starting,
            E::KilledAtLimit,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Running,
            E::KilledAtLimit,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Unreachable,
            E::KilledAtLimit,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Reconfiguring,
            E::KilledAtLimit,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        (
            S::Running,
            E::ReconfigurationDeclared,
            S::Reconfiguring,
            None,
        ),
        (
            S::Reconfiguring,
            E::ReconfigurationRegistered,
            S::Running,
            None,
        ),
        // No generation of the reconfigured resident remains: a confirmed
        // death, owed the same `stopped` record as every other.
        (
            S::Reconfiguring,
            E::ReconfigurationGone,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        // A sweep that finds a record's unit alive corrects this control
        // plane's bookkeeping. Nothing happened to the session.
        (S::HandingOff, swept(Liveness::Alive), S::Running, None),
        (S::Stopped, swept(Liveness::Alive), S::Running, None),
        (S::Unreachable, swept(Liveness::Alive), S::Running, None),
    ];
    assert_eq!(
        rows.len(),
        37,
        "every transition `next` can make owes a decided answer"
    );

    let mut reached = vec![false; rows.len()];
    for ev in every_event() {
        for from in ResidentState::ALL {
            let Step::To(to, _) = next(from, &ev) else {
                continue;
            };
            let at = rows
                .iter()
                .position(|(f, e, t, _)| *f == from && *e == ev && *t == to)
                .unwrap_or_else(|| {
                    panic!("{from:?} + {ev:?} -> {to:?} moves a record and owes nothing decided")
                });
            assert_eq!(
                mark(from, &ev, to),
                rows[at].3,
                "{from:?} + {ev:?} -> {to:?}"
            );
            reached[at] = true;
        }
    }
    for (at, hit) in reached.iter().enumerate() {
        let (from, ev, to, _) = &rows[at];
        assert!(*hit, "{from:?} + {ev:?} -> {to:?} is no longer reachable");
    }
}
