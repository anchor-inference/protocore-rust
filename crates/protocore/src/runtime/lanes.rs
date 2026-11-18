// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/lanes.py @ 5e0f073.
//!
//! Named lanes over shared history. Main always exists; extras take
//! exclusive locks.
//!
//! The reference mutates the `Lane` objects it is given (`acquire_lane`,
//! `release_lane`, `mark_diverged` change the item in the list and return the
//! list itself or one holding the same items), and callers rely on that. Here
//! the lane list is a `Vec<Lane>` the function takes by `&mut` and edits in
//! place; `ensure_main` and `create_lane` return a new list as the reference
//! does.

use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;

/// The id of the main lane.
pub const MAIN: &str = "main";

/// A lane failed with one of the reference's `ValueError` texts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LaneError {
    /// Lanes are disabled.
    #[error("lanes_disabled")]
    Disabled,
    /// A lane of that id exists.
    #[error("lane_exists")]
    Exists,
    /// No more lanes may be created.
    #[error("lanes_full")]
    Full,
    /// The lane is locked by another holder.
    #[error("lane_locked")]
    Locked,
    /// No lane has that id.
    #[error("unknown_lane")]
    Unknown,
}

/// One lane of a session: a line of history from a cursor, with its own model and tools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lane {
    /// The lane's id.
    pub lane_id: String,
    /// The history index the lane starts from.
    pub cursor: i64,
    /// The lane's model.
    pub model: String,
    /// The tools the lane may use.
    pub toolset: Vec<String>,
    /// The holder that locked the lane, when one did.
    pub locked_by: Option<String>,
    /// Whether the lane's history departed from the main one.
    pub diverged: bool,
}

impl Lane {
    /// A lane that is unlocked and has not diverged.
    pub fn new(lane_id: &str, cursor: i64, model: &str, toolset: &[String]) -> Self {
        Self {
            lane_id: lane_id.to_owned(),
            cursor,
            model: model.to_owned(),
            toolset: toolset.to_vec(),
            locked_by: None,
            diverged: false,
        }
    }

    /// The lane as the JSON object the reference writes.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("lane_id".to_owned(), Value::from(self.lane_id.clone()));
        out.insert("cursor".to_owned(), Value::from(self.cursor));
        out.insert("model".to_owned(), Value::from(self.model.clone()));
        out.insert(
            "toolset".to_owned(),
            Value::Array(self.toolset.iter().cloned().map(Value::from).collect()),
        );
        out.insert(
            "locked_by".to_owned(),
            self.locked_by.clone().map_or(Value::Null, Value::from),
        );
        out.insert("diverged".to_owned(), Value::Bool(self.diverged));
        out
    }
}

/// `lanes` with a main lane in front when it carries none.
pub fn ensure_main(lanes: &[Lane], model: &str, toolset: &[String]) -> Vec<Lane> {
    if lanes.iter().any(|item| item.lane_id == MAIN) {
        return lanes.to_vec();
    }
    let mut out = vec![Lane::new(MAIN, 0, model, toolset)];
    out.extend(lanes.iter().cloned());
    out
}

/// Refuse with `lanes_disabled` when lanes are off.
pub fn refuse_lanes_when_disabled(enabled: bool) -> Result<(), LaneError> {
    if !enabled {
        return Err(LaneError::Disabled);
    }
    Ok(())
}

/// The lanes with a new lane `lane_id` at `cursor`, refused when it exists or the lanes are full.
pub fn create_lane(
    lanes: &[Lane],
    lane_id: &str,
    cursor: i64,
    model: &str,
    toolset: &[String],
    rc: &LoopConstants,
) -> Result<Vec<Lane>, LaneError> {
    refuse_lanes_when_disabled(rc.lanes_enabled)?;
    let mut current = ensure_main(lanes, model, toolset);
    if current.iter().any(|item| item.lane_id == lane_id) {
        return Err(LaneError::Exists);
    }
    if current.len() as i64 >= rc.lanes_max_per_session {
        return Err(LaneError::Full);
    }
    current.push(Lane::new(lane_id, cursor, model, toolset));
    Ok(current)
}

/// Lock `lane_id` for `owner`, in place.
///
/// A lane some other owner holds is `lane_locked`; a lane the list does not
/// carry is `unknown_lane`. An empty owner string counts as no owner, as a
/// falsy `locked_by` does.
pub fn acquire_lane(lanes: &mut [Lane], lane_id: &str, owner: &str) -> Result<(), LaneError> {
    let mut found = false;
    for item in lanes.iter_mut() {
        if item.lane_id != lane_id {
            continue;
        }
        found = true;
        if let Some(holder) = item.locked_by.as_deref()
            && !holder.is_empty()
            && holder != owner
        {
            return Err(LaneError::Locked);
        }
        item.locked_by = Some(owner.to_owned());
    }
    if !found {
        return Err(LaneError::Unknown);
    }
    Ok(())
}

/// Unlock `lane_id` when `owner` holds it, in place; any other lane or
/// owner leaves it as it was.
pub fn release_lane(lanes: &mut [Lane], lane_id: &str, owner: &str) {
    for item in lanes.iter_mut() {
        if item.lane_id == lane_id && item.locked_by.as_deref() == Some(owner) {
            item.locked_by = None;
        }
    }
}

/// Mark every lane named `lane_id` as diverged, in place.
pub fn mark_diverged(lanes: &mut [Lane], lane_id: &str) {
    for item in lanes.iter_mut() {
        if item.lane_id == lane_id {
            item.diverged = true;
        }
    }
}

/// A reviewer lane after diverge must not hold main's lock.
pub fn reviewer_blocks_main(lanes: &[Lane]) -> bool {
    let Some(main) = lanes.iter().find(|item| item.lane_id == MAIN) else {
        return false;
    };
    let extra = || lanes.iter().filter(|item| item.lane_id != MAIN);
    if extra().any(|item| item.diverged) && main.locked_by.is_none() {
        return false;
    }
    match main.locked_by.as_deref() {
        Some(holder) if !holder.is_empty() => {
            extra().any(|item| item.locked_by.as_deref() == Some(holder))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc(enabled: bool, max: i64) -> LoopConstants {
        LoopConstants {
            lanes_enabled: enabled,
            lanes_max_per_session: max,
            ..LoopConstants::default()
        }
    }

    fn tools(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    fn lane(id: &str) -> Lane {
        Lane::new(id, 0, "m", &[])
    }

    #[test]
    fn ensure_main_adds_main_first_with_the_given_model_and_tools() {
        let out = ensure_main(&[lane("a")], "gpt", &tools(&["x"]));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], Lane::new(MAIN, 0, "gpt", &tools(&["x"])));
        assert_eq!(out[1].lane_id, "a");
    }

    #[test]
    fn ensure_main_keeps_a_list_that_has_main() {
        let given = vec![lane("a"), lane(MAIN)];
        assert_eq!(ensure_main(&given, "gpt", &[]), given);
    }

    #[test]
    fn a_disabled_flag_refuses() {
        assert_eq!(refuse_lanes_when_disabled(false), Err(LaneError::Disabled));
        assert_eq!(refuse_lanes_when_disabled(true), Ok(()));
        assert_eq!(LaneError::Disabled.to_string(), "lanes_disabled");
    }

    #[test]
    fn create_lane_is_refused_while_lanes_are_disabled() {
        assert_eq!(
            create_lane(&[], "a", 0, "m", &[], &rc(false, 4)),
            Err(LaneError::Disabled)
        );
    }

    #[test]
    fn create_lane_adds_main_and_the_new_lane() {
        let out = create_lane(&[], "rev", 3, "m", &tools(&["t"]), &rc(true, 4)).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].lane_id, MAIN);
        assert_eq!(out[1], Lane::new("rev", 3, "m", &tools(&["t"])));
    }

    #[test]
    fn create_lane_refuses_a_duplicate_id_including_main() {
        let given = [lane("a")];
        assert_eq!(
            create_lane(&given, "a", 0, "m", &[], &rc(true, 4)),
            Err(LaneError::Exists)
        );
        assert_eq!(
            create_lane(&given, MAIN, 0, "m", &[], &rc(true, 4)),
            Err(LaneError::Exists)
        );
    }

    #[test]
    fn create_lane_refuses_past_the_cap_counting_main() {
        let given = [lane(MAIN), lane("a")];
        assert_eq!(
            create_lane(&given, "b", 0, "m", &[], &rc(true, 2)),
            Err(LaneError::Full)
        );
        assert!(create_lane(&given, "b", 0, "m", &[], &rc(true, 3)).is_ok());
    }

    #[test]
    fn the_checks_run_in_order_disabled_exists_full() {
        let given = [lane(MAIN), lane("a")];
        assert_eq!(
            create_lane(&given, "a", 0, "m", &[], &rc(true, 2)),
            Err(LaneError::Exists)
        );
    }

    #[test]
    fn acquire_locks_an_unlocked_lane_in_place() {
        let mut lanes = vec![lane(MAIN), lane("a")];
        acquire_lane(&mut lanes, "a", "o1").unwrap();
        assert_eq!(lanes[1].locked_by.as_deref(), Some("o1"));
        assert_eq!(lanes[0].locked_by, None);
    }

    #[test]
    fn acquire_by_the_holder_again_is_fine() {
        let mut lanes = vec![lane("a")];
        acquire_lane(&mut lanes, "a", "o1").unwrap();
        acquire_lane(&mut lanes, "a", "o1").unwrap();
        assert_eq!(lanes[0].locked_by.as_deref(), Some("o1"));
    }

    #[test]
    fn acquire_by_another_owner_is_locked() {
        let mut lanes = vec![lane("a")];
        acquire_lane(&mut lanes, "a", "o1").unwrap();
        assert_eq!(acquire_lane(&mut lanes, "a", "o2"), Err(LaneError::Locked));
        assert_eq!(lanes[0].locked_by.as_deref(), Some("o1"));
    }

    #[test]
    fn acquire_of_a_lane_locked_by_an_empty_owner_takes_it() {
        let mut lanes = vec![lane("a")];
        lanes[0].locked_by = Some(String::new());
        acquire_lane(&mut lanes, "a", "o2").unwrap();
        assert_eq!(lanes[0].locked_by.as_deref(), Some("o2"));
    }

    #[test]
    fn acquire_of_an_unknown_lane_fails() {
        let mut lanes = vec![lane("a")];
        assert_eq!(acquire_lane(&mut lanes, "zz", "o"), Err(LaneError::Unknown));
        assert_eq!(acquire_lane(&mut [], "a", "o"), Err(LaneError::Unknown));
    }

    #[test]
    fn release_by_the_holder_unlocks() {
        let mut lanes = vec![lane("a")];
        acquire_lane(&mut lanes, "a", "o1").unwrap();
        release_lane(&mut lanes, "a", "o1");
        assert_eq!(lanes[0].locked_by, None);
    }

    #[test]
    fn release_by_another_owner_or_of_another_lane_changes_nothing() {
        let mut lanes = vec![lane("a"), lane("b")];
        acquire_lane(&mut lanes, "a", "o1").unwrap();
        release_lane(&mut lanes, "a", "o2");
        release_lane(&mut lanes, "b", "o1");
        release_lane(&mut lanes, "nope", "o1");
        assert_eq!(lanes[0].locked_by.as_deref(), Some("o1"));
        assert_eq!(lanes[1].locked_by, None);
    }

    #[test]
    fn mark_diverged_marks_only_the_named_lane() {
        let mut lanes = vec![lane("a"), lane("b")];
        mark_diverged(&mut lanes, "b");
        mark_diverged(&mut lanes, "missing");
        assert!(!lanes[0].diverged);
        assert!(lanes[1].diverged);
    }

    #[test]
    fn reviewer_blocks_main_is_false_without_main() {
        assert!(!reviewer_blocks_main(&[lane("a")]));
        assert!(!reviewer_blocks_main(&[]));
    }

    #[test]
    fn reviewer_blocks_main_is_false_when_main_is_unlocked() {
        let mut lanes = vec![lane(MAIN), lane("a")];
        lanes[1].locked_by = Some("o".to_owned());
        assert!(!reviewer_blocks_main(&lanes));
        lanes[1].diverged = true;
        assert!(!reviewer_blocks_main(&lanes));
    }

    #[test]
    fn reviewer_blocks_main_when_an_extra_lane_has_the_owner_of_main() {
        let mut lanes = vec![lane(MAIN), lane("a")];
        lanes[0].locked_by = Some("o".to_owned());
        lanes[1].locked_by = Some("o".to_owned());
        assert!(reviewer_blocks_main(&lanes));
        lanes[1].locked_by = Some("p".to_owned());
        assert!(!reviewer_blocks_main(&lanes));
    }

    #[test]
    fn a_diverged_extra_lane_with_main_locked_does_not_decide_alone() {
        let mut lanes = vec![lane(MAIN), lane("a")];
        lanes[0].locked_by = Some("o".to_owned());
        lanes[1].diverged = true;
        assert!(!reviewer_blocks_main(&lanes));
    }

    #[test]
    fn an_empty_main_owner_blocks_nothing() {
        let mut lanes = vec![lane(MAIN), lane("a")];
        lanes[0].locked_by = Some(String::new());
        lanes[1].locked_by = Some(String::new());
        assert!(!reviewer_blocks_main(&lanes));
    }

    #[test]
    fn to_dict_lists_the_toolset_and_the_lock() {
        let mut item = Lane::new("a", 2, "m", &tools(&["x", "y"]));
        item.locked_by = Some("o".to_owned());
        let dict = item.to_dict();
        assert_eq!(
            dict.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "lane_id",
                "cursor",
                "model",
                "toolset",
                "locked_by",
                "diverged"
            ]
        );
        assert_eq!(dict["toolset"], serde_json::json!(["x", "y"]));
        assert_eq!(dict["locked_by"], serde_json::json!("o"));
        assert_eq!(lane("b").to_dict()["locked_by"], Value::Null);
    }
}
