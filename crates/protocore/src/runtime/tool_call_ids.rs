// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_call_ids.py @ 0e80b0c: tool call ids
//! that are unique within a conversation.
//!
//! Everything that pairs a result with its call does it by id. Models that
//! write their own ids count them per response or from the history they were
//! shown (Kimi names its calls `functions.Write:0` and starts again from `:0`
//! once the context is compacted), so a later call can arrive carrying an
//! earlier call's id. Every call therefore gets an id of its own the moment
//! its response arrives ([`ToolCallIdAssigner`]), and a transcript stored
//! before that was true is read back with its repeats told apart by position
//! ([`rekey_repeated_tool_call_ids`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::contracts::llm::{ProviderDelta, ProviderDeltaKind};
use crate::contracts::types::{ContentBlock, Message};
use crate::runtime::text_analysis::pystr;

/// The logger the reference names (`logging.getLogger(__name__)`).
pub const LOGGER: &str = "protocore.runtime.tool_call_ids";

/// `_TRAILING_NUMBER = re.compile(r"^(.*?)(\d+)$", re.DOTALL)`.
pub const TRAILING_NUMBER_PATTERN: &str = r"^(.*?)(\d+)$";

/// `_CALL_DELTAS`: the delta kinds that name a call.
pub const CALL_DELTAS: [ProviderDeltaKind; 3] = [
    ProviderDeltaKind::ToolUseStart,
    ProviderDeltaKind::ToolUseInput,
    ProviderDeltaKind::ToolUseStop,
];

/// `_TRAILING_NUMBER.match(text)`: the stem and the value of the trailing run
/// of decimal digits (`\d`, of any script), the value as its decimal digits
/// without leading zeros (`int(...)`, unbounded), or `None` when the text does
/// not end in a digit.
fn trailing_number(text: &str) -> Option<(&str, String)> {
    let mut start = text.len();
    for (at, c) in text.char_indices().rev() {
        if !pystr::is_digit(c) {
            break;
        }
        start = at;
    }
    if start == text.len() {
        return None;
    }
    let mut digits: String = text[start..]
        .chars()
        .map(|c| char::from_digit(pystr::decimal_value(c).unwrap_or(0), 10).unwrap_or('0'))
        .collect::<String>()
        .trim_start_matches('0')
        .to_owned();
    if digits.is_empty() {
        digits.push('0');
    }
    Some((&text[..start], digits))
}

/// `a > b` of two numbers written as their decimal digits, no leading zeros.
fn greater(a: &str, b: &str) -> bool {
    a.len() > b.len() || (a.len() == b.len() && a > b)
}

/// `number + 1` of a number written as its decimal digits.
fn increment(number: &str) -> String {
    let mut digits: Vec<u8> = number.bytes().collect();
    for at in (0..digits.len()).rev() {
        if digits[at] == b'9' {
            digits[at] = b'0';
        } else {
            digits[at] += 1;
            return String::from_utf8(digits).unwrap_or_default();
        }
    }
    let mut out = String::with_capacity(digits.len() + 1);
    out.push('1');
    out.push_str(std::str::from_utf8(&digits).unwrap_or_default());
    out
}

/// `fresh_tool_call_id(provider_id, taken)`: an id not in `taken`, written in
/// the shape of `provider_id`.
///
/// An id that ends in a number gets the next number above every id of the
/// same stem (`functions.Write:0` becomes `functions.Write:3` when `:2` is
/// the highest taken); any other id gets `_2`, `_3`, ...
pub fn fresh_tool_call_id(provider_id: &str, taken: &HashSet<String>) -> String {
    let Some((stem, mut number)) = trailing_number(provider_id) else {
        let mut suffix: u64 = 2;
        loop {
            let candidate = format!("{provider_id}_{suffix}");
            if !taken.contains(&candidate) {
                return candidate;
            }
            suffix += 1;
        }
    };
    for other in taken {
        if let Some((other_stem, other_number)) = trailing_number(other)
            && other_stem == stem
            && greater(&other_number, &number)
        {
            number = other_number;
        }
    }
    loop {
        number = increment(&number);
        let candidate = format!("{stem}{number}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
}

/// The ids a conversation has used, as [`ToolCallIdAssigner`] reads and
/// extends them (`taken` of the reference, a set the caller keeps).
pub trait TakenIds {
    /// `id in taken`.
    fn is_taken(&mut self, id: &str) -> bool;
    /// `taken.add(id)`.
    fn take(&mut self, id: String);
    /// `fresh_tool_call_id(provider_id, taken)`.
    fn fresh(&mut self, provider_id: &str) -> String;
}

impl TakenIds for HashSet<String> {
    fn is_taken(&mut self, id: &str) -> bool {
        self.contains(id)
    }

    fn take(&mut self, id: String) {
        self.insert(id);
    }

    fn fresh(&mut self, provider_id: &str) -> String {
        fresh_tool_call_id(provider_id, self)
    }
}

/// What [`ToolCallIdAssigner::assign`] makes of one delta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Assigned {
    /// The delta as it came (`return delta`).
    Same,
    /// The delta with this id (`delta.model_copy(update={"tool_call_id": ...})`).
    Renamed(String),
}

/// The id one call delta carries in the conversation, and the id issued for
/// it when it was a repeat (`(provider id, issued id)`, for the warning).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Assignment {
    /// What the delta becomes.
    pub assigned: Assigned,
    /// A repeat renamed on its start: the provider's id and the new one.
    pub renamed_repeat: Option<(String, String)>,
}

/// `ToolCallIdAssigner(taken)`: renames the calls of one response so none
/// repeats an id already in use.
///
/// The set of ids taken is the caller's ([`ToolCallIdAssigner::assign_in`]
/// takes it on every call), so that a caller keeping it sees every id this
/// response handed out. Within one response the provider id is all a delta
/// carries, so a repeat that is still open is told apart by the order
/// adapters promise: an input belongs to the newest open call with that
/// provider id, and a stop to the oldest.
#[derive(Clone, Debug, Default)]
pub struct ToolCallIdAssigner {
    open: HashMap<String, VecDeque<String>>,
}

impl ToolCallIdAssigner {
    /// An assigner with no call open.
    pub fn new() -> Self {
        Self::default()
    }

    /// `assign(delta)` of a delta of `kind` naming `provider_id`, over the
    /// ids `taken`.
    pub fn assign_in(
        &mut self,
        kind: ProviderDeltaKind,
        provider_id: Option<&str>,
        taken: &mut impl TakenIds,
    ) -> Assignment {
        let same = Assignment {
            assigned: Assigned::Same,
            renamed_repeat: None,
        };
        let Some(provider_id) = provider_id.filter(|id| !id.is_empty()) else {
            return same;
        };
        if !CALL_DELTAS.contains(&kind) {
            return same;
        }
        let mut renamed_repeat = None;
        let open_calls = self.open.entry(provider_id.to_owned()).or_default();
        if kind == ProviderDeltaKind::ToolUseStart || open_calls.is_empty() {
            // A stop or an input with no start before it breaks the adapter
            // contract; it is still a call, and it still needs an id of its own.
            let issued = if taken.is_taken(provider_id) {
                let call_id = taken.fresh(provider_id);
                taken.take(call_id.clone());
                renamed_repeat = Some((provider_id.to_owned(), call_id.clone()));
                call_id
            } else {
                taken.take(provider_id.to_owned());
                provider_id.to_owned()
            };
            open_calls.push_back(issued);
        }
        let call_id = if kind == ProviderDeltaKind::ToolUseStop {
            open_calls.pop_front().unwrap_or_default()
        } else {
            open_calls.back().cloned().unwrap_or_default()
        };
        Assignment {
            assigned: if call_id == provider_id {
                Assigned::Same
            } else {
                Assigned::Renamed(call_id)
            },
            renamed_repeat,
        }
    }

    /// `assign(delta)`: `delta` carrying the conversation's id for its call;
    /// a repeat renamed is warned about on [`LOGGER`].
    pub fn assign(&mut self, delta: ProviderDelta, taken: &mut HashSet<String>) -> ProviderDelta {
        let assignment = self.assign_in(delta.kind, delta.tool_call_id.as_deref(), taken);
        if let Some((provider_id, call_id)) = &assignment.renamed_repeat {
            warn_repeat(provider_id, call_id);
        }
        match assignment.assigned {
            Assigned::Same => delta,
            Assigned::Renamed(call_id) => ProviderDelta {
                tool_call_id: Some(call_id),
                ..delta
            },
        }
    }
}

/// The warning `_issue` writes for a repeat it renamed.
pub fn warn_repeat(provider_id: &str, call_id: &str) {
    tracing::warn!(
        target: LOGGER,
        "the provider repeated tool call id {}; the call is kept as {}",
        crate::prompts::str_repr(provider_id),
        crate::prompts::str_repr(call_id),
    );
}

/// `rekey_repeated_tool_call_ids(messages)`: every repeated call id replaced
/// by one of its own.
///
/// A result belongs to the oldest call with its id that has none yet; a
/// result left over once every call with its id has one keeps its id for the
/// pairing repair to drop. Unchanged messages are returned as they are (the
/// same `Arc`); the renaming depends only on `messages`.
pub fn rekey_repeated_tool_call_ids(messages: Vec<Arc<Message>>) -> Vec<Arc<Message>> {
    // Only a call id carried by a second call renames anything: a list
    // without one is returned as it is, which is every list the stream wrote.
    let mut calls: HashSet<&str> = HashSet::new();
    let repeats = messages.iter().any(|message| {
        message.content_blocks.iter().any(|block| {
            matches!(block, ContentBlock::ToolUse(used) if !calls.insert(used.tool_call_id.as_str()))
        })
    });
    if !repeats {
        return messages;
    }
    let mut taken = tool_call_ids_in(messages.iter().map(|m| &**m));
    let mut seen_calls: HashSet<String> = HashSet::new();
    let mut awaiting_result: HashMap<String, VecDeque<String>> = HashMap::new();
    let mut rekeyed: Vec<Arc<Message>> = Vec::with_capacity(messages.len());
    for message in messages {
        let mut blocks: Option<Vec<ContentBlock>> = None;
        for (at, block) in message.content_blocks.iter().enumerate() {
            let replaced = match block {
                ContentBlock::ToolUse(used) => {
                    let stored_id = used.tool_call_id.clone();
                    let mut call_id = stored_id.clone();
                    let mut replaced = None;
                    if seen_calls.contains(&stored_id) {
                        call_id = fresh_tool_call_id(&stored_id, &taken);
                        taken.insert(call_id.clone());
                        let mut renamed = used.clone();
                        renamed.tool_call_id = call_id.clone();
                        replaced = Some(ContentBlock::ToolUse(renamed));
                    }
                    seen_calls.insert(stored_id.clone());
                    awaiting_result
                        .entry(stored_id)
                        .or_default()
                        .push_back(call_id);
                    replaced
                }
                ContentBlock::ToolResult(result) => {
                    match awaiting_result
                        .get_mut(&result.tool_call_id)
                        .and_then(VecDeque::pop_front)
                    {
                        Some(call_id) if call_id != result.tool_call_id => {
                            let mut renamed = result.clone();
                            renamed.tool_call_id = call_id;
                            Some(ContentBlock::ToolResult(renamed))
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(new_block) = replaced {
                blocks
                    .get_or_insert_with(|| message.content_blocks[..at].to_vec())
                    .push(new_block);
            } else if let Some(blocks) = blocks.as_mut() {
                blocks.push(block.clone());
            }
        }
        match blocks {
            Some(blocks) => {
                let mut copy = (*message).clone();
                copy.content_blocks = blocks;
                rekeyed.push(Arc::new(copy));
            }
            None => rekeyed.push(message),
        }
    }
    rekeyed
}

/// `tool_call_ids_in(messages)`: every call id `messages` carry, on a call or
/// on a result.
pub fn tool_call_ids_in<'a>(messages: impl IntoIterator<Item = &'a Message>) -> HashSet<String> {
    let mut ids = HashSet::new();
    extend_tool_call_ids(&mut ids, messages);
    ids
}

/// `used.update(tool_call_ids_in(messages))`.
pub fn extend_tool_call_ids<'a>(
    ids: &mut HashSet<String>,
    messages: impl IntoIterator<Item = &'a Message>,
) {
    for message in messages {
        for block in &message.content_blocks {
            let id = match block {
                ContentBlock::ToolUse(used) => &used.tool_call_id,
                ContentBlock::ToolResult(result) => &result.tool_call_id,
                _ => continue,
            };
            // Cloned only when it is new: most of a history is already in.
            if !ids.contains(id) {
                ids.insert(id.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::{MessageRole, TextBlock, ToolResultBlock, ToolUseBlock};

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_numbered_id_takes_the_next_number_above_its_stem() {
        let taken = set(&["functions.Write:0", "functions.Write:2", "functions.Read:7"]);
        assert_eq!(
            fresh_tool_call_id("functions.Write:0", &taken),
            "functions.Write:3"
        );
    }

    #[test]
    fn an_unnumbered_id_takes_a_suffix() {
        assert_eq!(
            fresh_tool_call_id("toolu_abc", &set(&["toolu_abc"])),
            "toolu_abc_2"
        );
        assert_eq!(
            fresh_tool_call_id("toolu_abc", &set(&["toolu_abc", "toolu_abc_2"])),
            "toolu_abc_3"
        );
    }

    #[test]
    fn numbers_are_unbounded_and_lose_their_leading_zeros_as_int_does() {
        let long = "c99999999999999999999999999999";
        assert_eq!(
            fresh_tool_call_id(long, &set(&[long])),
            "c100000000000000000000000000000"
        );
        assert_eq!(fresh_tool_call_id("x007", &set(&["x007"])), "x8");
        // `\d` is any script's decimal digit, and `int()` reads its value.
        assert_eq!(fresh_tool_call_id("x\u{0663}", &set(&["x\u{0663}"])), "x4");
        // The stem is the shortest prefix, so the whole trailing run is the number.
        assert_eq!(
            fresh_tool_call_id("a1b22", &set(&["a1b22", "a1b30"])),
            "a1b31"
        );
    }

    #[test]
    fn a_repeat_still_open_is_routed_by_the_adapter_order() {
        let mut taken = set(&["functions.Write:0"]);
        let mut assigner = ToolCallIdAssigner::new();
        let id = "functions.Write:0";
        let kinds = [
            ProviderDeltaKind::ToolUseStart,
            ProviderDeltaKind::ToolUseInput,
            ProviderDeltaKind::ToolUseStart,
            ProviderDeltaKind::ToolUseInput,
            ProviderDeltaKind::ToolUseStop,
            ProviderDeltaKind::ToolUseStop,
        ];
        let seen: Vec<Assigned> = kinds
            .iter()
            .map(|kind| assigner.assign_in(*kind, Some(id), &mut taken).assigned)
            .collect();
        let first = Assigned::Renamed("functions.Write:1".into());
        let second = Assigned::Renamed("functions.Write:2".into());
        assert_eq!(
            seen,
            vec![
                first.clone(),
                first.clone(),
                second.clone(),
                second.clone(),
                first,
                second
            ]
        );
        assert!(taken.contains("functions.Write:1") && taken.contains("functions.Write:2"));
    }

    #[test]
    fn an_unused_id_is_kept_and_a_stop_without_a_start_gets_its_own() {
        let mut taken = HashSet::new();
        let mut assigner = ToolCallIdAssigner::new();
        let kept = assigner.assign_in(ProviderDeltaKind::ToolUseStart, Some("call_1"), &mut taken);
        assert_eq!(kept.assigned, Assigned::Same);
        assert_eq!(taken, set(&["call_1"]));
        let mut taken = set(&["x"]);
        let lone = assigner.assign_in(ProviderDeltaKind::ToolUseStop, Some("x"), &mut taken);
        assert_eq!(lone.assigned, Assigned::Renamed("x_2".into()));
        let text = assigner.assign_in(ProviderDeltaKind::Text, Some("x"), &mut taken);
        assert_eq!(text.assigned, Assigned::Same);
    }

    fn call(id: &str, value: &str) -> Arc<Message> {
        Arc::new(Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: id.into(),
                name: "Write".into(),
                arguments_json: format!("{{\"v\": \"{value}\"}}"),
            })],
        ))
    }

    fn result(id: &str, text: &str) -> Arc<Message> {
        let mut block = ToolResultBlock::new(id, text);
        block.is_error = false;
        Arc::new(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(block)],
        ))
    }

    fn ids(messages: &[Arc<Message>]) -> Vec<String> {
        messages
            .iter()
            .flat_map(|m| m.content_blocks.iter())
            .filter_map(|b| match b {
                ContentBlock::ToolUse(u) => Some(u.tool_call_id.clone()),
                ContentBlock::ToolResult(r) => Some(r.tool_call_id.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_stored_repeat_is_paired_by_position() {
        let history = vec![
            call("c", "a"),
            result("c", "A"),
            call("c", "b"),
            result("c", "B"),
        ];
        let rekeyed = rekey_repeated_tool_call_ids(history.clone());
        assert_eq!(ids(&rekeyed), vec!["c", "c", "c_2", "c_2"]);
        assert!(Arc::ptr_eq(&rekeyed[0], &history[0]) && Arc::ptr_eq(&rekeyed[1], &history[1]));
        let twice = vec![call("c", "a"), result("c", "first"), result("c", "again")];
        let same = rekey_repeated_tool_call_ids(twice.clone());
        assert!(same.iter().zip(&twice).all(|(a, b)| Arc::ptr_eq(a, b)));
        let user = Arc::new(Message::new(
            MessageRole::User,
            vec![ContentBlock::Text(TextBlock::new("go"))],
        ));
        let kimi = vec![
            user,
            call("functions.Write:0", "a"),
            result("functions.Write:0", "A"),
            call("functions.Write:0", "b"),
            result("functions.Write:0", "B"),
        ];
        assert_eq!(
            ids(&rekey_repeated_tool_call_ids(kimi)),
            vec![
                "functions.Write:0",
                "functions.Write:0",
                "functions.Write:1",
                "functions.Write:1"
            ]
        );
    }
}
