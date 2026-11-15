use super::*;

#[test]
fn reconfiguring_is_hard_stoppable_but_not_resumable_or_removable() {
    assert_eq!(ResidentState::Reconfiguring.as_wire(), "reconfiguring");
    assert_eq!(
        verdict(ResidentState::Reconfiguring, Action::Stop),
        Verdict::Allowed
    );
    assert_eq!(
        verdict(ResidentState::Reconfiguring, Action::PickUp),
        Verdict::Refused("reconfiguring")
    );
    assert_eq!(
        verdict(ResidentState::Reconfiguring, Action::Remove),
        Verdict::Refused("reconfiguring")
    );
    assert_eq!(
        next(ResidentState::Reconfiguring, &Event::KillConfirmed),
        Step::To(ResidentState::Stopped, None)
    );
    assert_eq!(
        next(ResidentState::Reconfiguring, &Event::KilledAtLimit),
        Step::To(ResidentState::Stopped, Some(REASON_MEMORY_LIMIT))
    );
    for event in [
        Event::HarnessSpoke,
        Event::Launched,
        Event::HandoffDeclared,
        Event::RestartDeclared,
        Event::HarnessExited,
        Event::ConnectionRefused,
        Event::ShimLost {
            liveness: Liveness::Gone,
        },
        Event::ShimLost {
            liveness: Liveness::Alive,
        },
        Event::ShimLost {
            liveness: Liveness::Unknown("probe failed".into()),
        },
        Event::StartupDeadlinePassed {
            liveness: Liveness::Gone,
        },
        Event::StartupDeadlinePassed {
            liveness: Liveness::Alive,
        },
        Event::StartupDeadlinePassed {
            liveness: Liveness::Unknown("probe failed".into()),
        },
        Event::KillFailed,
        Event::Swept {
            liveness: Liveness::Gone,
        },
        Event::Swept {
            liveness: Liveness::Alive,
        },
        Event::Swept {
            liveness: Liveness::Unknown("probe failed".into()),
        },
    ] {
        assert_eq!(
            next(ResidentState::Reconfiguring, &event),
            Step::Stay,
            "generic evidence cannot settle reconfiguration: {event:?}"
        );
    }
}

#[test]
fn explicit_reconfiguration_events_are_the_only_non_stop_settlement_path() {
    use Event as E;
    use ResidentState as S;

    assert_eq!(
        next(S::Running, &E::ReconfigurationDeclared),
        Step::To(S::Reconfiguring, None)
    );
    assert_eq!(
        next(S::Reconfiguring, &E::ReconfigurationDeclared),
        Step::Stay
    );
    assert_eq!(
        next(S::Reconfiguring, &E::ReconfigurationRegistered),
        Step::To(S::Running, None)
    );
    assert_eq!(
        next(S::Reconfiguring, &E::ReconfigurationGone),
        Step::To(S::Stopped, None)
    );

    for event in [
        E::HarnessSpoke,
        E::HarnessExited,
        E::ConnectionRefused,
        E::ShimLost {
            liveness: Liveness::Gone,
        },
        E::StartupDeadlinePassed {
            liveness: Liveness::Gone,
        },
        E::Swept {
            liveness: Liveness::Gone,
        },
    ] {
        assert_eq!(next(S::Reconfiguring, &event), Step::Stay, "{event:?}");
    }
    assert_eq!(verdict(S::Reconfiguring, Action::Stop), Verdict::Allowed);
    assert_eq!(
        verdict(S::Reconfiguring, Action::PickUp),
        Verdict::Refused("reconfiguring")
    );
    assert_eq!(
        verdict(S::Reconfiguring, Action::Remove),
        Verdict::Refused("reconfiguring")
    );
}
