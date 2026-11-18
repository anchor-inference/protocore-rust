// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/telemetry.py @ 5e0f073.
//!
//! Low-cardinality span names; high-cardinality ids stay attributes.

use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;

/// The names a telemetry span may have.
pub const SPAN_NAMES: [&str; 6] = ["run", "turn", "step", "tool", "compact", "hook"];

/// A span name outside [`SPAN_NAMES`] (`ValueError("unknown_span")`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown_span")]
pub struct UnknownSpan;

/// One telemetry span: its name and attributes.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    /// The span's name (one of `SPAN_NAMES`).
    pub name: String,
    /// Its attributes.
    pub attributes: Map<String, Value>,
}

impl Span {
    /// The span as the JSON object the reference writes.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("name".to_owned(), Value::from(self.name.clone()));
        out.insert(
            "attributes".to_owned(),
            Value::Object(self.attributes.clone()),
        );
        out
    }
}

/// A span of `name` carrying `attributes`, or `None` while
/// `telemetry_spans_enabled` is off - the name is not even checked then.
pub fn start_span(
    name: &str,
    rc: &LoopConstants,
    attributes: Map<String, Value>,
) -> Result<Option<Span>, UnknownSpan> {
    if !rc.telemetry_spans_enabled {
        return Ok(None);
    }
    if !SPAN_NAMES.contains(&name) {
        return Err(UnknownSpan);
    }
    Ok(Some(Span {
        name: name.to_owned(),
        attributes,
    }))
}

/// Mark the span as a recovery of `intent_id`; no span is none.
pub fn mark_recovery(span: Option<Span>, intent_id: &str) -> Option<Span> {
    let mut span = span?;
    span.attributes
        .insert("recovery".to_owned(), Value::Bool(true));
    span.attributes
        .insert("intent_id".to_owned(), Value::from(intent_id));
    Some(span)
}

/// Whether `key` may be a Prometheus label: bounded in cardinality and not personal.
pub fn is_prometheus_safe_label(key: &str) -> bool {
    !matches!(key, "session_id" | "lane_id" | "operation_id" | "run_id")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rc(enabled: bool) -> LoopConstants {
        LoopConstants {
            telemetry_spans_enabled: enabled,
            ..LoopConstants::default()
        }
    }

    fn attrs() -> Map<String, Value> {
        json!({"run_id": "r1", "n": 3}).as_object().unwrap().clone()
    }

    #[test]
    fn the_span_names_are_the_six_low_cardinality_ones() {
        assert_eq!(
            SPAN_NAMES,
            ["run", "turn", "step", "tool", "compact", "hook"]
        );
    }

    #[test]
    fn a_disabled_flag_starts_no_span_and_checks_no_name() {
        assert_eq!(start_span("run", &rc(false), attrs()), Ok(None));
        assert_eq!(start_span("bogus", &rc(false), attrs()), Ok(None));
    }

    #[test]
    fn an_unknown_name_is_refused_when_enabled() {
        assert_eq!(start_span("bogus", &rc(true), attrs()), Err(UnknownSpan));
        assert_eq!(UnknownSpan.to_string(), "unknown_span");
    }

    #[test]
    fn a_span_carries_its_attributes() {
        let span = start_span("tool", &rc(true), attrs()).unwrap().unwrap();
        assert_eq!(span.name, "tool");
        assert_eq!(span.attributes["n"], json!(3));
        assert_eq!(
            span.to_dict()["attributes"],
            json!({"run_id": "r1", "n": 3})
        );
    }

    #[test]
    fn every_span_name_is_accepted() {
        for name in SPAN_NAMES {
            assert!(start_span(name, &rc(true), Map::new()).unwrap().is_some());
        }
    }

    #[test]
    fn mark_recovery_stamps_the_span_and_none_stays_none() {
        assert_eq!(mark_recovery(None, "i"), None);
        let span = start_span("run", &rc(true), Map::new()).unwrap();
        let marked = mark_recovery(span, "int-1").unwrap();
        assert_eq!(marked.attributes["recovery"], json!(true));
        assert_eq!(marked.attributes["intent_id"], json!("int-1"));
    }

    #[test]
    fn id_labels_are_not_prometheus_safe() {
        for key in ["session_id", "lane_id", "operation_id", "run_id"] {
            assert!(!is_prometheus_safe_label(key));
        }
        assert!(is_prometheus_safe_label("tool"));
        assert!(is_prometheus_safe_label(""));
    }
}
