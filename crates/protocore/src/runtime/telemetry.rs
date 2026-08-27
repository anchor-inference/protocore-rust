// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Spans, named from a closed set.
//!
//! A span's name is what a metric is grouped by, so it comes from a fixed
//! list; everything that identifies one particular run stays an attribute,
//! where it costs a label rather than a whole new series.

use indexmap::IndexMap;
use serde_json::Value;

use crate::contracts::runtime_constants::RuntimeConstants;

/// Every name a span may carry.
pub const SPAN_NAMES: [&str; 6] = ["run", "turn", "step", "tool", "compact", "hook"];

/// One span: a name from the closed set and whatever identifies this instance.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Span {
    pub name: String,
    pub attributes: IndexMap<String, Value>,
}

impl Span {
    pub fn to_map(&self) -> IndexMap<String, Value> {
        let mut out: IndexMap<String, Value> = IndexMap::new();
        out.insert("name".to_string(), Value::from(self.name.clone()));
        out.insert(
            "attributes".to_string(),
            Value::Object(
                self.attributes
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            ),
        );
        out
    }
}

/// Open a span, or nothing while spans are off.
///
/// A name outside the closed set is refused rather than recorded: a typo
/// would otherwise become a series of its own.
pub fn start_span(
    name: &str,
    rc: &RuntimeConstants,
    attributes: IndexMap<String, Value>,
) -> Result<Option<Span>, String> {
    if !rc.telemetry_spans_enabled {
        return Ok(None);
    }
    if !SPAN_NAMES.contains(&name) {
        return Err("unknown_span".to_string());
    }
    Ok(Some(Span {
        name: name.to_string(),
        attributes,
    }))
}

/// Mark a span as belonging to a recovery, naming the intent it recovers.
pub fn mark_recovery(span: Option<Span>, intent_id: &str) -> Option<Span> {
    let mut span = span?;
    span.attributes
        .insert("recovery".to_string(), Value::Bool(true));
    span.attributes
        .insert("intent_id".to_string(), Value::from(intent_id));
    Some(span)
}

/// Whether this attribute is safe to promote to a metric label.
///
/// The four that are not are the ones with an unbounded number of values.
pub fn is_prometheus_safe_label(key: &str) -> bool {
    !matches!(key, "session_id" | "lane_id" | "operation_id" | "run_id")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> RuntimeConstants {
        let mut rc = RuntimeConstants::default();
        rc.telemetry_spans_enabled = true;
        rc
    }

    #[test]
    fn spans_off_open_nothing() {
        let rc = RuntimeConstants::default();
        assert!(start_span("tool", &rc, IndexMap::new()).unwrap().is_none());
    }

    #[test]
    fn a_name_outside_the_set_is_refused() {
        assert_eq!(
            start_span("whatever", &armed(), IndexMap::new()).unwrap_err(),
            "unknown_span"
        );
    }

    #[test]
    fn a_recovery_mark_names_the_intent_it_recovers() {
        let span = start_span("tool", &armed(), IndexMap::new()).unwrap();
        let marked = mark_recovery(span, "op-1").expect("a span");
        assert_eq!(marked.attributes["recovery"], Value::Bool(true));
        assert_eq!(marked.attributes["intent_id"], Value::from("op-1"));
        assert_eq!(marked.to_map()["name"], Value::from("tool"));
    }

    #[test]
    fn nothing_marks_as_nothing() {
        assert!(mark_recovery(None, "op-1").is_none());
    }

    #[test]
    fn the_unbounded_identifiers_are_not_labels() {
        assert!(!is_prometheus_safe_label("run_id"));
        assert!(is_prometheus_safe_label("tool"));
    }
}
