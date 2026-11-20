// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/manifest_diff.py @ 0e80b0c.
//!
//! Which part of a request moved between two provider calls: the model, the
//! tool catalogue and the system prompt by digest, the history message by
//! message (bodies inline in the manifest or supplied by the host), in the
//! order a prompt cache reads a request. The volatile suffix a request
//! declares is left out of the history on both sides.
//!
//! Message bodies are compared as Python compares what `json.loads` returns
//! ([`crate::json_utils::Value`]); a host holding them as its own objects
//! uses [`first_difference`] with its own comparison.

use crate::contracts::observability::{ManifestValue, RequestManifest};
use crate::contracts::turn_context::VOLATILE_SUFFIX_MESSAGES_EXTRA_KEY;
use crate::json_utils::decode::{LoadsError, loads_bytes};
use crate::json_utils::value::{Key, Value};

/// The prefix parts in the order a prompt cache reads a request.
pub const PREFIX_ORDER: [&str; 4] = ["model", "tools", "system_prompt", "messages"];
/// The parts that are not part of any prefix.
pub const OTHER_PARTS: [&str; 5] = [
    "extra",
    "max_tokens",
    "temperature",
    "constants",
    "provider_chain",
];

/// The words `describe` names a prefix part with (`_PART_WORDS`).
pub fn part_words(part: &str) -> &'static str {
    match part {
        "model" => "the model",
        "tools" => "the tool catalogue",
        "system_prompt" => "the system prompt",
        "messages" => "the history",
        _ => "",
    }
}

/// What changed from one request to the next (`ManifestDiff`, a frozen
/// dataclass).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ManifestDiff {
    /// The parts of the request that changed.
    pub changed: Vec<String>,
    /// The first part whose change breaks the provider's prompt cache, when one does.
    pub prefix_break: Option<String>,
    /// The first message that changed, by index.
    pub first_changed_message: Option<i64>,
    /// Whether the previous request's messages were known to compare with.
    pub history_known: bool,
}

impl ManifestDiff {
    /// `describe()`: one line for a log or a status view.
    pub fn describe(&self) -> String {
        let head = match self.prefix_break.as_deref() {
            None => {
                if !self.history_known && self.changed.iter().any(|part| part == "messages") {
                    "prefix kept up to the history; whether the history only grew is unknown"
                        .to_string()
                } else {
                    "prefix kept".to_string()
                }
            }
            Some("messages") => format!(
                "prefix broken in the history at message {}",
                self.first_changed_message
                    .map_or_else(|| "None".to_string(), |index| index.to_string())
            ),
            Some(part) => format!("prefix broken by {}", part_words(part)),
        };
        let others: Vec<&str> = self
            .changed
            .iter()
            .map(String::as_str)
            .filter(|part| Some(*part) != self.prefix_break.as_deref())
            .collect();
        if others.is_empty() {
            head
        } else {
            format!("{head}; also changed: {}", others.join(", "))
        }
    }
}

/// Message bodies as a sink stored them or decoded (`MessageBodies`).
#[non_exhaustive]
pub enum MessageBodies<'a> {
    /// The canonical JSON, `bytes` or `str`.
    Json(&'a [u8]),
    /// Already decoded.
    Decoded(Vec<Value>),
}

/// The UTF-8 byte-order mark `json.loads` of `bytes` reads past.
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

/// `_decode`: the bodies as a list, `None` when the document is not one.
pub fn decode_bodies(bodies: MessageBodies<'_>) -> Result<Option<Vec<Value>>, LoadsError> {
    match bodies {
        MessageBodies::Decoded(items) => Ok(Some(items)),
        MessageBodies::Json(text) => {
            let text = text.strip_prefix(UTF8_BOM).unwrap_or(text);
            Ok(loads_bytes(text)?.into_list().ok())
        }
    }
}

fn inline(value: &ManifestValue) -> Result<Option<Vec<Value>>, LoadsError> {
    match value.inline.as_deref() {
        Some(text) => decode_bodies(MessageBodies::Json(text.as_bytes())),
        None => Ok(None),
    }
}

/// `_volatile_suffix`: how many trailing messages the request declared
/// volatile; a `bool` counts as the `int` it is in Python.
pub fn volatile_suffix(manifest: &RequestManifest) -> Result<i64, LoadsError> {
    let Some(text) = manifest.extra.inline.as_deref() else {
        return Ok(0);
    };
    let Ok(extra) = loads_bytes(text.as_bytes())?.into_dict() else {
        return Ok(0);
    };
    let key = Key::Str(VOLATILE_SUFFIX_MESSAGES_EXTRA_KEY.into());
    Ok(match extra.get(&key) {
        Some(Value::Bool(true)) => 1,
        Some(Value::Int(count)) => match count.as_i64() {
            Some(count) if count > 0 => count,
            Some(_) => 0,
            // A count past i64 is larger than any history.
            None if !count.is_negative() => i64::MAX,
            None => 0,
        },
        _ => 0,
    })
}

/// `seq[:len(seq) - suffix]` with Python's slice rules: the length kept.
pub fn stable_len(len: usize, suffix: i64) -> usize {
    let len_i = i64::try_from(len).unwrap_or(i64::MAX);
    let stop = len_i.saturating_sub(suffix);
    let stop = if stop < 0 {
        (len_i + stop).max(0)
    } else {
        stop
    };
    usize::try_from(stop).unwrap_or(usize::MAX).min(len)
}

/// `_first_difference`: the first index where `previous` stops being a
/// prefix of `current`; `differs(i)` is `current[i] != previous[i]`.
pub fn first_difference<E>(
    previous_len: usize,
    current_len: usize,
    mut differs: impl FnMut(usize) -> Result<bool, E>,
) -> Result<Option<usize>, E> {
    for index in 0..previous_len {
        if index >= current_len || differs(index)? {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

/// `Optional[float] != Optional[float]` as Python answers it.
fn temperature_differs(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some(x), Some(y)) => x != y,
        _ => true,
    }
}

/// The parts whose recorded values differ, prefix parts first in cache
/// order.
pub fn changed_parts(previous: &RequestManifest, current: &RequestManifest) -> Vec<String> {
    let mut changed: Vec<&str> = Vec::new();
    if previous.model != current.model {
        changed.push("model");
    }
    for (slot, before, after) in [
        ("tools", &previous.tools, &current.tools),
        (
            "system_prompt",
            &previous.system_prompt,
            &current.system_prompt,
        ),
        ("messages", &previous.messages, &current.messages),
    ] {
        if before.sha256 != after.sha256 {
            changed.push(slot);
        }
    }
    if previous.extra.sha256 != current.extra.sha256 {
        changed.push("extra");
    }
    if previous.max_tokens != current.max_tokens {
        changed.push("max_tokens");
    }
    if temperature_differs(previous.temperature, current.temperature) {
        changed.push("temperature");
    }
    if previous.constants_sha256 != current.constants_sha256 {
        changed.push("constants");
    }
    if (
        previous.provider_chain_position,
        &previous.provider_chain_model,
    ) != (
        current.provider_chain_position,
        &current.provider_chain_model,
    ) {
        changed.push("provider_chain");
    }
    PREFIX_ORDER
        .iter()
        .chain(OTHER_PARTS.iter())
        .filter(|part| changed.contains(part))
        .map(|part| (*part).to_string())
        .collect()
}

/// The diff from the ordered parts, the first changed message, and whether
/// both histories were known.
pub fn conclude(
    ordered: Vec<String>,
    first_changed: Option<usize>,
    history_known: bool,
) -> ManifestDiff {
    let mut prefix_break = ["model", "tools", "system_prompt"]
        .iter()
        .find(|part| ordered.iter().any(|have| have == *part))
        .map(|part| (*part).to_string());
    if prefix_break.is_none() && first_changed.is_some() {
        prefix_break = Some("messages".to_string());
    }
    let messages_changed = ordered.iter().any(|part| part == "messages");
    ManifestDiff {
        changed: ordered,
        prefix_break,
        first_changed_message: first_changed.map(|index| i64::try_from(index).unwrap_or(i64::MAX)),
        history_known: history_known || !messages_changed,
    }
}

/// `diff_request_manifests(previous, current, *, previous_messages=None,
/// current_messages=None)`.
pub fn diff_request_manifests(
    previous: &RequestManifest,
    current: &RequestManifest,
    previous_messages: Option<MessageBodies<'_>>,
    current_messages: Option<MessageBodies<'_>>,
) -> Result<ManifestDiff, LoadsError> {
    let ordered = changed_parts(previous, current);
    let before = match previous_messages {
        Some(bodies) => decode_bodies(bodies)?,
        None => inline(&previous.messages)?,
    };
    let after = match current_messages {
        Some(bodies) => decode_bodies(bodies)?,
        None => inline(&current.messages)?,
    };
    let history_known = before.is_some() && after.is_some();
    let mut first_changed = None;
    if ordered.iter().any(|part| part == "messages")
        && let (Some(before), Some(after)) = (&before, &after)
    {
        let stable_before = stable_len(before.len(), volatile_suffix(previous)?);
        let stable_after = stable_len(after.len(), volatile_suffix(current)?);
        first_changed = first_difference::<LoadsError>(stable_before, stable_after, |index| {
            Ok(after[index] != before[index])
        })?;
    }
    Ok(conclude(ordered, first_changed, history_known))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_follow_python() {
        assert_eq!(stable_len(5, 0), 5);
        assert_eq!(stable_len(5, 2), 3);
        assert_eq!(stable_len(3, 4), 2);
        assert_eq!(stable_len(3, 9), 0);
    }

    #[test]
    fn describe_names_the_break_and_the_rest() {
        let diff = conclude(vec!["tools".into(), "messages".into()], None, false);
        assert_eq!(
            diff.describe(),
            "prefix broken by the tool catalogue; also changed: messages"
        );
        let diff = conclude(vec!["messages".into()], Some(3), true);
        assert_eq!(diff.describe(), "prefix broken in the history at message 3");
        let diff = conclude(vec!["messages".into()], None, false);
        assert!(!diff.history_known);
        assert!(diff.describe().contains("unknown"));
        assert_eq!(conclude(Vec::new(), None, false).describe(), "prefix kept");
    }
}
