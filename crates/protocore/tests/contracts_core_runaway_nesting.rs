// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `reject_runaway_nesting` walks a mapping without making a path for each
//! value, and names the path of the one that is too deep.

use protocore::constants::MAX_DATA_NESTING_DEPTH;
use protocore::contracts::types::reject_runaway_nesting;
use serde_json::{Map, Value, json};

fn nested(levels: usize) -> Map<String, Value> {
    let mut inner = json!(1);
    for _ in 1..levels {
        inner = json!({ "a": inner });
    }
    let mut out = Map::new();
    out.insert("k".to_string(), inner);
    out
}

#[test]
fn an_empty_mapping_and_a_flat_one_pass() {
    assert!(reject_runaway_nesting(&Map::new(), "F").is_ok());
    let flat = json!({"a": 1, "b": [1, 2, {"c": 3}], "d": "x"});
    assert!(reject_runaway_nesting(flat.as_object().unwrap(), "F").is_ok());
}

#[test]
fn the_last_depth_below_the_limit_passes_and_the_limit_is_refused_with_its_path() {
    assert!(reject_runaway_nesting(&nested(MAX_DATA_NESTING_DEPTH), "F").is_ok());
    let error = reject_runaway_nesting(&nested(MAX_DATA_NESTING_DEPTH + 1), "F").unwrap_err();
    assert!(
        error.starts_with(&format!(
            "F is nested deeper than {MAX_DATA_NESTING_DEPTH} levels"
        )),
        "{error}"
    );
    assert!(error.contains("gave up at F.k.a"), "{error}");
}

#[test]
fn a_list_counts_as_a_level_and_names_its_index() {
    let mut inner = json!([1]);
    for _ in 0..MAX_DATA_NESTING_DEPTH {
        inner = json!([inner]);
    }
    let mut map = Map::new();
    map.insert("k".to_string(), inner);
    let error = reject_runaway_nesting(&map, "F").unwrap_err();
    assert!(error.contains("gave up at F.k[0][0]"), "{error}");
}
