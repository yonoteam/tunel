use super::*;

use Event as E;
use ResidentState as S;

fn to(step: Step) -> Option<ResidentState> {
    match step {
        Step::To(s, _) => Some(s),
        // Neither of these moves a record, which is the only question the
        // property tests below ask this helper.
        Step::Explain(_) | Step::Stay => None,
    }
}

mod marks;
mod reconfiguring;
mod serialization;
mod transitions;
mod verdicts;
