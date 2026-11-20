// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/pending_reads.py @ 0e80b0c.
//!
//! Forced read-back of the files a tool result declares. Any tool may set
//! [`PENDING_READS_METADATA_KEY`] on its result to a list of paths meaning
//! "the caller must open these before it relies on this". While one is
//! unread the loop names the host's read tool as the forced `tool_choice`;
//! the moment the last one is read the gate stops forcing.
//!
//! Bounded three ways: a run of `pending_reads_max_forced_attempts`
//! consecutive forced turns that cleared nothing releases the set; a released
//! path is never forced again; the set is capped at `pending_reads_max_paths`.
//!
//! The state the pin keeps on the engine (`_pending_read_paths`,
//! `_pending_reads_satisfied`, `_pending_reads_abandoned`,
//! `_pending_reads_forced_attempts`) is [`PendingReadsState`], the engine's
//! slot of this module. The decisions are functions over that state and the
//! engine's configuration ([`PendingReadsCx`]), so the turn calls them under
//! its own lock and the binding through [`with_state`].

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use crate::contracts::types::{PENDING_READS_METADATA_KEY, ToolCall};
use crate::runtime::query_engine::QueryEngine;
use crate::runtime::tool_arguments::argument_names;

/// Logger of the module.
pub const LOGGER: &str = "protocore.runtime.pending_reads";

/// The engine's read-back state (`query_engine.py:1692-1695`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PendingReadsState {
    /// `_pending_read_paths`: declaration order.
    pub paths: Vec<String>,
    /// `_pending_reads_satisfied`: every path read this run (normalised).
    pub satisfied: BTreeSet<String>,
    /// `_pending_reads_abandoned`: every path the gate gave up on.
    pub abandoned: BTreeSet<String>,
    /// `_pending_reads_forced_attempts`: consecutive forced turns.
    pub forced_attempts: i64,
}

/// What the decisions read of the engine besides the state: `config.run_id`,
/// `config.rc`, `config.tool_roles`.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct PendingReadsCx<'a> {
    /// The run.
    pub run_id: &'a str,
    /// Its constants.
    pub rc: &'a LoopConstants,
    /// What the host's tools do.
    pub roles: &'a ToolRoleMap,
}

/// `string_argument(arguments, slot, roles=...)` over a call's argument map.
pub(crate) fn map_string_argument<'a>(
    arguments: &'a Map<String, Value>,
    slot: ToolArgumentSlot,
    roles: &ToolRoleMap,
) -> Option<&'a str> {
    argument_names(slot, roles).iter().find_map(|name| {
        arguments
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    })
}

/// Python's `str.strip()` (Unicode whitespace and the separators U+001C..U+001F).
pub(crate) fn py_strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// `forced_tool_name(engine)` (`pending_reads.py:72`): the host's one
/// file-reading tool, or `None` (said out loud).
pub fn forced_tool_name(cx: PendingReadsCx<'_>) -> Option<String> {
    let name = cx.roles.sole_name(ToolRole::ReadsPath);
    if name.is_none() {
        tracing::warn!(
            target: LOGGER,
            "DIAG pending_reads.no_read_tool run={}: the read-back gate is enabled but the role map names no single file-reading tool",
            cx.run_id,
        );
    }
    name
}

/// `is_enabled(engine)` (`:90`).
pub fn is_enabled(rc: &LoopConstants) -> bool {
    rc.pending_reads_enabled
}

/// `_normalise(path)` (`:95`): POSIX separators, no `./` prefix, no trailing `/`.
pub fn normalise(path: &str) -> String {
    let mut text = py_strip(path).replace('\\', "/");
    while let Some(rest) = text.strip_prefix("./") {
        text = rest.to_string();
    }
    text.trim_end_matches('/').to_string()
}

/// `_same_file(declared, read)` (`:109`).
pub fn same_file(declared: &str, read: &str) -> bool {
    let left = normalise(declared);
    let right = normalise(read);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left == right {
        return true;
    }
    left.ends_with(&format!("/{right}")) || right.ends_with(&format!("/{left}"))
}

/// `_declared_paths(metadata)` (`:140`): the declared paths, tolerant of
/// any shape.
pub fn declared_paths(metadata: Option<&Map<String, Value>>) -> Vec<String> {
    let Some(metadata) = metadata.filter(|m| !m.is_empty()) else {
        return Vec::new();
    };
    let Some(Value::Array(raw)) = metadata.get(PENDING_READS_METADATA_KEY) else {
        return Vec::new();
    };
    raw.iter()
        .filter_map(Value::as_str)
        .map(py_strip)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

impl PendingReadsState {
    /// The state's keys of `QueryEngine.snapshot()` (`query_engine.py:3307-3310`):
    /// the paths in order, the sets sorted.
    pub fn snapshot_fields(&self) -> Vec<(&'static str, Value)> {
        vec![
            ("pending_read_paths", Value::from(self.paths.clone())),
            (
                "pending_reads_satisfied",
                Value::from(self.satisfied.iter().cloned().collect::<Vec<_>>()),
            ),
            (
                "pending_reads_abandoned",
                Value::from(self.abandoned.iter().cloned().collect::<Vec<_>>()),
            ),
            (
                "pending_reads_forced_attempts",
                Value::from(self.forced_attempts),
            ),
        ]
    }

    /// Whether `path` was read back already.
    pub fn already_read(&self, path: &str) -> bool {
        self.satisfied.iter().any(|seen| same_file(path, seen))
    }

    /// Whether the read-back of `path` was given up.
    pub fn abandoned_path(&self, path: &str) -> bool {
        self.abandoned.iter().any(|gone| same_file(path, gone))
    }

    /// Whether the run used up its read-back attempts.
    pub fn attempts_exhausted(&self, rc: &LoopConstants) -> bool {
        self.forced_attempts >= rc.pending_reads_max_forced_attempts
    }

    fn joined(&self) -> String {
        self.paths.join(", ")
    }

    /// `observe_tool_result(engine, tool_call, metadata, *, is_error)` (`:157`).
    pub fn observe_tool_result(
        &mut self,
        cx: PendingReadsCx<'_>,
        tool_call: &ToolCall,
        metadata: Option<&Map<String, Value>>,
        is_error: bool,
    ) {
        if !is_enabled(cx.rc) {
            return;
        }
        if cx
            .roles
            .has_role(Some(&tool_call.name), ToolRole::ReadsPath)
            && !is_error
        {
            let read_path =
                map_string_argument(&tool_call.arguments, ToolArgumentSlot::Path, cx.roles);
            if let Some(read_path) = read_path {
                self.record_read(read_path);
            }
        }
        if is_error {
            return;
        }
        let declared = declared_paths(metadata);
        if !declared.is_empty() {
            self.record_declarations(cx, &declared);
        }
    }

    /// `_record_read` (`:206`).
    pub fn record_read(&mut self, read_path: &str) {
        self.satisfied.insert(normalise(read_path));
        let before = self.paths.len();
        self.paths.retain(|pending| !same_file(pending, read_path));
        if self.paths.len() != before {
            self.forced_attempts = 0;
        }
    }

    /// `_record_declarations` (`:223`).
    pub fn record_declarations(&mut self, cx: PendingReadsCx<'_>, declared: &[String]) {
        let cap = cx.rc.pending_reads_max_paths;
        for path in declared {
            if i64::try_from(self.paths.len()).unwrap_or(i64::MAX) >= cap {
                tracing::warn!(
                    target: LOGGER,
                    "DIAG pending_reads.cap_reached run={} cap={} dropped={}",
                    cx.run_id,
                    cap,
                    path,
                );
                return;
            }
            if self.already_read(path) || self.abandoned_path(path) {
                continue;
            }
            if self.paths.iter().any(|existing| same_file(existing, path)) {
                continue;
            }
            self.paths.push(path.clone());
        }
    }

    /// `peek_forced_tool(engine)` (`:241`): the tool to force on this stream.
    pub fn peek_forced_tool(&self, cx: PendingReadsCx<'_>) -> Option<String> {
        if !is_enabled(cx.rc) || self.paths.is_empty() || self.attempts_exhausted(cx.rc) {
            return None;
        }
        forced_tool_name(cx)
    }

    /// `charge_forced_attempt(engine)` (`:274`).
    pub fn charge_forced_attempt(&mut self, cx: PendingReadsCx<'_>) {
        self.forced_attempts += 1;
        tracing::warn!(
            target: LOGGER,
            "DIAG pending_reads.forced run={} attempt={}/{} pending={} paths={}",
            cx.run_id,
            self.forced_attempts,
            cx.rc.pending_reads_max_forced_attempts,
            self.paths.len(),
            self.joined(),
        );
    }

    /// `note_not_forced(engine, *, reason)` (`:303`): purely diagnostic.
    pub fn note_not_forced(&self, cx: PendingReadsCx<'_>, reason: &str) {
        if !is_enabled(cx.rc) {
            return;
        }
        tracing::warn!(
            target: LOGGER,
            "DIAG pending_reads.not_forced run={} reason={} attempt={}/{} pending={} paths={}",
            cx.run_id,
            reason,
            self.forced_attempts,
            cx.rc.pending_reads_max_forced_attempts,
            self.paths.len(),
            self.joined(),
        );
    }

    /// `release_exhausted(engine)` (`:332`): the abandoned paths, or none.
    pub fn release_exhausted(&mut self, cx: PendingReadsCx<'_>) -> Vec<String> {
        if !is_enabled(cx.rc) {
            return Vec::new();
        }
        if self.paths.is_empty() || !self.attempts_exhausted(cx.rc) {
            return Vec::new();
        }
        let abandoned = std::mem::take(&mut self.paths);
        self.abandoned
            .extend(abandoned.iter().map(|path| normalise(path)));
        self.forced_attempts = 0;
        tracing::warn!(
            target: LOGGER,
            "DIAG pending_reads.release_exhausted run={} attempts={} abandoned={}",
            cx.run_id,
            cx.rc.pending_reads_max_forced_attempts,
            abandoned.join(", "),
        );
        abandoned
    }
}

/// Run `f` on the engine's read-back state with its configuration, for code
/// that holds no state lock of the engine (the binding).
///
/// `f` works on a copy taken out of the engine's slot, which is stored back
/// after it returns: the slot's lock is not held while `f` runs, so the
/// records `f` logs reach `logging` at once (a record written under a
/// native lock waits for the thread's next record).
pub fn with_state<R>(
    engine: &QueryEngine,
    f: impl FnOnce(&mut PendingReadsState, PendingReadsCx<'_>) -> R,
) -> R {
    let config = engine.config();
    let cx = PendingReadsCx {
        run_id: &config.run_id,
        rc: &config.rc,
        roles: &config.tool_roles,
    };
    let mut state = engine
        .slots()
        .with_unwitnessed(|state: &mut PendingReadsState| state.clone());
    let before = state.clone();
    let result = f(&mut state, cx);
    if state != before {
        engine
            .slots()
            .with_unwitnessed(|slot: &mut PendingReadsState| *slot = state);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roles() -> ToolRoleMap {
        ToolRoleMap::declare(
            [
                ("Read".to_owned(), vec![ToolRole::ReadsPath]),
                ("Agent".to_owned(), vec![ToolRole::DelegatesWork]),
            ],
            Vec::<(ToolArgumentSlot, Vec<String>)>::new(),
        )
    }

    fn rc() -> LoopConstants {
        LoopConstants {
            pending_reads_enabled: true,
            ..LoopConstants::default()
        }
    }

    fn call(name: &str, args: Value) -> ToolCall {
        serde_json::from_value(json!({"id": "c", "name": name, "arguments": args})).unwrap()
    }

    fn declare(paths: Value) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert(PENDING_READS_METADATA_KEY.into(), paths);
        m
    }

    #[test]
    fn engage_release_and_exhaust() {
        let (rc, roles) = (rc(), roles());
        let cx = PendingReadsCx {
            run_id: "r",
            rc: &rc,
            roles: &roles,
        };
        let mut s = PendingReadsState::default();
        let read_tool = roles.sole_name(ToolRole::ReadsPath).unwrap();
        s.observe_tool_result(
            cx,
            &call("Agent", json!({})),
            Some(&declare(json!(["reports/a.md", " ", 3, "reports/b.md"]))),
            false,
        );
        assert_eq!(s.paths, vec!["reports/a.md", "reports/b.md"]);
        assert_eq!(s.peek_forced_tool(cx), Some(read_tool.clone()));
        s.observe_tool_result(
            cx,
            &call(&read_tool, json!({"file_path": "/workspace/reports/a.md"})),
            None,
            false,
        );
        assert_eq!(s.paths, vec!["reports/b.md"]);
        for _ in 0..rc.pending_reads_max_forced_attempts {
            s.charge_forced_attempt(cx);
        }
        assert_eq!(s.peek_forced_tool(cx), None);
        assert_eq!(s.release_exhausted(cx), vec!["reports/b.md"]);
        assert!(s.paths.is_empty());
        // An abandoned path never engages again.
        s.observe_tool_result(
            cx,
            &call("Agent", json!({})),
            Some(&declare(json!(["./reports/b.md"]))),
            false,
        );
        assert!(s.paths.is_empty());
    }

    #[test]
    fn the_snapshot_keeps_order_and_sorts_the_sets() {
        let s = PendingReadsState {
            paths: vec!["b.md".into(), "a.md".into()],
            satisfied: ["z".to_string(), "c".to_string()].into_iter().collect(),
            abandoned: BTreeSet::new(),
            forced_attempts: 2,
        };
        assert_eq!(
            Value::Object(
                s.snapshot_fields()
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect()
            ),
            json!({
                "pending_read_paths": ["b.md", "a.md"],
                "pending_reads_satisfied": ["c", "z"],
                "pending_reads_abandoned": [],
                "pending_reads_forced_attempts": 2,
            })
        );
    }

    #[test]
    fn same_file_needs_a_component_boundary() {
        assert!(same_file("reports/audit.md", "/workspace/reports/audit.md"));
        assert!(!same_file("a/audit.md", "b/audit.md"));
        assert!(!same_file("audit.md", "xaudit.md"));
        assert!(same_file(".\\a\\b.md", "a/b.md/"));
        assert!(!same_file("", ""));
    }

    #[test]
    fn errors_never_engage() {
        let (rc, roles) = (rc(), roles());
        let cx = PendingReadsCx {
            run_id: "r",
            rc: &rc,
            roles: &roles,
        };
        let mut s = PendingReadsState::default();
        s.observe_tool_result(
            cx,
            &call("Agent", json!({})),
            Some(&declare(json!(["x.md"]))),
            true,
        );
        assert!(s.paths.is_empty());
    }
}
