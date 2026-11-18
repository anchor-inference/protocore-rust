// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_IncrementalPartialView` and `RobustStreamingJSONParser`: a stream's
//! partial value kept up to date chunk by chunk, so a snapshot costs the
//! open spine instead of a re-parse and re-repair of the whole buffer.
//!
//! The view builds its tree through a [`TreeBuilder`], so one algorithm
//! serves two kinds of tree: [`ValueBuilder`] builds [`Value`]s for native
//! callers, and the binding builds Python objects directly, so that a
//! snapshot handed to Python shares its finished containers with the view
//! as the reference's does and costs what the reference's costs. Equality
//! (`==`, `!=`) is the builder's too, which for the binding is Python's.

use super::decode::loads_bytes;
use super::parse::{Cause, ParseError, PartialJSONParser, StreamingJSONParser};
use super::pystr::{CodePoints, PyStr, is_py_space};
use super::value::{Key, Value};

/// Longest tag prefix `strip_thinking` reacts to, kept across chunks
/// (`_THINK_TAG_LOOKBEHIND`, `len("<thinking")`).
pub const THINK_TAG_LOOKBEHIND: usize = 9;

/// Parser states (`_ST_*`).
pub const ST_BEFORE: u8 = 0;
/// Expecting a value.
pub const ST_VALUE: u8 = 1;
/// Expecting an object key or the object's end.
pub const ST_OBJ_KEY: u8 = 2;
/// Expecting the colon after a key.
pub const ST_OBJ_COLON: u8 = 3;
/// After a value: expecting a comma or the container's end.
pub const ST_AFTER: u8 = 4;
/// Inside a string literal.
pub const ST_STRING: u8 = 5;
/// Inside a scalar token (a number, `true`, `false`, `null`).
pub const ST_TOKEN: u8 = 6;
/// The top-level value is complete.
pub const ST_DONE: u8 = 7;

/// Escape states inside a string (`_ESC_*`).
pub const ESC_NONE: u8 = 0;
/// The last character was a backslash.
pub const ESC_BACKSLASH: u8 = 1;
/// Reading the four hex digits of a `\u` escape.
pub const ESC_HEX: u8 = 2;

/// The single-character escapes of JSON (`_SIMPLE_ESCAPES`).
pub const SIMPLE_ESCAPES: [(char, char); 8] = [
    ('"', '"'),
    ('\\', '\\'),
    ('/', '/'),
    ('b', '\u{8}'),
    ('f', '\u{c}'),
    ('n', '\n'),
    ('r', '\r'),
    ('t', '\t'),
];
/// `_HEX_DIGITS`.
pub const HEX_DIGITS: &str = "0123456789abcdefABCDEF";
/// Characters of a scalar token (`_TOKEN_CHARS`).
pub const TOKEN_CHARS: &str = "+-.0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
/// Surrogate arithmetic (`_SURROGATE_*`).
pub const SURROGATE_HIGH_FIRST: u32 = 0xD800;
/// The last high surrogate.
pub const SURROGATE_HIGH_LAST: u32 = 0xDBFF;
/// The first low surrogate.
pub const SURROGATE_LOW_FIRST: u32 = 0xDC00;
/// The last low surrogate.
pub const SURROGATE_LOW_LAST: u32 = 0xDFFF;
/// The first code point a surrogate pair encodes.
pub const SURROGATE_BASE: u32 = 0x1_0000;
/// The bits the high surrogate carries above the low one.
pub const SURROGATE_SHIFT: u32 = 10;
/// Hex digits of a `\u` escape (`_UNICODE_ESCAPE_DIGITS`).
pub const UNICODE_ESCAPE_DIGITS: usize = 4;

/// The JSON whitespace the view skips.
const JSON_WHITESPACE: &[u8] = b" \t\n\r";

/// Where a value sits in its container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    /// The value of this key of an object.
    Key(PyStr),
    /// The item at this index of a list.
    Index(usize),
}

/// How the view builds and compares its tree.
pub trait TreeBuilder {
    /// A value of the tree.
    type Node;
    /// A failure of the builder.
    type Error;

    /// Another reference to `node` (a copy for owned values).
    fn clone_node(&mut self, node: &Self::Node) -> Self::Node;

    /// A new empty object (`{}`) or array (`[]`).
    fn container(&mut self, is_object: bool) -> Result<Self::Node, Self::Error>;
    /// `container[slot] = value`; an index equal to the length appends.
    fn place(
        &mut self,
        container: &mut Self::Node,
        slot: &Slot,
        value: Self::Node,
    ) -> Result<(), Self::Error>;
    /// `dict(container)` / `list(container)`: a shallow copy.
    fn copy(&mut self, container: &Self::Node, is_object: bool) -> Result<Self::Node, Self::Error>;
    /// A node of a parsed value.
    fn value(&mut self, value: Value) -> Result<Self::Node, Self::Error>;
    /// `left == right`.
    fn eq(&mut self, left: &Self::Node, right: &Self::Node) -> Result<bool, Self::Error>;
    /// `left != right`.
    fn ne(&mut self, left: &Self::Node, right: &Self::Node) -> Result<bool, Self::Error>;
}

/// A tree of [`Value`]s. A snapshot copies the spine deeply (a `Value` owns
/// its members), which costs the size of the open containers rather than
/// their width.
#[derive(Debug, Default, Clone, Copy)]
pub struct ValueBuilder;

impl TreeBuilder for ValueBuilder {
    type Node = Value;
    type Error = std::convert::Infallible;

    fn clone_node(&mut self, node: &Value) -> Value {
        node.clone()
    }

    fn container(&mut self, is_object: bool) -> Result<Value, Self::Error> {
        Ok(if is_object {
            Value::Dict(super::value::Dict::new())
        } else {
            Value::List(Vec::new())
        })
    }

    fn place(
        &mut self,
        container: &mut Value,
        slot: &Slot,
        value: Value,
    ) -> Result<(), Self::Error> {
        match (container, slot) {
            (Value::Dict(dict), Slot::Key(key)) => {
                dict.insert(Key::Str(key.clone()), value);
            }
            (Value::List(items), Slot::Index(index)) => {
                if *index == items.len() {
                    items.push(value);
                } else if let Some(item) = items.get_mut(*index) {
                    *item = value;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn copy(&mut self, container: &Value, _is_object: bool) -> Result<Value, Self::Error> {
        Ok(container.clone())
    }

    fn value(&mut self, value: Value) -> Result<Value, Self::Error> {
        Ok(value)
    }

    fn eq(&mut self, left: &Value, right: &Value) -> Result<bool, Self::Error> {
        Ok(left == right)
    }

    fn ne(&mut self, left: &Value, right: &Value) -> Result<bool, Self::Error> {
        Ok(left != right)
    }
}

/// One open container (`_Frame`) and the slot it occupies in its parent.
#[derive(Debug)]
struct Frame<N> {
    container: N,
    is_object: bool,
    key: Option<PyStr>,
    slot: Option<Slot>,
    len: usize,
}

/// What [`IncrementalPartialView::snapshot`] answers.
#[derive(Debug, Clone, PartialEq)]
pub enum Snapshot<N> {
    /// Nothing to show yet (`None`).
    Nothing,
    /// The repair path's answer depends on leniency the view does not
    /// model (`_AMBIGUOUS`): ask the text parser.
    Ambiguous,
    /// The value parsed so far.
    Value(N),
}

/// `_IncrementalPartialView`: a live mirror of `PartialJSONParser.parse`
/// over a growing buffer, for the JSON grammar only; outside it
/// [`Self::supported`] turns `false` and the caller asks the text parser.
#[derive(Debug)]
#[non_exhaustive]
pub struct IncrementalPartialView<N> {
    /// Whether the text so far is within the JSON grammar the view mirrors.
    pub supported: bool,
    /// Changes already folded into the tree since the last emission.
    pub tree_dirty: bool,
    /// The scalar still being typed, as the last snapshot showed it
    /// (`None` is `_UNSET`).
    pub pending: Option<N>,
    /// The pending scalar as last handed out (`None` is `_UNSET`).
    pub emitted_pending: Option<N>,
    state: u8,
    root: Option<N>,
    stack: Vec<Frame<N>>,
    token: Vec<u8>,
    string: PyStr,
    string_is_key: bool,
    escape: u8,
    hex: Vec<u8>,
    high_surrogate: Option<u32>,
    trailing_space: usize,
    tail: PyStr,
}

impl<N> Default for IncrementalPartialView<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `<think` occurs in `text.lower()`.
fn mentions_think_tag(text: &PyStr) -> bool {
    const NEEDLE: &[u32] = &[0x3C, 0x74, 0x68, 0x69, 0x6E, 0x6B];
    let mut lowered: Vec<u32> = Vec::with_capacity(text.len_bytes());
    for cp in text.code_points() {
        match cp {
            0x41..=0x5A => lowered.push(cp + 0x20),
            // KELVIN SIGN lowers to `k`.
            0x212A => lowered.push(0x6B),
            // `İ` lowers to `i` and a combining dot.
            0x130 => {
                lowered.push(0x69);
                lowered.push(0x307);
            }
            _ => lowered.push(cp),
        }
    }
    lowered.windows(NEEDLE.len()).any(|window| window == NEEDLE)
}

fn hex_value(digits: &[u8]) -> u32 {
    digits.iter().fold(0, |acc, digit| {
        acc * 16 + char::from(*digit).to_digit(16).unwrap_or(0)
    })
}

impl<N> IncrementalPartialView<N> {
    /// Every node the view holds: the root, the open containers, the
    /// pending scalar and the one last handed out. A container nested in
    /// the root is listed again for each place the view keeps it.
    pub fn nodes(&self) -> impl Iterator<Item = &N> {
        self.root
            .iter()
            .chain(self.stack.iter().map(|frame| &frame.container))
            .chain(self.pending.iter())
            .chain(self.emitted_pending.iter())
    }

    /// An empty view.
    pub fn new() -> Self {
        Self {
            supported: true,
            tree_dirty: false,
            pending: None,
            emitted_pending: None,
            state: ST_BEFORE,
            root: None,
            stack: Vec::new(),
            token: Vec::new(),
            string: PyStr::new(),
            string_is_key: false,
            escape: ESC_NONE,
            hex: Vec::new(),
            high_surrogate: None,
            trailing_space: 0,
            tail: PyStr::new(),
        }
    }

    /// `reset`: drop all state, as after a complete value was emitted.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// The parser's state (one of the `ST_*` constants).
    pub const fn state(&self) -> u8 {
        self.state
    }

    /// `consume`: feed the characters the accumulator just took.
    pub fn consume<B: TreeBuilder<Node = N>>(
        &mut self,
        builder: &mut B,
        chunk: &PyStr,
    ) -> Result<(), B::Error> {
        if !self.supported {
            return Ok(());
        }
        let mut joined = self.tail.clone();
        joined.push_pystr(chunk);
        if mentions_think_tag(&joined) {
            self.supported = false;
            return Ok(());
        }
        self.tail = joined.last_chars(THINK_TAG_LOOKBEHIND);
        for (_, cp) in CodePoints::new(chunk.as_bytes()) {
            self.feed(builder, cp)?;
            if !self.supported {
                return Ok(());
            }
        }
        Ok(())
    }

    fn feed<B: TreeBuilder<Node = N>>(&mut self, builder: &mut B, cp: u32) -> Result<(), B::Error> {
        let mut state = self.state;
        if state == ST_STRING {
            return self.feed_string(builder, cp);
        }
        let byte = u8::try_from(cp).ok().filter(u8::is_ascii);
        if state == ST_TOKEN {
            if let Some(byte) = byte.filter(|byte| TOKEN_CHARS.as_bytes().contains(byte)) {
                self.token.push(byte);
                return Ok(());
            }
            if !self.close_token(builder)? {
                return Ok(());
            }
            state = self.state;
        }
        if byte.is_some_and(|byte| JSON_WHITESPACE.contains(&byte)) {
            return Ok(());
        }
        match state {
            ST_BEFORE => match byte {
                Some(b'{') => self.open(builder, true)?,
                Some(b'[') => self.open(builder, false)?,
                _ => {}
            },
            ST_VALUE => self.feed_value(builder, byte)?,
            ST_OBJ_KEY => match byte {
                Some(b'"') => self.open_string(true),
                Some(b'}') => self.close_container(builder)?,
                _ => self.supported = false,
            },
            ST_OBJ_COLON => {
                if byte == Some(b':') {
                    self.state = ST_VALUE;
                } else {
                    self.supported = false;
                }
            }
            ST_AFTER => self.feed_after(builder, byte)?,
            _ => self.supported = false,
        }
        Ok(())
    }

    fn feed_value<B: TreeBuilder<Node = N>>(
        &mut self,
        builder: &mut B,
        byte: Option<u8>,
    ) -> Result<(), B::Error> {
        match byte {
            Some(b'"') => self.open_string(false),
            Some(b'{') => self.open(builder, true)?,
            Some(b'[') => self.open(builder, false)?,
            Some(closer @ (b'}' | b']')) => {
                // A closer where a value was promised: the repair path drops
                // the value-less key or the trailing comma.
                let Some(frame) = self.stack.last_mut() else {
                    self.supported = false;
                    return Ok(());
                };
                if frame.is_object != (closer == b'}') {
                    self.supported = false;
                    return Ok(());
                }
                frame.key = None;
                self.close_container(builder)?;
            }
            Some(token) if TOKEN_CHARS.as_bytes().contains(&token) => {
                self.token.clear();
                self.token.push(token);
                self.state = ST_TOKEN;
            }
            _ => self.supported = false,
        }
        Ok(())
    }

    fn feed_after<B: TreeBuilder<Node = N>>(
        &mut self,
        builder: &mut B,
        byte: Option<u8>,
    ) -> Result<(), B::Error> {
        let Some(frame) = self.stack.last() else {
            self.supported = false;
            return Ok(());
        };
        match byte {
            Some(b',') => {
                self.state = if frame.is_object {
                    ST_OBJ_KEY
                } else {
                    ST_VALUE
                };
            }
            Some(closer @ (b'}' | b']')) if frame.is_object == (closer == b'}') => {
                self.close_container(builder)?;
            }
            _ => self.supported = false,
        }
        Ok(())
    }

    /// `_attach`: place a finished value in the open container; its slot.
    fn attach<B: TreeBuilder<Node = N>>(
        &mut self,
        builder: &mut B,
        value: N,
    ) -> Result<Option<Slot>, B::Error> {
        let Some(frame) = self.stack.last_mut() else {
            self.root = Some(value);
            return Ok(None);
        };
        if frame.is_object {
            let Some(key) = frame.key.take() else {
                self.supported = false;
                return Ok(None);
            };
            let slot = Slot::Key(key);
            builder.place(&mut frame.container, &slot, value)?;
            return Ok(Some(slot));
        }
        let slot = Slot::Index(frame.len);
        builder.place(&mut frame.container, &slot, value)?;
        frame.len += 1;
        Ok(Some(slot))
    }

    fn open<B: TreeBuilder<Node = N>>(
        &mut self,
        builder: &mut B,
        is_object: bool,
    ) -> Result<(), B::Error> {
        let container = builder.container(is_object)?;
        let attached = builder.clone_node(&container);
        let slot = self.attach(builder, attached)?;
        if !self.supported {
            return Ok(());
        }
        self.stack.push(Frame {
            container,
            is_object,
            key: None,
            slot,
            len: 0,
        });
        self.state = if is_object { ST_OBJ_KEY } else { ST_VALUE };
        self.tree_dirty = true;
        Ok(())
    }

    fn close_container<B: TreeBuilder<Node = N>>(
        &mut self,
        builder: &mut B,
    ) -> Result<(), B::Error> {
        let Some(frame) = self.stack.pop() else {
            self.supported = false;
            return Ok(());
        };
        // The parent already holds the container when the builder's nodes
        // are shared (Python objects); a builder of owned values gets the
        // finished one here.
        match (self.stack.last_mut(), frame.slot) {
            (Some(parent), Some(slot)) => {
                builder.place(&mut parent.container, &slot, frame.container)?
            }
            (None, _) => self.root = Some(frame.container),
            (Some(_), None) => {}
        }
        self.state = if self.stack.is_empty() {
            ST_DONE
        } else {
            ST_AFTER
        };
        Ok(())
    }

    fn close_token<B: TreeBuilder<Node = N>>(&mut self, builder: &mut B) -> Result<bool, B::Error> {
        let Ok(value) = loads_bytes(&self.token) else {
            self.supported = false;
            return Ok(false);
        };
        let node = builder.value(value)?;
        let attached = builder.clone_node(&node);
        self.attach(builder, attached)?;
        if !self.supported {
            return Ok(false);
        }
        self.settle(builder, &node)?;
        self.state = ST_AFTER;
        Ok(true)
    }

    fn open_string(&mut self, is_key: bool) {
        self.state = ST_STRING;
        self.string.clear();
        self.string_is_key = is_key;
        self.escape = ESC_NONE;
        self.hex.clear();
        self.high_surrogate = None;
        self.trailing_space = 0;
    }

    fn emit_char(&mut self, cp: u32, from_escape: bool) {
        self.flush_high_surrogate();
        self.string.push(cp);
        if !from_escape && is_py_space(cp) {
            // The repair path strips the buffer before closing an open
            // string, so literal trailing whitespace is not shown yet.
            self.trailing_space += 1;
            return;
        }
        self.trailing_space = 0;
    }

    fn flush_high_surrogate(&mut self) {
        if let Some(high) = self.high_surrogate.take() {
            self.string.push(high);
            self.trailing_space = 0;
        }
    }

    fn feed_string<B: TreeBuilder<Node = N>>(
        &mut self,
        builder: &mut B,
        cp: u32,
    ) -> Result<(), B::Error> {
        let ch = char::from_u32(cp);
        if self.escape == ESC_BACKSLASH {
            if ch == Some('u') {
                self.escape = ESC_HEX;
                self.hex.clear();
                return Ok(());
            }
            let Some(mapped) = SIMPLE_ESCAPES
                .iter()
                .find(|(escape, _)| Some(*escape) == ch)
                .map(|(_, mapped)| *mapped)
            else {
                self.supported = false;
                return Ok(());
            };
            self.escape = ESC_NONE;
            self.emit_char(u32::from(mapped), true);
            return Ok(());
        }
        if self.escape == ESC_HEX {
            let Some(digit) = ch.filter(|c| HEX_DIGITS.contains(*c)) else {
                self.supported = false;
                return Ok(());
            };
            self.hex.push(digit as u8);
            if self.hex.len() < UNICODE_ESCAPE_DIGITS {
                return Ok(());
            }
            self.escape = ESC_NONE;
            let code = hex_value(&self.hex);
            self.hex.clear();
            self.emit_code_point(code);
            return Ok(());
        }
        match ch {
            Some('"') => return self.close_string(builder),
            Some('\\') => {
                self.escape = ESC_BACKSLASH;
                return Ok(());
            }
            _ => {}
        }
        if cp < 0x20 {
            // Raw control characters are refused by the JSON scanner and
            // tolerated by the literal rescue behind the text parser.
            self.supported = false;
            return Ok(());
        }
        self.emit_char(cp, false);
        Ok(())
    }

    fn emit_code_point(&mut self, code: u32) {
        if let Some(high) = self.high_surrogate
            && (SURROGATE_LOW_FIRST..=SURROGATE_LOW_LAST).contains(&code)
        {
            let high = high - SURROGATE_HIGH_FIRST;
            let low = code - SURROGATE_LOW_FIRST;
            self.high_surrogate = None;
            self.string
                .push(SURROGATE_BASE + ((high << SURROGATE_SHIFT) | low));
            self.trailing_space = 0;
            return;
        }
        self.flush_high_surrogate();
        if (SURROGATE_HIGH_FIRST..=SURROGATE_HIGH_LAST).contains(&code) {
            self.high_surrogate = Some(code);
            return;
        }
        self.emit_char(code, true);
    }

    fn close_string<B: TreeBuilder<Node = N>>(&mut self, builder: &mut B) -> Result<(), B::Error> {
        self.flush_high_surrogate();
        let text = std::mem::take(&mut self.string);
        if self.string_is_key {
            match self.stack.last_mut() {
                Some(frame) if frame.is_object => {
                    frame.key = Some(text);
                    self.state = ST_OBJ_COLON;
                }
                _ => self.supported = false,
            }
            return Ok(());
        }
        let node = builder.value(Value::Str(text))?;
        let attached = builder.clone_node(&node);
        self.attach(builder, attached)?;
        if !self.supported {
            return Ok(());
        }
        self.settle(builder, &node)?;
        self.state = ST_AFTER;
        self.trailing_space = 0;
        Ok(())
    }

    /// `_settle`: fold a finished scalar into the tree; it changes what a
    /// caller sees only if it differs from the value last handed out.
    fn settle<B: TreeBuilder<Node = N>>(
        &mut self,
        builder: &mut B,
        value: &N,
    ) -> Result<(), B::Error> {
        let changed = match &self.emitted_pending {
            None => true,
            Some(emitted) => builder.ne(value, emitted)?,
        };
        if changed {
            self.tree_dirty = true;
        }
        self.emitted_pending = None;
        Ok(())
    }

    /// `snapshot`: the partial value, nothing, or ambiguous.
    pub fn snapshot<B: TreeBuilder<Node = N>>(
        &mut self,
        builder: &mut B,
    ) -> Result<Snapshot<N>, B::Error> {
        let state = self.state;
        self.pending = None;
        if state == ST_BEFORE || self.root.is_none() {
            return Ok(Snapshot::Nothing);
        }
        let mut pending: Option<N> = None;
        if state == ST_STRING {
            if self.escape == ESC_BACKSLASH {
                // The repair path's closing quote would be swallowed by the
                // lone backslash; only the text parser knows the outcome.
                return Ok(Snapshot::Nothing);
            }
            if self.escape != ESC_NONE && !self.string_is_key {
                return Ok(Snapshot::Nothing);
            }
            if !self.string_is_key {
                let mut text = self.string.clone();
                if let Some(high) = self.high_surrogate {
                    text.push(high);
                } else if self.trailing_space > 0 {
                    let keep = text.len_chars() - self.trailing_space;
                    text =
                        PyStr::from_code_points(text.code_points().take(keep)).unwrap_or_default();
                }
                let node = builder.value(Value::Str(text))?;
                self.pending = Some(builder.clone_node(&node));
                pending = Some(node);
            }
        } else if state == ST_TOKEN {
            let Ok(value) = loads_bytes(&self.token) else {
                return Ok(Snapshot::Ambiguous);
            };
            let node = builder.value(value)?;
            self.pending = Some(builder.clone_node(&node));
            pending = Some(node);
        }
        if self.stack.is_empty() {
            return Ok(match &self.root {
                Some(root) => Snapshot::Value(builder.clone_node(root)),
                None => Snapshot::Nothing,
            });
        }
        let mut copies: Vec<N> = Vec::with_capacity(self.stack.len());
        for frame in &self.stack {
            copies.push(builder.copy(&frame.container, frame.is_object)?);
        }
        if let Some(pending) = pending {
            let frame = self
                .stack
                .last()
                .map(|frame| (frame.is_object, frame.key.clone(), frame.len));
            let Some((is_object, key, len)) = frame else {
                return Ok(Snapshot::Ambiguous);
            };
            let slot = if is_object {
                let Some(key) = key else {
                    return Ok(Snapshot::Ambiguous);
                };
                Slot::Key(key)
            } else {
                Slot::Index(len)
            };
            if let Some(last) = copies.last_mut() {
                builder.place(last, &slot, pending)?;
            }
        }
        let mut child = copies.pop();
        for index in (1..self.stack.len()).rev() {
            let (Some(mut parent), Some(value)) = (copies.pop(), child.take()) else {
                break;
            };
            if let Some(slot) = &self.stack[index].slot {
                builder.place(&mut parent, slot, value)?;
            }
            child = Some(parent);
        }
        Ok(child.map_or(Snapshot::Nothing, Snapshot::Value))
    }
}

/// What `RobustStreamingJSONParser` keeps besides its three parts.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RobustState<N> {
    /// The partial last handed out (`None` is `_UNSET`).
    pub last_partial: Option<N>,
    /// Whether the next chunk must be checked against the text parser.
    pub recheck: bool,
    /// The last complete value emitted.
    pub last_complete: Option<N>,
}

impl<N> Default for RobustState<N> {
    fn default() -> Self {
        Self {
            last_partial: None,
            recheck: false,
            last_complete: None,
        }
    }
}

/// A failure of [`robust_consume`]: the parsers' exception, or the
/// builder's.
#[derive(Debug, Clone, PartialEq)]
pub enum RobustError<E> {
    /// The parsers refused the text.
    Parse(ParseError),
    /// The tree builder failed.
    Build(E),
}

impl<E> From<ParseError> for RobustError<E> {
    fn from(error: ParseError) -> Self {
        Self::Parse(error)
    }
}

fn optional_equal<B: TreeBuilder>(
    builder: &mut B,
    left: Option<&B::Node>,
    right: Option<&B::Node>,
) -> Result<bool, B::Error> {
    match (left, right) {
        (None, None) => Ok(true),
        (Some(left), Some(right)) => builder.eq(left, right),
        _ => Ok(false),
    }
}

/// `_settle_emission`: record that `value` is what a caller has seen.
pub fn settle_emission<B: TreeBuilder>(
    builder: &mut B,
    view: &mut IncrementalPartialView<B::Node>,
    state: &mut RobustState<B::Node>,
    value: Option<B::Node>,
) {
    view.tree_dirty = false;
    view.emitted_pending = view
        .pending
        .as_ref()
        .map(|pending| builder.clone_node(pending));
    state.recheck = false;
    if let Some(value) = value {
        state.last_partial = Some(value);
    }
}

/// `RobustStreamingJSONParser.consume` over its parts: a complete value,
/// a partial one that differs from the last shown, or nothing.
pub fn robust_consume<B: TreeBuilder>(
    builder: &mut B,
    streaming: &mut StreamingJSONParser,
    partial: &PartialJSONParser,
    view: &mut IncrementalPartialView<B::Node>,
    state: &mut RobustState<B::Node>,
    chunk: &PyStr,
    emit_partial: bool,
) -> Result<Option<B::Node>, RobustError<B::Error>> {
    let complete = match streaming.consume(chunk) {
        Ok(complete) => complete,
        Err(error) => {
            if matches!(error, ParseError::NestingDepth(_)) {
                view.reset();
            }
            return Err(RobustError::Parse(error));
        }
    };
    if let Some(value) = complete {
        let node = builder.value(value).map_err(RobustError::Build)?;
        state.last_complete = Some(builder.clone_node(&node));
        state.last_partial = None;
        state.recheck = false;
        view.reset();
        return Ok(Some(node));
    }
    view.consume(builder, chunk).map_err(RobustError::Build)?;
    if !emit_partial {
        return Ok(None);
    }
    if view.supported {
        match view.snapshot(builder).map_err(RobustError::Build)? {
            Snapshot::Ambiguous => {}
            Snapshot::Nothing => return Ok(None),
            Snapshot::Value(snapshot) => {
                if !view.tree_dirty
                    && optional_equal(
                        builder,
                        view.pending.as_ref(),
                        view.emitted_pending.as_ref(),
                    )
                    .map_err(RobustError::Build)?
                {
                    return Ok(None);
                }
                if state.recheck {
                    let same = match &state.last_partial {
                        Some(last) => builder.eq(&snapshot, last).map_err(RobustError::Build)?,
                        None => false,
                    };
                    if same {
                        settle_emission(builder, view, state, Some(snapshot));
                        return Ok(None);
                    }
                }
                let shown = builder.clone_node(&snapshot);
                settle_emission(builder, view, state, Some(shown));
                return Ok(Some(snapshot));
            }
        }
    }
    // The view declined this buffer: the repair path decides, and the next
    // emission is compared against its answer in full.
    let repaired = partial.parse(&streaming.buffer_text())?;
    let node = match repaired {
        Some(value) => Some(builder.value(value).map_err(RobustError::Build)?),
        None => None,
    };
    let duplicate = match (&node, &state.last_partial) {
        (None, _) => true,
        (Some(node), Some(last)) => builder.eq(node, last).map_err(RobustError::Build)?,
        (Some(_), None) => false,
    };
    let shown = node.as_ref().map(|node| builder.clone_node(node));
    settle_emission(builder, view, state, shown);
    state.recheck = true;
    Ok(if duplicate { None } else { node })
}

/// `RobustStreamingJSONParser.finalize` over its parts: the last complete
/// value, or the repair of what was streamed (or of `raw_fallback`).
pub fn robust_finalize<B: TreeBuilder>(
    builder: &mut B,
    streaming: &StreamingJSONParser,
    partial: &PartialJSONParser,
    state: &RobustState<B::Node>,
    raw_fallback: &PyStr,
) -> Result<B::Node, RobustError<B::Error>> {
    if let Some(complete) = &state.last_complete {
        return Ok(builder.clone_node(complete));
    }
    let buffered = streaming.buffer_text();
    let candidate = if buffered.is_empty() {
        raw_fallback
    } else {
        &buffered
    };
    match partial.parse(candidate)? {
        Some(value) => builder.value(value).map_err(RobustError::Build),
        None => Err(RobustError::Parse(ParseError::OutputParser {
            message: "stream_parse_failed".to_string(),
            cause: Cause::None,
        })),
    }
}

/// `RobustStreamingJSONParser` over [`Value`]s.
#[derive(Debug)]
#[non_exhaustive]
pub struct RobustStreamingJSONParser {
    /// The accumulator that finds the first complete value.
    pub streaming: StreamingJSONParser,
    /// The parser of the truncated buffer.
    pub partial: PartialJSONParser,
    /// The live mirror of the partial parse.
    pub view: IncrementalPartialView<Value>,
    /// What the parser keeps between chunks.
    pub state: RobustState<Value>,
}

impl Default for RobustStreamingJSONParser {
    fn default() -> Self {
        Self::new(super::parse::DEFAULT_MAX_DEPTH)
    }
}

impl RobustStreamingJSONParser {
    /// A parser refusing documents nested past `max_depth`.
    pub fn new(max_depth: i64) -> Self {
        Self {
            streaming: StreamingJSONParser::new(max_depth),
            partial: PartialJSONParser::new(max_depth),
            view: IncrementalPartialView::new(),
            state: RobustState::default(),
        }
    }

    /// Consume a chunk; return a complete or partial JSON value, or `None`.
    pub fn consume(
        &mut self,
        chunk: &PyStr,
        emit_partial: bool,
    ) -> Result<Option<Value>, ParseError> {
        robust_consume(
            &mut ValueBuilder,
            &mut self.streaming,
            &self.partial,
            &mut self.view,
            &mut self.state,
            chunk,
            emit_partial,
        )
        .map_err(|error| match error {
            RobustError::Parse(error) => error,
            RobustError::Build(never) => match never {},
        })
    }

    /// Return the last complete value, or attempt one final partial repair.
    pub fn finalize(&self, raw_fallback: &PyStr) -> Result<Value, ParseError> {
        robust_finalize(
            &mut ValueBuilder,
            &self.streaming,
            &self.partial,
            &self.state,
            raw_fallback,
        )
        .map_err(|error| match error {
            RobustError::Parse(error) => error,
            RobustError::Build(never) => match never {},
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(text: &str, size: usize) -> Vec<PyStr> {
        let chars: Vec<char> = text.chars().collect();
        chars
            .chunks(size)
            .map(|chunk| PyStr::from(chunk.iter().collect::<String>()))
            .collect()
    }

    /// Accumulate, re-repair the whole buffer each chunk, drop repeats.
    fn reference(text: &str, size: usize) -> Vec<Value> {
        let mut accumulator = StreamingJSONParser::default();
        let repairer = PartialJSONParser::default();
        let mut previous: Option<Value> = None;
        let mut out = Vec::new();
        for chunk in chunks(text, size) {
            if let Some(complete) = accumulator.consume(&chunk).expect("no error") {
                out.push(complete);
                previous = None;
                continue;
            }
            let Some(partial) = repairer
                .parse(&accumulator.buffer_text())
                .expect("no error")
            else {
                continue;
            };
            if previous.as_ref() == Some(&partial) {
                continue;
            }
            previous = Some(partial.clone());
            out.push(partial);
        }
        out
    }

    fn actual(text: &str, size: usize) -> Vec<Value> {
        let mut parser = RobustStreamingJSONParser::default();
        chunks(text, size)
            .iter()
            .filter_map(|chunk| parser.consume(chunk, true).expect("no error"))
            .collect()
    }

    #[test]
    fn emissions_match_the_repair_path() {
        let document = "{\"a\": [1, 2.5, \"x y \", {\"k\\\"\": null}], \"кл\": \"зн\\ud83d\\ude00\", \"t\": true, \"e\": []}";
        for cut in 1..=document.chars().count() {
            let truncated: String = document.chars().take(cut).collect();
            for size in [1, 2, 3, 7, 64] {
                assert_eq!(
                    actual(&truncated, size),
                    reference(&truncated, size),
                    "{truncated:?} / {size}"
                );
            }
        }
    }

    #[test]
    fn identical_partials_are_not_repeated() {
        let mut parser = RobustStreamingJSONParser::default();
        assert!(
            parser
                .consume(&PyStr::from("{\"a\": 1"), true)
                .expect("ok")
                .is_some()
        );
        assert!(
            parser
                .consume(&PyStr::from(""), true)
                .expect("ok")
                .is_none()
        );
        let mut parser = RobustStreamingJSONParser::default();
        parser
            .consume(&PyStr::from("{\"a\": 1, \"b\":"), false)
            .expect("ok");
        assert_eq!(
            parser
                .finalize(&PyStr::new())
                .ok()
                .and_then(|v| v.get("a").cloned()),
            Some(Value::int(1))
        );
    }
}
