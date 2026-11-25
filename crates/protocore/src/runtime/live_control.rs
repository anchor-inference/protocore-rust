// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/live_control.py @ 5e0f073.
//!
//! The steer and follow-up queues, the placement of queued items as one
//! user message, the live thinking check, and the bookkeeping that lets a
//! host's durable copy of the queues tell a placed item from one it took
//! back or one that arrived after the engine's last read ([`QueueSync`]).
//!
//! A queue entry is what a host or a store wrote: a dict, a
//! [`QueuedPrompt`], or some other object of which only its `text` is read
//! ([`QueueEntry`]). The engine keeps its queues and their bookkeeping in
//! its [`LiveQueues`] slot (`_steer_queue`, `_follow_up_queue`,
//! `_queue_sync`); the functions over an engine are methods of it.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::contracts::runtime_constants::{LoopConstants, QueueDrainMode};
use crate::contracts::types::{
    ContentBlock, IMAGE_REFS_METADATA_KEY, ImageRefBlock, Message, MessageRole,
    QUEUED_ITEMS_METADATA_KEY, TextBlock,
};
use crate::runtime::skill_index::py_strip;

/// `QueueKind` `"steer"`.
pub const KIND_STEER: &str = "steer";
/// `QueueKind` `"follow_up"`.
pub const KIND_FOLLOW_UP: &str = "follow_up";
/// The prefix of a minted item id (`f"q_{uuid4().hex[:12]}"`).
pub const QUEUED_ID_PREFIX: &str = "q_";
/// How many hex digits of the uuid a minted id keeps.
pub const QUEUED_ID_HEX_DIGITS: usize = 12;
/// The run modes `validate_thinking_for_mode` accepts.
pub const RUN_MODE_DIRECT: &str = "direct";
/// The run mode whose turns plan first.
pub const RUN_MODE_DEEP: &str = "deep";

/// `QueuedPrompt` (slots dataclass): one pending steer or follow-up item.
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedPrompt {
    /// The item's id.
    pub id: String,
    /// `"steer"` or `"follow_up"`, or whatever a store wrote there.
    pub kind: Value,
    /// Its text.
    pub text: String,
    /// Its attachments (image references), as JSON.
    pub attachments: Vec<Value>,
}

impl QueuedPrompt {
    /// `to_dict()`.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("id".into(), Value::from(self.id.clone()));
        out.insert("kind".into(), self.kind.clone());
        out.insert("text".into(), Value::from(self.text.clone()));
        out.insert("attachments".into(), Value::Array(self.attachments.clone()));
        out
    }

    /// `QueuedPrompt.from_dict(raw)`: `KeyError` names a missing `id` or
    /// `kind`.
    pub fn from_dict(raw: &Map<String, Value>) -> Result<Self, MissingKey> {
        let id = raw.get("id").ok_or(MissingKey("id"))?;
        let kind = raw.get("kind").ok_or(MissingKey("kind"))?;
        Ok(Self {
            id: py_str(id),
            kind: kind.clone(),
            text: or_empty_str(raw.get("text")),
            attachments: or_empty_list(raw.get("attachments")),
        })
    }

    /// `new_queued_prompt(kind, text, *, attachments, item_id)` with the id
    /// already chosen (`item_id or minted`).
    pub fn new(kind: &str, text: String, attachments: Vec<Value>, id: String) -> Self {
        Self {
            id,
            kind: Value::from(kind),
            text,
            attachments,
        }
    }

    /// `item.text.strip()`.
    pub fn stripped(&self) -> &str {
        py_strip(&self.text)
    }
}

/// A `KeyError(key)` of `from_dict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct MissingKey(pub &'static str);

/// `str(value)` for a JSON value as Python's `str` renders the same object.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (None, Some(u), _) => u.to_string(),
            (None, None, Some(f)) if f.fract() == 0.0 && f.abs() < 1e16 => format!("{f:.1}"),
            _ => n.to_string(),
        },
        // `str()` of a list or a dict is its `repr()`, which a store never
        // writes as an id or a text; the JSON text stands in for it.
        other => crate::json_utils::marker::text(other),
    }
}

/// Whether a JSON value is falsy (`not value`).
pub fn py_falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

/// `str(raw.get(key) or "")`.
fn or_empty_str(value: Option<&Value>) -> String {
    match value {
        Some(v) if !py_falsy(v) => py_str(v),
        _ => String::new(),
    }
}

/// `list(raw.get(key) or [])` for the shapes a store writes (a list; any
/// other truthy value is not a list of attachments the core can read).
fn or_empty_list(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.keys().map(|k| Value::from(k.clone())).collect(),
        Some(Value::String(s)) => s.chars().map(|c| Value::from(c.to_string())).collect(),
        _ => Vec::new(),
    }
}

/// One entry of a queue, as a host or a store wrote it.
#[derive(Debug, Clone, PartialEq)]
pub enum QueueEntry {
    /// A dict.
    Dict(Map<String, Value>),
    /// A `QueuedPrompt`.
    Prompt(QueuedPrompt),
    /// Any other object: only `getattr(raw, "text", "")` is read.
    Other {
        /// The object's `text`, or empty.
        text: String,
    },
}

impl QueueEntry {
    /// `_queue_item_id(raw)`.
    pub fn item_id(&self) -> String {
        match self {
            Self::Prompt(item) => item.id.clone(),
            Self::Dict(raw) => or_empty_str(raw.get("id")),
            Self::Other { .. } => String::new(),
        }
    }

    /// `_restorable(raw, kind)`: the entry as an item, or `None` when it
    /// carries neither words nor attachments.
    pub fn restorable(&self, kind: &str) -> Option<QueuedPrompt> {
        let item = match self {
            Self::Prompt(item) => item.clone(),
            Self::Dict(raw) => QueuedPrompt {
                id: or_empty_str(raw.get("id")),
                kind: match raw.get("kind") {
                    Some(v) if !py_falsy(v) => v.clone(),
                    _ => Value::from(kind),
                },
                text: or_empty_str(raw.get("text")),
                attachments: or_empty_list(raw.get("attachments")),
            },
            Self::Other { text } => QueuedPrompt {
                id: String::new(),
                kind: Value::from(kind),
                text: text.clone(),
                attachments: Vec::new(),
            },
        };
        if item.stripped().is_empty() && item.attachments.is_empty() {
            return None;
        }
        Some(item)
    }

    /// The dict of a dict entry.
    pub fn as_dict(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::Dict(raw) => Some(raw),
            _ => None,
        }
    }
}

/// Why `enqueue` refused (`ValueError(reason)`).
pub fn enqueue_refusal(queue_len: usize, text: &str, rc: &LoopConstants) -> Option<&'static str> {
    if !rc.steer_follow_up_enabled {
        return Some("steer_follow_up_disabled");
    }
    if text.chars().count() as i64 > rc.max_queued_chars {
        return Some("queued_item_too_long");
    }
    if queue_len as i64 >= rc.max_queued_items {
        return Some("queue_full");
    }
    None
}

/// `place_items(queue, mode)`: how many items of the front are placed.
pub fn placed_count(queue_len: usize, mode: QueueDrainMode) -> usize {
    match mode {
        QueueDrainMode::All => queue_len,
        QueueDrainMode::OneAtATime => queue_len.min(1),
    }
}

/// `_image_ref(attachment)`: the image an attachment names.
pub fn image_ref(attachment: &Map<String, Value>) -> Option<ImageRefBlock> {
    let blob_ref = attachment.get("blob_ref")?.as_str()?;
    let mime_type = attachment.get("mime_type")?.as_str()?;
    if blob_ref.is_empty() || !mime_type.starts_with("image/") {
        return None;
    }
    Some(ImageRefBlock {
        blob_ref: blob_ref.to_string(),
        mime_type: mime_type.to_string(),
    })
}

/// What `placed_as_user_message(items)` decides: the joined text (no
/// block when there are no words) and the images, in order.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Placement {
    /// The joined text; `None` when the items carry no words.
    pub text: Option<String>,
    /// The images, in order.
    pub images: Vec<ImageRefBlock>,
}

/// The decision of `placed_as_user_message` (`live_control.py:110-152`);
/// `None` for items with neither words nor an image. An attachment that is
/// not a dict is no image (`isinstance(attachment, dict)`).
pub fn placement(items: &[QueuedPrompt]) -> Option<Placement> {
    let texts: Vec<&str> = items
        .iter()
        .map(QueuedPrompt::stripped)
        .filter(|t| !t.is_empty())
        .collect();
    let images: Vec<ImageRefBlock> = items
        .iter()
        .flat_map(|item| item.attachments.iter())
        .filter_map(|attachment| attachment.as_object().and_then(image_ref))
        .collect();
    if texts.is_empty() && images.is_empty() {
        return None;
    }
    Some(Placement {
        text: (!texts.is_empty()).then(|| texts.join("\n\n")),
        images,
    })
}

/// `placed_as_user_message(items)` as the crate's message.
pub fn placed_as_user_message(items: &[QueuedPrompt]) -> Option<Message> {
    let placement = placement(items)?;
    let mut metadata = Map::new();
    metadata.insert(
        QUEUED_ITEMS_METADATA_KEY.into(),
        Value::Array(
            items
                .iter()
                .map(|item| {
                    let mut record = Map::new();
                    record.insert("id".into(), Value::from(item.id.clone()));
                    record.insert("kind".into(), item.kind.clone());
                    record.insert("attachments".into(), Value::Array(item.attachments.clone()));
                    Value::Object(record)
                })
                .collect(),
        ),
    );
    if !placement.images.is_empty() {
        metadata.insert(
            IMAGE_REFS_METADATA_KEY.into(),
            Value::Array(
                placement
                    .images
                    .iter()
                    .map(|image| serde_json::to_value(image).unwrap_or(Value::Null))
                    .collect(),
            ),
        );
    }
    let blocks = placement
        .text
        .map(|text| vec![ContentBlock::Text(TextBlock::new(text))])
        .unwrap_or_default();
    let mut message = Message::new(MessageRole::User, blocks);
    message.metadata = metadata;
    Some(message)
}

/// `validate_thinking_for_mode(run_mode, thinking_enabled)`: the
/// `ValueError` reason, if any.
pub fn thinking_refusal(run_mode: &str, thinking_enabled: bool) -> Option<&'static str> {
    if run_mode != RUN_MODE_DIRECT && run_mode != RUN_MODE_DEEP {
        return Some("invalid_run_mode");
    }
    if run_mode == RUN_MODE_DEEP && !thinking_enabled {
        return Some("deep_requires_thinking");
    }
    None
}

/// `lease_key(scope_id, session_id, lane)`.
pub fn lease_key(scope_id: &str, session_id: &str, lane: &str) -> String {
    format!("pc:lease:{scope_id}:{session_id}:{lane}")
}

/// `merge_queue(kept, stored, seen)`: which stored entries follow the
/// engine's remainder (`true` = kept): those whose id the engine neither
/// holds nor was handed.
pub fn merge_queue_mask(kept_ids: &[String], stored_ids: &[String], seen: &[String]) -> Vec<bool> {
    let known: HashSet<&str> = kept_ids
        .iter()
        .chain(seen.iter())
        .map(String::as_str)
        .collect();
    stored_ids
        .iter()
        .map(|id| !known.contains(id.as_str()))
        .collect()
}

/// `QueueSync`: what the engine's queues owe a host's durable copy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueSync {
    /// The ids the last read handed the engine, per queue.
    pub seen_steer: Vec<String>,
    /// The ids of follow-up items the host has seen.
    pub seen_follow_up: Vec<String>,
    /// Ids taken back since that read; a read that predates the withdrawal must not put them back,
    /// and the write-back must not call them consumed.
    pub withdrawn: Vec<String>,
    /// Follow-ups turned into steers since that read, in the order turned.
    pub promoted: Vec<String>,
    /// Ids placed into the history since the last write-back, in the order
    /// of the `queue_update` events that named them: the only consumed
    /// items.
    pub placed: Vec<String>,
}

impl QueueSync {
    /// `seen()`.
    pub fn seen(&self) -> Vec<String> {
        self.seen_steer
            .iter()
            .chain(self.seen_follow_up.iter())
            .cloned()
            .collect()
    }
}

/// `QueueMerge` (frozen): what a host writes back, and what it may say the
/// model read. `steer` / `follow_up` index the entries they are made of.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct QueueMerge<T> {
    /// The steer queue to write back.
    pub steer: Vec<T>,
    /// The follow-up queue to write back.
    pub follow_up: Vec<T>,
    /// The ids of items the model read.
    pub consumed: Vec<String>,
}

/// The engine's live-control state: `_steer_queue`, `_follow_up_queue`
/// and `_queue_sync` (`query_engine.py:1546-1548`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LiveQueues {
    /// The steer queue.
    pub steer: Vec<QueueEntry>,
    /// The follow-up queue.
    pub follow_up: Vec<QueueEntry>,
    /// What the host's durable copy is owed.
    pub sync: QueueSync,
}

/// Why an engine-level queue call refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueueRefusal(pub &'static str);

impl LiveQueues {
    fn queue(&self, kind: &str) -> &Vec<QueueEntry> {
        if kind == KIND_STEER {
            &self.steer
        } else {
            &self.follow_up
        }
    }

    /// `restore_queued_items(engine)`: drain both queues, steers first,
    /// keeping each item whole.
    pub fn restore(&mut self) -> Vec<QueuedPrompt> {
        let items = self.queued_items();
        self.steer.clear();
        self.follow_up.clear();
        items
    }

    /// `queued_items(engine)`.
    pub fn queued_items(&self) -> Vec<QueuedPrompt> {
        [(KIND_STEER, &self.steer), (KIND_FOLLOW_UP, &self.follow_up)]
            .into_iter()
            .flat_map(|(kind, queue)| queue.iter().filter_map(move |raw| raw.restorable(kind)))
            .collect()
    }

    /// `leftover_queued_ids(engine)`.
    pub fn leftover_ids(&self) -> Vec<String> {
        self.queued_items()
            .into_iter()
            .map(|item| item.id)
            .filter(|id| !id.is_empty())
            .collect()
    }

    /// `queue_input(engine, kind, ...)` for an item already made: refused
    /// under the caps, else appended as its dict. `kind` other than
    /// `"steer"` goes to the follow-ups, as on the reference.
    pub fn queue_input(
        &mut self,
        item: &QueuedPrompt,
        rc: &LoopConstants,
    ) -> Result<(), QueueRefusal> {
        let kind = item.kind.as_str().unwrap_or_default();
        let len = self.queue(kind).len();
        if let Some(reason) = enqueue_refusal(len, &item.text, rc) {
            return Err(QueueRefusal(reason));
        }
        let entry = QueueEntry::Dict(item.to_dict());
        if kind == KIND_STEER {
            self.steer.push(entry);
        } else {
            self.follow_up.push(entry);
        }
        Ok(())
    }

    /// `withdraw_queued(engine, item_id)`.
    pub fn withdraw(&mut self, item_id: &str) -> bool {
        let before = self.steer.len() + self.follow_up.len();
        self.steer.retain(|raw| raw.item_id() != item_id);
        self.follow_up.retain(|raw| raw.item_id() != item_id);
        let removed = self.steer.len() + self.follow_up.len() != before;
        if (removed || !self.sync.seen().iter().any(|s| s == item_id))
            && !self.sync.withdrawn.iter().any(|w| w == item_id)
        {
            self.sync.withdrawn.push(item_id.to_string());
        }
        removed
    }

    /// `promote_queued(engine, item_id)`.
    pub fn promote(&mut self, item_id: &str) -> bool {
        let Some(index) = self
            .follow_up
            .iter()
            .position(|raw| raw.item_id() == item_id)
        else {
            return false;
        };
        let raw = self.follow_up[index].clone();
        let moved = match &raw {
            QueueEntry::Dict(map) => Some(map.clone()),
            other => other.restorable(KIND_FOLLOW_UP).map(|item| item.to_dict()),
        };
        let Some(mut moved) = moved else {
            // `queue.pop(index)` happened on a copy the reference then drops.
            return false;
        };
        self.follow_up.remove(index);
        moved.insert("kind".into(), Value::from(KIND_STEER));
        self.steer.push(QueueEntry::Dict(moved));
        if !self.sync.promoted.iter().any(|p| p == item_id) {
            self.sync.promoted.push(item_id.to_string());
        }
        true
    }

    /// `load_queued(engine, steer, follow_up)`: entries that are not dicts
    /// are dropped (`isinstance(item, dict)`).
    /// An item placed since the last write-back stays out too: the store
    /// lists it until that write-back, and a read in between would place
    /// it a second time.
    pub fn load(&mut self, steer: &[QueueEntry], follow_up: &[QueueEntry]) {
        let withdrawn: HashSet<String> = self
            .sync
            .withdrawn
            .iter()
            .chain(self.sync.placed.iter())
            .cloned()
            .collect();
        let promoted: HashSet<String> = self.sync.promoted.iter().cloned().collect();
        let mut next_steer: Vec<QueueEntry> = steer
            .iter()
            .filter(|item| {
                matches!(item, QueueEntry::Dict(_)) && !withdrawn.contains(&item.item_id())
            })
            .cloned()
            .collect();
        let next_follow_up: Vec<QueueEntry> = follow_up
            .iter()
            .filter(|item| {
                let id = item.item_id();
                matches!(item, QueueEntry::Dict(_))
                    && !withdrawn.contains(&id)
                    && !promoted.contains(&id)
            })
            .cloned()
            .collect();
        let steer_ids: HashSet<String> = next_steer.iter().map(QueueEntry::item_id).collect();
        for raw in &self.steer {
            let id = raw.item_id();
            if promoted.contains(&id)
                && !steer_ids.contains(&id)
                && matches!(raw, QueueEntry::Dict(_))
            {
                next_steer.push(raw.clone());
            }
        }
        self.sync.seen_steer = next_steer.iter().map(QueueEntry::item_id).collect();
        self.sync.seen_follow_up = next_follow_up.iter().map(QueueEntry::item_id).collect();
        self.steer = next_steer;
        self.follow_up = next_follow_up;
    }

    /// `merge_queued(engine, stored_steer, stored_follow_up)`. The merged
    /// queues name their entries: [`MergedEntry::Kept`] is the engine's
    /// dict, [`MergedEntry::Stored`] the index of a stored entry.
    ///
    /// Consumed is judged only by the `queue_update` events
    /// ([`QueueSync::placed`]), never by an item having left the engine's
    /// lists: a stop empties those lists to hand the items back and then
    /// writes back, and such an item stays in the store for the host to
    /// decide about. What the store lists and the engine neither holds nor
    /// placed nor gave up stays: an arrival after the read, and an item a
    /// stop handed back.
    pub fn merge(
        &mut self,
        stored_steer: &[String],
        stored_follow_up: &[String],
    ) -> QueueMerge<MergedEntry> {
        let kept_steer: Vec<Map<String, Value>> = self
            .steer
            .iter()
            .filter_map(|raw| raw.as_dict().cloned())
            .collect();
        let kept_follow_up: Vec<Map<String, Value>> = self
            .follow_up
            .iter()
            .filter_map(|raw| raw.as_dict().cloned())
            .collect();
        let id_of = |map: &Map<String, Value>| QueueEntry::Dict(map.clone()).item_id();
        let steer_ids: Vec<String> = kept_steer.iter().map(id_of).collect();
        let follow_up_ids: Vec<String> = kept_follow_up.iter().map(id_of).collect();
        let held: HashSet<&String> = steer_ids.iter().chain(follow_up_ids.iter()).collect();
        let withdrawn: HashSet<&String> = self.sync.withdrawn.iter().collect();
        let mut consumed: Vec<String> = Vec::new();
        for id in &self.sync.placed {
            if !id.is_empty()
                && !held.contains(id)
                && !withdrawn.contains(id)
                && !consumed.contains(id)
            {
                consumed.push(id.clone());
            }
        }
        let mut gone = consumed.clone();
        gone.extend(self.sync.withdrawn.iter().cloned());
        let merged = |kept: &[Map<String, Value>],
                      kept_ids: &[String],
                      other_ids: &[String],
                      stored: &[String]| {
            let mut seen = gone.clone();
            seen.extend(other_ids.iter().cloned());
            let mask = merge_queue_mask(kept_ids, stored, &seen);
            let mut out: Vec<MergedEntry> = kept.iter().cloned().map(MergedEntry::Kept).collect();
            out.extend(
                mask.iter()
                    .enumerate()
                    .filter(|(_, keep)| **keep)
                    .map(|(index, _)| MergedEntry::Stored(index)),
            );
            out
        };
        let merged_steer = merged(&kept_steer, &steer_ids, &follow_up_ids, stored_steer);
        let merged_follow_up = merged(
            &kept_follow_up,
            &follow_up_ids,
            &steer_ids,
            stored_follow_up,
        );
        self.sync.seen_steer = steer_ids;
        self.sync.seen_follow_up = follow_up_ids;
        self.sync.withdrawn.clear();
        self.sync.promoted.clear();
        self.sync.placed.clear();
        QueueMerge {
            steer: merged_steer,
            follow_up: merged_follow_up,
            consumed,
        }
    }

    /// `note_placed(engine, item_ids)`: the items a `queue_update` names
    /// were placed into the history, recorded where that event is made, so
    /// the write-back's `consumed` is exactly the ids the events reported,
    /// in their order.
    pub fn note_placed<'a>(&mut self, item_ids: impl IntoIterator<Item = &'a str>) {
        for id in item_ids {
            if !id.is_empty() && !self.sync.placed.iter().any(|p| p == id) {
                self.sync.placed.push(id.to_owned());
            }
        }
    }

    /// The queue entries as the snapshot writes them
    /// (`list(self._steer_queue)`): dicts as they are, an item as its dict.
    pub fn snapshot_list(queue: &[QueueEntry]) -> Result<Vec<Value>, QueueRefusal> {
        queue
            .iter()
            .map(|raw| match raw {
                QueueEntry::Dict(map) => Ok(Value::Object(map.clone())),
                QueueEntry::Prompt(_) | QueueEntry::Other { .. } => Err(QueueRefusal(
                    "a queue entry that is not a dict cannot be written to the snapshot as JSON",
                )),
            })
            .collect()
    }
}

/// One entry of a merged queue.
#[derive(Debug, Clone, PartialEq)]
pub enum MergedEntry {
    /// `dict(raw)` of an entry the engine still holds.
    Kept(Map<String, Value>),
    /// The stored entry at this index.
    Stored(usize),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dict(value: Value) -> QueueEntry {
        QueueEntry::Dict(value.as_object().unwrap().clone())
    }

    fn enabled() -> LoopConstants {
        LoopConstants {
            steer_follow_up_enabled: true,
            max_queued_items: 2,
            max_queued_chars: 5,
            ..LoopConstants::default()
        }
    }

    #[test]
    fn caps_refuse_in_the_reference_order() {
        assert_eq!(
            enqueue_refusal(0, "x", &LoopConstants::default()),
            Some("steer_follow_up_disabled")
        );
        assert_eq!(
            enqueue_refusal(9, "toolong", &enabled()),
            Some("queued_item_too_long")
        );
        assert_eq!(enqueue_refusal(2, "ok", &enabled()), Some("queue_full"));
        assert_eq!(enqueue_refusal(1, "ыыыыы", &enabled()), None);
    }

    #[test]
    fn placement_joins_words_and_keeps_images_in_order() {
        let item = |text: &str, attachments: Value| QueuedPrompt {
            id: "q".into(),
            kind: Value::from(KIND_STEER),
            text: text.into(),
            attachments: attachments.as_array().unwrap().clone(),
        };
        let items = [
            item(
                " first ",
                json!([{"blob_ref": "a", "mime_type": "image/png"}, {"blob_ref": "l", "mime_type": "text/plain"}]),
            ),
            item(
                "  ",
                json!(["not a dict", {"blob_ref": "b", "mime_type": "image/jpeg"}]),
            ),
        ];
        let placed = placement(&items).unwrap();
        assert_eq!(placed.text.as_deref(), Some("first"));
        let refs: Vec<&str> = placed.images.iter().map(|i| i.blob_ref.as_str()).collect();
        assert_eq!(refs, vec!["a", "b"]);
        assert_eq!(placement(&[item(" ", json!([]))]), None);
        let message = placed_as_user_message(&[item(
            "",
            json!([{"blob_ref": "a", "mime_type": "image/png"}]),
        )])
        .unwrap();
        assert!(message.content_blocks.is_empty());
        assert_eq!(
            message.metadata[IMAGE_REFS_METADATA_KEY],
            json!([{"kind": "image_ref", "blob_ref": "a", "mime_type": "image/png"}])
        );
    }

    #[test]
    fn restore_drains_whole_items_steers_first_and_keeps_entries_without_ids() {
        let mut queues = LiveQueues {
            steer: vec![
                dict(json!({"text": "look left"})),
                dict(json!({"id": "x", "text": " "})),
            ],
            follow_up: vec![dict(
                json!({"text": "", "attachments": [{"blob_ref": "x"}]}),
            )],
            sync: QueueSync::default(),
        };
        let items = queues.restore();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, json!("steer"));
        assert_eq!(items[1].kind, json!("follow_up"));
        assert!(queues.steer.is_empty() && queues.follow_up.is_empty());
    }

    #[test]
    fn a_withdrawal_and_a_promotion_outlive_a_stale_read_and_merge_counts_only_placed_items() {
        let mut queues = LiveQueues::default();
        queues.load(
            &[dict(json!({"id": "s1", "text": "a"}))],
            &[
                dict(json!({"id": "f1", "text": "b"})),
                dict(json!({"id": "f2", "text": "c"})),
            ],
        );
        assert!(queues.withdraw("f2"));
        assert!(queues.promote("f1"));
        assert!(!queues.promote("f1"));
        // A read written before both.
        queues.load(
            &[dict(json!({"id": "s1", "text": "a"}))],
            &[
                dict(json!({"id": "f1", "text": "b"})),
                dict(json!({"id": "f2", "text": "c"})),
            ],
        );
        let ids: Vec<String> = queues.steer.iter().map(QueueEntry::item_id).collect();
        assert_eq!(ids, vec!["s1", "f1"]);
        assert!(queues.follow_up.is_empty());
        // s1 placed, and named by its `queue_update`.
        queues.steer.remove(0);
        queues.note_placed(["s1"]);
        let merge = queues.merge(&["s1".into(), "late".into()], &["f1".into(), "f2".into()]);
        assert_eq!(merge.consumed, vec!["s1"]);
        assert_eq!(merge.steer.len(), 2);
        assert_eq!(merge.steer[1], MergedEntry::Stored(1));
        assert!(merge.follow_up.is_empty());
        assert_eq!(queues.sync.seen_steer, vec!["f1"]);
    }

    #[test]
    fn a_stop_that_hands_the_items_back_consumes_none_of_them() {
        let mut queues = LiveQueues::default();
        let stored = [
            dict(json!({"id": "s1", "text": "a"})),
            dict(json!({"id": "s2", "text": "b"})),
        ];
        queues.load(&stored, &[]);
        assert_eq!(queues.restore().len(), 2);
        let merge = queues.merge(&["s1".into(), "s2".into()], &[]);
        assert!(merge.consumed.is_empty());
        assert_eq!(
            merge.steer,
            vec![MergedEntry::Stored(0), MergedEntry::Stored(1)]
        );
    }

    #[test]
    fn a_placed_item_is_not_handed_over_again_by_a_read_before_the_write_back() {
        let mut queues = LiveQueues::default();
        let stored = [
            dict(json!({"id": "s1", "text": "a"})),
            dict(json!({"id": "s2", "text": "b"})),
        ];
        queues.load(&stored, &[]);
        queues.steer.remove(0);
        queues.note_placed(["s1", "", "s1"]);
        assert_eq!(queues.sync.placed, vec!["s1"]);
        queues.load(&stored, &[]);
        let ids: Vec<String> = queues.steer.iter().map(QueueEntry::item_id).collect();
        assert_eq!(ids, vec!["s2"]);
        let merge = queues.merge(&["s1".into(), "s2".into()], &[]);
        assert_eq!(merge.consumed, vec!["s1"]);
        assert!(queues.sync.placed.is_empty());
    }

    #[test]
    fn modes_and_thinking() {
        assert_eq!(placed_count(3, QueueDrainMode::OneAtATime), 1);
        assert_eq!(placed_count(0, QueueDrainMode::OneAtATime), 0);
        assert_eq!(placed_count(3, QueueDrainMode::All), 3);
        assert_eq!(thinking_refusal("x", true), Some("invalid_run_mode"));
        assert_eq!(
            thinking_refusal("deep", false),
            Some("deep_requires_thinking")
        );
        assert_eq!(thinking_refusal("direct", false), None);
        assert_eq!(lease_key("a", "b", "c"), "pc:lease:a:b:c");
    }
}
