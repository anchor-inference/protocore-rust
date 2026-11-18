// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every user or assistant message the runtime builds is marked or listed.
//!
//! The property the reference asserts over the text of its `runtime/`
//! package (`test_every_user_or_assistant_message_the_runtime_builds_is_marked_or_listed`),
//! asserted over the text of this crate's `runtime/`: a message the loop
//! writes for itself carries metadata (the marker its origin is derived
//! from), so a host filters the loop's notes on a value instead of a phrase.
//! A construction of a `user` or `assistant` message whose function never
//! writes the message's metadata is a finding, unless it is listed in
//! [`UNMARKED_ON_PURPOSE`] with the reason it carries no marker.
//!
//! A construction is `Message::new(MessageRole::User | Assistant, ..)`,
//! `Message::text_message(..)` of those roles, or a `Message { role: .. }`
//! literal; "marked" is the reference's test read in Rust, where metadata is
//! written after the constructor: the enclosing function inserts into,
//! extends or assigns a `metadata`, or the literal names the field.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

/// Constructions that carry no marker on purpose, by `<file under runtime/>::<fn>`,
/// with the reason. A new unmarked injection site fails the scan until it
/// is marked or listed here.
const UNMARKED_ON_PURPOSE: &[(&str, &str)] = &[
    (
        "context/session_compaction/run.rs::call",
        "a session summariser's own request, never put into history",
    ),
    (
        "context/session_memory.rs::bound_catchup_source",
        "a gap marker inside a summariser's source text",
    ),
    (
        "context/session_memory.rs::summary_message",
        "a cross-run seed, tagged by tag_seeded_reference",
    ),
    (
        "context/session_memory.rs::ledger_message",
        "a cross-run seed, tagged by tag_seeded_reference",
    ),
    (
        "loop_strategies.rs::fetch_plan_fallback",
        "a one-off structured request, never put into history",
    ),
    (
        "loop_strategies.rs::append_plan_turn",
        "the model's own plan, recorded as its turn",
    ),
];

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The runtime's source files this branch tracks (`git ls-files`), or a walk
/// of the directory where there is no index.
fn runtime_sources() -> Vec<PathBuf> {
    let root = crate_root();
    let listed = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z", "--", "src/runtime/*.rs"])
        .output();
    if let Ok(out) = listed
        && out.status.success()
    {
        let names: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|n| !n.is_empty())
            .map(|n| root.join(n))
            .filter(|p| p.is_file())
            .collect();
        if !names.is_empty() {
            return names;
        }
    }
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("readable source directory") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&root.join("src/runtime"), &mut out);
    out
}

/// The code of a file without its tests and with its line comments blanked
/// (lengths kept, so offsets still name lines).
fn code_of(text: &str) -> String {
    let code = text.split("#[cfg(test)]").next().unwrap_or_default();
    let comment = Regex::new(r"//[^\n]*").expect("pattern");
    comment
        .replace_all(code, |m: &regex::Captures<'_>| " ".repeat(m[0].len()))
        .into_owned()
}

/// `(file under runtime/::fn, line)` of every user or assistant message the
/// runtime builds, and whether its function writes metadata.
fn constructions() -> Vec<(String, usize, bool)> {
    let site = Regex::new(
        r"(?s)Message::(?:new|text_message)\(\s*MessageRole::(?:User|Assistant)\b|Message\s*\{[^}]{0,80}?role:\s*MessageRole::(?:User|Assistant)\b",
    )
    .expect("pattern");
    let function = Regex::new(r"\bfn\s+(\w+)").expect("pattern");
    let marks = Regex::new(
        r"\.metadata\s*\.\s*(?:insert|extend|entry)\s*\(|\.metadata\s*=[^=]|\bmetadata\s*:\s*\S",
    )
    .expect("pattern");
    let runtime = crate_root().join("src/runtime");
    let mut found = Vec::new();
    for file in runtime_sources() {
        let shown = file
            .strip_prefix(&runtime)
            .expect("under src/runtime")
            .to_string_lossy()
            .replace('\\', "/");
        let code = code_of(&fs::read_to_string(&file).expect("readable source"));
        let starts: Vec<(usize, String)> = function
            .captures_iter(&code)
            .map(|c| (c.get(0).expect("match").start(), c[1].to_owned()))
            .collect();
        for m in site.find_iter(&code) {
            let enclosing = starts.iter().rposition(|(at, _)| *at <= m.start());
            let (start, name) = enclosing
                .map(|i| (starts[i].0, starts[i].1.clone()))
                .unwrap_or((0, "<module>".to_owned()));
            let end = enclosing
                .and_then(|i| starts.get(i + 1))
                .map_or(code.len(), |(at, _)| *at);
            let marked = marks.is_match(&code[start..end]);
            let line = code[..m.start()].matches('\n').count() + 1;
            found.push((format!("{shown}::{name}"), line, marked));
        }
    }
    found
}

#[test]
fn every_user_or_assistant_message_the_runtime_builds_is_marked_or_listed() {
    let listed: BTreeMap<&str, &str> = UNMARKED_ON_PURPOSE.iter().copied().collect();
    let sites = constructions();
    assert!(
        sites.len() >= 20,
        "the scan found only {} constructions; it is looking at the wrong tree",
        sites.len()
    );
    let unlisted: Vec<String> = sites
        .iter()
        .filter(|(key, _, marked)| !marked && !listed.contains_key(key.as_str()))
        .map(|(key, line, _)| format!("{key} (line {line})"))
        .collect();
    assert!(
        unlisted.is_empty(),
        "unmarked injection sites: {}",
        unlisted.join(", ")
    );
    // A listed site that is gone or marked now leaves the list: a stale
    // entry would excuse the next unmarked construction of that name.
    let unmarked: BTreeSet<&str> = sites
        .iter()
        .filter(|(_, _, marked)| !marked)
        .map(|(key, _, _)| key.as_str())
        .collect();
    let stale: Vec<&str> = listed
        .keys()
        .copied()
        .filter(|key| !unmarked.contains(key))
        .collect();
    assert!(
        stale.is_empty(),
        "listed as unmarked on purpose, but no unmarked construction is there: {stale:?}"
    );
}
