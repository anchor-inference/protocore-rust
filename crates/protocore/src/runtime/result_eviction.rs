// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/result_eviction.py @ 0e80b0c.
//!
//! Evict unmarked results of read-shaped tools from the next LLM request.
//! Which tools count as read-shaped is a tenant policy
//! (`LoopConstants.result_eviction_tool_names`), not a core invariant.
//!
//! The engine's history is never mutated: only the view a request is built
//! from is rewritten, and compacted-tool-result placeholders are left as
//! they are. Every function here reads a history in one pass (or a fixed
//! number of passes), never once per block.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::constants::PROTOCOL_COMPACTED_TOOL_RESULT_V1;
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::{
    ToolArgumentSlot, ToolRole, ToolRoleMap, WORKSPACE_INSPECTION_ROLES, WORKSPACE_MUTATION_ROLES,
};
use crate::contracts::types::{ContentBlock, Message, ToolResultBlock, ToolUseBlock};
use crate::json_utils::loads_lenient;
use crate::ports::PortError;
use crate::ports::history::HistorySnapshot;
use crate::runtime::tool_arguments::{argument_names, string_argument};

/// The roles whose call makes an earlier view of the same path untrue
/// (`PATH_INVALIDATING_ROLES`): every role that changes a file, not only the
/// one that rewrites it whole.
pub const PATH_INVALIDATING_ROLES: [ToolRole; 4] = WORKSPACE_MUTATION_ROLES;

/// The template that replaces an evicted result.
pub const RESULT_EVICTION_TEMPLATE: &str = "result_eviction";

/// Metadata key an evicted result is marked with.
pub const EVICTED_METADATA_KEY: &str = "evicted";

/// A template render, as the request pipeline hands it to the view rewrites:
/// `IPromptTemplateProvider.render(name, context)` bound to the call's
/// witness by the caller, so the rewrites never hold a port themselves.
pub type Render<'r> = dyn FnMut(&str, &Map<String, Value>) -> Result<String, PortError> + 'r;

/// Which tools' unmarked results may be dropped from the next request
/// (`evictable_tool_names`): the configured names, or - when the list is
/// empty - the host's workspace-inspection tools.
pub fn evictable_tool_names(rc: &LoopConstants, roles: &ToolRoleMap) -> BTreeSet<String> {
    let configured: BTreeSet<String> = rc.result_eviction_tool_names.iter().cloned().collect();
    if !configured.is_empty() {
        return configured;
    }
    roles.names_with(&WORKSPACE_INSPECTION_ROLES)
}

/// `is_compacted_placeholder(content)`: the marker anywhere in the text (the
/// wire-format module's test of the same name asks for it at the start).
pub fn is_compacted_placeholder(content: &str) -> bool {
    content.contains(PROTOCOL_COMPACTED_TOOL_RESULT_V1)
}

/// How many times [`tool_names_by_call_id`] has walked a history in this
/// process: the property a per-block lookup would break is "one walk per
/// pass", and this is how a test asks for it.
static TOOL_NAME_WALKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The number of history walks [`tool_names_by_call_id`] has made.
pub fn tool_name_walks() -> u64 {
    TOOL_NAME_WALKS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Every call id in `history` mapped to the name of the tool it called, in
/// one forward pass; the first block for an id wins
/// (`tool_names_by_call_id`). Borrowed from the history, nothing copied.
pub fn tool_names_by_call_id<'a, I>(history: I) -> HashMap<&'a str, &'a str>
where
    I: IntoIterator<Item = &'a Message>,
{
    TOOL_NAME_WALKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut names: HashMap<&'a str, &'a str> = HashMap::new();
    for message in history {
        for block in &message.content_blocks {
            if let ContentBlock::ToolUse(block) = block {
                names
                    .entry(block.tool_call_id.as_str())
                    .or_insert(block.name.as_str());
            }
        }
    }
    names
}

/// The name of the tool whose `ToolUseBlock` carries `tool_call_id`
/// (`tool_name_for_result`); `None` when the call is no longer there.
pub fn tool_name_for_result<'a, I>(history: I, tool_call_id: &str) -> Option<&'a str>
where
    I: IntoIterator<Item = &'a Message>,
{
    history.into_iter().find_map(|message| {
        message.content_blocks.iter().find_map(|block| match block {
            ContentBlock::ToolUse(block) if block.tool_call_id == tool_call_id => {
                Some(block.name.as_str())
            }
            _ => None,
        })
    })
}

/// `posixpath.normpath(path)`.
pub fn posix_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let mut initial_slashes = usize::from(path.starts_with('/'));
    if initial_slashes == 1 && path.starts_with("//") && !path.starts_with("///") {
        initial_slashes = 2;
    }
    let mut comps: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp != ".." || (initial_slashes == 0 && comps.is_empty()) || comps.last() == Some(&"..")
        {
            comps.push(comp);
        } else if !comps.is_empty() {
            comps.pop();
        }
    }
    let joined = comps.join("/");
    let out = format!("{}{}", "/".repeat(initial_slashes), joined);
    if out.is_empty() { ".".to_string() } else { out }
}

/// One spelling for a path, so two names for one file compare equal
/// (`_normalised_path`): pure text, no filesystem.
fn normalised_path(path: Option<&str>) -> Option<String> {
    match path {
        None | Some("") => None,
        Some(path) => Some(posix_normpath(path)),
    }
}

/// The path argument of a call, read the way the runtime reads arguments
/// (`_call_path`). The substring test first: most calls carry no path.
pub fn call_path(
    block: &ToolUseBlock,
    roles: &ToolRoleMap,
    spellings: &[String],
) -> Option<String> {
    if !spellings
        .iter()
        .any(|name| block.arguments_json.contains(name.as_str()))
    {
        return None;
    }
    let arguments = loads_lenient(&block.arguments_json).ok()?;
    normalised_path(string_argument(&arguments, ToolArgumentSlot::Path, roles))
}

/// The normalised path argument of every tool call of one message, by block
/// index, remembered per message allocation and spelling list: a message is
/// immutable, so its arguments are parsed once for the life of the message,
/// not on every request build.
fn message_call_paths(
    message: &Arc<Message>,
    roles: &ToolRoleMap,
    spellings: &[String],
    spellings_key: u64,
) -> Arc<[(usize, Arc<str>)]> {
    use crate::exec::lock::{Level, LevelLock};
    use std::sync::{OnceLock, Weak};
    type Memo = HashMap<(usize, u64), (Weak<Message>, Arc<[(usize, Arc<str>)]>)>;
    type Order = std::collections::VecDeque<(usize, u64)>;
    static MEMO: OnceLock<LevelLock<(Memo, Order)>> = OnceLock::new();
    const MAX_ENTRIES: usize = 16_384;
    let memo = MEMO.get_or_init(|| LevelLock::with_default(Level::Cell));
    let key = (Arc::as_ptr(message) as usize, spellings_key);
    if let Some(found) = memo.with(|(entries, _)| {
        entries
            .get(&key)
            .filter(|(source, _)| Weak::as_ptr(source) == Arc::as_ptr(message))
            .map(|(_, paths)| paths.clone())
    }) {
        return found;
    }
    let paths: Arc<[(usize, Arc<str>)]> = message
        .content_blocks
        .iter()
        .enumerate()
        .filter_map(|(index, block)| match block {
            ContentBlock::ToolUse(call) => {
                call_path(call, roles, spellings).map(|path| (index, Arc::from(path)))
            }
            _ => None,
        })
        .collect();
    memo.with(|(entries, order)| {
        if entries
            .insert(key, (Arc::downgrade(message), paths.clone()))
            .is_none()
        {
            order.push_back(key);
        }
        while entries.len() > MAX_ENTRIES {
            let Some(old) = order.pop_front() else {
                break;
            };
            entries.remove(&old);
        }
    });
    paths
}

/// Call ids whose pinned result the run has since made untrue
/// (`pins_invalidated_by_writes`): a result carrying a path is invalidated by
/// any later successful write - counted from where the write's own result
/// lands - or still unanswered write, whose tool holds a path-changing role
/// and whose path argument names the same file.
pub fn pins_invalidated_by_writes(
    history: &HistorySnapshot,
    roles: &ToolRoleMap,
) -> HashSet<String> {
    let mut invalidated: HashSet<String> = HashSet::new();
    if !roles.is_declared() {
        return invalidated;
    }
    let writing_names = roles.names_with(&PATH_INVALIDATING_ROLES);
    if writing_names.is_empty() {
        return invalidated;
    }
    let spellings = argument_names(ToolArgumentSlot::Path, roles);
    // Whether each answered call failed; the last answer for an id wins, as
    // a dict comprehension keeps it.
    let mut answered: HashMap<&str, bool> = HashMap::new();
    for message in history.iter() {
        for block in &message.content_blocks {
            if let ContentBlock::ToolResult(block) = block {
                answered.insert(block.tool_call_id.as_str(), block.is_error);
            }
        }
    }
    let spellings_key = {
        use std::hash::{Hash, Hasher};
        let mut state = std::collections::hash_map::DefaultHasher::new();
        spellings.hash(&mut state);
        state.finish()
    };
    // The results that read each path, in order, and how many of them are in
    // `invalidated` already: a later write adds only the ones after those,
    // so a history that writes the same files over and over is one pass, not
    // one pass per write.
    let mut results_by_path: HashMap<Arc<str>, (Vec<&str>, usize)> = HashMap::new();
    let invalidate = |entry: &mut (Vec<&str>, usize), invalidated: &mut HashSet<String>| {
        let (ids, done) = entry;
        invalidated.extend(ids[*done..].iter().map(|id| (*id).to_string()));
        *done = ids.len();
    };
    let mut call_paths: HashMap<&str, Arc<str>> = HashMap::new();
    let mut writing_calls: HashSet<&str> = HashSet::new();
    for position in 0..history.len() {
        let Some(shared) = history.get_shared(position) else {
            continue;
        };
        let message: &Message = shared;
        let has_use = message
            .content_blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolUse(_)));
        let paths = if has_use {
            message_call_paths(shared, roles, &spellings, spellings_key)
        } else {
            Arc::from(Vec::new())
        };
        for (block_index, block) in message.content_blocks.iter().enumerate() {
            match block {
                ContentBlock::ToolUse(block) => {
                    let Some(path) = paths
                        .iter()
                        .find(|(index, _)| *index == block_index)
                        .map(|(_, path)| path.clone())
                    else {
                        continue;
                    };
                    let id = block.tool_call_id.as_str();
                    if !writing_names.contains(&block.name) {
                        call_paths.insert(id, path);
                        continue;
                    }
                    if answered.contains_key(id) {
                        writing_calls.insert(id);
                    } else if let Some(entry) = results_by_path.get_mut(&*path) {
                        invalidate(entry, &mut invalidated);
                    }
                    call_paths.insert(id, path);
                }
                ContentBlock::ToolResult(block) => {
                    let id = block.tool_call_id.as_str();
                    let own = normalised_path(block.path.as_deref()).map(Arc::<str>::from);
                    let called = call_paths.get(id).cloned();
                    // A set of the two spellings: the same path once.
                    let mut known: Vec<Arc<str>> = Vec::with_capacity(2);
                    for path in [own, called].into_iter().flatten() {
                        if !known.contains(&path) {
                            known.push(path);
                        }
                    }
                    if writing_calls.contains(id) && !block.is_error {
                        for path in &known {
                            if let Some(entry) = results_by_path.get_mut(&**path) {
                                invalidate(entry, &mut invalidated);
                            }
                        }
                    }
                    for path in known {
                        results_by_path.entry(path).or_default().0.push(id);
                    }
                }
                _ => {}
            }
        }
    }
    invalidated
}

/// Whether this result must survive the next request build
/// (`is_pinned_result`). An invalidated pin loses to nothing else.
pub fn is_pinned_result(
    block: &ToolResultBlock,
    pinned_ids: &HashSet<String>,
    keep_marked: bool,
    invalidated_ids: &HashSet<String>,
) -> bool {
    if !keep_marked {
        return false;
    }
    if invalidated_ids.contains(&block.tool_call_id) {
        return false;
    }
    if pinned_ids.contains(&block.tool_call_id) {
        return true;
    }
    if block.metadata.get("retention") == Some(&Value::String("pinned".to_string())) {
        return true;
    }
    match block.metadata.get("keep") {
        Some(Value::Bool(true)) => true,
        Some(Value::String(text)) => text == "true",
        _ => false,
    }
}

/// The id -> tool name map of a plan: walked from the history, or given by a
/// host that replaced `tool_names_by_call_id`.
enum ToolNames<'h> {
    Walked(HashMap<&'h str, &'h str>),
    Given(HashMap<String, String>),
}

impl ToolNames<'_> {
    fn get(&self, call_id: &str) -> Option<&str> {
        match self {
            ToolNames::Walked(names) => names.get(call_id).copied(),
            ToolNames::Given(names) => names.get(call_id).map(String::as_str),
        }
    }
}

/// What one request build decides about eviction, computed once over the
/// history and then applied message by message ([`EvictionPlan::apply`]).
pub struct EvictionPlan<'h> {
    evictable: BTreeSet<String>,
    pinned: HashSet<String>,
    keep_marked: bool,
    tool_names: ToolNames<'h>,
    invalidated: HashSet<String>,
}

impl<'h> EvictionPlan<'h> {
    /// The plan for `history`; `None` when eviction is off or no tool
    /// qualifies (the view is then the history as it is).
    pub fn new(
        history: &'h HistorySnapshot,
        rc: &LoopConstants,
        pinned_ids: &HashSet<String>,
        roles: &ToolRoleMap,
    ) -> Option<Self> {
        Self::with_names(history, rc, pinned_ids, roles, None)
    }

    /// [`EvictionPlan::new`] over the names a host's own
    /// `tool_names_by_call_id` gave, instead of a walk of the history.
    pub fn with_names(
        history: &'h HistorySnapshot,
        rc: &LoopConstants,
        pinned_ids: &HashSet<String>,
        roles: &ToolRoleMap,
        given: Option<HashMap<String, String>>,
    ) -> Option<Self> {
        if !rc.result_eviction_enabled {
            return None;
        }
        let evictable = evictable_tool_names(rc, roles);
        if evictable.is_empty() {
            return None;
        }
        Some(Self {
            evictable,
            pinned: pinned_ids.clone(),
            keep_marked: rc.result_eviction_keep_marked,
            tool_names: match given {
                Some(names) => ToolNames::Given(names),
                None => ToolNames::Walked(tool_names_by_call_id(history.iter())),
            },
            invalidated: pins_invalidated_by_writes(history, roles),
        })
    }

    /// The message with its evictable results replaced, or `None` when it
    /// keeps every block; the evicted call ids are appended to `evicted`.
    pub fn apply(
        &self,
        message: &Message,
        render: &mut Render<'_>,
        evicted: &mut Vec<String>,
    ) -> Result<Option<Message>, PortError> {
        let mut new_blocks: Option<Vec<ContentBlock>> = None;
        for (index, block) in message.content_blocks.iter().enumerate() {
            let replacement = match block {
                ContentBlock::ToolResult(result) => self.evict(result, render)?,
                _ => None,
            };
            match replacement {
                Some(result) => {
                    evicted.push(result.tool_call_id.clone());
                    let blocks =
                        new_blocks.get_or_insert_with(|| message.content_blocks[..index].to_vec());
                    blocks.push(ContentBlock::ToolResult(result));
                }
                None => {
                    if let Some(blocks) = new_blocks.as_mut() {
                        blocks.push(block.clone());
                    }
                }
            }
        }
        Ok(new_blocks.map(|content_blocks| Message {
            content_blocks,
            ..message.clone_without_blocks()
        }))
    }

    /// Whether [`apply`](Self::apply) would rewrite `message`, and a digest of
    /// what it would decide: the call ids it evicts, hashed into `state`.
    /// Cheap - no render, no copy - so a caller can reuse an earlier rewrite.
    pub fn decision(&self, message: &Message, state: &mut impl std::hash::Hasher) -> bool {
        use std::hash::Hash;
        let mut any = false;
        for (index, block) in message.content_blocks.iter().enumerate() {
            if let ContentBlock::ToolResult(result) = block
                && self.would_evict(result)
            {
                index.hash(state);
                any = true;
            }
        }
        any
    }

    /// The call ids [`apply`](Self::apply) evicts from `message`, appended.
    pub fn evicted_ids(&self, message: &Message, evicted: &mut Vec<String>) {
        for block in &message.content_blocks {
            if let ContentBlock::ToolResult(result) = block
                && self.would_evict(result)
            {
                evicted.push(result.tool_call_id.clone());
            }
        }
    }

    fn would_evict(&self, block: &ToolResultBlock) -> bool {
        !is_compacted_placeholder(&block.content)
            && self
                .tool_names
                .get(block.tool_call_id.as_str())
                .is_some_and(|name| self.evictable.contains(name))
            && !is_pinned_result(block, &self.pinned, self.keep_marked, &self.invalidated)
    }

    fn evict(
        &self,
        block: &ToolResultBlock,
        render: &mut Render<'_>,
    ) -> Result<Option<ToolResultBlock>, PortError> {
        if is_compacted_placeholder(&block.content) {
            return Ok(None);
        }
        let Some(name) = self.tool_names.get(block.tool_call_id.as_str()) else {
            return Ok(None);
        };
        if !self.evictable.contains(name) {
            return Ok(None);
        }
        if is_pinned_result(block, &self.pinned, self.keep_marked, &self.invalidated) {
            return Ok(None);
        }
        let mut context = Map::new();
        context.insert(
            "tool_call_id".to_string(),
            Value::String(block.tool_call_id.clone()),
        );
        let placeholder = render(RESULT_EVICTION_TEMPLATE, &context)?;
        let mut metadata = block.metadata.clone();
        metadata.insert(EVICTED_METADATA_KEY.to_string(), Value::Bool(true));
        Ok(Some(ToolResultBlock {
            content: placeholder,
            metadata,
            ..block.clone_without_content()
        }))
    }
}

/// A shallow copy of a message without its blocks, for `model_copy(update=
/// {"content_blocks": ...})`.
pub(crate) trait CloneWithout {
    fn clone_without_blocks(&self) -> Message;
}

impl CloneWithout for Message {
    fn clone_without_blocks(&self) -> Message {
        Message {
            role: self.role,
            content_blocks: Vec::new(),
            reasoning_content: self.reasoning_content.clone(),
            reasoning_items: self.reasoning_items.clone(),
            created_at: self.created_at,
            metadata: self.metadata.clone(),
        }
    }
}

/// A copy of a result without its text, for `model_copy(update=
/// {"content": ...})`.
pub(crate) trait CloneWithoutContent {
    fn clone_without_content(&self) -> ToolResultBlock;
}

impl CloneWithoutContent for ToolResultBlock {
    fn clone_without_content(&self) -> ToolResultBlock {
        ToolResultBlock {
            tool_call_id: self.tool_call_id.clone(),
            content: String::new(),
            is_error: self.is_error,
            metadata: self.metadata.clone(),
            canonical_ref: self.canonical_ref.clone(),
            canonical_content: self.canonical_content.clone(),
            path: self.path.clone(),
            images: self.images.clone(),
        }
    }
}

/// A view message: the history's own shared message, or a rewritten copy.
pub type ViewMessage = Arc<Message>;

/// `evict_history_for_llm`: the view with unmarked read-shaped results
/// replaced, and the evicted call ids. Unchanged messages are the history's
/// own (shared, not copied).
pub fn evict_history_for_llm(
    history: &HistorySnapshot,
    rc: &LoopConstants,
    render: &mut Render<'_>,
    pinned_ids: &HashSet<String>,
    roles: &ToolRoleMap,
) -> Result<(Vec<ViewMessage>, Vec<String>), PortError> {
    evict_history_with_names(history, rc, render, pinned_ids, roles, None)
}

/// [`evict_history_for_llm`] over the names a host's own
/// `tool_names_by_call_id` gave.
pub fn evict_history_with_names(
    history: &HistorySnapshot,
    rc: &LoopConstants,
    render: &mut Render<'_>,
    pinned_ids: &HashSet<String>,
    roles: &ToolRoleMap,
    given: Option<HashMap<String, String>>,
) -> Result<(Vec<ViewMessage>, Vec<String>), PortError> {
    let shared = || history.iter_shared().cloned();
    let Some(plan) = EvictionPlan::with_names(history, rc, pinned_ids, roles, given) else {
        return Ok((shared().collect(), Vec::new()));
    };
    let mut evicted = Vec::new();
    let mut view = Vec::with_capacity(history.len());
    for message in shared() {
        match plan.apply(&message, render, &mut evicted)? {
            Some(rewritten) => view.push(Arc::new(rewritten)),
            None => view.push(message),
        }
    }
    Ok((view, evicted))
}

/// [`evict_history_for_llm`] as a history: the list itself, not a copy of
/// it, when no result is replaced - the same messages in the same order
/// either way.
pub fn evicted_history(
    history: &HistorySnapshot,
    rc: &LoopConstants,
    render: &mut Render<'_>,
    pinned_ids: &HashSet<String>,
    roles: &ToolRoleMap,
) -> Result<(HistorySnapshot, Vec<String>), PortError> {
    let Some(plan) = EvictionPlan::new(history, rc, pinned_ids, roles) else {
        return Ok((history.clone(), Vec::new()));
    };
    let mut evicted = Vec::new();
    // The view is made at the first message that is rewritten.
    let mut view: Option<Vec<ViewMessage>> = None;
    for (index, message) in history.iter_shared().enumerate() {
        match plan.apply(message, render, &mut evicted)? {
            Some(rewritten) => view
                .get_or_insert_with(|| history.iter_shared().take(index).cloned().collect())
                .push(Arc::new(rewritten)),
            None => {
                if let Some(view) = view.as_mut() {
                    view.push(message.clone());
                }
            }
        }
    }
    Ok(match view {
        Some(view) => (view.into_iter().collect(), evicted),
        None => (history.clone(), evicted),
    })
}

/// Cap tool output lines (`apply_line_cap`); `max_lines <= 0` is a no-op.
pub fn apply_line_cap(content: &str, max_lines: i64) -> String {
    let Ok(cap) = usize::try_from(max_lines) else {
        return content.to_string();
    };
    if cap == 0 {
        return content.to_string();
    }
    let lines = py_splitlines(content);
    if lines.len() <= cap {
        return content.to_string();
    }
    let mut kept: Vec<String> = lines[..cap]
        .iter()
        .map(|line| (*line).to_string())
        .collect();
    kept.push(format!("...[{} lines truncated]", lines.len() - cap));
    kept.join("\n")
}

/// `str.splitlines()` (without the ends): the boundaries Python's `str`
/// knows, `\r\n` as one.
pub fn py_splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        let boundary = matches!(
            c,
            '\n' | '\r'
                | '\u{0b}'
                | '\u{0c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !boundary {
            continue;
        }
        lines.push(&text[start..index]);
        let mut next = index + c.len_utf8();
        if c == '\r'
            && let Some((_, '\n')) = chars.peek()
        {
            chars.next();
            next += 1;
        }
        start = next;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normpath_matches_posixpath() {
        for (path, expected) in [
            ("", "."),
            ("./a/b/", "a/b"),
            ("a//b/./c/..", "a/b"),
            ("/../a", "/a"),
            ("//x/../y", "//y"),
            ("///x", "/x"),
            ("../../a", "../../a"),
            ("a/../..", ".."),
            ("/", "/"),
            (".", "."),
        ] {
            assert_eq!(posix_normpath(path), expected, "{path:?}");
        }
    }

    #[test]
    fn line_cap() {
        assert_eq!(apply_line_cap("a\nb\nc", 2), "a\nb\n...[1 lines truncated]");
        assert_eq!(apply_line_cap("a\nb", 0), "a\nb");
        assert_eq!(apply_line_cap("a\r\nb\n", 2), "a\r\nb\n");
        assert_eq!(py_splitlines("a\r\nb\x0bc\n"), ["a", "b", "c"]);
    }
}
