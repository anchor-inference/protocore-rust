# Code moved out of the build

The sources here translate the upstream core at 2.0.0a3 (`c326b1a`). They are kept
outside `src/`, so neither cargo nor rustfmt reads them, at the paths they had there.
A file moves back into `src/` when its module is ported to the pinned revision
(`export/UPSTREAM`), updated to what that revision says, in the same commit that
deletes it here. When the port is complete only the rows marked *a3-only* remain.

Left in `src/` from the a3 translation because an a26 module of the same name
exists and nothing in it changed between the two revisions: `runtime/chain_parser.rs`
(leaves), `safety/mod.rs` and `safety/shell.rs` (hooks); `constants.rs`, `events.rs`,
`runtime/loop_state.rs` (leaves) and `json_utils.rs` (rc), which were left behind the
pin at first, are ported to it now.

Removed from here once their modules were ported in `src/`: the core and store
contracts, the turn events, the two budgets, the runtime constants with their
provider and budgets, token counting.

Owner is the area that ports the file (the same names as the gate fragments in
`export/gate/subsets.d/` and the binding modules in `crates/protocore-py/src/bind/`).

61 files, 32953 lines.

| Owner | Files | Lines |
|---|---:|---:|
| a3-only, not ported | 16 | 9808 |
| context | 3 | 2348 |
| context-manager | 3 | 1796 |
| dispatch | 11 | 5391 |
| hooks | 1 | 101 |
| integration | 4 | 5736 |
| policies | 8 | 1636 |
| providers | 2 | 1891 |
| resume | 3 | 699 |
| stream | 3 | 1155 |
| tools | 4 | 1877 |
| window | 3 | 515 |

| File (under `src/`) | Owner | Lines | Note |
|---|---|---:|---|
| `contracts/ask_user.rs` | a3-only, not ported | 351 | no a26 module |
| `contracts/lean_tool_surface.rs` | a3-only, not ported | 267 | no a26 module |
| `contracts/mod.rs` | integration | 40 | a3 module index; the a26 tree has its own |
| `contracts/references.rs` | a3-only, not ported | 200 | no a26 module |
| `contracts/terminal_answer_validation.rs` | a3-only, not ported | 135 | no a26 module |
| `contracts/tool_action_preconditions.rs` | a3-only, not ported | 129 | no a26 module |
| `contracts/verification.rs` | a3-only, not ported | 2785 | no a26 module |
| `ingress.rs` | hooks | 101 | translation of protocore/ingress.py |
| `runtime/adaptive_safety_band.rs` | a3-only, not ported | 409 | no a26 module |
| `runtime/answer_narration.rs` | dispatch | 390 | translation of protocore/runtime/answer_narration.py |
| `runtime/background.rs` | a3-only, not ported | 416 | no a26 module |
| `runtime/candidate_delivery.rs` | dispatch | 176 | translation of protocore/runtime/candidate_delivery.py |
| `runtime/compact_checkpoint.rs` | window | 270 | translation of protocore/runtime/compact_checkpoint.py |
| `runtime/context/compaction.rs` | context | 1811 | translation of protocore/runtime/context/compaction.py |
| `runtime/context/manager.rs` | context-manager | 584 | translation of protocore/runtime/context/manager.py |
| `runtime/context/mod.rs` | context-manager | 22 | a3 module index; the a26 tree has its own |
| `runtime/context/session_memory.rs` | context-manager | 1190 | translation of protocore/runtime/context/session_memory.py |
| `runtime/deadline_clock.rs` | policies | 175 | translation of protocore/runtime/deadline_clock.py |
| `runtime/execution_profile.rs` | policies | 135 | translation of protocore/runtime/execution_profile.py |
| `runtime/finalization_contract.rs` | a3-only, not ported | 308 | no a26 module |
| `runtime/finalization_gate.rs` | a3-only, not ported | 1062 | no a26 module |
| `runtime/intent.rs` | dispatch | 210 | translation of protocore/runtime/intent.py |
| `runtime/lanes.rs` | policies | 149 | translation of protocore/runtime/lanes.py |
| `runtime/live_control.rs` | resume | 196 | translation of protocore/runtime/live_control.py |
| `runtime/llm/delta_bridge.rs` | stream | 374 | translation of protocore/runtime/llm/delta_bridge.py |
| `runtime/llm/mod.rs` | stream | 11 | a3 module index; the a26 tree has its own |
| `runtime/longfile_convergence.rs` | dispatch | 1022 | translation of protocore/runtime/longfile_convergence.py |
| `runtime/loop_guard.rs` | policies | 282 | translation of protocore/runtime/loop_guard.py |
| `runtime/loop_strategies.rs` | policies | 487 | translation of protocore/runtime/loop_strategies.py |
| `runtime/mod.rs` | integration | 57 | a3 module index; the a26 tree has its own |
| `runtime/path_policy.rs` | a3-only, not ported | 420 | no a26 module |
| `runtime/pending_reads.rs` | dispatch | 295 | translation of protocore/runtime/pending_reads.py |
| `runtime/permission_widen.rs` | dispatch | 269 | translation of protocore/runtime/permission_widen.py |
| `runtime/prompt_caching.rs` | window | 138 | translation of protocore/runtime/prompt_caching.py |
| `runtime/query.rs` | integration | 3394 | a26 splits it into runtime/query/ (request: context; stream, recovery, compaction_round: stream; dispatch, terminal, helpers: dispatch; resume, background, skills: resume). The hook `$regex` matcher (`ToolNamePatterns`, `hook_matchers_could_match_tool*`) goes to dispatch |
| `runtime/query_engine.rs` | integration | 2245 | a26 splits it into runtime/query_engine/ (snapshot, resume, live: resume) |
| `runtime/read_dedup_cache.rs` | a3-only, not ported | 285 | no a26 module |
| `runtime/resilience.rs` | stream | 770 | translation of protocore/runtime/resilience.py |
| `runtime/result_eviction.rs` | context | 331 | translation of protocore/runtime/result_eviction.py |
| `runtime/rules_activation.rs` | resume | 367 | translation of protocore/runtime/rules_activation.py |
| `runtime/run_tool_preconditions.rs` | dispatch | 283 | translation of protocore/runtime/run_tool_preconditions.py |
| `runtime/session_tree.rs` | a3-only, not ported | 106 | no a26 module |
| `runtime/skill_index.rs` | resume | 136 | translation of protocore/runtime/skill_index.py |
| `runtime/soft_stop.rs` | dispatch | 182 | translation of protocore/runtime/soft_stop.py |
| `runtime/telemetry.rs` | policies | 124 | translation of protocore/runtime/telemetry.py |
| `runtime/terminal_payload_normalize.rs` | a3-only, not ported | 2592 | includes the HTML entity table written by gen_html_entities.py |
| `runtime/tool_dispatch.rs` | dispatch | 1128 | translation of protocore/runtime/tool_dispatch.py |
| `runtime/tool_permission.rs` | dispatch | 863 | translation of protocore/runtime/tool_permission.py |
| `runtime/tool_pool.rs` | a3-only, not ported | 193 | no a26 module |
| `runtime/tool_preconditions.rs` | dispatch | 573 | translation of protocore/runtime/tool_preconditions.py |
| `runtime/tool_registry.rs` | tools | 399 | translation of protocore/runtime/tool_registry.py |
| `runtime/tool_result_split.rs` | window | 107 | translation of protocore/runtime/tool_result_split.py |
| `runtime/tool_retrieval.rs` | tools | 616 | translation of protocore/runtime/tool_retrieval.py |
| `runtime/typed_hooks.rs` | a3-only, not ported | 150 | no a26 module |
| `runtime/usage.rs` | policies | 169 | translation of protocore/runtime/usage.py |
| `runtime/usage_ledger.rs` | policies | 115 | translation of protocore/runtime/usage_ledger.py |
| `runtime/wire_format.rs` | context | 206 | translation of protocore/runtime/wire_format.py |
| `tests_support/adapters.rs` | providers | 1880 | translation of protocore/tests_support/adapters.py |
| `tests_support/mod.rs` | providers | 11 | a3 module index; the a26 tree has its own |
| `tools/memory.rs` | tools | 855 | translation of protocore/tools/memory.py |
| `tools/mod.rs` | tools | 7 | a3 module index; the a26 tree has its own |
