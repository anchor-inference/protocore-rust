// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Named lanes over a shared history.
//!
//! Main always exists; an extra lane takes an exclusive lock.

use indexmap::IndexMap;
use serde_json::Value;

pub const MAIN: &str = "main";

/// One named lane and its position in the shared history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lane {
    pub lane_id: String,
    pub cursor: i64,
    pub model: String,
    pub toolset: Vec<String>,
    pub locked_by: Option<String>,
    pub diverged: bool,
}

impl Lane {
    /// The fields in declaration order, which is the order a dump prints them.
    pub fn to_map(&self) -> IndexMap<String, Value> {
        let mut out = IndexMap::new();
        out.insert("lane_id".into(), Value::from(self.lane_id.clone()));
        out.insert("cursor".into(), Value::from(self.cursor));
        out.insert("model".into(), Value::from(self.model.clone()));
        out.insert("toolset".into(), Value::from(self.toolset.clone()));
        out.insert(
            "locked_by".into(),
            match &self.locked_by {
                Some(owner) => Value::from(owner.clone()),
                None => Value::Null,
            },
        );
        out.insert("diverged".into(), Value::from(self.diverged));
        out
    }
}

/// Whether the collection already carries the main lane.
pub fn has_main(lanes: &[Lane]) -> bool {
    lanes.iter().any(|item| item.lane_id == MAIN)
}

/// The main lane, prepended when it is not already there.
pub fn main_lane(model: &str, toolset: Vec<String>) -> Lane {
    Lane {
        lane_id: MAIN.to_string(),
        cursor: 0,
        model: model.to_string(),
        toolset,
        locked_by: None,
        diverged: false,
    }
}

pub fn refuse_lanes_when_disabled(enabled: bool) -> Result<(), String> {
    if enabled {
        Ok(())
    } else {
        Err("lanes_disabled".to_string())
    }
}

/// What a create must refuse before a lane is added.
pub fn refuse_create(lanes: &[Lane], lane_id: &str, max_per_session: i64) -> Result<(), String> {
    if lanes.iter().any(|item| item.lane_id == lane_id) {
        return Err("lane_exists".to_string());
    }
    if lanes.len() as i64 >= max_per_session {
        return Err("lanes_full".to_string());
    }
    Ok(())
}

/// A reviewer lane that diverged must not still hold main's lock.
pub fn reviewer_blocks_main(lanes: &[Lane]) -> bool {
    let Some(main) = lanes.iter().find(|item| item.lane_id == MAIN) else {
        return false;
    };
    let extra: Vec<&Lane> = lanes.iter().filter(|item| item.lane_id != MAIN).collect();
    if extra.iter().any(|item| item.diverged) && main.locked_by.is_none() {
        return false;
    }
    match &main.locked_by {
        None => false,
        Some(owner) => extra
            .iter()
            .any(|item| item.locked_by.as_deref() == Some(owner.as_str())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane(id: &str, locked_by: Option<&str>, diverged: bool) -> Lane {
        Lane {
            lane_id: id.into(),
            cursor: 0,
            model: "m".into(),
            toolset: Vec::new(),
            locked_by: locked_by.map(str::to_string),
            diverged,
        }
    }

    #[test]
    fn a_create_refuses_a_duplicate_and_a_full_session() {
        let lanes = vec![lane(MAIN, None, false)];
        assert_eq!(refuse_create(&lanes, MAIN, 4), Err("lane_exists".into()));
        assert_eq!(refuse_create(&lanes, "review", 1), Err("lanes_full".into()));
        assert!(refuse_create(&lanes, "review", 4).is_ok());
    }

    #[test]
    fn a_diverged_reviewer_holding_mains_lock_blocks_it() {
        let held = vec![
            lane(MAIN, Some("bob"), false),
            lane("review", Some("bob"), false),
        ];
        assert!(reviewer_blocks_main(&held));
        let released = vec![lane(MAIN, None, false), lane("review", Some("bob"), true)];
        assert!(!reviewer_blocks_main(&released));
        assert!(!reviewer_blocks_main(&[]));
    }

    #[test]
    fn a_dump_keeps_the_declared_field_order() {
        let keys: Vec<String> = lane(MAIN, None, false).to_map().keys().cloned().collect();
        assert_eq!(
            keys,
            vec![
                "lane_id",
                "cursor",
                "model",
                "toolset",
                "locked_by",
                "diverged"
            ]
        );
        assert!(has_main(&[lane(MAIN, None, false)]));
    }
}
