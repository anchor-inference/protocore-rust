// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The prompt provider against the pinned package, case by case.
//!
//! `export/gate/golden/prompts.jsonl` is written by
//! `export/gate/golden_cases/prompts.py` in the reference environment: every
//! render call of the pin's test suite and a synthetic corpus, each with what
//! the pin's Jinja2 provider returned or raised. Every case must give the same
//! bytes, or the same exception class with the same message; the cases that
//! cannot are named in `KNOWN_DIFFERENCES` with the reason, and a listed case
//! that starts to agree fails the test too, so the list stays exact.

use std::collections::BTreeMap;
use std::path::PathBuf;

use protocore::prompts::{
    JinjaPromptTemplateProvider, OrderedMap, PromptTemplateError, ProviderOptions, TemplateRoot,
    Value, tuple,
};

const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/prompts.jsonl"
);

const NOT_FOUND: &str = "protocore.contracts.prompts.PromptTemplateNotFoundError";
const RENDER: &str = "protocore.contracts.prompts.PromptTemplateRenderError";

/// Cases whose outcome the native provider does not reproduce, and why.
/// `output` differences change rendered text; `message` ones only the text
/// of an exception whose class agrees.
const KNOWN_DIFFERENCES: &[(&str, &str)] = &[
    (
        "val_concat_float",
        "output: `~` turns a float into text with the engine's own formatting (1e16 as \
         10000000000000000.0), not Python's str(); printing, join, string and format are Python's",
    ),
    (
        "val_dict_literal",
        "output: a dict literal written in a template keeps its keys sorted in the engine; \
         dicts of the context keep their order",
    ),
    (
        "f_striptags",
        "loud: filter not provided (needs the HTML5 entity table); the render fails to parse",
    ),
    (
        "f_wordwrap",
        "loud: filter not provided (Python's textwrap); the render fails to parse",
    ),
    (
        "t_callable",
        "output: a Python method of a str/list/dict named without a call is not a value in the \
         engine, so `is callable` is false for it",
    ),
    (
        "c_macro_varargs",
        "loud: the implicit `varargs` / `kwargs` of a macro are not supported; the call raises TypeError",
    ),
    (
        "c_loop_controls",
        "message: an unknown tag inside an open block — Jinja2 adds the tags it was looking for",
    ),
    (
        "e_type_add",
        "message: TypeError of an operator on mismatched types names the engine's kinds",
    ),
    (
        "e_unpack",
        "message: TypeError of unpacking a non-iterable names no type",
    ),
    (
        "i_bad_included",
        "message: the parser's text of a syntax error in an included template",
    ),
];

fn decode(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::from(()),
        serde_json::Value::Bool(b) => Value::from(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(u) = n.as_u64() {
                Value::from(u)
            } else {
                Value::from(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        serde_json::Value::String(s) => Value::from(s.as_str()),
        serde_json::Value::Array(items) => {
            Value::from(items.iter().map(decode).collect::<Vec<_>>())
        }
        serde_json::Value::Object(map) => {
            if let Some(items) = map.get("$tuple").filter(|_| map.len() == 1) {
                let items = items.as_array().cloned().unwrap_or_default();
                return tuple(items.iter().map(decode).collect());
            }
            if let Some(pairs) = map.get("$dict").filter(|_| map.len() == 1) {
                let pairs = pairs.as_array().cloned().unwrap_or_default();
                return pairs
                    .iter()
                    .map(|pair| (decode(&pair[0]), decode(&pair[1])))
                    .collect::<OrderedMap>()
                    .into_value();
            }
            if let Some(f) = map.get("$float").filter(|_| map.len() == 1) {
                return Value::from(
                    f.as_str()
                        .unwrap_or("nan")
                        .parse::<f64>()
                        .unwrap_or(f64::NAN),
                );
            }
            if let Some(i) = map.get("$int").filter(|_| map.len() == 1) {
                let digits = i.as_str().unwrap_or("0");
                return match digits.parse::<i128>() {
                    Ok(i) => Value::from(i),
                    Err(_) => Value::from(digits),
                };
            }
            map.iter()
                .map(|(k, v)| (Value::from(k.as_str()), decode(v)))
                .collect::<OrderedMap>()
                .into_value()
        }
    }
}

fn context(value: &serde_json::Value) -> OrderedMap {
    let serde_json::Value::Object(map) = value else {
        panic!("a context is a JSON object: {value}");
    };
    map.iter()
        .map(|(k, v)| (Value::from(k.as_str()), decode(v)))
        .collect()
}

/// `(class, message)` the way the reference names it.
fn outcome(result: Result<String, PromptTemplateError>) -> Result<String, (String, String)> {
    result.map_err(|err| match err {
        PromptTemplateError::NotFound(m) => (NOT_FOUND.to_string(), m),
        PromptTemplateError::Render(m) => (RENDER.to_string(), m),
        PromptTemplateError::Unwrapped { class, message, .. } => (class.to_string(), message),
    })
}

fn tmp_root() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("golden_prompts");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn every_golden_case_renders_as_the_pin() {
    let text = std::fs::read_to_string(GOLDEN).expect("golden file");
    let root = tmp_root();
    let known: BTreeMap<&str, &str> = KNOWN_DIFFERENCES.iter().copied().collect();
    let mut checked = 0usize;
    let mut by_corpus: BTreeMap<String, usize> = BTreeMap::new();
    let mut unexpected = Vec::new();
    let mut stale = Vec::new();
    for (lineno, line) in text.lines().enumerate() {
        let case: serde_json::Value = serde_json::from_str(line).expect("case");
        let id = case["id"].as_str().unwrap().to_string();
        let root = match &case["files"] {
            serde_json::Value::Null => TemplateRoot::Bundled,
            serde_json::Value::Object(files) => {
                let dir = root.join(format!("{lineno:04}"));
                std::fs::create_dir_all(&dir).unwrap();
                for (name, body) in files {
                    let path = dir.join(name);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(&path, body.as_str().unwrap()).unwrap();
                }
                TemplateRoot::Dir(dir)
            }
            other => panic!("files: {other}"),
        };
        let registry = case["registry"].as_object().map(|r| {
            r.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect()
        });
        let include_allowlist = case["include_allowlist"]
            .as_array()
            .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect());
        let provider = JinjaPromptTemplateProvider::new(ProviderOptions {
            root,
            registry,
            include_allowlist,
            inject_current_date: false,
        });
        let mut got = outcome(provider.render(
            case["name"].as_str().unwrap(),
            Some(context(&case["context"])),
        ));
        if let (Err((_, message)), TemplateRoot::Dir(dir)) = (&mut got, provider.root()) {
            *message = message.replace(&*dir.to_string_lossy(), "<template_dir>");
        }
        let want = match case["expect"].get("ok") {
            Some(ok) => Ok(ok.as_str().unwrap().to_string()),
            None => Err((
                case["expect"]["error"].as_str().unwrap().to_string(),
                case["expect"]["message"].as_str().unwrap().to_string(),
            )),
        };
        checked += 1;
        *by_corpus
            .entry(case["corpus"].as_str().unwrap().to_string())
            .or_default() += 1;
        match (got == want, known.contains_key(id.as_str())) {
            (true, false) => {}
            (true, true) => stale.push(id),
            (false, true) => {}
            (false, false) => unexpected.push(format!("{id}:\n  want {want:?}\n  got  {got:?}")),
        }
    }
    println!(
        "golden prompts: {checked} cases {by_corpus:?}, {} known differences",
        known.len()
    );
    assert!(checked > 0);
    assert!(
        stale.is_empty(),
        "listed as different but now agree: {stale:?}"
    );
    assert!(
        unexpected.is_empty(),
        "{} of {checked} cases differ from the pin:\n{}",
        unexpected.len(),
        unexpected.join("\n")
    );
}
