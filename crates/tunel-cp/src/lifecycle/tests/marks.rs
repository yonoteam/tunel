use super::*;

/// Every event `next` accepts, with each liveness, so iterating over this
/// and `ALL` visits every cell of `next`.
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

/// Checks the marks table cell by cell against the transitions `next`
/// returns.
///
/// The rows are written out by hand. Rows derived from `mark` would agree
/// with it by construction and check nothing.
///
/// Three properties, each of which can fail on its own:
///
/// - every `To` cell of `next` queues exactly the mark in its row,
///   **including the cells that queue nothing**. A row asserting `None`
///   catches `HandoffDeclared` or `Swept { Alive }` starting to queue a mark.
/// - a `To` cell with no row fails, so a new transition cannot be added
///   without a decided mark.
/// - a row that no cell reaches fails, so a row cannot remain after its
///   transition is removed.
#[test]
fn every_transition_that_moves_a_record_owes_exactly_the_mark_decided_for_it() {
    let unknown = || Liveness::Unknown("systemctl said nothing".into());
    let shim_lost = |liveness| E::ShimLost { liveness };
    let deadline = |liveness| E::StartupDeadlinePassed { liveness };
    let swept = |liveness| E::Swept { liveness };

    let rows: Vec<(S, Event, S, Option<Mark>)> = vec![
        // A harness message only proves liveness. The `Launched` event queues the
        // pick-up and resume marks, because its origin state still shows
        // what the session was before.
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
        // The mark is queued on `KillConfirmed`. Marking the declaration
        // would need a retraction on `KillFailed`, and a trace has none.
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
        // Undoing a declaration is not an event in the session. The
        // `interrupted` mark already queued remains: `KillFailed` from
        // `Starting` is a `Stay` and has no row here, so these marks record
        // what was ordered, not what completed.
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
        // The one mark with a reason, asserted by value: no other record
        // explains the refusal, and no state word states it.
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
        // A ceiling kill queues the same `stopped` mark as a confirmed kill,
        // with no reason of its own: `next` writes the sentence onto the
        // record and the queue uses it, so the trace and the activity map
        // cannot show different sentences.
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
        // No generation of the reconfigured resident remains. That is a
        // confirmed stop and queues the same `stopped` mark as every other.
        (
            S::Reconfiguring,
            E::ReconfigurationGone,
            S::Stopped,
            owes(MarkKind::Stopped),
        ),
        // A sweep that finds a record's unit alive corrects the control
        // plane's own record. Nothing happened to the session.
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
