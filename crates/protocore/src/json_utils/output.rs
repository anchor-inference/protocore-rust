// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `JsonOutputParser` and the RFC 6902 diff its stream yields.
//!
//! The reference validates with a Pydantic model; natively the schema check
//! is a closure from the parsed value to the caller's type, and its refusal
//! becomes `OutputParserException("pydantic_validation_failed:<reason>")`
//! as the reference's does.

use super::encode::{DumpOptions, dumps};
use super::parse::{Cause, DEFAULT_MAX_DEPTH, ParseError, PartialJSONParser};
use super::pystr::PyStr;
use super::value::{Key, Value};
use super::view::RobustStreamingJSONParser;

/// `_escape_json_pointer_token`: `~` to `~0`, then `/` to `~1`.
pub fn escape_json_pointer_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// An RFC 6902 operation of [`json_diff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PatchOp {
    /// `add`.
    Add,
    /// `remove`.
    Remove,
    /// `replace`.
    Replace,
}

impl PatchOp {
    /// The operation's name as RFC 6902 spells it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Replace => "replace",
        }
    }
}

/// One patch: `{"op": ..., "path": ..., "value": ...}` (no value for a
/// removal).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Patch {
    /// The operation.
    pub op: PatchOp,
    /// The JSON pointer it applies to.
    pub path: String,
    /// The new value; `None` for a removal.
    pub value: Option<Value>,
}

fn key_token(key: &Key) -> String {
    match key {
        Key::Str(text) => escape_json_pointer_token(&text.to_string_lossy()),
        other => escape_json_pointer_token(&format!("{other:?}")),
    }
}

fn replace(path: &str, value: &Value) -> Vec<Patch> {
    vec![Patch {
        op: PatchOp::Replace,
        path: if path.is_empty() {
            "/".to_string()
        } else {
            path.to_string()
        },
        value: Some(value.clone()),
    }]
}

/// `_json_diff`: a lightweight RFC 6902 diff. Removed keys come first, then
/// added ones, then the changes under the common keys; the reference walks
/// Python sets there, whose order is the hash's, and this walks the
/// documents' own order.
pub fn json_diff(old: &Value, new: &Value, path: &str) -> Vec<Patch> {
    let mut patches = Vec::new();
    let mut at = path.to_string();
    diff_into(old, new, &mut at, &mut patches);
    patches
}

/// [`json_diff`] under the pointer `path`, into `patches`. One buffer holds
/// the pointer of the level being walked: a level appends its key and
/// truncates it back, so a walk keeps one pointer, not one per level (a
/// document nested `n` deep would otherwise hold `n` pointers of up to `n`
/// tokens, quadratic in its depth).
fn diff_into(old: &Value, new: &Value, path: &mut String, patches: &mut Vec<Patch>) {
    crate::exec::stack::deep(|| {
        if std::mem::discriminant(old) != std::mem::discriminant(new) {
            patches.extend(replace(path, new));
            return;
        }
        match (old, new) {
            (Value::Dict(before), Value::Dict(after)) => {
                let at = path.len();
                for key in before.keys().filter(|key| !after.contains_key(*key)) {
                    path.push('/');
                    path.push_str(&key_token(key));
                    patches.push(Patch {
                        op: PatchOp::Remove,
                        path: path.clone(),
                        value: None,
                    });
                    path.truncate(at);
                }
                for (key, value) in after.iter().filter(|(key, _)| !before.contains_key(*key)) {
                    path.push('/');
                    path.push_str(&key_token(key));
                    patches.push(Patch {
                        op: PatchOp::Add,
                        path: path.clone(),
                        value: Some(value.clone()),
                    });
                    path.truncate(at);
                }
                for (key, value) in before {
                    if let Some(other) = after.get(key) {
                        path.push('/');
                        path.push_str(&key_token(key));
                        diff_into(value, other, path, patches);
                        path.truncate(at);
                    }
                }
            }
            _ if old != new => patches.extend(replace(path, new)),
            _ => {}
        }
    });
}

/// The prompt suffix without a schema.
pub const NO_SCHEMA_INSTRUCTIONS: &str = "Return a valid JSON object and nothing else.";
/// The prompt suffix's lead before a schema.
pub const SCHEMA_INSTRUCTIONS_LEAD: &str =
    "Return a JSON object that strictly matches this JSON Schema:\n";

/// `get_format_instructions` for a schema (or none).
pub fn format_instructions(schema: Option<&Value>) -> Result<String, ParseError> {
    let Some(schema) = schema else {
        return Ok(NO_SCHEMA_INSTRUCTIONS.to_string());
    };
    let options = DumpOptions {
        indent: Some(2),
        ..DumpOptions::default()
    };
    Ok(format!(
        "{SCHEMA_INSTRUCTIONS_LEAD}{}",
        dumps(schema, options)?
    ))
}

/// The refusal of a validator.
pub fn validation_failed(reason: &str) -> ParseError {
    ParseError::OutputParser {
        message: format!("pydantic_validation_failed:{reason}"),
        cause: Cause::None,
    }
}

/// `JsonOutputParser` with a native validator.
pub struct JsonOutputParser<T, F>
where
    F: Fn(Value) -> Result<T, String>,
{
    /// The deepest nesting a document may have.
    pub max_depth: i64,
    /// The parser of a truncated document.
    pub partial_parser: PartialJSONParser,
    validate: F,
}

/// A validator that accepts every value.
pub type NoSchema = fn(Value) -> Result<Value, String>;

impl JsonOutputParser<Value, NoSchema> {
    /// A parser without a schema: values come back as parsed.
    pub fn without_schema() -> Self {
        Self::new(Ok, DEFAULT_MAX_DEPTH)
    }
}

impl<T, F> JsonOutputParser<T, F>
where
    F: Fn(Value) -> Result<T, String>,
{
    /// A parser that checks each value with `validate`, refusing documents nested past `max_depth`.
    pub fn new(validate: F, max_depth: i64) -> Self {
        Self {
            max_depth,
            partial_parser: PartialJSONParser::new(max_depth),
            validate,
        }
    }

    fn checked(&self, value: Value) -> Result<T, ParseError> {
        (self.validate)(value).map_err(|reason| validation_failed(&reason))
    }

    /// `parse`.
    pub fn parse(&self, text: &PyStr) -> Result<T, ParseError> {
        match self.partial_parser.parse(text)? {
            Some(value) => self.checked(value),
            None => Err(ParseError::OutputParser {
                message: "invalid_json_output".to_string(),
                cause: Cause::None,
            }),
        }
    }

    /// `parse_result` for generations given as text.
    pub fn parse_result(
        &self,
        generations: &[PyStr],
        partial: bool,
    ) -> Result<Option<T>, ParseError> {
        let Some(first) = generations.first() else {
            return Err(ParseError::OutputParser {
                message: "empty_generation_result".to_string(),
                cause: Cause::None,
            });
        };
        if partial {
            return match self.partial_parser.parse(first)? {
                Some(value) => self.checked(value).map(Some),
                None => Ok(None),
            };
        }
        self.parse(first).map(Some)
    }

    /// `parse_stream`: the validated values the stream emits, in order (or
    /// diffs against the previous emission, which the caller computes from
    /// the values with [`json_diff`]).
    pub fn parse_stream<'a>(
        &self,
        chunks: impl IntoIterator<Item = &'a PyStr>,
        include_partial: bool,
    ) -> Result<Vec<T>, ParseError> {
        let mut parser = RobustStreamingJSONParser::new(self.max_depth);
        let mut out = Vec::new();
        for chunk in chunks {
            if let Some(value) = parser.consume(chunk, include_partial)? {
                out.push(self.checked(value)?);
            }
        }
        Ok(out)
    }

    /// `parse_stream_final`.
    pub fn parse_stream_final<'a>(
        &self,
        chunks: impl IntoIterator<Item = &'a PyStr>,
    ) -> Result<T, ParseError> {
        let mut parser = RobustStreamingJSONParser::new(self.max_depth);
        let mut last: Option<Value> = None;
        let mut raw = PyStr::new();
        for chunk in chunks {
            raw.push_pystr(chunk);
            if let Some(value) = parser.consume(chunk, true)? {
                last = Some(value);
            }
        }
        let value = match last {
            Some(value) => value,
            None => parser.finalize(&raw)?,
        };
        self.checked(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_utils::decode::loads;

    fn value(text: &str) -> Value {
        loads(&PyStr::from(text)).expect("json")
    }

    #[test]
    fn diffs_follow_the_reference() {
        let patches = json_diff(&value("{\"a\": 1}"), &value("[1]"), "");
        assert_eq!(
            patches,
            vec![Patch {
                op: PatchOp::Replace,
                path: "/".into(),
                value: Some(value("[1]"))
            }]
        );
        let patches = json_diff(
            &value("{\"a\": 1, \"b\": 2}"),
            &value("{\"a\": 1, \"c\": 3}"),
            "",
        );
        let ops: Vec<_> = patches.iter().map(|patch| patch.op.name()).collect();
        assert_eq!(ops, vec!["remove", "add"]);
        let patches = json_diff(
            &value("{\"a/b\": 1, \"c~d\": 2}"),
            &value("{\"a/b\": 9, \"c~d\": 2}"),
            "",
        );
        assert_eq!(patches[0].path, "/a~1b");
        assert!(json_diff(&value("[1, 2]"), &value("[1, 2]"), "").is_empty());
        assert_eq!(json_diff(&Value::int(1), &Value::Bool(true), "").len(), 1);
    }

    #[test]
    fn the_output_parser_parses_streams_and_validates() {
        let parser = JsonOutputParser::without_schema();
        let chunks: Vec<PyStr> = ["{\"a\": ", "1, \"b\": ", "2}"]
            .into_iter()
            .map(PyStr::from)
            .collect();
        assert_eq!(
            parser.parse_stream_final(&chunks).expect("ok"),
            value("{\"a\": 1, \"b\": 2}")
        );
        let truncated = [PyStr::from("{\"a\": 1, \"b\": ")];
        assert_eq!(
            parser.parse_stream_final(&truncated).expect("ok"),
            value("{\"a\": 1}")
        );
        let strict = JsonOutputParser::new(
            |value: Value| {
                value
                    .get("count")
                    .cloned()
                    .ok_or_else(|| "count missing".to_string())
            },
            DEFAULT_MAX_DEPTH,
        );
        assert_eq!(
            strict
                .parse(&PyStr::from("{}"))
                .expect_err("refused")
                .message(),
            "pydantic_validation_failed:count missing"
        );
        assert_eq!(
            format_instructions(None).expect("ok"),
            NO_SCHEMA_INSTRUCTIONS
        );
    }
}
