// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Parsing a streamed answer of N deltas on the native provider's pieces:
//! the same bytes `export/gate/native_provider/bench_stream.py` gives the
//! pinned adapter, read through the line splitting, the event splitting, the
//! JSON parse and the assembler. `bench_stream RUNS DELTAS` prints one JSON
//! line with the median time of each shape.

use std::time::Instant;

use protocore_openai::stream::{
    AssemblerOptions, BodyLines, SseDecoder, SseItem, StreamAssembler, normalize_usage,
};
use serde_json::{Map, Value, json};

fn event(delta: Value, finish: Option<&str>) -> Value {
    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
}

fn body(shape: &str, deltas: usize) -> Vec<u8> {
    let mut events = Vec::new();
    if shape == "text" {
        for n in 0..deltas {
            events.push(event(json!({"content": format!("tok{n} ")}), None));
        }
        events.push(event(json!({}), Some("stop")));
    } else {
        events.push(event(
            json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": "f", "arguments": ""}}]}),
            None,
        ));
        for n in 0..deltas {
            let piece = if n == 0 {
                "{\"k\": ".to_owned()
            } else if n < deltas - 1 {
                format!("\"v{n}\", \"k{n}\": ")
            } else {
                format!("\"v{n}\"}}")
            };
            events.push(event(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": piece}}]}),
                None,
            ));
        }
        events.push(event(json!({}), Some("tool_calls")));
    }
    events
        .push(json!({"choices": [], "usage": {"prompt_tokens": 100, "completion_tokens": deltas}}));
    let mut out = String::new();
    for e in events {
        out.push_str(&format!("data: {e}\n\n"));
    }
    out.push_str("data: [DONE]\n\n");
    out.into_bytes()
}

/// What the provider does with a body, minus the socket: pieces of the body
/// in, deltas out.
fn parse(raw: &[u8]) -> usize {
    let mut lines = BodyLines::default();
    let mut sse = SseDecoder::default();
    let mut assembler = StreamAssembler::new(AssemblerOptions::default());
    let mut count = 0;
    let mut done = false;
    let handle = |item: SseItem, assembler: &mut StreamAssembler, count: &mut usize| -> bool {
        let SseItem::Data(data) = item else {
            return false;
        };
        if data.trim() == "[DONE]" {
            return true;
        }
        if let Ok(Value::Object(chunk)) = serde_json::from_str::<Value>(&data) {
            *count += assembler.feed(&chunk).len();
        }
        false
    };
    // 4 KiB pieces, as a socket hands them over.
    'body: for piece in raw.chunks(4096) {
        for line in lines.push(piece) {
            if let Some(item) = sse.push_line(&line)
                && handle(item, &mut assembler, &mut count)
            {
                done = true;
                break 'body;
            }
        }
    }
    if !done {
        for line in lines.finish() {
            if let Some(item) = sse.push_line(&line) {
                handle(item, &mut assembler, &mut count);
            }
        }
    }
    count += assembler.close().len();
    let usage: Map<String, Value> = assembler.usage.clone().unwrap_or_default();
    let _ = std::hint::black_box(normalize_usage(&usage));
    count
}

fn main() {
    let mut args = std::env::args().skip(1);
    let runs: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(7);
    let deltas: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(10_000);
    let mut result = Map::new();
    for shape in ["text", "calls"] {
        let raw = body(shape, deltas);
        let mut times = Vec::new();
        let mut produced = 0;
        for _ in 0..runs {
            let started = Instant::now();
            produced = parse(&raw);
            times.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        result.insert(
            shape.to_owned(),
            json!({"median_ms": times[times.len() / 2], "deltas": produced, "bytes": raw.len()}),
        );
    }
    println!("{}", Value::Object(result));
}
