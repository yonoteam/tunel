use super::*;

use Event as E;
use ResidentState as S;

fn to(step: Step) -> Option<ResidentState> {
    match step {
        Step::To(s, _) => Some(s),
        // Neither step changes a record's state, and the property tests use
        // this helper only to ask whether the state changed.
        Step::Explain(_) | Step::Stay => None,
    }
}

mod marks;
mod reconfiguring;
mod serialization;
mod transitions;
mod verdicts;
