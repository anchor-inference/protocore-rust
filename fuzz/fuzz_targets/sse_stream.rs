// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A provider's streamed response body: bytes cut anywhere, decoded to
//! lines, server-sent events and JSON chunks, and folded into deltas, as the
//! native provider reads a response. A body is whatever the server sends.

#![no_main]

use libfuzzer_sys::fuzz_target;
use protocore_openai::spec::TextGrammar;
use protocore_openai::stream::{AssemblerOptions, BodyLines, SseDecoder, SseItem, StreamAssembler};
use protocore_openai::util::json_loads;
use serde_json::Value;

fn fold(assembler: &mut StreamAssembler, item: Option<SseItem>) {
    if let Some(SseItem::Data(data)) = item
        && let Some(Value::Object(chunk)) = json_loads(&data)
    {
        let _ = assembler.feed(&chunk);
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&control, body)) = data.split_first() else {
        return;
    };
    let mut assembler = StreamAssembler::new(AssemblerOptions {
        repair_partial_arguments: control & 1 != 0,
        keep_reasoning_details: control & 2 != 0,
        text_tool_calls: if control & 4 != 0 { vec![TextGrammar::Dsml] } else { Vec::new() },
        close_finished_calls_after: (control & 0x80 != 0).then_some(1),
    });
    let mut lines = BodyLines::default();
    let mut sse = SseDecoder::default();
    let step = usize::from(control >> 3) + 1;
    for chunk in body.chunks(step) {
        for line in lines.push(chunk) {
            let item = sse.push_line(&line);
            fold(&mut assembler, item);
        }
    }
    for line in lines.finish() {
        let item = sse.push_line(&line);
        fold(&mut assembler, item);
    }
    let item = sse.finish();
    fold(&mut assembler, item);
    let _ = assembler.close();
});
