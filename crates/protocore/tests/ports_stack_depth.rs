// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deeply nested data on threads with little stack (`exec::stack`).
//!
//! Every walk here gets a document nested past anything a stack holds and
//! runs on a thread of [`SMALL_STACK`] bytes, a fraction of a tokio worker's
//! 2 MiB: it answers with a value or an error by name, whatever the build.
//! The last test holds every self-recursive function of the crates to one of
//! the guards.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;

use protocore::contracts::snapshot::{migrate_snapshot, python_compact_json};
use protocore::json_utils::{
    self, DEFAULT_MAX_DEPTH, DumpOptions, ParseError, PartialJSONParser, PyStr,
    RobustStreamingJSONParser, StreamingJSONParser,
};
use serde_json::{Map, Value, json};

/// The system allocator, counting per thread the bytes that thread
/// allocated and has not freed, and their peak: what one walk holds, with
/// the other tests of the binary running beside it.
struct PerThread;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

// SAFETY: every call is the system allocator's with the same arguments; the
// counters are thread-local cells without destructors, only added to and
// read (`try_with`: nothing is counted while a thread is torn down).
unsafe impl GlobalAlloc for PerThread {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let size = layout.size() as isize;
            let _ = LIVE.try_with(|live| {
                live.set(live.get() + size);
                let _ = PEAK.try_with(|peak| peak.set(peak.get().max(live.get())));
            });
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = LIVE.try_with(|live| live.set(live.get() - layout.size() as isize));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: PerThread = PerThread;

/// The most this thread held at once, in bytes, since the counters were reset.
fn reset_peak() {
    let live = LIVE.with(Cell::get);
    PEAK.with(|peak| peak.set(live));
}

fn held_at_peak(since: isize) -> usize {
    (PEAK.with(Cell::get) - since).max(0) as usize
}

/// What a walk of a [`PATHOLOGICAL`] document may hold at once in any build:
/// the document itself, a copy or two of it and the walk's own stack
/// segments, linear in the depth. (A walk that kept a copy of its path per
/// level held about 10 GB in a debug build.)
const WALK_MEMORY_CEILING: usize = 1024 * 1024 * 1024;

/// The stack of every thread a test runs its walk on.
const SMALL_STACK: usize = 256 * 1024;

/// Deeper than a debug build's frames fit into eight megabytes.
const PATHOLOGICAL: usize = 100_000;

fn on_small_stack<R: Send + 'static>(body: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(body)
        .expect("a thread")
        .join()
        .expect("the walk returned instead of overflowing the stack")
}

/// `{"a": {"a": ... 1 ...}}`, built without recursion and taken apart the
/// same way, so only the walk under test recurses.
struct Deep(Option<Value>);

impl Deep {
    fn object(depth: usize) -> Self {
        let mut value = json!(1);
        for _ in 0..depth {
            let mut map = Map::new();
            map.insert("a".into(), value);
            value = Value::Object(map);
        }
        Self(Some(value))
    }

    fn array(depth: usize) -> Self {
        let mut value = json!(1);
        for _ in 0..depth {
            value = Value::Array(vec![value]);
        }
        Self(Some(value))
    }

    fn value(&self) -> &Value {
        self.0.as_ref().expect("a value")
    }
}

impl Drop for Deep {
    fn drop(&mut self) {
        let mut stack: Vec<Value> = self.0.take().into_iter().collect();
        while let Some(value) = stack.pop() {
            match value {
                Value::Object(map) => stack.extend(map.into_iter().map(|(_, v)| v)),
                Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
    }
}

fn deep_text(depth: usize) -> String {
    format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth))
}

#[test]
#[cfg_attr(miri, ignore = "megabytes of input")]
fn every_json_entry_point_refuses_a_pathological_document_by_name() {
    on_small_stack(|| {
        let text = PyStr::from(deep_text(PATHOLOGICAL));
        let unclosed = PyStr::from("[".repeat(PATHOLOGICAL));
        fn depth<T>(result: Result<T, ParseError>) -> bool {
            matches!(result, Err(ParseError::NestingDepth(_)))
        }
        assert!(depth(json_utils::parse_complete_json_any(
            &text,
            DEFAULT_MAX_DEPTH
        )));
        assert!(depth(json_utils::parse_complete_json(
            &text,
            DEFAULT_MAX_DEPTH
        )));
        assert!(depth(
            PartialJSONParser::new(DEFAULT_MAX_DEPTH).parse(&unclosed)
        ));
        assert!(depth(
            StreamingJSONParser::new(DEFAULT_MAX_DEPTH).consume(&text)
        ));
        assert!(depth(
            RobustStreamingJSONParser::new(DEFAULT_MAX_DEPTH).consume(&unclosed, true)
        ));
        assert_eq!(
            json_utils::is_strict_json_text(&text, DEFAULT_MAX_DEPTH).ok(),
            Some(false)
        );
        // `json.loads` itself: the reference's RecursionError, past the
        // decoder's own limit.
        assert!(matches!(
            json_utils::loads(&text),
            Err(json_utils::LoadsError::Recursion { object: true })
        ));
    });
}

#[test]
#[cfg_attr(miri, ignore = "megabytes of input")]
fn a_python_literal_nested_past_the_stack_is_refused() {
    on_small_stack(|| {
        // Brackets stop at the tokenizer's 200 levels; unary operators have
        // no such limit in the tokenizer, only in the walk.
        for source in [
            format!("[{}1]", "-".repeat(PATHOLOGICAL)),
            format!("[{}1]", "not ".repeat(PATHOLOGICAL)),
            format!("{}1{}", "(".repeat(PATHOLOGICAL), ")".repeat(PATHOLOGICAL)),
        ] {
            let _ = json_utils::literal::literal_eval(source.as_bytes());
        }
    });
}

#[test]
#[cfg_attr(miri, ignore = "megabytes of input")]
fn json_values_nested_past_the_stack_are_walked_whole() {
    let held = on_small_stack(|| {
        let since = LIVE.with(Cell::get);
        reset_peak();
        for deep in [Deep::object(PATHOLOGICAL), Deep::array(PATHOLOGICAL)] {
            let value = deep.value();
            let own = json_utils::Value::from_serde(value);
            let written = json_utils::dumps_serde(value, DumpOptions::default());
            assert!(written.len() > PATHOLOGICAL);
            let back = Deep(Some(own.to_serde_lossy()));
            let pruned = Deep(Some(protocore::contracts::evidence::exclude_none(value)));
            assert_eq!(
                python_compact_json(pruned.value()),
                python_compact_json(back.value())
            );
            assert!(json_utils::json_diff(&own, &own, "").is_empty());
            // The native value copies, compares and drops level by level.
            let copy = own.clone();
            assert!(copy == own);
            drop((copy, own));
        }
        held_at_peak(since)
    });
    assert!(
        held < WALK_MEMORY_CEILING,
        "the walks of a document {PATHOLOGICAL} levels deep held {held} bytes at once"
    );
}

/// A tokio worker's stack.
const WORKER_STACK: usize = 2 * 1024 * 1024;

fn on_worker_stack<R: Send + 'static>(body: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::Builder::new()
        .stack_size(WORKER_STACK)
        .spawn(body)
        .expect("a thread")
        .join()
        .expect("the value was copied and dropped within a worker's stack")
}

/// What the ingresses let in is shallow enough for the walks of the
/// libraries under them (serde_json's and minijinja's copies, comparisons
/// and drops recurse) on a tokio worker's stack, in any build: a JSON text
/// stops at serde_json's 128 levels, a Python object at
/// `MAX_DATA_NESTING_DEPTH`, a template variable at the same depth (deeper
/// containers stay the host's objects), and `json.loads` at the decoder's
/// `NATIVE_NESTING_LIMIT`, whose values copy and drop without recursion.
#[test]
#[cfg_attr(miri, ignore = "megabytes of stack")]
fn what_an_ingress_admits_is_walked_on_a_worker_stack() {
    use protocore::constants::MAX_DATA_NESTING_DEPTH;
    use protocore::json_utils::decode::NATIVE_NESTING_LIMIT;
    use protocore::prompts::jinja_provider::{JinjaPromptTemplateProvider, ProviderOptions};
    use protocore::prompts::port::context_from_json;
    on_worker_stack(|| {
        let text = deep_text(NATIVE_NESTING_LIMIT - 1);
        let own = json_utils::loads(&PyStr::from(text.as_str())).expect("within the limit");
        let copy = own.clone();
        assert!(copy == own);
        assert!(json_utils::dumps(&own, DumpOptions::default()).is_ok());
        drop((copy, own));

        let deep = Deep::object(MAX_DATA_NESTING_DEPTH);
        let value = deep.value().clone();
        assert!(&value == deep.value());
        let snapshot = json!({"schema_version": 1, "history": [], "metadata": value});
        let _ = migrate_snapshot(snapshot);

        let provider = JinjaPromptTemplateProvider::new(ProviderOptions {
            inject_current_date: false,
            ..ProviderOptions::default()
        });
        let mut context = Map::new();
        context.insert("x".into(), deep.value().clone());
        for body in ["{{ x | tojson }}", "{{ x | pprint }}", "{{ x }}"] {
            let rendered = provider.render_body(body, Some(context_from_json(&context)));
            assert!(rendered.is_ok(), "{body}: {rendered:?}");
        }
    });
}

#[test]
#[cfg_attr(miri, ignore = "a schema expanded a hundred thousand levels")]
fn a_schema_that_refers_to_itself_stops_at_its_limit() {
    on_small_stack(|| {
        let schema = json!({
            "$defs": {"Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}}},
            "properties": {"head": {"$ref": "#/$defs/Node"}},
        });
        let outcome = protocore::tools::ask_user::inline_json_schema(
            schema.as_object().unwrap(),
            PATHOLOGICAL,
        );
        assert!(outcome.is_err());
    });
}

// --- the scan ------------------------------------------------------------------

/// The guards of `exec::stack`, and the explicit bounds that make a walk's
/// depth the program's rather than the data's.
const GUARDS: &[&str] = &[
    "stack::deep(",
    "stack::grow(",
    "stack::room(",
    "depth::Level::enter(",
    "depth::level(",
    "depth::room(",
    "Recursion::enter(",
    "MAX_DATA_NESTING_DEPTH",
    "depth >",
    "depth >=",
    "budget",
    "DEEPEST",
    "ODD_FLOAT_DEPTH",
];

#[test]
#[cfg_attr(miri, ignore = "reads the source tree")]
fn every_self_recursive_function_takes_a_guard() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut unguarded = Vec::new();
    for krate in ["protocore/src", "protocore-py/src", "protocore-openai/src"] {
        visit(&root.join(krate), &mut |path, text| {
            let shown = path.display().to_string().replace('\\', "/");
            for (name, line, body) in self_recursive(text) {
                let known = KNOWN_BOUNDED
                    .iter()
                    .any(|(file, known)| shown.ends_with(file) && *known == name);
                if known || GUARDS.iter().any(|g| body.contains(g)) {
                    continue;
                }
                unguarded.push(format!("{shown}:{line}: fn {name}"));
            }
        });
    }
    assert!(
        unguarded.is_empty(),
        "recursive walks with no stack guard (exec::stack), and not known to walk no data:\n{}",
        unguarded.join("\n")
    );
}

/// Functions the scan reports that walk no data, as (the end of the path,
/// the name), and why.
const KNOWN_BOUNDED: &[(&str, &str)] = &[
    // A method that calls the free function of its name, once.
    ("snapshot/json.rs", "type_name"),
    ("snapshot/json.rs", "truthy"),
    ("dispatcher.rs", "error_signature"),
    ("tests_support/adapters/llm.rs", "count_tokens"),
    ("leaves/chain_parser.rs", "parse_chain"),
    ("policies/deadline_clock.rs", "restore_deadline_clock"),
    ("context_manager/session_compaction.rs", "compact_session"),
    ("contracts_core/attempt_ledger.rs", "required_declarations"),
    ("contracts_core/tool_registry.rs", "make_tool_group"),
    ("resume/engine_methods.rs", "register"),
    ("resume/history_marker.rs", "register"),
    ("resume/interrupts.rs", "register"),
    ("resume/interrupts.rs", "release_interrupt"),
    ("stream/reasoning.rs", "clear_reasoning_recovery_overrides"),
    ("stream/reasoning.rs", "reset_reasoning_recovery"),
    ("tools/retrieval.rs", "bundled"),
    ("tools/tool_search_tool.rs", "invoke"),
    ("providers/chain.rs", "resume"),
    ("providers/chain.rs", "close"),
    ("providers/context_window.rs", "resume"),
    ("policies/turn_engine.rs", "drop"),
    ("engine/state_list.rs", "item_at"),
    ("engine/state_list.rs", "store_at"),
    ("providers/chain.rs", "unusable"),
    ("providers/context_window.rs", "decide"),
    ("runtime/query/mod.rs", "persist_history"),
    ("runtime/run_work_budget.rs", "mint_run_work_ledger"),
    ("protocore-openai/src/provider.rs", "request_headers"),
    // The history's trie: 32-way nodes, so its depth is the logarithm of
    // the number of messages.
    ("ports/history.rs", "shared_in"),
    ("ports/history.rs", "push_tail"),
    ("ports/history.rs", "new_path"),
    // Annotations and schemas of the crate's own models: as deep as a type
    // is written.
    ("types/model_input.rs", "shape_of"),
    ("types/model_input.rs", "walk"),
    ("types/model_input.rs", "fine"),
    ("types/model_input.rs", "meets"),
    ("types/model_meta.rs", "as_annotated"),
    ("surface/unbuilt.rs", "is_type_argument"),
    // A fixed list of nested names, one level.
    ("contracts_stores/workspace.rs", "text_content"),
    // The scripted turn of the bridge's tests.
    ("rt/testing.rs", "parse"),
    ("bind/adapters/replay.rs", "put_each"),
    ("bind/adapters/work.rs", "stop_each"),
    // The tests of the guard itself.
    ("exec/stack.rs", "depth_of"),
    ("exec/stack.rs", "host_walk"),
    ("exec/stack.rs", "room_runs_out"),
];

fn visit(dir: &Path, each: &mut dyn FnMut(&Path, &str)) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .expect("a directory")
        .flatten()
        .collect();
    entries.sort_by_key(std::fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            visit(&path, each);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&path).expect("a source file");
            each(&path, &text);
        }
    }
}

/// `(name, line, body)` of every function whose body calls a function of
/// its own name: `name(`, `self.name(` or `Self::name(`, not `x.name(` or
/// `T::name(`. A scan of the text, not of the syntax tree: it finds a
/// recursion it may not prove, and `KNOWN_BOUNDED` says why one is not.
fn self_recursive(text: &str) -> Vec<(String, usize, String)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(offset) = text[at..].find("fn ") {
        let start = at + offset;
        at = start + 3;
        if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            continue;
        }
        let name: String = text[at..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if name.is_empty() {
            continue;
        }
        let Some(open) = body_start(text, at + name.len()) else {
            continue;
        };
        let Some(close) = matching_brace(bytes, open) else {
            continue;
        };
        let body = &text[open + 1..close];
        if calls_itself(body, &name) {
            let line = text[..start].matches('\n').count() + 1;
            found.push((name, line, body.to_string()));
        }
    }
    found
}

/// The `{` that opens the body of the signature starting at `from`, or
/// `None` for a declaration without one.
fn body_start(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut parens = 0i32;
    for (i, &b) in bytes.iter().enumerate().skip(from) {
        match b {
            b'(' => parens += 1,
            b')' => parens -= 1,
            b';' if parens == 0 => return None,
            b'{' if parens == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn matching_brace(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'\'' if bytes.get(i + 2) == Some(&b'\'') => i += 2,
            _ => {}
        }
        i += 1;
    }
    None
}

fn calls_itself(body: &str, name: &str) -> bool {
    let bytes = body.as_bytes();
    let mut at = 0;
    while let Some(offset) = body[at..].find(name) {
        let start = at + offset;
        let end = start + name.len();
        at = end;
        let before = &body[..start];
        let plain = before
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == ':'));
        let own = before.ends_with("self.") || before.ends_with("Self::");
        if !(plain || own) {
            continue;
        }
        let rest = body[end..].trim_start();
        let rest = rest.strip_prefix("::<").map_or(rest, |generic| {
            generic
                .find('>')
                .map_or(generic, |close| &generic[close + 1..])
        });
        if rest.starts_with('(') && bytes.get(end).is_some() {
            return true;
        }
    }
    false
}
