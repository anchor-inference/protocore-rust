// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The property the reference asserts over the text of `_dispatch_tool`,
//! asserted over the text of this crate: a serial delegation's tree slot
//! is released and taken again only in the dispatch of one tool call
//! (`dispatch_tool_in_step`, the reference's `_dispatch_tool`), and the
//! fan-out's own wait (`delegation_batch_in_step`, the reference's gather
//! in `_stream_one_assistant_message`) is the only other place. The old
//! per-call-site serial wrapper does not come back.

use std::fs;
use std::path::{Path, PathBuf};

fn src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("readable source directory") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The name of the `fn` whose body holds line `at` (the nearest `fn`
/// declaration above it at column zero).
fn enclosing_fn(lines: &[&str], at: usize) -> String {
    for line in lines[..=at].iter().rev() {
        let trimmed = line.trim_start();
        if trimmed.len() != line.len() {
            continue;
        }
        let rest = trimmed
            .trim_start_matches("pub(crate) ")
            .trim_start_matches("pub(super) ")
            .trim_start_matches("pub ")
            .trim_start_matches("async ");
        if let Some(after) = rest.strip_prefix("fn ") {
            return after
                .split(|c: char| c == '(' || c == '<')
                .next()
                .unwrap_or_default()
                .to_owned();
        }
    }
    String::new()
}

/// Every call of `needle` outside comments and outside the budget module
/// that defines the permit, as `(file, enclosing fn)`.
fn call_sites(needle: &str) -> Vec<(String, String)> {
    let mut files = Vec::new();
    rust_files(&src(), &mut files);
    let mut sites = Vec::new();
    for file in files {
        let name = file
            .strip_prefix(src())
            .expect("under src")
            .to_string_lossy()
            .replace('\\', "/");
        if name == "runtime/subagent_budget.rs" {
            continue;
        }
        let text = fs::read_to_string(&file).expect("readable source");
        let lines: Vec<&str> = text.lines().collect();
        for (at, line) in lines.iter().enumerate() {
            let code = line.split("//").next().unwrap_or_default();
            if code.contains(needle) {
                sites.push((name.clone(), enclosing_fn(&lines, at)));
            }
        }
    }
    sites.sort();
    sites.dedup();
    sites
}

#[test]
fn the_delegation_slot_is_released_and_taken_again_only_where_the_reference_does() {
    let allowed = [
        ("runtime/query/dispatch/serial.rs", "dispatch_tool_in_step"),
        (
            "runtime/query/dispatch/fanout.rs",
            "delegation_batch_in_step",
        ),
    ];
    let releases = call_sites(".release_while_waiting()");
    assert!(
        releases
            .iter()
            .any(|(f, n)| (f.as_str(), n.as_str()) == allowed[0]),
        "the serial dispatch releases the slot around the join: {releases:?}"
    );
    for (file, function) in &releases {
        assert!(
            allowed.contains(&(file.as_str(), function.as_str())),
            "the tree slot is released in {file}::{function}, outside the dispatch: {releases:?}"
        );
    }
    // The slot is taken again by `reacquire_permit` (the cancellable
    // `await permit.reacquire()`); in the serial dispatch a refusal of the
    // delegation hands it back through `refuse_delegation`, which only the
    // dispatch calls.
    let reacquires = call_sites("reacquire_permit(");
    let reacquire_allowed = [
        allowed[0],
        allowed[1],
        ("runtime/query/dispatch/serial.rs", "refuse_delegation"),
        ("runtime/query/dispatch/delegation.rs", "reacquire_permit"),
    ];
    assert!(
        reacquires
            .iter()
            .any(|(f, n)| (f.as_str(), n.as_str()) == allowed[0]),
        "the serial dispatch takes the slot again: {reacquires:?}"
    );
    for (file, function) in &reacquires {
        assert!(
            reacquire_allowed.contains(&(file.as_str(), function.as_str())),
            "the tree slot is taken again in {file}::{function}, outside the dispatch: {reacquires:?}"
        );
    }
    let direct = call_sites(".reacquire()");
    assert_eq!(
        direct,
        vec![(
            "runtime/query/dispatch/delegation.rs".to_owned(),
            "reacquire_permit".to_owned()
        )],
        "a permit is reacquired only through reacquire_permit"
    );
    let refusals = call_sites("refuse_delegation(");
    for (file, function) in &refusals {
        assert!(
            (file.as_str(), function.as_str()) == allowed[0]
                || (file.as_str(), function.as_str())
                    == ("runtime/query/dispatch/serial.rs", "refuse_delegation"),
            "refuse_delegation is reached from {file}::{function}: {refusals:?}"
        );
    }
    // The removed per-call-site serial wrapper stays removed.
    assert!(
        call_sites("serial_tree_permit").is_empty(),
        "the per-call-site serial wrapper came back"
    );
}
