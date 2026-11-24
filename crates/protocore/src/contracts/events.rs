// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/events.py @ 0e80b0c: which events a
//! stream keeps for replay, and the payload members a store may keep once
//! under a digest. `IEventStream` is a port trait.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::contracts::types::{is_truthy, str_enum};

/// Base of the event-stream domain errors (`EventStreamError`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct EventStreamError(pub String);

str_enum!(
    /// Whether a stream has to keep an event for replay.
    EventDurability {
        /// Kept: a subscriber that reconnects is replayed it.
        Durable = "durable",
        /// Fanned out to whoever is subscribed, then free to drop. What it carried reaches durable
        /// state another way, so a replay without it is complete.
        LiveOnly = "live_only",
    }
);

/// Events a stream only forwards live.
pub const LIVE_ONLY_EVENT_NAMES: &[&str] = &["content_block_delta", "tool_use_input_delta"];

/// Whether the event called `name` must be kept for replay.
pub fn event_durability(name: &str, live_only: &[&str]) -> EventDurability {
    if live_only.contains(&name) {
        EventDurability::LiveOnly
    } else {
        EventDurability::Durable
    }
}

/// Where the runtime names the tool surface an advertisement describes, and whether this
/// advertisement carries the descriptions. Spelled here so a store and the runtime read and write
/// the same keys.
pub const TOOL_SURFACE_DIGEST_FIELD: &str = "tool_surface_digest";
/// The member of an advertisement that says whether it carries the tool descriptions.
pub const TOOL_SURFACE_DESCRIBED_FIELD: &str = "tool_surface_described";

/// One payload member a store may keep once, under a digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ByReferenceField {
    /// The member whose value repeats across events.
    pub field: &'static str,
    /// A member in which the emitter names the value's digest itself. The emitter's name wins over
    /// one computed here, so a complete and an abridged copy of one value land on one key.
    pub digest_field: Option<&'static str>,
    /// A boolean member that is `False` when this event carries an abridged copy of the value.
    /// Absent means complete.
    pub complete_field: Option<&'static str>,
}

/// The events whose payload carries a member kept by reference.
pub const BY_REFERENCE_EVENTS: &[(&str, ByReferenceField)] = &[(
    "tool_surface_advertised",
    ByReferenceField {
        field: "tools",
        digest_field: Some(TOOL_SURFACE_DIGEST_FIELD),
        complete_field: Some(TOOL_SURFACE_DESCRIBED_FIELD),
    },
)];

/// An event's payload split into what a row keeps and what is kept once.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct PayloadReference {
    /// The payload to store with the event: the referenced member replaced by `{"digest": ...,
    /// "count": ...}`, everything else as it was.
    pub payload: Map<String, Value>,
    /// The member that was replaced.
    pub field: String,
    /// The key the value is kept under.
    pub digest: String,
    /// The value to keep under `digest`.
    pub value: Value,
    /// Whether `value` is the full copy. A store writes a complete value over whatever it holds for
    /// the digest, and an abridged one only where it holds nothing: an abridged copy must never
    /// replace the full one.
    pub complete: bool,
}

/// Split the payload of an event called `name` for a store that keeps the
/// by-reference member once: the row gets `{"digest", "count"}` instead.
/// `None` when the event has no such member or the payload lacks it.
pub fn payload_by_reference(
    name: &str,
    payload: &Map<String, Value>,
    fields: &[(&str, ByReferenceField)],
) -> Option<PayloadReference> {
    let spec = fields
        .iter()
        .find(|(event, _)| *event == name)
        .map(|(_, spec)| *spec)?;
    let value = payload
        .get(spec.field)
        .filter(|value| !value.is_null())?
        .clone();
    let named = spec
        .digest_field
        .and_then(|field| payload.get(field))
        .filter(|named| is_truthy(named));
    let digest = match named {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => {
            if *flag {
                "True".into()
            } else {
                "False".into()
            }
        }
        Some(other) => crate::json_utils::marker::text(other),
        None => {
            let body = crate::json_utils::dumps_serde(
                &value,
                crate::json_utils::DumpOptions::compact().sorted(),
            );
            Sha256::digest(body.as_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        }
    };
    let complete = match spec.complete_field {
        Some(field) => payload.get(field).is_none_or(is_truthy),
        None => true,
    };
    let count = match &value {
        Value::Array(items) => items.len(),
        Value::Object(map) => map.len(),
        _ => 1,
    };
    let mut row = payload.clone();
    let mut reference = Map::new();
    reference.insert("digest".into(), Value::String(digest.clone()));
    reference.insert("count".into(), Value::from(count));
    row.insert(spec.field.to_owned(), Value::Object(reference));
    Some(PayloadReference {
        payload: row,
        field: spec.field.to_owned(),
        digest,
        value,
        complete,
    })
}
