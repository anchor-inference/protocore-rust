// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_outcomes.py @ 0e80b0c: the outcome
//! store's in-memory default and the rules a run applies with it - which
//! calls are recorded when, how a recorded outcome is matched back to the
//! call it answers after a restart, and where in history a replayed result
//! goes.

use std::collections::HashSet;

use indexmap::IndexMap;

use crate::contracts::tool_outcome::{ToolInvocationRecord, ToolInvocationState};
use crate::contracts::types::{ContentBlock, Message, MessageRole, ToolResultBlock, ToolUseBlock};
use crate::exec::lock::{Level, LevelLock};
use crate::ports::PortFuture;
use crate::ports::drive::CallCx;
use crate::ports::tools::ToolOutcomeStore;

/// The prefix of an invocation id minted without a durable intent
/// (`f"inv_{uuid4().hex[:16]}"`).
pub const INVOCATION_ID_PREFIX: &str = "inv_";
/// How many hex digits of the uuid the id keeps.
const INVOCATION_ID_HEX_DIGITS: usize = 16;

/// The key a record is kept under: `(tenant_id, run_id, invocation_id)`.
pub type OutcomeKey = (String, String, String);

/// What [`OutcomeBook`] needs of a record: its key and whether it is
/// finished. The crate's [`ToolInvocationRecord`] is one; the binding keeps
/// the host's record objects as given, under the same rules.
pub trait OutcomeEntry {
    /// The record's key.
    fn key(&self) -> OutcomeKey;
    /// Whether the call it records finished.
    fn is_finished(&self) -> bool;
}

impl OutcomeEntry for ToolInvocationRecord {
    fn key(&self) -> OutcomeKey {
        (
            self.tenant_id.clone(),
            self.run_id.clone(),
            self.invocation_id.clone(),
        )
    }

    fn is_finished(&self) -> bool {
        self.state == ToolInvocationState::Finished
    }
}

/// The dict of `InMemoryToolOutcomeStore._records` and its rules, over any
/// record type: insertion order as a `dict` keeps it (re-assigning a key
/// keeps its place, removing one closes the gap).
#[derive(Debug)]
pub struct OutcomeBook<R> {
    records: IndexMap<OutcomeKey, R>,
}

impl<R> Default for OutcomeBook<R> {
    fn default() -> Self {
        Self {
            records: IndexMap::new(),
        }
    }
}

impl<R: OutcomeEntry> OutcomeBook<R> {
    /// `record_started` (`tool_outcomes.py:39`): a finished record is never
    /// overwritten; otherwise `started` (made by the caller: the record with
    /// `state="started"` and no outcome) takes the key. `false` when the
    /// held record is finished and nothing changed.
    pub fn record_started(&mut self, key: OutcomeKey, started: impl FnOnce() -> R) -> bool {
        if self.records.get(&key).is_some_and(R::is_finished) {
            return false;
        }
        self.records.insert(key, started());
        true
    }

    /// `record_finished` (`:46`): the first finish wins; `false` for a
    /// second one.
    pub fn record_finished(&mut self, key: OutcomeKey, finished: impl FnOnce() -> R) -> bool {
        if self.records.get(&key).is_some_and(R::is_finished) {
            return false;
        }
        self.records.insert(key, finished());
        true
    }

    /// `list_run` (`:54`): the records of one run, in insertion order.
    pub fn list_run<'a>(
        &'a self,
        tenant_id: &'a str,
        run_id: &'a str,
    ) -> impl Iterator<Item = &'a R> + 'a {
        self.records
            .iter()
            .filter(move |((tenant, run, _), _)| tenant == tenant_id && run == run_id)
            .map(|(_, record)| record)
    }

    /// `discard` (`:61`): forget the named invocations of one run.
    pub fn discard<S: AsRef<str>>(&mut self, tenant_id: &str, run_id: &str, ids: &[S]) {
        for id in ids {
            let key = (
                tenant_id.to_owned(),
                run_id.to_owned(),
                id.as_ref().to_owned(),
            );
            self.records.shift_remove(&key);
        }
    }

    /// Whether the record held under `key` is finished (a later start or
    /// finish of it changes nothing).
    pub fn holds_finished(&self, key: &OutcomeKey) -> bool {
        self.records.get(key).is_some_and(R::is_finished)
    }

    /// How many records it holds.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Every record held, in the order they were first recorded.
    pub fn records(&self) -> impl Iterator<Item = &R> {
        self.records.values()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

/// `InMemoryToolOutcomeStore` (`tool_outcomes.py:22`): the dict-backed
/// `IToolOutcomeStore`, durable only as long as the process.
pub struct InMemoryToolOutcomeStore {
    book: LevelLock<OutcomeBook<ToolInvocationRecord>>,
}

impl Default for InMemoryToolOutcomeStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryToolOutcomeStore {
    /// An empty store.
    pub fn new() -> Self {
        Self {
            book: LevelLock::new(Level::Cell, OutcomeBook::default()),
        }
    }

    /// `record.model_copy(update={"state": "started", "outcome": None})`.
    fn started(record: ToolInvocationRecord) -> ToolInvocationRecord {
        ToolInvocationRecord {
            state: ToolInvocationState::Started,
            outcome: None,
            ..record
        }
    }

    /// `record.model_copy(update={"state": "finished"})`.
    fn finished(record: ToolInvocationRecord) -> ToolInvocationRecord {
        ToolInvocationRecord {
            state: ToolInvocationState::Finished,
            ..record
        }
    }

    /// Record that a call started.
    pub fn put_started(&self, record: ToolInvocationRecord) {
        let key = record.key();
        self.book
            .with(|book| book.record_started(key, || Self::started(record)));
    }

    /// Record that a call finished; false when a finished record was there already.
    pub fn put_finished(&self, record: ToolInvocationRecord) -> bool {
        let key = record.key();
        self.book
            .with(|book| book.record_finished(key, || Self::finished(record)))
    }

    /// The records of one run, in order.
    pub fn records_of(&self, tenant_id: &str, run_id: &str) -> Vec<ToolInvocationRecord> {
        self.book
            .with(|book| book.list_run(tenant_id, run_id).cloned().collect())
    }

    /// Forget these records of one run.
    pub fn forget(&self, tenant_id: &str, run_id: &str, invocation_ids: &[String]) {
        self.book
            .with(|book| book.discard(tenant_id, run_id, invocation_ids));
    }
}

impl ToolOutcomeStore for InMemoryToolOutcomeStore {
    fn record_started<'a>(
        &'a self,
        _cx: &CallCx,
        record: ToolInvocationRecord,
    ) -> PortFuture<'a, ()> {
        self.put_started(record);
        crate::ports::ready(Ok(()))
    }

    fn record_finished<'a>(
        &'a self,
        _cx: &CallCx,
        record: ToolInvocationRecord,
    ) -> PortFuture<'a, bool> {
        let changed = self.put_finished(record);
        crate::ports::ready(Ok(changed))
    }

    fn list_run<'a>(
        &'a self,
        _cx: &CallCx,
        tenant_id: &str,
        run_id: &str,
    ) -> PortFuture<'a, Vec<ToolInvocationRecord>> {
        let records = self.records_of(tenant_id, run_id);
        crate::ports::ready(Ok(records))
    }

    fn discard<'a>(
        &'a self,
        _cx: &CallCx,
        tenant_id: &str,
        run_id: &str,
        invocation_ids: Vec<String>,
    ) -> PortFuture<'a, ()> {
        self.forget(tenant_id, run_id, &invocation_ids);
        crate::ports::ready(Ok(()))
    }
}

/// `new_invocation_id()` (`:69`): an identity for a call that has no
/// durable intent record to borrow one from.
pub fn new_invocation_id() -> String {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("{INVOCATION_ID_PREFIX}{}", &hex[..INVOCATION_ID_HEX_DIGITS])
}

/// What the two history rules read of a message: its role and the call ids
/// of its `tool_use` and `tool_result` blocks, in block order.
pub trait PairingView {
    /// The message's role.
    fn role(&self) -> MessageRole;
    /// `(is_result, tool_call_id)` of every tool block, in order.
    fn tool_blocks(&self) -> Vec<(bool, &str)>;
}

impl PairingView for Message {
    fn role(&self) -> MessageRole {
        self.role
    }

    fn tool_blocks(&self) -> Vec<(bool, &str)> {
        self.content_blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse(u) => Some((false, u.tool_call_id.as_str())),
                ContentBlock::ToolResult(r) => Some((true, r.tool_call_id.as_str())),
                _ => None,
            })
            .collect()
    }
}

impl<T: PairingView + ?Sized> PairingView for std::sync::Arc<T> {
    fn role(&self) -> MessageRole {
        (**self).role()
    }

    fn tool_blocks(&self) -> Vec<(bool, &str)> {
        (**self).tool_blocks()
    }
}

/// The indices, as `(message, block)`, of every `tool_use` that no
/// `tool_result` answers yet, keyed by call id in the order of a `dict`
/// filled by the walk (`unanswered_tool_uses`, `:74`): the first use of an
/// id fixes its place, a later use of the same id is the one kept.
pub fn unanswered_tool_use_positions<M: PairingView>(
    history: &[M],
) -> IndexMap<String, (usize, usize)> {
    let mut answered: HashSet<&str> = HashSet::new();
    let mut uses: IndexMap<String, (usize, usize)> = IndexMap::new();
    for (m, message) in history.iter().enumerate() {
        for (b, (is_result, id)) in message.tool_blocks().into_iter().enumerate() {
            if is_result {
                answered.insert(id);
            } else {
                uses.insert(id.to_owned(), (m, b));
            }
        }
    }
    uses.retain(|id, _| !answered.contains(id.as_str()));
    uses
}

/// `unanswered_tool_uses(history)` (`:74`) over the crate's messages.
pub fn unanswered_tool_uses(history: &[Message]) -> IndexMap<String, ToolUseBlock> {
    unanswered_tool_use_positions(history)
        .into_iter()
        .filter_map(|(id, (m, b))| {
            let block = history[m]
                .content_blocks
                .iter()
                .filter(|block| {
                    matches!(
                        block,
                        ContentBlock::ToolUse(_) | ContentBlock::ToolResult(_)
                    )
                })
                .nth(b)?;
            match block {
                ContentBlock::ToolUse(u) => Some((id, u.clone())),
                _ => None,
            }
        })
        .collect()
}

/// Where `place_result_in_source_order` (`:83`) inserts the result for
/// `tool_call_id`: after the first assistant message that asked for it,
/// behind every tool message right after it that answers only calls asked
/// before it in that message. `None` when no assistant message asked for
/// the call.
pub fn result_position<M: PairingView>(history: &[M], tool_call_id: &str) -> Option<usize> {
    for (index, message) in history.iter().enumerate() {
        if message.role() != MessageRole::Assistant {
            continue;
        }
        let order: Vec<&str> = message
            .tool_blocks()
            .into_iter()
            .filter(|(is_result, _)| !is_result)
            .map(|(_, id)| id)
            .collect();
        // `order.index(...)`: the first occurrence.
        let Some(position) = order.iter().position(|id| *id == tool_call_id) else {
            continue;
        };
        let earlier: HashSet<&str> = order[..position].iter().copied().collect();
        let mut at = index + 1;
        while at < history.len() && history[at].role() == MessageRole::Tool {
            let answers: HashSet<&str> = history[at]
                .tool_blocks()
                .into_iter()
                .filter(|(is_result, _)| *is_result)
                .map(|(_, id)| id)
                .collect();
            if answers.is_empty() || !answers.is_subset(&earlier) {
                break;
            }
            at += 1;
        }
        return Some(at);
    }
    None
}

/// `place_result_in_source_order(history, block)` (`:83`) over the crate's
/// messages: `false` when history holds no call the block answers.
pub fn place_result_in_source_order(history: &mut Vec<Message>, block: ToolResultBlock) -> bool {
    match result_position(history, &block.tool_call_id) {
        Some(at) => {
            history.insert(
                at,
                Message::new(MessageRole::Tool, vec![ContentBlock::ToolResult(block)]),
            );
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::TextBlock;

    fn batch(ids: &[&str]) -> Vec<Message> {
        vec![
            Message::new(
                MessageRole::User,
                vec![ContentBlock::Text(TextBlock::new("go"))],
            ),
            Message::new(
                MessageRole::Assistant,
                ids.iter()
                    .map(|id| {
                        ContentBlock::ToolUse(ToolUseBlock {
                            tool_call_id: (*id).to_owned(),
                            name: "Send".to_owned(),
                            arguments_json: "{}".to_owned(),
                        })
                    })
                    .collect(),
            ),
        ]
    }

    fn answered(history: &[Message]) -> Vec<String> {
        history
            .iter()
            .flat_map(|m| m.content_blocks.iter())
            .filter_map(|b| match b {
                ContentBlock::ToolResult(r) => Some(r.tool_call_id.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn replayed_out_of_order_lands_in_source_order() {
        let mut history = batch(&["a", "b", "c"]);
        for id in ["c", "a", "b"] {
            assert!(place_result_in_source_order(
                &mut history,
                ToolResultBlock::new(id, id)
            ));
        }
        assert_eq!(answered(&history), ["a", "b", "c"]);
    }

    #[test]
    fn a_result_for_an_unknown_call_is_not_placed() {
        let mut history = batch(&["a"]);
        assert!(!place_result_in_source_order(
            &mut history,
            ToolResultBlock::new("zz", "x")
        ));
        assert!(answered(&history).is_empty());
    }

    #[test]
    fn only_unanswered_calls_are_listed_in_first_seen_order() {
        let mut history = batch(&["b", "a", "c"]);
        history.push(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(ToolResultBlock::new("a", "done"))],
        ));
        let open: Vec<String> = unanswered_tool_uses(&history).into_keys().collect();
        assert_eq!(open, ["b", "c"]);
    }

    #[test]
    fn a_finished_record_is_never_overwritten() {
        let store = InMemoryToolOutcomeStore::new();
        let record = ToolInvocationRecord {
            invocation_id: "i".into(),
            tenant_id: "t".into(),
            run_id: "r".into(),
            tool_call_id: "c".into(),
            tool_name: "Send".into(),
            arguments_digest: "d".into(),
            step: 0,
            repeat_safe: false,
            state: ToolInvocationState::Started,
            outcome: None,
        };
        assert!(store.put_finished(record.clone()));
        assert!(!store.put_finished(record.clone()));
        store.put_started(record);
        let held = store.records_of("t", "r");
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].state, ToolInvocationState::Finished);
        store.forget("t", "r", &["i".to_owned()]);
        assert!(store.records_of("t", "r").is_empty());
    }

    #[test]
    fn invocation_ids_do_not_repeat() {
        let a = new_invocation_id();
        assert_eq!(
            a.len(),
            INVOCATION_ID_PREFIX.len() + INVOCATION_ID_HEX_DIGITS
        );
        assert_ne!(a, new_invocation_id());
    }
}
