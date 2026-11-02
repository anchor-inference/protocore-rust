// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fork / clone a session path without mutating the source.
//!
//! A branch is a new session that starts life holding a copy of some prefix of
//! another one's transcript. The source is never touched: whatever the branch
//! goes on to do, the session it came from is still the session it was.
//!
//! Two ways in, and the difference is about when they are allowed. A fork
//! names the message to branch from and may be taken at any point; a clone
//! takes the whole transcript and is refused until the run that produced it
//! has settled, because copying a conversation that is still being written
//! would copy half a turn.

use indexmap::IndexMap;

/// The refusals, spelled the way the reference spells them.
pub const REASON_TREE_DISABLED: &str = "session_tree_disabled";
pub const REASON_CLONE_REQUIRES_SETTLED: &str = "clone_requires_settled";

/// What the branch's own record says it is.
pub const KIND_FORK: &str = "fork";
pub const KIND_CLONE: &str = "clone";

/// How many messages a fork copies.
///
/// The prefix runs to `upto_index` inclusive, so an index before the start
/// still copies the first message rather than nothing — that is what a
/// negative index means to the reader this mirrors, and the branch is then
/// clipped to the configured cap. A cap counted from the end (a negative one)
/// drops that many from the tail instead, which is the same reading.
pub fn copied_count(history_len: usize, upto_index: i64, cap: i64) -> usize {
    let inclusive = usize::try_from(upto_index.max(0))
        .unwrap_or(0)
        .saturating_add(1);
    let prefix = inclusive.min(history_len);
    if cap >= 0 {
        prefix.min(usize::try_from(cap).unwrap_or(usize::MAX))
    } else {
        let from_end = usize::try_from(cap.unsigned_abs()).unwrap_or(usize::MAX);
        prefix.saturating_sub(from_end)
    }
}

/// The record a branch carries about where it came from.
///
/// Written in one place so a fork and a clone say the same things in the same
/// order, and differ only in the one field that actually differs.
pub fn audit(parent_session_id: &str, actor: &str, kind: &str) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    out.insert(
        "parent_session_id".to_string(),
        parent_session_id.to_string(),
    );
    out.insert("actor".to_string(), actor.to_string());
    out.insert("kind".to_string(), kind.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fork_copies_the_prefix_it_names() {
        assert_eq!(copied_count(4, 1, 500), 2);
        assert_eq!(copied_count(4, 3, 500), 4);
        assert_eq!(copied_count(4, 9, 500), 4);
    }

    #[test]
    fn an_index_before_the_start_still_copies_the_first_message() {
        assert_eq!(copied_count(4, -1, 500), 1);
        assert_eq!(copied_count(0, -1, 500), 0);
    }

    #[test]
    fn the_most_negative_cap_drops_everything() {
        assert_eq!(copied_count(10, 9, i64::MIN), 0);
    }

    #[test]
    fn the_cap_clips_the_copy_and_a_zero_cap_copies_nothing() {
        assert_eq!(copied_count(10, 9, 3), 3);
        assert_eq!(copied_count(10, 9, 0), 0);
        assert_eq!(copied_count(10, 9, -3), 7);
        assert_eq!(copied_count(2, 9, -3), 0);
    }

    #[test]
    fn the_record_names_the_parent_the_actor_and_the_kind_in_that_order() {
        let record = audit("s0", "user", KIND_FORK);
        assert_eq!(
            record.keys().cloned().collect::<Vec<_>>(),
            vec![
                "parent_session_id".to_string(),
                "actor".into(),
                "kind".into()
            ]
        );
        assert_eq!(record["kind"], "fork");
        assert_eq!(audit("s0", "operator", KIND_CLONE)["actor"], "operator");
    }
}
