// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compaction wire format against the reference's answers
//! (`export/gate/golden/wire_format.jsonl`, recorded on the pin by
//! `export/gate/golden_cases/wire_format.py`).

use protocore::contracts::types::{CompactionSourceRef, ContractModel};
use protocore::runtime::wire_format::{
    CompactionVariant, WireFormatError, is_compacted_placeholder, parse_compacted_placeholder,
    parse_seed_mask, render_compacted_placeholder, render_seed_mask_head, render_seed_mask_more,
    render_seed_mask_preview_heading,
};
use serde_json::{Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/wire_format.jsonl"
));

fn variant(name: &str) -> CompactionVariant {
    match name {
        "SNAPSHOT" => CompactionVariant::Snapshot,
        _ => CompactionVariant::Rerun,
    }
}

fn error_class(error: &WireFormatError) -> &'static str {
    match error {
        WireFormatError::Base64Padding | WireFormatError::Base64Length(_) => "Error",
        WireFormatError::Utf8 => "UnicodeDecodeError",
        WireFormatError::Tokens(_) => "ValueError",
    }
}

#[test]
fn every_case_answers_as_the_pin() {
    let mut cases = 0;
    for line in GOLDEN.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["case"].as_str().unwrap();
        match case["kind"].as_str().unwrap() {
            "render" => {
                let reference = CompactionSourceRef::from_json(case["ref"].clone()).unwrap();
                let text = render_compacted_placeholder(
                    &reference,
                    variant(case["variant"].as_str().unwrap()),
                );
                assert_eq!(text, case["observed"].as_str().unwrap(), "{name}");
            }
            "parse" => {
                let text = case["text"].as_str().unwrap();
                let parsed = match parse_compacted_placeholder(text) {
                    Ok(None) => Value::Null,
                    Ok(Some((reference, variant))) => {
                        json!({"ref": reference.to_json(), "variant": variant.as_str()})
                    }
                    Err(error) => json!({"error": error_class(&error)}),
                };
                let got = json!({"is": is_compacted_placeholder(text), "parsed": parsed});
                assert_eq!(got, case["observed"], "{name}: {text:?}");
            }
            "mask_render" => {
                let args = case["args"].as_array().unwrap();
                let text = match case["what"].as_str().unwrap() {
                    "head" => render_seed_mask_head(
                        args[0].as_str().unwrap(),
                        args[1].as_u64().unwrap() as usize,
                        args[2].as_bool().unwrap(),
                    ),
                    "more" => render_seed_mask_more(args[0].as_u64().unwrap() as usize),
                    _ => render_seed_mask_preview_heading(args[0].as_u64().unwrap() as usize),
                };
                assert_eq!(text, case["observed"].as_str().unwrap(), "{name}");
            }
            "mask_parse" => {
                let text = case["text"].as_str().unwrap();
                let got = match parse_seed_mask(text) {
                    None => Value::Null,
                    Some(mask) => json!({
                        "lines": mask.lines,
                        "reported_error": mask.reported_error,
                        "characters": mask.characters,
                    }),
                };
                assert_eq!(got, case["observed"], "{name}: {text:?}");
            }
            other => panic!("unknown kind {other}"),
        }
        cases += 1;
    }
    assert!(cases > 300);
}
