// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Splitting a tool result into what the model reads and what a reader sees.
//!
//! A result can be far larger than the model needs to act on it and still be
//! exactly what a person wants to look at. The model gets a bounded body with
//! a pointer where the rest went; the whole thing travels beside it in the
//! details, which never reach the next request.

use indexmap::IndexMap;
use serde_json::Value;

use crate::contracts::runtime_constants::RuntimeConstants;

/// Split one result into the body the model reads and the details beside it.
///
/// With the feature off the content passes through and there are no details
/// at all. Within the bound the content is unchanged but the details carry the
/// full copy, so a reader always has the whole thing.
pub fn split_result(
    content: &str,
    rc: &RuntimeConstants,
    details: Option<&IndexMap<String, Value>>,
) -> (String, Option<IndexMap<String, Value>>) {
    if !rc.tool_result_split_enabled {
        return (content.to_string(), None);
    }
    let limit = usize::try_from(rc.tool_result_content_max_chars).unwrap_or(0);
    let length = content.chars().count();
    let mut payload: IndexMap<String, Value> = details.cloned().unwrap_or_default();
    if length <= limit {
        payload
            .entry("full_content".to_string())
            .or_insert_with(|| Value::from(content));
        return (content.to_string(), Some(payload));
    }
    let dropped = length - limit;
    let kept: String = content.chars().take(limit).collect();
    let model = format!("{kept}\n[truncated {dropped} chars; full result in details]");
    payload.insert("full_content".to_string(), Value::from(content));
    payload.insert("truncated_chars".to_string(), Value::from(dropped as i64));
    (model, Some(payload))
}

/// The body the next request carries, which never includes the details.
pub fn llm_content_only(content: &str) -> String {
    content.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed(limit: i64) -> RuntimeConstants {
        let mut rc = RuntimeConstants::default();
        rc.tool_result_split_enabled = true;
        rc.tool_result_content_max_chars = limit;
        rc
    }

    #[test]
    fn the_feature_off_passes_the_content_through() {
        let rc = RuntimeConstants::default();
        let (content, details) = split_result("body", &rc, None);
        assert_eq!(content, "body");
        assert!(details.is_none());
    }

    #[test]
    fn within_the_bound_the_details_still_carry_the_whole_thing() {
        let (content, details) = split_result("body", &armed(10), None);
        assert_eq!(content, "body");
        assert_eq!(
            details.expect("details")["full_content"],
            Value::from("body")
        );
    }

    #[test]
    fn past_the_bound_the_body_points_at_the_details() {
        let (content, details) = split_result("abcdefghij", &armed(4), None);
        assert_eq!(content, "abcd\n[truncated 6 chars; full result in details]");
        let details = details.expect("details");
        assert_eq!(details["truncated_chars"], Value::from(6));
        assert_eq!(details["full_content"], Value::from("abcdefghij"));
    }

    #[test]
    fn a_caller_supplied_full_content_is_left_alone_within_the_bound() {
        let mut given: IndexMap<String, Value> = IndexMap::new();
        given.insert("full_content".to_string(), Value::from("elsewhere"));
        let (_content, details) = split_result("body", &armed(10), Some(&given));
        assert_eq!(
            details.expect("details")["full_content"],
            Value::from("elsewhere")
        );
    }

    #[test]
    fn the_bound_counts_characters_not_bytes() {
        let text = "\u{43f}\u{440}\u{438}\u{432}\u{435}\u{442}";
        let (content, _details) = split_result(text, &armed(3), None);
        assert!(content.starts_with("\u{43f}\u{440}\u{438}\n[truncated 3 chars"));
    }
}
