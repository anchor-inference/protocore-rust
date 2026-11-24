// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `json_utils` against the answers of the pinned reference
//! (`export/gate/golden/json_utils*.jsonl`, written by
//! `export/gate/golden_cases/json_utils.py`): `json.loads` with its refusals,
//! the literal rescue, `strip_thinking`, the depth bound, the parses,
//! candidate extraction, repair of hand-written and 5 000 generated
//! truncations, `_atomise`, the accumulator and the robust stream parser,
//! `_json_diff` and the compiler's warnings. The gate's interpreter
//! (CPython 3.14) answered every case; 3.12, 3.13 and 3.15 answered the
//! hand-written ones, and each file is replayed as its interpreter.

use std::cell::RefCell;

use serde_json::{Value as Json, json};

use protocore::contracts::config::python_float_repr;
use protocore::json_utils::decode::LoadsError;
use protocore::json_utils::host::{PythonHost, with_host};
use protocore::json_utils::literal::{LiteralErrorKind, literal_eval};
use protocore::json_utils::parse::cleanup_dangling_tokens;
use protocore::json_utils::view::RobustStreamingJSONParser;
use protocore::json_utils::{
    Cause, Key, ParseError, PartialJSONParser, PyStr, StreamingJSONParser, Value, atomise,
    exceeds_nesting_depth, extract_json_slice, is_strict_json_text, json_diff, loads, parse_any,
    parse_complete_json, parse_complete_json_any, strip_thinking, structured_json_candidates,
    structured_json_strings,
};

const GOLDEN: [(&str, &str); 4] = [
    (
        "3.14",
        include_str!("../../../export/gate/golden/json_utils.jsonl"),
    ),
    (
        "3.12",
        include_str!("../../../export/gate/golden/json_utils-py312.jsonl"),
    ),
    (
        "3.13",
        include_str!("../../../export/gate/golden/json_utils-py313.jsonl"),
    ),
    (
        "3.15",
        include_str!("../../../export/gate/golden/json_utils-py315.jsonl"),
    ),
];

const DEFAULT_DEPTH: i64 = protocore::json_utils::DEFAULT_MAX_DEPTH;

/// The interpreter a golden file was written by, with the few names and
/// identifiers its cases use, recording the warnings it is shown.
struct GoldenHost {
    minor: u32,
    warnings: RefCell<Vec<(String, usize)>>,
}

impl PythonHost for GoldenHost {
    fn python_minor(&self) -> u32 {
        self.minor
    }

    fn syntax_warning(&self, message: &str, lineno: usize) -> bool {
        self.warnings
            .borrow_mut()
            .push((message.to_string(), lineno));
        true
    }

    fn unicode_name(&self, name: &str) -> Option<u32> {
        (name.eq_ignore_ascii_case("BULLET")).then_some(0x2022)
    }

    fn identifier(&self, name: &str) -> Option<String> {
        match name {
            "\u{17F}et" => Some("set".to_string()),
            "\u{FF34}\u{FF52}\u{FF55}\u{FF45}" => Some("True".to_string()),
            _ => None,
        }
    }
}

fn text(input: &Json) -> PyStr {
    match input {
        Json::String(text) => PyStr::from(text.as_str()),
        Json::Object(map) if map.contains_key("cp") => PyStr::from_code_points(
            map["cp"]
                .as_array()
                .expect("code points")
                .iter()
                .map(|cp| u32::try_from(cp.as_u64().expect("a code point")).expect("u32")),
        )
        .expect("code points in range"),
        other => panic!("not a golden text: {other}"),
    }
}

fn enc_text(text: &PyStr) -> Json {
    match text.as_str() {
        Some(plain) => Json::String(plain.to_string()),
        None => json!({"cp": text.code_points().collect::<Vec<_>>()}),
    }
}

fn enc_key(key: &Key) -> Json {
    match key {
        Key::None => Json::Null,
        Key::Bool(flag) => Json::Bool(*flag),
        Key::Int(int) => json!({"int": int.to_string()}),
        Key::Float(float) => json!({"float": python_float_repr(*float)}),
        Key::Complex(real, imag) => {
            json!({"complex": [python_float_repr(*real), python_float_repr(*imag)]})
        }
        Key::Str(text) => enc_text(text),
        Key::Bytes(bytes) => {
            json!({"bytes": bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()})
        }
        Key::Ellipsis => json!({"ellipsis": true}),
        Key::Tuple(items) => json!({"tuple": items.iter().map(enc_key).collect::<Vec<_>>()}),
    }
}

fn enc(value: &Value) -> Json {
    match value {
        Value::None => Json::Null,
        Value::Bool(flag) => Json::Bool(*flag),
        Value::Int(int) => json!({"int": int.to_string()}),
        Value::Float(float) => json!({"float": python_float_repr(*float)}),
        Value::Str(text) => enc_text(text),
        Value::List(items) => Json::Array(items.iter().map(enc).collect()),
        Value::Dict(dict) => json!({"dict": dict
            .iter()
            .map(|(key, value)| json!([enc_key(key), enc(value)]))
            .collect::<Vec<_>>()}),
    }
}

fn raised(error: &ParseError) -> Json {
    let class = match error {
        ParseError::OutputParser { .. } => "OutputParserException",
        ParseError::NestingDepth(_) => "JSONNestingDepthExceeded",
        ParseError::Value(_) => "ValueError",
        ParseError::Type(_) => "TypeError",
        ParseError::Overflow(_) => "OverflowError",
        ParseError::Recursion(_) => "RecursionError",
    };
    let cause = match error {
        ParseError::OutputParser { cause, .. } => match cause {
            Cause::None => Json::Null,
            Cause::Suppressed => json!("suppressed"),
            Cause::Decode { .. } => json!("JSONDecodeError"),
            Cause::Literal(_) => json!("literal"),
        },
        _ => Json::Null,
    };
    json!({"raise": class, "message": error.message(), "cause": cause})
}

fn answer(result: Result<Json, ParseError>) -> Json {
    match result {
        Ok(value) => json!({"value": value}),
        Err(error) => raised(&error),
    }
}

fn depth_of(input: &Json) -> i64 {
    input.as_i64().expect("a depth")
}

/// The stream case: the accumulator and the robust parser over chunks.
fn stream(input: &Json) -> Json {
    let chunks: Vec<PyStr> = input[0]
        .as_array()
        .expect("chunks")
        .iter()
        .map(text)
        .collect();
    let emit_partial = input[1].as_bool().expect("a flag");
    let mut streaming = StreamingJSONParser::default();
    let accum: Vec<Json> = chunks
        .iter()
        .map(|chunk| {
            answer(
                streaming
                    .consume(chunk)
                    .map(|v| v.as_ref().map_or(Json::Null, enc)),
            )
        })
        .collect();
    let mut robust = RobustStreamingJSONParser::default();
    let outs: Vec<Json> = chunks
        .iter()
        .map(|chunk| {
            answer(
                robust
                    .consume(chunk, emit_partial)
                    .map(|v| v.as_ref().map_or(Json::Null, enc)),
            )
        })
        .collect();
    let mut joined = PyStr::new();
    for chunk in &chunks {
        joined.push_pystr(chunk);
    }
    let finalize = answer(robust.finalize(&joined).map(|value| enc(&value)));
    json!({
        "streaming": accum,
        "buffer": enc_text(&streaming.buffer_text()),
        "robust": outs,
        "finalize": finalize,
    })
}

fn loads_answer(input: &PyStr) -> Json {
    match loads(input) {
        Ok(value) => json!({"value": enc(&value)}),
        Err(LoadsError::Decode(error)) => json!({
            "raise": "JSONDecodeError",
            "message": error.to_string(),
            // `raw_decode` raises "Expecting value" from None.
            "cause": if error.msg == "Expecting value" { json!("suppressed") } else { Json::Null },
        }),
        Err(LoadsError::IntDigits { .. }) => {
            json!({"raise": "ValueError", "message": loads(input).err().map(|e| e.to_string()), "cause": null})
        }
        Err(LoadsError::Recursion { .. }) => json!({"raise": "RecursionError"}),
    }
}

fn run_case(case: &str, input: &Json, host: &GoldenHost) -> Json {
    match case {
        "loads" => loads_answer(&text(input)),
        "parse_any" => answer(parse_any(text(input).as_bytes(), DEFAULT_DEPTH).map(|v| enc(&v))),
        "strip_thinking" => answer(Ok(enc_text(&strip_thinking(&text(input))))),
        "exceeds" => Json::Bool(exceeds_nesting_depth(
            text(&input[0]).as_bytes(),
            depth_of(&input[1]),
        )),
        "extract_slice" => {
            answer(extract_json_slice(text(input).as_bytes(), DEFAULT_DEPTH).map(|t| enc_text(&t)))
        }
        "parse_complete_json_any" => {
            answer(parse_complete_json_any(&text(input), DEFAULT_DEPTH).map(|v| enc(&v)))
        }
        "parse_complete_json" => {
            answer(parse_complete_json(&text(input), DEFAULT_DEPTH).map(|d| enc(&Value::Dict(d))))
        }
        "is_strict_json_text" => {
            answer(is_strict_json_text(&text(input), DEFAULT_DEPTH).map(Json::Bool))
        }
        "structured_json_candidates" => {
            answer(structured_json_candidates(&text(input)).map(|found| {
                Json::Array(found.into_iter().map(|d| enc(&Value::Dict(d))).collect())
            }))
        }
        "structured_json_strings" => answer(
            structured_json_strings(&text(input))
                .map(|found| Json::Array(found.iter().map(enc_text).collect())),
        ),
        "partial" => answer(
            PartialJSONParser::default()
                .parse_with_flag(&text(input))
                .map(|(value, flag)| json!([value.as_ref().map_or(Json::Null, enc), flag])),
        ),
        "repair" => answer(
            PartialJSONParser::default()
                .repair(&text(input))
                .map(|t| enc_text(&t)),
        ),
        "atomise" => {
            let source = text(input);
            let bytes = source.as_bytes();
            Json::Array(
                atomise(bytes)
                    .iter()
                    .map(|atom| {
                        let piece =
                            PyStr::from_generalized_utf8(bytes[atom.start..atom.end].to_vec())
                                .expect("an atom is whole characters");
                        json!([atom.kind.name(), enc_text(&piece), atom.closed])
                    })
                    .collect(),
            )
        }
        "parse_complete_json_any_depth" => {
            answer(parse_complete_json_any(&text(&input[0]), depth_of(&input[1])).map(|v| enc(&v)))
        }
        "partial_depth" => answer(
            PartialJSONParser::new(depth_of(&input[1]))
                .parse_with_flag(&text(&input[0]))
                .map(|(value, flag)| json!([value.as_ref().map_or(Json::Null, enc), flag])),
        ),
        "stream" => stream(input),
        "diff" => {
            let old = loads_value(&input[0]);
            let new = loads_value(&input[1]);
            let mut patches: Vec<Json> = json_diff(&old, &new, "")
                .into_iter()
                .map(|patch| {
                    json!([
                        patch.op.name(),
                        patch.path,
                        patch.value.as_ref().map_or(Json::Null, enc)
                    ])
                })
                .collect();
            patches.sort_by_key(|patch| (patch[0].to_string(), patch[1].to_string()));
            Json::Array(patches)
        }
        "warnings" => {
            host.warnings.borrow_mut().clear();
            let _ = literal_eval(text(input).as_bytes());
            Json::Array(
                host.warnings
                    .borrow()
                    .iter()
                    .map(|(message, line)| json!([message, line]))
                    .collect(),
            )
        }
        "literal_eval_accepts" => json!(match literal_eval(text(input).as_bytes()) {
            Ok(_) => "ok",
            Err(error) if error.kind == LiteralErrorKind::Overflow => "OverflowError",
            Err(_) => "refused",
        }),
        other => panic!("unknown golden case {other}"),
    }
}

/// A golden value of `_json_diff`'s operands (only plain JSON there).
fn loads_value(encoded: &Json) -> Value {
    match encoded {
        Json::Null => Value::None,
        Json::Bool(flag) => Value::Bool(*flag),
        Json::String(text) => Value::str(text),
        Json::Array(items) => Value::List(items.iter().map(loads_value).collect()),
        Json::Object(map) if map.contains_key("int") => Value::int(
            map["int"]
                .as_str()
                .and_then(|t| t.parse().ok())
                .expect("small int"),
        ),
        Json::Object(map) if map.contains_key("float") => Value::Float(
            map["float"]
                .as_str()
                .and_then(|t| t.parse().ok())
                .expect("float"),
        ),
        Json::Object(map) if map.contains_key("dict") => Value::Dict(
            map["dict"]
                .as_array()
                .expect("pairs")
                .iter()
                .map(|pair| {
                    let key = match &pair[0] {
                        Json::String(text) => Key::str(text),
                        other => panic!("a diff key is text: {other}"),
                    };
                    (key, loads_value(&pair[1]))
                })
                .collect(),
        ),
        other => panic!("not a diff operand: {other}"),
    }
}

/// Whether two answers agree; `literal_eval_accepts` only tells acceptance
/// and the uncaught overflow from a refusal (the refusal's class is a
/// description here, not CPython's).
fn agrees(case: &str, mine: &Json, theirs: &Json) -> bool {
    if case == "literal_eval_accepts" {
        let theirs = theirs.as_str().unwrap_or("");
        let theirs = if matches!(theirs, "ok" | "OverflowError") {
            theirs
        } else {
            "refused"
        };
        return mine.as_str() == Some(theirs);
    }
    mine == theirs
}

/// A golden line; some hold values nested past serde's default limit.
fn parse_line(line: &str) -> Json {
    use serde::Deserialize;
    let mut deserializer = serde_json::Deserializer::from_str(line);
    deserializer.disable_recursion_limit();
    Json::deserialize(&mut deserializer).expect("a golden line is JSON")
}

fn replay(version: &str, golden: &str) -> (usize, Vec<String>) {
    let lines: Vec<Json> = golden.lines().map(parse_line).collect();
    let header = lines
        .iter()
        .find(|line| line["case"] == "python")
        .expect("the interpreter");
    let minor = u32::try_from(header["expect"][1].as_u64().expect("minor")).expect("u32");
    assert_eq!(format!("3.{minor}"), version, "the file's interpreter");
    let host: &'static GoldenHost = Box::leak(Box::new(GoldenHost {
        minor,
        warnings: RefCell::new(Vec::new()),
    }));
    let mut failures = Vec::new();
    let mut count = 0;
    with_host(host, || {
        for line in lines.iter().filter(|line| line["case"] != "python") {
            let case = line["case"].as_str().expect("a case name");
            let mine = run_case(case, &line["input"], host);
            count += 1;
            if !agrees(case, &mine, &line["expect"]) {
                failures.push(format!(
                    "[{version}] {case} {}\n  native:    {mine}\n  reference: {}",
                    line["input"], line["expect"]
                ));
            }
        }
    });
    (count, failures)
}

/// Stack for a replay: a golden line nests a 300-level value three times
/// over in its tagged form, and serde reads it recursively.
const REPLAY_STACK_BYTES: usize = 64 * 1024 * 1024;

fn assert_replays(index: usize) {
    let (version, golden) = GOLDEN[index];
    let (count, failures) = std::thread::Builder::new()
        .stack_size(REPLAY_STACK_BYTES)
        .spawn(move || replay(version, golden))
        .expect("a replay thread")
        .join()
        .expect("the replay finished");
    assert!(count > 1000, "{version}: only {count} cases");
    assert!(
        failures.is_empty(),
        "{} of {count} cases differ from CPython {version}:\n{}",
        failures.len(),
        failures
            .iter()
            .take(25)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn every_case_answers_as_the_gate_s_interpreter() {
    assert_replays(0);
}

#[test]
fn the_hand_written_cases_answer_as_cpython_3_13() {
    assert_replays(1);
}

#[test]
fn the_hand_written_cases_answer_as_cpython_3_14() {
    assert_replays(2);
}

#[test]
fn cleanup_is_idempotent_on_its_own_output() {
    for raw in [
        "{\"a\": 1, \"b\":",
        "[1, 2,",
        "{\"a\": {\"b\": 1,}, \"c\"",
        "  {\"x\"  ",
    ] {
        let once = cleanup_dangling_tokens(raw.as_bytes());
        assert_eq!(cleanup_dangling_tokens(once.as_bytes()), once, "{raw}");
    }
}
