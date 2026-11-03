# Code moved out of the build

The sources here translate the upstream core at 2.0.0a3 (`c326b1a`). They are kept
outside `src/`, so neither cargo nor rustfmt reads them, at the paths they had there.
A file moves back into `src/` when its module is ported to the pinned revision
(`export/UPSTREAM`), updated to what that revision says, in the same commit that
deletes it here. When the port is complete only the rows marked *a3-only* remain.

The model base went back into `src/types/`, brought up to the pin: the Pydantic
emulation (`compat.rs` → `types/pydantic.rs`), the model declarations
(`model_meta.rs` → `types/model_meta.rs`), the catalog they read, now generated
from the pin by `export/scripts/gen_model_meta.py` (`model_catalog.rs` →
`types/model_catalog.rs`), and the model macro (`contracts/py_model.rs` →
`types/model.rs`, without the a3 `intern_str_enum!`: at the pin an enumeration
is the facade's Python class). The concrete models below still belong to their
areas and are built on that base.

Removed from here once their bindings were ported: the a3 host bridge and its
awaitable driver (`rt/`), the leaf modules (`bind/leaves/`), the runtime constants
with their provider, budgets and token counting, and `json_utils` (`bind/rc/`,
`types/runtime_constants.rs`).

Owner is the area that ports the file (the same names as the gate fragments in
`export/gate/subsets.d/` and the binding modules in `crates/protocore-py/src/bind/`).

78 files, 53817 lines.

| Owner | Files | Lines |
|---|---:|---:|
| a3-only, not ported | 16 | 6458 |
| context | 3 | 1111 |
| context-manager | 2 | 1136 |
| dispatch | 11 | 6687 |
| hooks | 2 | 255 |
| integration | 9 | 17676 |
| policies | 9 | 2751 |
| providers | 3 | 2796 |
| resume | 3 | 640 |
| stream | 2 | 1320 |
| tools | 3 | 1340 |
| types | 12 | 11275 |
| window | 3 | 372 |

| File (under `src/`) | Owner | Lines | Note |
|---|---|---:|---|
| `contracts/ask_user.rs` | a3-only, not ported | 603 | no a26 module |
| `contracts/attempt_ledger.rs` | types | 724 | binding of protocore/contracts/attempt_ledger.py |
| `contracts/hooks.rs` | types | 59 | binding of protocore/contracts/hooks.py |
| `contracts/lean_tool_surface.rs` | a3-only, not ported | 110 | no a26 module |
| `contracts/llm.rs` | types | 633 | binding of protocore/contracts/llm.py |
| `contracts/memory.rs` | types | 1021 | binding of protocore/contracts/memory.py |
| `contracts/mod.rs` | integration | 54 | module index of the a3 binding; the binding is laid out in rt/compat/types/bind/engine/surface |
| `contracts/references.rs` | a3-only, not ported | 88 | no a26 module |
| `contracts/resilience.rs` | types | 527 | binding of protocore/contracts/resilience.py |
| `contracts/search.rs` | types | 35 | binding of protocore/contracts/search.py |
| `contracts/skills.rs` | types | 533 | binding of protocore/contracts/skills.py |
| `contracts/terminal_answer_validation.rs` | a3-only, not ported | 457 | no a26 module |
| `contracts/tool_action_preconditions.rs` | a3-only, not ported | 576 | no a26 module |
| `contracts/tool_chunking.rs` | types | 45 | binding of protocore/contracts/tool_chunking.py |
| `contracts/tool_registry.rs` | types | 274 | binding of protocore/contracts/tool_registry.py |
| `contracts/tools.rs` | types | 466 | binding of protocore/contracts/tools.py |
| `contracts/types.rs` | types | 5550 | binding of protocore/contracts/types.py |
| `contracts/verification.rs` | a3-only, not ported | 1210 | no a26 module |
| `contracts/workspace.rs` | types | 1408 | binding of protocore/contracts/workspace.py |
| `ingress.rs` | hooks | 56 | binding of protocore.ingress |
| `runtime/adaptive_safety_band.rs` | a3-only, not ported | 486 | no a26 module |
| `runtime/answer_narration.rs` | dispatch | 154 | binding of protocore/runtime/answer_narration.py |
| `runtime/background.rs` | a3-only, not ported | 998 | no a26 module |
| `runtime/candidate_delivery.rs` | dispatch | 124 | binding of protocore/runtime/candidate_delivery.py |
| `runtime/compact_checkpoint.rs` | window | 267 | binding of protocore/runtime/compact_checkpoint.py |
| `runtime/context/compaction.rs` | context | 898 | binding of protocore/runtime/context/compaction.py |
| `runtime/context/manager.rs` | context-manager | 491 | binding of protocore/runtime/context/manager.py |
| `runtime/context/mod.rs` | integration | 22 | module index of the a3 binding; the binding is laid out in rt/compat/types/bind/engine/surface |
| `runtime/context/session_memory.rs` | context-manager | 645 | binding of protocore/runtime/context/session_memory.py |
| `runtime/correctness_bind.rs` | policies | 197 | binding of protocore/runtime/correctness_bind.py |
| `runtime/deadline_clock.rs` | policies | 158 | binding of protocore/runtime/deadline_clock.py |
| `runtime/execution_profile.rs` | policies | 57 | binding of protocore/runtime/execution_profile.py |
| `runtime/finalization_contract.rs` | a3-only, not ported | 72 | no a26 module |
| `runtime/finalization_gate.rs` | a3-only, not ported | 547 | no a26 module |
| `runtime/intent.rs` | dispatch | 290 | binding of protocore/runtime/intent.py |
| `runtime/lanes.rs` | policies | 303 | binding of protocore/runtime/lanes.py |
| `runtime/live_control.rs` | resume | 302 | binding of protocore/runtime/live_control.py |
| `runtime/llm/delta_bridge.rs` | stream | 110 | binding of protocore/runtime/llm/delta_bridge.py |
| `runtime/llm/mod.rs` | integration | 16 | module index of the a3 binding; the binding is laid out in rt/compat/types/bind/engine/surface |
| `runtime/longfile_convergence.rs` | dispatch | 623 | binding of protocore/runtime/longfile_convergence.py |
| `runtime/loop_guard.rs` | policies | 189 | binding of protocore/runtime/loop_guard.py |
| `runtime/loop_strategies.rs` | policies | 1191 | binding of protocore/runtime/loop_strategies.py |
| `runtime/mod.rs` | integration | 118 | module index of the a3 binding; the binding is laid out in rt/compat/types/bind/engine/surface |
| `runtime/path_policy.rs` | a3-only, not ported | 60 | no a26 module |
| `runtime/pending_reads.rs` | dispatch | 410 | binding of protocore/runtime/pending_reads.py |
| `runtime/permission_widen.rs` | dispatch | 196 | binding of protocore/runtime/permission_widen.py |
| `runtime/prompt_caching.rs` | window | 45 | binding of protocore/runtime/prompt_caching.py |
| `runtime/query.rs` | integration | 13847 | binding of protocore/runtime/query.py; `_hook_matchers_could_match_tool` and the Python `re` pattern reader go to dispatch |
| `runtime/query_engine.rs` | integration | 3567 | binding of protocore/runtime/query_engine.py |
| `runtime/read_dedup_cache.rs` | a3-only, not ported | 644 | no a26 module |
| `runtime/resilience.rs` | stream | 1210 | binding of protocore/runtime/resilience.py |
| `runtime/result_eviction.rs` | context | 128 | binding of protocore/runtime/result_eviction.py |
| `runtime/rules_activation.rs` | resume | 248 | binding of protocore/runtime/rules_activation.py |
| `runtime/run_tool_preconditions.rs` | dispatch | 153 | binding of protocore/runtime/run_tool_preconditions.py |
| `runtime/session_tree.rs` | a3-only, not ported | 172 | no a26 module |
| `runtime/skill_index.rs` | resume | 90 | binding of protocore/runtime/skill_index.py |
| `runtime/soft_stop.rs` | dispatch | 306 | binding of protocore/runtime/soft_stop.py |
| `runtime/telemetry.rs` | policies | 174 | binding of protocore/runtime/telemetry.py |
| `runtime/terminal_payload_normalize.rs` | a3-only, not ported | 39 | no a26 module |
| `runtime/tool_dispatch.rs` | dispatch | 3165 | binding of protocore/runtime/tool_dispatch.py |
| `runtime/tool_permission.rs` | dispatch | 896 | binding of protocore/runtime/tool_permission.py |
| `runtime/tool_pool.rs` | a3-only, not ported | 130 | no a26 module |
| `runtime/tool_preconditions.rs` | dispatch | 370 | binding of protocore/runtime/tool_preconditions.py |
| `runtime/tool_registry.rs` | tools | 432 | binding of protocore/runtime/tool_registry.py |
| `runtime/tool_result_split.rs` | window | 60 | binding of protocore/runtime/tool_result_split.py |
| `runtime/tool_retrieval.rs` | tools | 284 | binding of protocore/runtime/tool_retrieval.py |
| `runtime/typed_hooks.rs` | a3-only, not ported | 266 | no a26 module |
| `runtime/usage.rs` | policies | 230 | binding of protocore/runtime/usage.py |
| `runtime/usage_ledger.rs` | policies | 252 | binding of protocore/runtime/usage_ledger.py |
| `runtime/wire_format.rs` | context | 85 | binding of protocore/runtime/wire_format.py |
| `safety/mod.rs` | integration | 16 | module index of the a3 binding; the binding is laid out in rt/compat/types/bind/engine/surface |
| `safety/shell.rs` | hooks | 199 | binding of protocore/safety/shell.py |
| `tests_support/adapters.rs` | providers | 2099 | binding of protocore/tests_support/adapters.py |
| `tests_support/mod.rs` | integration | 20 | module index of the a3 binding; the binding is laid out in rt/compat/types/bind/engine/surface |
| `tests_support/runtime.rs` | providers | 313 | binding of protocore/tests_support/runtime.py |
| `tests_support/tables.rs` | providers | 384 | in-memory adapter tables |
| `tools/memory.rs` | tools | 624 | binding of protocore/tools/memory.py |
| `tools/mod.rs` | integration | 16 | module index of the a3 binding; the binding is laid out in rt/compat/types/bind/engine/surface |
