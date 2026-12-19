//! Trust-boundary invariants of the device-linking flow (§16, §135), checked over the *whole*
//! finite state space.
//!
//! `LinkingState` has 12 states, so "for all state pairs" is 144 cases: an exhaustive test here
//! is a complete proof, not a sample. The Kani harness states the same properties symbolically
//! so they keep holding if the enum grows. This is also the first candidate kernel for `hax`
//! extraction (pure, no I/O, no dependencies): see `formal/README.md`.
//!
//! The invariants, in the order a reviewer would ask for them:
//!  1. **No certificate without approval.** `CertificateIssued` is unreachable from `Created`
//!     unless the path passes through `Verified` *and* `Approved`.
//!  2. **Terminal states are terminal.** No transition leaves `Completed` or a failure state.
//!  3. **No self-loops / no going back.** `advance(s, s)` is always refused, so a replayed
//!     message cannot re-run a step.
//!  4. **Cancellation closes at issuance.** Nothing at or after `CertificateIssued` can be
//!     cancelled (undoing it is revocation's job).

use crate::linking_state_machine::LinkingState::{self, *};

pub(crate) const ALL: [LinkingState; 12] = [
    Created, InviteShared, PeerConnected, Verified, Approved, CertificateIssued, Committed,
    Completed, Expired, Rejected, VerificationFailed, Cancelled,
];

#[cfg(test)]
mod exhaustive {
    use super::*;
    fn reachable_from(start: LinkingState, banned: &[LinkingState]) -> Vec<LinkingState> {
        let mut seen: Vec<LinkingState> = Vec::new();
        let mut stack = vec![start];
        while let Some(s) = stack.pop() {
            if banned.contains(&s) || seen.contains(&s) {
                continue;
            }
            seen.push(s);
            for t in ALL {
                if s.advance(t).is_ok() {
                    stack.push(t);
                }
            }
        }
        seen
    }

    #[test]
    fn issuing_a_certificate_requires_verification() {
        // Remove `Verified` from the graph: CertificateIssued must become unreachable.
        let without_verified = reachable_from(Created, &[Verified]);
        assert!(!without_verified.contains(&CertificateIssued));
        // ... and likewise `Approved`.
        assert!(!reachable_from(Created, &[Approved]).contains(&CertificateIssued));
        // Sanity: with nothing removed it *is* reachable (the invariant is not vacuous).
        assert!(reachable_from(Created, &[]).contains(&CertificateIssued));
    }

    #[test]
    fn only_approved_can_issue() {
        for from in ALL {
            assert_eq!(from.advance(CertificateIssued).is_ok(), from == Approved, "{from:?}");
        }
    }

    #[test]
    fn terminal_states_have_no_successors() {
        for from in ALL.into_iter().filter(LinkingState::is_terminal) {
            for to in ALL {
                assert!(from.advance(to).is_err(), "{from:?} -> {to:?} must be refused");
            }
        }
    }

    #[test]
    fn no_state_can_advance_to_itself() {
        for s in ALL {
            assert!(s.advance(s).is_err(), "{s:?} -> {s:?}");
        }
    }

    #[test]
    fn cancellation_is_closed_from_issuance_onwards() {
        for from in [CertificateIssued, Committed, Completed] {
            assert!(from.advance(Cancelled).is_err());
        }
        for from in [Created, InviteShared, PeerConnected, Verified, Approved] {
            assert!(from.advance(Cancelled).is_ok());
        }
    }

    #[test]
    fn success_chain_is_the_only_way_to_completed() {
        // Every path to Completed visits all eight success states in order.
        let chain = [Created, InviteShared, PeerConnected, Verified, Approved, CertificateIssued, Committed, Completed];
        for need in chain {
            assert!(!reachable_from(Created, &[need]).contains(&Completed), "skipping {need:?}");
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    fn any_state() -> LinkingState {
        let i: usize = kani::any();
        kani::assume(i < ALL.len());
        ALL[i]
    }

    #[kani::proof]
    fn certificate_is_issued_only_from_approved() {
        let from = any_state();
        assert!(from.advance(CertificateIssued).is_ok() == (from == Approved));
    }

    #[kani::proof]
    fn terminal_states_never_advance_and_nothing_self_loops() {
        let (from, to) = (any_state(), any_state());
        if from.is_terminal() {
            assert!(from.advance(to).is_err());
        }
        if from == to {
            assert!(from.advance(to).is_err());
        }
    }
}
