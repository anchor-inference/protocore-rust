// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Memory-safety caps and protocol-level constants — not runtime-tunable.
//!
//! Behind the pin: this is still the translation of protocore/constants.py at
//! 2.0.0a3 (`c326b1a`), and its tests check that version. The leaves area
//! brings it up to `export/UPSTREAM` (see `legacy-a3/INVENTORY.md`).

/// Single tool-call argument payload cap (bytes).
pub const MAX_TOOL_CALL_ARGUMENT_BYTES: usize = 128 * 1024;

/// Single envelope payload cap (`AgentEnvelope.payload`) in characters.
pub const MAX_ENVELOPE_PAYLOAD_CHARS: usize = 25_000;

/// Single subagent task payload cap in characters.
pub const MAX_DELEGATE_TASK_CHARS: usize = 12_000;

/// Structural cap: ExecutionReport events.
pub const MAX_REPORT_EVENTS: usize = 500;

/// Structural cap: tool-call details on an ExecutionReport.
pub const MAX_TOOL_CALL_DETAILS: usize = 1000;

/// Structural cap: LLM-call details on an ExecutionReport.
pub const MAX_LLM_CALL_DETAILS: usize = 500;

/// Structural cap: warnings on an ExecutionReport.
pub const MAX_WARNINGS: usize = 200;

/// Structural cap: subagent runs on an ExecutionReport.
pub const MAX_SUBAGENT_RUNS: usize = 200;

/// Structural cap: artifacts on an ExecutionReport.
pub const MAX_ARTIFACTS: usize = 500;

/// Defensive JSON parser character cap.
pub const MAX_STRUCTURED_JSON_CHARS: usize = 1_000_000;

/// Nesting-depth ceiling for model-supplied data structures.
pub const MAX_DATA_NESTING_DEPTH: usize = 200;

/// Protocol marker for cross-pod compacted tool-result placeholders.
pub const PROTOCOL_COMPACTED_TOOL_RESULT_V1: &str = "PROTOCOL_COMPACTED_TOOL_RESULT_V1";

/// Default model name used in test fixtures and bench. Not a runtime default.
pub const DEFAULT_MODEL: &str = "qwen3.6-35b-a3b";

/// Protocol version string surfaced in envelopes.
pub const PROTOCOL_VERSION: &str = "2.0.0";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_match_upstream_invariants() {
        assert_eq!(MAX_TOOL_CALL_ARGUMENT_BYTES, 128 * 1024);
        assert_eq!(MAX_ENVELOPE_PAYLOAD_CHARS, 25_000);
        assert_eq!(MAX_DELEGATE_TASK_CHARS, 12_000);
        assert_eq!(MAX_DATA_NESTING_DEPTH, 200);
        assert_eq!(MAX_STRUCTURED_JSON_CHARS, 1_000_000);
        assert_eq!(PROTOCOL_VERSION, "2.0.0");
        assert_eq!(DEFAULT_MODEL, "qwen3.6-35b-a3b");
        assert_eq!(
            PROTOCOL_COMPACTED_TOOL_RESULT_V1,
            "PROTOCOL_COMPACTED_TOOL_RESULT_V1"
        );
    }
}
