// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's history as the ports hand it out: a persistent list of
//! shared messages.
//!
//! A [`HistorySnapshot`] is a value. Cloning one is three reference counts.
//! Appending to one makes a new version in amortized constant time and
//! leaves every other clone as it was. So a port can hand the engine's list
//! out on every read, and a turn can append a message and write the list
//! back, without copying the messages or the list.
//!
//! The layout is a 32-way trie of full leaves plus a tail that holds the
//! last 1 to 32 messages, as in a Clojure vector. An append writes into the
//! tail. Only when the tail is full is it moved into the trie, which copies
//! one path of at most 32 pointers per level, at most six levels for any
//! history a run can hold. Reading message `i` walks that path. A walk over
//! the whole list visits each leaf once.
//!
//! A fact about the list that is a fold over its messages - which tool each
//! call id named, where the run last did work - is kept with the list
//! ([`HistoryFact`], [`HistorySnapshot::fact`]). Every clone of a history
//! and every list made by appending to one share the kept facts, and a fact
//! asked of a list that extends the one it was folded over takes only the
//! messages appended since. Whether one list extends another is read from
//! the trie: two versions hold the same nodes for the messages they share,
//! so the comparison walks one path of the trie and the two tails, not the
//! lists.

use std::any::{Any, TypeId};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::contract::Message;
use crate::exec::lock::{Level, LevelLock};

const BITS: u32 = 5;
const WIDTH: usize = 1 << BITS;
const MASK: usize = WIDTH - 1;

#[derive(Clone)]
enum Node {
    Branch(Vec<Arc<Node>>),
    Leaf(Vec<Arc<Message>>),
}

/// The engine's history: a persistent list of shared messages.
#[derive(Clone)]
pub struct HistorySnapshot {
    len: usize,
    /// The level of the root's children: `BITS` while they are leaves.
    shift: u32,
    root: Arc<Node>,
    tail: Arc<Vec<Arc<Message>>>,
    /// The facts folded over versions of this list ([`HistoryFact`]):
    /// shared by every clone and by every list appended to one.
    facts: Arc<Facts>,
}

impl Default for HistorySnapshot {
    fn default() -> Self {
        Self::new()
    }
}

impl HistorySnapshot {
    /// An empty history.
    pub fn new() -> Self {
        Self {
            len: 0,
            shift: BITS,
            root: Arc::new(Node::Branch(Vec::new())),
            tail: Arc::new(Vec::new()),
            facts: Arc::new(Facts::default()),
        }
    }

    /// How many messages it holds.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The index of the first message of the tail.
    fn tail_offset(&self) -> usize {
        if self.len < WIDTH {
            0
        } else {
            ((self.len - 1) >> BITS) << BITS
        }
    }

    /// The leaf that holds message `index`, which is below `tail_offset`.
    fn leaf(&self, index: usize) -> &[Arc<Message>] {
        let mut node = &*self.root;
        let mut level = self.shift;
        loop {
            match node {
                Node::Branch(children) => {
                    let Some(child) = children.get((index >> level) & MASK) else {
                        return &[];
                    };
                    node = child;
                    level = level.saturating_sub(BITS);
                }
                Node::Leaf(items) => return items,
            }
        }
    }

    /// The shared message at `index`.
    pub fn get_shared(&self, index: usize) -> Option<&Arc<Message>> {
        if index >= self.len {
            return None;
        }
        let offset = self.tail_offset();
        if index >= offset {
            self.tail.get(index - offset)
        } else {
            self.leaf(index).get(index & MASK)
        }
    }

    /// The message at `index`.
    pub fn get(&self, index: usize) -> Option<&Message> {
        self.get_shared(index).map(|message| &**message)
    }

    /// The first message.
    pub fn first(&self) -> Option<&Message> {
        self.get(0)
    }

    /// The last message.
    pub fn last(&self) -> Option<&Message> {
        self.tail.last().map(|message| &**message)
    }

    /// The messages in order.
    pub fn iter(&self) -> Iter<'_> {
        Iter {
            history: self,
            index: 0,
            leaf: &[],
        }
    }

    /// Append `message`: this value becomes the longer list, and every clone
    /// of it stays as it was. Amortized constant time.
    pub fn push(&mut self, message: impl Into<Arc<Message>>) {
        let message = message.into();
        if self.len - self.tail_offset() < WIDTH {
            Arc::make_mut(&mut self.tail).push(message);
            self.len += 1;
            return;
        }
        let full = std::mem::replace(&mut self.tail, Arc::new(vec![message]));
        let leaf = Node::Leaf(Arc::try_unwrap(full).unwrap_or_else(|shared| (*shared).clone()));
        if (self.len >> BITS) > (1usize << self.shift) {
            let path = new_path(self.shift, leaf);
            let old = std::mem::replace(&mut self.root, Arc::new(Node::Branch(Vec::new())));
            self.root = Arc::new(Node::Branch(vec![old, path]));
            self.shift += BITS;
        } else {
            self.root = push_tail(self.len, self.shift, &self.root, leaf);
        }
        self.len += 1;
    }

    /// A new list: this one and `message` after it.
    #[must_use]
    pub fn pushed(&self, message: impl Into<Arc<Message>>) -> Self {
        let mut next = self.clone();
        next.push(message);
        next
    }

    /// The messages as an owned list (a copy of every message).
    pub fn to_vec(&self) -> Vec<Message> {
        self.iter().cloned().collect()
    }

    /// Whether `self` and `other` are the same version of one list: no
    /// message was copied between them.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.len == other.len
            && Arc::ptr_eq(&self.root, &other.root)
            && Arc::ptr_eq(&self.tail, &other.tail)
    }

    /// How many leading messages of `self` and `other` are the same shared
    /// messages: the longest prefix both hold as the very same `Arc`s.
    ///
    /// Two versions of one list (a clone and what was appended to it) share
    /// the nodes of the messages they have in common, and a shared node is
    /// taken whole, so this walks one path of the trie and the tails. Two
    /// lists built apart are compared message by message.
    pub fn shared_prefix_len(&self, other: &Self) -> usize {
        self.version().shared_prefix_len(&other.version())
    }

    fn version(&self) -> Version {
        Version {
            len: self.len,
            shift: self.shift,
            root: self.root.clone(),
            tail: self.tail.clone(),
        }
    }

    /// The fact `F` of this history, read by `read`.
    ///
    /// The fold kept for the list is brought up to date first: when it was
    /// folded over a version this history extends, only the messages
    /// appended since are taken; otherwise (the list was rebuilt, cut, or
    /// the kept fold is of a longer or a diverged version) it is folded
    /// again from the first message. Either way `read` sees exactly what a
    /// fold over the whole list gives.
    ///
    /// `read` runs with no lock held and may ask for other facts.
    pub fn fact<F: HistoryFact, R>(&self, read: impl FnOnce(&F) -> R) -> R {
        let kind = TypeId::of::<F>();
        // Taken out of the table while it is brought up to date and read:
        // a thread that asks meanwhile folds its own and the later one put
        // back stays.
        let taken = self.facts.kept.with(|kept| {
            kept.iter()
                .position(|k| k.kind == kind)
                .map(|at| kept.swap_remove(at))
        });
        let mine = self.version();
        let (mut state, from) = match taken {
            Some(Kept { of, state, .. }) => match state.downcast::<F>() {
                Ok(state) if of.len <= mine.len && of.shared_prefix_len(&mine) == of.len => {
                    (state, of.len)
                }
                _ => (Box::new(F::default()), 0),
            },
            None => (Box::new(F::default()), 0),
        };
        if from < self.len {
            FACT_MESSAGES_TAKEN.fetch_add(
                u64::try_from(self.len - from).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
            let mut index = from;
            let mut rest = self.iter_shared_from(from);
            while let Some(message) = rest.next_shared() {
                state.take(index, message);
                index += 1;
            }
        }
        let out = read(&state);
        self.facts.kept.with(|kept| {
            kept.retain(|k| k.kind != kind);
            kept.push(Kept {
                kind,
                of: mine,
                state,
            });
        });
        out
    }

    /// The shared messages in order: the list's own `Arc`s, leaf by leaf
    /// (a walk of `get_shared` over the indexes goes down the trie for
    /// every message).
    pub fn iter_shared(&self) -> impl Iterator<Item = &Arc<Message>> + '_ {
        let mut rest = self.iter_shared_from(0);
        std::iter::from_fn(move || rest.next_shared())
    }

    /// The messages from `index` on, as the shared `Arc`s.
    fn iter_shared_from(&self, index: usize) -> SharedIter<'_> {
        SharedIter {
            history: self,
            index,
            leaf: &[],
        }
    }
}

/// How many messages every [`HistorySnapshot::fact`] of this process has
/// taken so far: what shows that a fact asked again after an append took
/// the appended messages only.
pub fn fact_messages_taken() -> u64 {
    FACT_MESSAGES_TAKEN.load(Ordering::Relaxed)
}

static FACT_MESSAGES_TAKEN: AtomicU64 = AtomicU64::new(0);

/// A fact about a history that is a fold over its messages in order, kept
/// with the list and brought up to date by what was appended since
/// ([`HistorySnapshot::fact`]).
///
/// The fold starts from `Default` and takes every message once, with its
/// index. It may depend on nothing but the messages it took, in the order
/// it took them: for a history that extends the one the fact was folded
/// over, the kept state takes only the new messages, and that must be what
/// a fold over the whole list gives. What a caller asks with parameters of
/// its own (a tool's name, a floor) it reads from the state, which
/// therefore keeps an index, not an answer.
pub trait HistoryFact: Default + Send + Sync + 'static {
    /// Take the next message, the one at `index`.
    fn take(&mut self, index: usize, message: &Arc<Message>);
}

/// One version of a list, without the facts kept beside it.
#[derive(Clone)]
struct Version {
    len: usize,
    shift: u32,
    root: Arc<Node>,
    tail: Arc<Vec<Arc<Message>>>,
}

impl Version {
    /// The index of the first message of the tail: how many messages the
    /// trie holds.
    fn tail_offset(&self) -> usize {
        if self.len < WIDTH {
            0
        } else {
            ((self.len - 1) >> BITS) << BITS
        }
    }

    /// The shared message at `index`, which is below `len`.
    fn get_shared(&self, index: usize) -> Option<&Arc<Message>> {
        let offset = self.tail_offset();
        if index >= offset {
            return self.tail.get(index - offset);
        }
        let mut node = &*self.root;
        let mut level = self.shift;
        loop {
            match node {
                Node::Branch(children) => {
                    node = children.get((index >> level) & MASK)?;
                    level = level.saturating_sub(BITS);
                }
                Node::Leaf(items) => return items.get(index & MASK),
            }
        }
    }

    /// See [`HistorySnapshot::shared_prefix_len`].
    fn shared_prefix_len(&self, other: &Version) -> usize {
        let limit = self.len.min(other.len);
        // The tries first: a node both hold is skipped whole.
        let (deep, flat) = if self.shift >= other.shift {
            (self, other)
        } else {
            (other, self)
        };
        // The deeper trie's first children down to the other's depth cover
        // the same indexes as the other's root.
        let mut node = &deep.root;
        let mut level = deep.shift;
        let mut same_depth = true;
        while level > flat.shift {
            match &**node {
                Node::Branch(children) if !children.is_empty() => {
                    node = &children[0];
                    level -= BITS;
                }
                _ => {
                    same_depth = false;
                    break;
                }
            }
        }
        let in_tries = deep.tail_offset().min(flat.tail_offset());
        let mut common = if same_depth {
            shared_in(node, &flat.root, level, 0).min(in_tries)
        } else {
            0
        };
        // Then message by message: the rest of a trie against a tail, and
        // the tails.
        while common < limit {
            match (self.get_shared(common), other.get_shared(common)) {
                (Some(a), Some(b)) if Arc::ptr_eq(a, b) => common += 1,
                _ => break,
            }
        }
        common
    }
}

/// The index after the last leading message the tries under `a` and `b`
/// share, both nodes holding the messages from `base` on with children at
/// `level` (a leaf's messages at level 0). A node both hold is not entered:
/// what is under it is the same. The answer may run past what a trie holds
/// when a shared node is its last; the caller caps it.
fn shared_in(a: &Arc<Node>, b: &Arc<Node>, level: u32, base: usize) -> usize {
    if Arc::ptr_eq(a, b) {
        return base.saturating_add(WIDTH << level);
    }
    match (&**a, &**b) {
        (Node::Branch(xs), Node::Branch(ys)) => {
            for (i, (x, y)) in xs.iter().zip(ys).enumerate() {
                let child_base = base + (i << level);
                if !Arc::ptr_eq(x, y) {
                    return shared_in(x, y, level.saturating_sub(BITS), child_base);
                }
            }
            base + (xs.len().min(ys.len()) << level)
        }
        (Node::Leaf(xs), Node::Leaf(ys)) => {
            base + xs
                .iter()
                .zip(ys)
                .take_while(|(x, y)| Arc::ptr_eq(x, y))
                .count()
        }
        _ => base,
    }
}

struct Kept {
    kind: TypeId,
    /// The version `state` is the fold of.
    of: Version,
    state: Box<dyn Any + Send + Sync>,
}

/// The facts kept for the versions of one list.
struct Facts {
    kept: LevelLock<Vec<Kept>>,
}

impl Default for Facts {
    fn default() -> Self {
        Self {
            kept: LevelLock::new(Level::Cell, Vec::new()),
        }
    }
}

/// The shared messages of a [`HistorySnapshot`] from an index on.
struct SharedIter<'a> {
    history: &'a HistorySnapshot,
    index: usize,
    leaf: &'a [Arc<Message>],
}

impl<'a> SharedIter<'a> {
    fn next_shared(&mut self) -> Option<&'a Arc<Message>> {
        if self.leaf.is_empty() {
            if self.index >= self.history.len {
                return None;
            }
            let offset = self.history.tail_offset();
            self.leaf = if self.index >= offset {
                &self.history.tail[self.index - offset..]
            } else {
                &self.history.leaf(self.index)[self.index & MASK..]
            };
        }
        let (first, rest) = self.leaf.split_first()?;
        self.leaf = rest;
        self.index += 1;
        Some(first)
    }
}

/// The trie `parent` (at `level`) with `leaf` placed after its last leaf;
/// `len` is the length of the list before the append.
fn push_tail(len: usize, level: u32, parent: &Arc<Node>, leaf: Node) -> Arc<Node> {
    let Node::Branch(children) = &**parent else {
        return Arc::new(leaf);
    };
    let mut children = children.clone();
    let index = ((len - 1) >> level) & MASK;
    if level == BITS {
        children.push(Arc::new(leaf));
    } else if let Some(child) = children.get(index) {
        let child = push_tail(len, level - BITS, child, leaf);
        children[index] = child;
    } else {
        children.push(new_path(level - BITS, leaf));
    }
    Arc::new(Node::Branch(children))
}

/// `leaf` under a chain of single-child branches down from `level`.
fn new_path(level: u32, leaf: Node) -> Arc<Node> {
    if level == 0 {
        Arc::new(leaf)
    } else {
        Arc::new(Node::Branch(vec![new_path(level - BITS, leaf)]))
    }
}

/// The messages of a [`HistorySnapshot`] in order.
pub struct Iter<'a> {
    history: &'a HistorySnapshot,
    index: usize,
    leaf: &'a [Arc<Message>],
}

impl<'a> Iterator for Iter<'a> {
    type Item = &'a Message;

    fn next(&mut self) -> Option<&'a Message> {
        if self.leaf.is_empty() {
            if self.index >= self.history.len {
                return None;
            }
            let offset = self.history.tail_offset();
            self.leaf = if self.index >= offset {
                &self.history.tail[self.index - offset..]
            } else {
                &self.history.leaf(self.index)[self.index & MASK..]
            };
        }
        let (first, rest) = self.leaf.split_first()?;
        self.leaf = rest;
        self.index += 1;
        Some(first)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.history.len - self.index;
        (left, Some(left))
    }
}

impl ExactSizeIterator for Iter<'_> {}

impl<'a> IntoIterator for &'a HistorySnapshot {
    type Item = &'a Message;
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

impl<M: Into<Arc<Message>>> FromIterator<M> for HistorySnapshot {
    fn from_iter<I: IntoIterator<Item = M>>(messages: I) -> Self {
        let mut history = Self::new();
        for message in messages {
            history.push(message);
        }
        history
    }
}

impl<M: Into<Arc<Message>>> Extend<M> for HistorySnapshot {
    fn extend<I: IntoIterator<Item = M>>(&mut self, messages: I) {
        for message in messages {
            self.push(message);
        }
    }
}

impl From<Vec<Message>> for HistorySnapshot {
    fn from(messages: Vec<Message>) -> Self {
        messages.into_iter().collect()
    }
}

impl From<&[Message]> for HistorySnapshot {
    fn from(messages: &[Message]) -> Self {
        messages.iter().cloned().collect()
    }
}

impl std::ops::Index<usize> for HistorySnapshot {
    type Output = Message;

    fn index(&self, index: usize) -> &Message {
        match self.get(index) {
            Some(message) => message,
            None => panic!(
                "history index {index} out of range for {} messages",
                self.len
            ),
        }
    }
}

impl PartialEq for HistorySnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.ptr_eq(other) || (self.len == other.len && self.iter().eq(other.iter()))
    }
}

impl fmt::Debug for HistorySnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::MessageRole;

    fn message(i: usize) -> Message {
        Message::text_message(MessageRole::User, format!("m{i}"))
    }

    /// What tells two test messages apart (each has its own timestamp).
    fn text(message: &Message) -> String {
        format!("{:?}", message.content_blocks)
    }

    #[test]
    fn every_length_reads_back_in_order_across_the_trie_levels() {
        let mut history = HistorySnapshot::new();
        let mut reference = Vec::new();
        for i in 0..(WIDTH * WIDTH * WIDTH + 3 * WIDTH + 5) {
            history.push(message(i));
            reference.push(message(i));
            let n = history.len();
            // Every length up to two leaves, then the lengths around each
            // point where the tail moves into the trie or the trie grows a
            // level.
            let boundary = [
                WIDTH,
                WIDTH * WIDTH,
                WIDTH * WIDTH + WIDTH,
                WIDTH * WIDTH * WIDTH,
            ]
            .iter()
            .any(|edge| n.abs_diff(*edge) <= 1 || n.abs_diff(*edge + WIDTH) <= 1);
            if n <= 2 * WIDTH + 2 || boundary || n.is_multiple_of(997) {
                assert_eq!(history.len(), reference.len());
                for (index, expected) in reference.iter().enumerate() {
                    assert_eq!(text(&history[index]), text(expected), "at {index} of {n}");
                }
                let walked: Vec<String> = history.iter().map(text).collect();
                let wanted: Vec<String> = reference.iter().map(text).collect();
                assert_eq!(walked, wanted, "walk of {n}");
                assert_eq!(history.iter().len(), n);
            }
        }
        assert!(history.get(history.len()).is_none());
        assert_eq!(
            text(history.last().unwrap()),
            text(reference.last().unwrap())
        );
    }

    #[test]
    fn a_clone_keeps_the_list_it_had() {
        let mut history: HistorySnapshot = (0..100).map(message).collect();
        let kept = history.clone();
        assert!(kept.ptr_eq(&history));
        history.push(message(100));
        let branch = kept.pushed(message(999));
        assert_eq!(kept.len(), 100);
        assert_eq!(history.len(), 101);
        assert_eq!(text(&history[100]), text(&message(100)));
        assert_eq!(text(&branch[100]), text(&message(999)));
        assert!(!kept.ptr_eq(&history));
        // The messages are shared, not copied.
        assert!(Arc::ptr_eq(
            kept.get_shared(5).unwrap(),
            history.get_shared(5).unwrap()
        ));
        let copy: HistorySnapshot = kept.iter().cloned().collect();
        assert_eq!(kept, copy);
        assert!(!kept.ptr_eq(&copy));
    }
}
