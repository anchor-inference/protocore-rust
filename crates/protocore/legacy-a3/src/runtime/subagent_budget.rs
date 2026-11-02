// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tree-wide concurrency bound on parallel delegation.
//!
//! A per-turn width cap bounds one fan-out group, and composes
//! multiplicatively down a tree: a root that fans out W children, each of
//! which fans out W of its own, runs W × W at once, because every nested group
//! carries its own independent cap. On a shared sandbox that product is the
//! thing a tenant actually hits.
//!
//! A single shared semaphore held for each child's whole run would deadlock
//! instead, because the join is blocking: a parent keeps its permit for the
//! child's entire run while that child needs permits of its own. The
//! arrangement here releases while waiting — a permit is held only by a run
//! doing its own local work, and a run blocked on its descendants gives its
//! slot back for the duration. The invariant that buys is that no permit
//! holder needs a further permit to make progress, so the budget can never
//! form an acquisition cycle.
//!
//! The awaiting itself belongs to the host's event loop; what is stated here
//! is the cap sentinel and the held/released machine, whose whole point is
//! that every transition is idempotent. A permit that double-released would
//! hand a slot it does not own to some other run.

/// A cap of zero means unlimited: the bound is inert and only the per-turn
/// width caps apply, which is byte-identical to having no tree budget at all.
pub const UNLIMITED_TREE_CAP: i64 = 0;

/// Whether this cap selects the no-op mode.
///
/// Defensively non-positive rather than exactly zero, so a misconfigured
/// negative cap reads as "no bound" rather than as a bound nothing can satisfy.
pub fn is_unlimited(cap: i64) -> bool {
    cap <= UNLIMITED_TREE_CAP
}

/// Whether one permit currently owns a slot.
///
/// Every mutator answers whether a slot has to actually move, so the caller
/// touches the semaphore exactly when the state changed and never otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermitState {
    held: bool,
}

impl PermitState {
    pub fn new(held: bool) -> Self {
        Self { held }
    }

    pub fn is_held(&self) -> bool {
        self.held
    }

    /// Give the slot back, if this permit is holding one.
    pub fn release(&mut self) -> bool {
        if !self.held {
            return false;
        }
        self.held = false;
        true
    }

    /// Take a slot, if this permit is not already holding one.
    pub fn acquire(&mut self) -> bool {
        if self.held {
            return false;
        }
        self.held = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_and_below_are_the_unlimited_sentinel() {
        assert!(is_unlimited(0));
        assert!(is_unlimited(-1));
        assert!(!is_unlimited(1));
    }

    #[test]
    fn a_release_moves_a_slot_once() {
        let mut permit = PermitState::new(true);
        assert!(permit.release());
        assert!(!permit.release());
        assert!(!permit.is_held());
    }

    #[test]
    fn an_acquire_moves_a_slot_once() {
        let mut permit = PermitState::new(false);
        assert!(permit.acquire());
        assert!(!permit.acquire());
        assert!(permit.is_held());
    }

    #[test]
    fn the_two_transitions_round_trip() {
        let mut permit = PermitState::new(true);
        assert!(permit.release());
        assert!(permit.acquire());
        assert!(permit.is_held());
    }
}
