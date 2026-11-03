# Native port: area `context`

Compaction, request building, wire format.

Written by this area only (`export/owners.d/context.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Translated in `crates/protocore`, each checked against the pin by a golden file:

| Module | Rust | Golden |
|---|---|---|
| `runtime/wire_format.py` | `runtime/wire_format.rs` (base64 tails decoded as the non-strict decoder does) | `wire_format.jsonl` |
| `runtime/result_eviction.py` | `runtime/result_eviction.rs` | `context_core.jsonl` (`eviction`, `apply_line_cap`) |
| `runtime/tool_image_retention.py` | `runtime/tool_image_retention.rs` | `request_budget.jsonl` (`evicted_image_tokens`), `ctx_outbound.rs` |
| `runtime/context/carrier.py` | `runtime/context/carrier.rs` | `context_core.jsonl` (`carrier`, `carrier_header`, `summary_budget`) |
| `runtime/context/ledger.py` | `runtime/context/ledger.rs` | `context_core.jsonl` (`identifiers`, `ledger`) |
| `compaction.py` estimation | `runtime/context/compaction/estimate.rs` | `request_budget.jsonl` |
| `compaction.py` tier 1 | `runtime/context/compaction.rs` | none yet (no binding) |
| `runtime/request_budget.py` | `runtime/request_budget.rs`, over `tool_surface` | `request_budget.jsonl` |
| `query.py:1693` `build_llm_request` | `runtime/query/request.rs` | `ctx_outbound.rs` |

Not translated yet: tier 2 (summarising), tier 2b (fold), the floor and the
unit grouping of `compaction.py` (lines 1143-3108). Nothing is bound to Python:
the facade still binds stand-ins for every name of the area's modules, because
the Python objects of `Message`, the blocks, `CompactionSourceRef`,
`LoopConstants`, `ToolRoleMap` and `LLMRequest` belong to the types area.

## The hot path

- A request is built from the engine's `HistorySnapshot` without copying a
  message: `LLMRequest.messages` holds the history's `Arc<Message>`s.
- `OutboundPipeline` (`runtime/query/request.rs`) runs every per-message view
  pass (eviction, image retention, and the window's passes as they land) in one
  walk. A pass decides once over the whole history (`ViewStage::plan`), reports
  per message whether and how it would rewrite (`decision`, no render, no copy),
  and only then rewrites, each pass seeing the previous one's message as a
  `Cow`. A message no pass rewrites is the history's own `Arc`.
- `ViewCache` keeps the previous view's rewrites keyed by the source message and
  the passes' decisions, so a result evicted on one request is not rendered
  and copied again on the next. It holds exactly one view's rewrites. It must be
  cleared when the template provider changes.
- Token estimates (`TokenEstimator`), request digests (`message_digest`) and the
  path arguments of tool calls (`pins_invalidated_by_writes`) are memoised per
  message allocation under a weak reference: an address seen again is the same
  immutable message, and a memo never keeps a history alive.
- What is still O(n) per request: the eviction plan (the tool-name map and the
  pin invalidation pass) and the estimate sum. These are about 0.8 µs per message.

Measured with `cargo test --release -p protocore --test ctx_outbound -- --ignored --nocapture`.

## Native exceptions

`export/gate/native_exceptions.d/context.toml`:
`test_eviction_walks_the_transcript_for_names_once_per_pass` patches
`result_eviction.tool_names_by_call_id` to count walks. The crate counts them
itself with `tool_name_walks()`, and `tests/ctx_tool_name_walks.rs` asserts one
walk per pass. Its tier-1 twin, `test_tier1_walks_the_transcript_for_names_once_per_pass`,
gets the same substitute once tier 1 has a binding.

## Files

Every file this area owns matches a pattern of `export/owners.d/context.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/context.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/context.toml`, `export/gate/log_messages.d/context.toml`,
`export/gate/gate.d/context.toml` (its checks: the three golden files asked of the pin again)
and `export/facade/native.d/context.toml` (the names the extension builds for its modules).
The golden generators are `export/gate/golden_cases/{context_core,request_budget,wire_format}.py`,
with their shared helpers in `_context_golden.py`.
