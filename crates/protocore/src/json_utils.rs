// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Defensive JSON parsing and streaming: `protocore.json_utils`.
//!
//! The reference module is the small-model harness's JSON layer: it strips
//! `<think>` spans, parses leniently (any value, the first balanced slice of
//! mixed text, a Python-literal rescue), parses strictly (an object, with
//! `json.loads`' error text), repairs truncated documents, and follows a
//! stream chunk by chunk. Its answers are `json.loads`' and
//! `ast.literal_eval`'s, so this port carries both, decision for decision:
//! values are Python's (`NaN`, integers of any size, lone surrogates,
//! dictionary keys of any hashable literal kind) and so are the refusals.
//!
//! - [`pystr`] - text as Python holds it (lone surrogates included);
//! - [`value`] - the values ([`Value`], [`Key`]) with Python's `==`;
//! - [`decode`] - `json.loads`, and `loads_lenient`, which maps the result to
//!   plain `serde_json` for code that wants that;
//! - [`literal`] - `ast.literal_eval` for the rescue;
//! - [`encode`] - `json.dumps`;
//! - [`thinking`] - `strip_thinking` and the Markdown fence;
//! - [`parse`] - the module's parse functions, repair and the accumulator;
//! - [`view`] - the incremental partial view and the robust stream parser;
//! - [`output`] - `JsonOutputParser` and its RFC 6902 diff;
//! - [`host`] - what the running interpreter decides (the binding's hook).

pub mod bigint;
pub mod decode;
pub mod encode;
pub mod host;
pub mod literal;
pub mod marker;
pub mod output;
pub mod parse;
pub mod pystr;
pub mod thinking;
pub mod value;
pub mod view;

pub use bigint::Int;
pub use decode::{DecodeError, LoadsError, loads, loads_bytes, loads_lenient};
pub use encode::{DumpOptions, EncodeError, dumps, dumps_serde};
pub use output::{JsonOutputParser, Patch, PatchOp, escape_json_pointer_token, json_diff};
pub use parse::{
    Atom, AtomKind, Cause, DEFAULT_MAX_DEPTH, ParseError, PartialJSONParser, StreamingJSONParser,
    atomise, exceeds_nesting_depth, extract_json_slice, is_strict_json_text, parse_any,
    parse_complete_json, parse_complete_json_any, reject_deep_nesting, structured_json_candidates,
    structured_json_strings,
};
pub use pystr::PyStr;
pub use thinking::strip_thinking;
pub use value::{Dict, Key, Value};
pub use view::{IncrementalPartialView, RobustStreamingJSONParser, Snapshot, TreeBuilder};

/// `strip_thinking_tokens`: the reference's other name of [`strip_thinking`].
pub fn strip_thinking_tokens(text: &PyStr) -> PyStr {
    strip_thinking(text)
}
