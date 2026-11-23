// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Memory-safety caps and protocol-level constants — not runtime-tunable.
//!
//! Translation of protocore/constants.py @ d17adf3. These values bound
//! memory growth in pathological cases (a ten-megabyte tool argument); they
//! are compile-time invariants, not settings. What an operator tunes lives in
//! `LoopConstants`.

/// Single tool-call argument payload cap, in bytes: 4-8x headroom over the
/// longest legitimate write payloads, well below any provider cap.
pub const MAX_TOOL_CALL_ARGUMENT_BYTES: usize = 128 * 1024;

/// Single envelope payload cap (`AgentEnvelope.payload`), in characters.
pub const MAX_ENVELOPE_PAYLOAD_CHARS: usize = 25_000;

/// Single subagent task payload cap, in characters.
pub const MAX_DELEGATE_TASK_CHARS: usize = 12_000;

/// Structural cap: events on an `ExecutionReport`.
pub const MAX_REPORT_EVENTS: usize = 500;

/// Structural cap: tool-call details on an `ExecutionReport`.
pub const MAX_TOOL_CALL_DETAILS: usize = 1000;

/// Structural cap: LLM-call details on an `ExecutionReport`.
pub const MAX_LLM_CALL_DETAILS: usize = 500;

/// Structural cap: warnings on an `ExecutionReport`.
pub const MAX_WARNINGS: usize = 200;

/// Structural cap: subagent runs on an `ExecutionReport`.
pub const MAX_SUBAGENT_RUNS: usize = 200;

/// Structural cap: artifacts on an `ExecutionReport`.
pub const MAX_ARTIFACTS: usize = 500;

/// Defensive JSON parser character cap.
pub const MAX_STRUCTURED_JSON_CHARS: usize = 1_000_000;

/// Nesting-depth ceiling for model-supplied data structures (tool-call
/// argument JSON, metadata, run-state snapshots). The structural floor where
/// no `LoopConstants` is in scope, and the default of
/// `LoopConstants.max_data_nesting_depth`.
pub const MAX_DATA_NESTING_DEPTH: usize = 200;

/// The largest image a tool may hand back inline, as raw bytes.
pub const MAX_INLINE_TOOL_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// How many images one tool result may carry.
pub const MAX_TOOL_RESULT_IMAGES: usize = 16;

/// Protocol marker for cross-pod compacted tool-result placeholders.
pub const PROTOCOL_COMPACTED_TOOL_RESULT_V1: &str = "PROTOCOL_COMPACTED_TOOL_RESULT_V1";

/// Default model name used in test fixtures and bench. Not a runtime default.
pub const DEFAULT_MODEL: &str = "qwen3.6-35b-a3b";

/// How many per-message token estimates one estimator remembers.
pub const MAX_TOKEN_ESTIMATE_CACHE_ENTRIES: usize = 4096;

/// How many prepared turns one session's seed cache keeps (each holds a
/// turn's full and masked messages).
pub const MAX_SESSION_SEED_CACHE_ENTRIES: usize = 1024;

/// How many distinct tool surfaces one process remembers.
pub const MAX_TOOL_SURFACE_CACHE_ENTRIES: usize = 8;

/// How many (surface, reader) pairs one process remembers having described
/// the tools to.
pub const MAX_TOOL_SURFACE_AUDIENCES: usize = 4096;

/// Protocol version string surfaced in envelopes.
pub const PROTOCOL_VERSION: &str = "2.0.0";

/// An integer constant of the module with its name, for a binding that
/// publishes every one of them.
pub const INTEGER_CONSTANTS: [(&str, usize); 17] = [
    ("MAX_TOOL_CALL_ARGUMENT_BYTES", MAX_TOOL_CALL_ARGUMENT_BYTES),
    ("MAX_ENVELOPE_PAYLOAD_CHARS", MAX_ENVELOPE_PAYLOAD_CHARS),
    ("MAX_DELEGATE_TASK_CHARS", MAX_DELEGATE_TASK_CHARS),
    ("MAX_REPORT_EVENTS", MAX_REPORT_EVENTS),
    ("MAX_TOOL_CALL_DETAILS", MAX_TOOL_CALL_DETAILS),
    ("MAX_LLM_CALL_DETAILS", MAX_LLM_CALL_DETAILS),
    ("MAX_WARNINGS", MAX_WARNINGS),
    ("MAX_SUBAGENT_RUNS", MAX_SUBAGENT_RUNS),
    ("MAX_ARTIFACTS", MAX_ARTIFACTS),
    ("MAX_STRUCTURED_JSON_CHARS", MAX_STRUCTURED_JSON_CHARS),
    ("MAX_DATA_NESTING_DEPTH", MAX_DATA_NESTING_DEPTH),
    ("MAX_INLINE_TOOL_IMAGE_BYTES", MAX_INLINE_TOOL_IMAGE_BYTES),
    ("MAX_TOOL_RESULT_IMAGES", MAX_TOOL_RESULT_IMAGES),
    (
        "MAX_TOKEN_ESTIMATE_CACHE_ENTRIES",
        MAX_TOKEN_ESTIMATE_CACHE_ENTRIES,
    ),
    (
        "MAX_SESSION_SEED_CACHE_ENTRIES",
        MAX_SESSION_SEED_CACHE_ENTRIES,
    ),
    (
        "MAX_TOOL_SURFACE_CACHE_ENTRIES",
        MAX_TOOL_SURFACE_CACHE_ENTRIES,
    ),
    ("MAX_TOOL_SURFACE_AUDIENCES", MAX_TOOL_SURFACE_AUDIENCES),
];

/// The text constants of the module with their names.
pub const TEXT_CONSTANTS: [(&str, &str); 3] = [
    (
        "PROTOCOL_COMPACTED_TOOL_RESULT_V1",
        PROTOCOL_COMPACTED_TOOL_RESULT_V1,
    ),
    ("DEFAULT_MODEL", DEFAULT_MODEL),
    ("PROTOCOL_VERSION", PROTOCOL_VERSION),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_match_the_pin() {
        assert_eq!(MAX_TOOL_CALL_ARGUMENT_BYTES, 131_072);
        assert_eq!(MAX_ENVELOPE_PAYLOAD_CHARS, 25_000);
        assert_eq!(MAX_DELEGATE_TASK_CHARS, 12_000);
        assert_eq!(MAX_REPORT_EVENTS, 500);
        assert_eq!(MAX_TOOL_CALL_DETAILS, 1000);
        assert_eq!(MAX_LLM_CALL_DETAILS, 500);
        assert_eq!(MAX_WARNINGS, 200);
        assert_eq!(MAX_SUBAGENT_RUNS, 200);
        assert_eq!(MAX_ARTIFACTS, 500);
        assert_eq!(MAX_STRUCTURED_JSON_CHARS, 1_000_000);
        assert_eq!(MAX_DATA_NESTING_DEPTH, 200);
        assert_eq!(MAX_INLINE_TOOL_IMAGE_BYTES, 20_971_520);
        assert_eq!(MAX_TOOL_RESULT_IMAGES, 16);
        assert_eq!(MAX_TOKEN_ESTIMATE_CACHE_ENTRIES, 4096);
        assert_eq!(MAX_SESSION_SEED_CACHE_ENTRIES, 1024);
        assert_eq!(MAX_TOOL_SURFACE_CACHE_ENTRIES, 8);
        assert_eq!(MAX_TOOL_SURFACE_AUDIENCES, 4096);
        assert_eq!(PROTOCOL_VERSION, "2.0.0");
        assert_eq!(DEFAULT_MODEL, "qwen3.6-35b-a3b");
        assert_eq!(
            PROTOCOL_COMPACTED_TOOL_RESULT_V1,
            "PROTOCOL_COMPACTED_TOOL_RESULT_V1"
        );
    }

    #[test]
    fn the_tables_name_every_constant_of_the_module_once() {
        let mut names: Vec<&str> = INTEGER_CONSTANTS
            .iter()
            .map(|(n, _)| *n)
            .chain(TEXT_CONSTANTS.iter().map(|(n, _)| *n))
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 20);
    }
}
