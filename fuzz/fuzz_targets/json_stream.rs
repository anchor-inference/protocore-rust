// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The JSON a model writes: every parser of `json_utils` over the same
//! bytes, whole and in chunks, with the repair of a truncated document and
//! the literal reader. None may panic or overflow the stack; each answers
//! with a value or an error.

#![no_main]

use libfuzzer_sys::fuzz_target;
use protocore::json_utils::{
    self, DEFAULT_MAX_DEPTH, DumpOptions, PartialJSONParser, PyStr, RobustStreamingJSONParser,
    StreamingJSONParser,
};

fuzz_target!(|data: &[u8]| {
    let Some((&control, body)) = data.split_first() else {
        return;
    };
    let text = PyStr::from(String::from_utf8_lossy(body).into_owned());
    // A lone surrogate is text to the reference, so the parsers take it too.
    let general = PyStr::from_generalized_utf8(body.to_vec()).ok();
    let max_depth = if control & 0x80 == 0 { DEFAULT_MAX_DEPTH } else { i64::from(control & 0x3f) };

    for text in std::iter::once(&text).chain(general.as_ref()) {
        let _ = json_utils::parse_complete_json_any(text, max_depth);
        let _ = json_utils::parse_complete_json(text, max_depth);
        let _ = json_utils::is_strict_json_text(text, max_depth);
        let _ = json_utils::structured_json_candidates(text);
        let _ = json_utils::structured_json_strings(text);
        let _ = json_utils::strip_thinking(text);
        let partial = PartialJSONParser::new(max_depth);
        let _ = partial.parse(text);
        let _ = partial.parse_with_flag(text);
        if let Ok(value) = json_utils::loads(text) {
            let _ = json_utils::dumps(&value, DumpOptions::default());
        }
        if let Ok(literal) = json_utils::literal::literal_eval(text.as_bytes()) {
            let _ = json_utils::literal::normalise(literal);
        }
    }

    // The same bytes as a stream, cut where the control byte says.
    let step = usize::from(control & 0x1f) + 1;
    let mut streaming = StreamingJSONParser::new(max_depth);
    let mut robust = RobustStreamingJSONParser::new(max_depth);
    let decoded = String::from_utf8_lossy(body);
    let chars: Vec<char> = decoded.chars().collect();
    for chunk in chars.chunks(step) {
        let chunk = PyStr::from(chunk.iter().collect::<String>());
        let _ = streaming.consume(&chunk);
        let _ = robust.consume(&chunk, control & 0x40 != 0);
    }
    let _ = robust.finalize(&text);
});
