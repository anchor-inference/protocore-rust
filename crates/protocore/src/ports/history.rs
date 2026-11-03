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

use std::fmt;
use std::sync::Arc;

use super::contract::Message;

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
