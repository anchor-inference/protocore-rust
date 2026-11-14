// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Prompt templates rendered with variables a caller or a model supplied:
//! every bundled template, and a set of bodies that reach the filters, over
//! a context read from the input as JSON. Rendering may fail by name; it may
//! not panic or overflow the stack.

#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use protocore::prompts::jinja_provider::{JinjaPromptTemplateProvider, ProviderOptions};
use protocore::prompts::port::context_from_json;
use serde_json::{Map, Value};

const BODIES: &[&str] = &[
    "{{ x }}",
    "{{ x | tojson }}",
    "{{ x | tojson(indent=2) }}",
    "{{ x | pprint }}",
    "{{ x | string }} {{ x | length }}",
    "{% for k in x %}{{ k }}{% endfor %}",
    "{% for k, v in x.items() %}{{ k }}={{ v }};{% endfor %}",
    "{{ x | join(', ') }}",
    "{{ x | default('d') | upper }}",
    "{{ '%s and %r' % (x, x) }}",
    "{{ x | dictsort | list }}",
    "{{ x is mapping }}{{ x[0] }}{{ x.a }}",
    "{{ x | trim | wordwrap(5) }}",
    "{{ (x | tojson) | fromjson if false else x | e }}",
];

fn provider() -> &'static JinjaPromptTemplateProvider {
    static PROVIDER: OnceLock<JinjaPromptTemplateProvider> = OnceLock::new();
    PROVIDER.get_or_init(|| {
        JinjaPromptTemplateProvider::new(ProviderOptions {
            inject_current_date: false,
            ..ProviderOptions::default()
        })
    })
}

fuzz_target!(|data: &[u8]| {
    let Some((&control, body)) = data.split_first() else {
        return;
    };
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    // The JSON reader stops at 128 levels; a host's object is let in up to
    // `MAX_DATA_NESTING_DEPTH` (deeper containers stay the host's), so the
    // high bits nest the value to about there.
    for _ in 0..usize::from(control >> 5) * 10 {
        value = Value::Array(vec![value]);
    }
    let provider = provider();
    // The value as the variable `x` of a body.
    let mut one = Map::new();
    one.insert("x".into(), value.clone());
    let source = BODIES[usize::from(control) % BODIES.len()];
    let _ = provider.render_body(source, Some(context_from_json(&one)));
    // The value as the whole context of a bundled template: every variable a
    // template reads is the caller's.
    if let Value::Object(context) = &value {
        let names = provider.known_templates();
        let name = names[usize::from(control) % names.len()].to_owned();
        let _ = provider.render_json(&name, Some(context));
    }
});
