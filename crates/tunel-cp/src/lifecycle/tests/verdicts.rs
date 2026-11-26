use super::*;

/// No refusal word may name two states. A shared word made the app print
/// "still running" on a row labelled Handed off.
#[test]
fn no_refusal_word_covers_two_states() {
    for act in [Action::PickUp, Action::Remove] {
        let mut seen = std::collections::BTreeMap::new();
        for s in ResidentState::ALL {
            if let Verdict::Refused(word) = verdict(s, act) {
                if let Some(other) = seen.insert(word, s) {
                    panic!("{word:?} is returned for both {other:?} and {s:?}");
                }
            }
        }
    }
}

/// Every state permits a stop, so `Unreachable` and `HandingOff` always offer
/// the phone an action.
#[test]
fn every_state_permits_a_stop() {
    for s in ResidentState::ALL {
        assert_eq!(verdict(s, Action::Stop), Verdict::Allowed, "{s:?}");
    }
}

/// Asserts the exact `Verdict` for the eighteen `(Action, ResidentState)`
/// cells of the six states other than `Reconfiguring`, whose verdicts
/// `reconfiguring.rs` asserts.
/// The test `no_refusal_word_covers_two_states` checks only that no two states share a
/// refusal word. It would pass if `already-running` changed to another unused
/// word, and it does not distinguish `NeedsFreeSession` from `Refused`.
#[test]
fn verdict_is_exact_for_every_action_and_state() {
    use Action as A;
    let cases = [
        (A::PickUp, S::Starting, Verdict::Refused("starting")),
        (A::PickUp, S::Running, Verdict::Refused("already-running")),
        // A kill in flight is not a completed handoff and must not be picked
        // up: the resident may still be alive.
        (A::PickUp, S::HandingOff, Verdict::Refused("handing-off")),
        // A completed handoff is decided by a check for a process using the
        // session, not refused on its state word.
        (A::PickUp, S::HandedOff, Verdict::NeedsFreeSession),
        (A::PickUp, S::Stopped, Verdict::NeedsFreeSession),
        // A unit the launcher has not confirmed down must not authorize
        // resume or irreversible removal.
        (A::PickUp, S::Unreachable, Verdict::Refused("unreachable")),
        (A::Remove, S::Starting, Verdict::Refused("starting")),
        (A::Remove, S::Running, Verdict::Refused("running")),
        (A::Remove, S::HandingOff, Verdict::Refused("handing-off")),
        (A::Remove, S::HandedOff, Verdict::NeedsFreeSession),
        (A::Remove, S::Stopped, Verdict::NeedsFreeSession),
        (A::Remove, S::Unreachable, Verdict::Refused("unreachable")),
        (A::Stop, S::Starting, Verdict::Allowed),
        (A::Stop, S::Running, Verdict::Allowed),
        (A::Stop, S::HandingOff, Verdict::Allowed),
        (A::Stop, S::HandedOff, Verdict::Allowed),
        (A::Stop, S::Stopped, Verdict::Allowed),
        (A::Stop, S::Unreachable, Verdict::Allowed),
    ];
    assert_eq!(cases.len(), 18, "3 actions x 6 legacy states");
    for (act, state, expected) in cases {
        assert_eq!(verdict(state, act), expected, "{act:?} on {state:?}");
    }
}
