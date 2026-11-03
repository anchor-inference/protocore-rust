// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lock rule of the turn, checked on the sources: inside a closure that
//! runs under a native lock — the closure given to `LevelLock::with` /
//! `try_with`, `EngineSlots::with` / `with_unwitnessed`, an engine's
//! `with_state` — there is
//!
//! * no `.await` (an async block that awaits counts too),
//! * no use of the port witness `cx` and no `.ports()` / `.emit(…)` /
//!   `.scope()` — every port method takes `cx`, so a closure that cannot name
//!   it cannot call a port,
//! * no entry into the interpreter (`py_enter`),
//! * and log records of level WARN or above only where they are listed in
//!   [`BUFFERED_LOGS`]: the log layer buffers them while a lock is held, and
//!   the list keeps that visible.
//!
//! The types make most of this impossible already (the closure is sync, the
//! witness is borrowed mutably while the state is locked); the scan catches
//! what the types cannot: a witness smuggled in by a capture.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

/// Closures that run with a native lock held, by the method they are given
/// to.
const LOCKED_CLOSURE_METHODS: &[&str] = &["with", "try_with", "with_state", "with_unwitnessed"];

/// Receivers whose `.with(…)` does not take a native lock: thread-local and
/// task-local keys of the crate itself.
const NOT_A_LOCK: &[&str] = &["HELD", "CURRENT_DRIVE"];

/// Method names that reach a port or the drive.
const PORT_REACH: &[&str] = &["ports", "emit", "scope", "host"];

/// `file: function` of every WARN-or-above log record written under a lock.
const BUFFERED_LOGS: &[&str] = &[];

#[derive(Default, Debug)]
struct Findings {
    violations: Vec<String>,
    logs: Vec<String>,
}

struct Scan<'f> {
    file: &'f str,
    function: Vec<String>,
    depth: usize,
    out: &'f mut Findings,
}

impl Scan<'_> {
    fn here(&self) -> String {
        format!(
            "{}: {}",
            self.file,
            self.function.last().map_or("<top>", String::as_str)
        )
    }

    /// A breach at `node`, with its line (`proc-macro2`'s `span-locations`).
    fn report(&mut self, node: &impl Spanned, what: &str) {
        let at = self.here();
        let line = node.span().start().line;
        self.out
            .violations
            .push(format!("{at} (line {line}): {what} under a native lock"));
    }
}

fn last_ident(path: &syn::Path) -> String {
    path.segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default()
}

fn receiver_name(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Path(p) => Some(last_ident(&p.path)),
        syn::Expr::Field(f) => match &f.member {
            syn::Member::Named(ident) => Some(ident.to_string()),
            syn::Member::Unnamed(_) => None,
        },
        _ => None,
    }
}

impl<'ast> Visit<'ast> for Scan<'_> {
    fn visit_item_fn(&mut self, i: &'ast syn::ItemFn) {
        self.function.push(i.sig.ident.to_string());
        visit::visit_item_fn(self, i);
        self.function.pop();
    }

    fn visit_impl_item_fn(&mut self, i: &'ast syn::ImplItemFn) {
        self.function.push(i.sig.ident.to_string());
        visit::visit_impl_item_fn(self, i);
        self.function.pop();
    }

    fn visit_trait_item_fn(&mut self, i: &'ast syn::TraitItemFn) {
        self.function.push(i.sig.ident.to_string());
        visit::visit_trait_item_fn(self, i);
        self.function.pop();
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let method = call.method.to_string();
        if self.depth > 0 && PORT_REACH.contains(&method.as_str()) {
            self.report(&call.method, &format!("`.{method}()`"));
        }
        let locked = LOCKED_CLOSURE_METHODS.contains(&method.as_str())
            && !receiver_name(&call.receiver).is_some_and(|r| NOT_A_LOCK.contains(&r.as_str()));
        self.visit_expr(&call.receiver);
        for arg in &call.args {
            if locked && matches!(arg, syn::Expr::Closure(_)) {
                self.depth += 1;
                self.visit_expr(arg);
                self.depth -= 1;
            } else {
                self.visit_expr(arg);
            }
        }
    }

    fn visit_expr_await(&mut self, i: &'ast syn::ExprAwait) {
        if self.depth > 0 {
            self.report(i, "`.await`");
        }
        visit::visit_expr_await(self, i);
    }

    fn visit_expr_path(&mut self, i: &'ast syn::ExprPath) {
        if self.depth > 0 {
            let name = last_ident(&i.path);
            if name == "cx" && i.path.segments.len() == 1 {
                self.report(i, "the port witness `cx`");
            }
            if name == "py_enter" {
                self.report(i, "`py_enter`");
            }
        }
        visit::visit_expr_path(self, i);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if self.depth > 0 {
            let name = last_ident(&mac.path);
            if name == "warn" || name == "error" {
                let at = self.here();
                self.out.logs.push(at);
            }
        }
        visit::visit_macro(self, mac);
    }
}

fn scan_source(file: &str, source: &str) -> Findings {
    let parsed = syn::parse_file(source).unwrap_or_else(|e| panic!("{file}: {e}"));
    let mut out = Findings::default();
    Scan {
        file,
        function: Vec::new(),
        depth: 0,
        out: &mut out,
    }
    .visit_file(&parsed);
    out
}

fn sources(dir: &Path, into: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            sources(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

#[test]
fn nothing_under_a_native_lock_calls_a_port_awaits_or_enters_the_interpreter() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    assert!(
        files.len() > 50,
        "the scan sees the crate ({} files)",
        files.len()
    );
    let mut report = String::new();
    let mut logs = Vec::new();
    for path in &files {
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let found = scan_source(&rel, &std::fs::read_to_string(path).unwrap());
        for v in found.violations {
            writeln!(report, "{v}").unwrap();
        }
        logs.extend(found.logs);
    }
    assert!(report.is_empty(), "lock discipline broken:\n{report}");
    logs.sort();
    let mut expected: Vec<String> = BUFFERED_LOGS.iter().map(|s| (*s).to_owned()).collect();
    expected.sort();
    assert_eq!(
        logs, expected,
        "WARN-or-above records under a lock must be listed in BUFFERED_LOGS"
    );
}

#[test]
fn the_scan_finds_each_kind_of_breach() {
    let source = r#"
        fn bad(state: &LevelLock<u8>, cx: &CallCx) {
            state.with(|s| {
                let _ = cx.ports().llm.count_tokens(cx, "x", None);
            });
            state.with(|s| async { port.call().await });
            state.try_with(|s| py_enter(|py| ()));
            engine.with_state(&mut cx, |s| tracing::warn!("x"));
        }
    "#;
    let found = scan_source("fixture.rs", source);
    let text = found.violations.join("\n");
    assert!(text.contains("`.ports()`"), "{text}");
    assert!(text.contains("the port witness `cx`"), "{text}");
    assert!(text.contains("`.await`"), "{text}");
    assert!(text.contains("`py_enter`"), "{text}");
    assert_eq!(found.logs, vec!["fixture.rs: bad".to_owned()]);
}

#[test]
fn the_scan_accepts_the_disciplined_shape() {
    let source = r#"
        async fn good(state: &LevelLock<u8>, cx: &CallCx) {
            let input = state.with(|s| *s);
            let tokens = cx.ports().llm.count_tokens(cx, "x", None);
            let out = cx.ports().llm.complete_text(cx, req).await;
            state.with(|s| *s = input + 1);
            HELD.with(|held| held.get());
            CURRENT_DRIVE.with(|d| cx.emit(ev));
        }
    "#;
    let found = scan_source("fixture.rs", source);
    assert!(found.violations.is_empty(), "{:?}", found.violations);
    assert!(found.logs.is_empty());
}
