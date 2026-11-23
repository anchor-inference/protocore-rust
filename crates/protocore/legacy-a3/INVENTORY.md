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
provider and budgets, token counting; then the ingress parse (hooks), the history
window's compact checkpoint, prompt caching and tool-result split (window), result
eviction, the wire format and compaction (context), the tool registry and tool
retrieval (tools), with the a3 module indexes of `tools/` and `tests_support/`.
The memory tools (`tools/memory.rs`) and the in-memory test adapters
(`tests_support/adapters.rs`) were removed with them and are back: `src/` has the
memory tools' inputs and checks but not their results (`remember_result_content`,
`recall_line`, `blocked_write_content`, the scope resolution), and of the adapters
only the provider, blob store, event stream and hook manager; the search index,
skill store, agent dispatch, session, run and todo stores are still here.

A file leaves only when its translation is in, judged item by item by
`export/scripts/check_legacy.py`: every public top-level item of the a3 file is
defined by name in the crate's `src/`, or the table of removed items below
accounts for it - by the item of `src/` that replaced it (the first backticked
name, which must exist) or by why the pin has none. The check reads the files
deleted since `1a2d645` from git and fails on one whose items are not all in.

Owner is the area that ports the file (the same names as the gate fragments in
`export/gate/subsets.d/` and the binding modules in `crates/protocore-py/src/bind/`).

48 files, 28661 lines.

| Owner | Files | Lines |
|---|---:|---:|
| a3-only, not ported | 16 | 9808 |
| context-manager | 3 | 1796 |
| dispatch | 11 | 5391 |
| integration | 4 | 5734 |
| policies | 6 | 1343 |
| providers | 1 | 1880 |
| resume | 3 | 699 |
| stream | 3 | 1155 |
| tools | 1 | 855 |

| File (under `src/`) | Owner | Lines | Note |
|---|---|---:|---|
| `contracts/ask_user.rs` | a3-only, not ported | 351 | no a26 module |
| `contracts/lean_tool_surface.rs` | a3-only, not ported | 267 | no a26 module |
| `contracts/mod.rs` | integration | 40 | a3 module index; the a26 tree has its own |
| `contracts/references.rs` | a3-only, not ported | 200 | no a26 module |
| `contracts/terminal_answer_validation.rs` | a3-only, not ported | 135 | no a26 module |
| `contracts/tool_action_preconditions.rs` | a3-only, not ported | 129 | no a26 module |
| `contracts/verification.rs` | a3-only, not ported | 2785 | no a26 module |
| `runtime/adaptive_safety_band.rs` | a3-only, not ported | 409 | no a26 module |
| `runtime/background.rs` | a3-only, not ported | 416 | no a26 module |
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
| `runtime/mod.rs` | integration | 55 | a3 module index; the a26 tree has its own |
| `runtime/path_policy.rs` | a3-only, not ported | 420 | no a26 module |
| `runtime/pending_reads.rs` | dispatch | 295 | translation of protocore/runtime/pending_reads.py |
| `runtime/permission_widen.rs` | dispatch | 269 | translation of protocore/runtime/permission_widen.py |
| `runtime/query.rs` | integration | 3394 | a26 splits it into runtime/query/ (request: context; stream, recovery, compaction_round: stream; dispatch, terminal, helpers: dispatch; resume, background, skills: resume). The hook `$regex` matcher (`ToolNamePatterns`, `hook_matchers_could_match_tool*`) goes to dispatch |
| `runtime/query_engine.rs` | integration | 2245 | a26 splits it into runtime/query_engine/ (snapshot, resume, live: resume) |
| `runtime/read_dedup_cache.rs` | a3-only, not ported | 285 | no a26 module |
| `runtime/resilience.rs` | stream | 770 | translation of protocore/runtime/resilience.py |
| `runtime/run_tool_preconditions.rs` | dispatch | 283 | translation of protocore/runtime/run_tool_preconditions.py |
| `runtime/session_tree.rs` | a3-only, not ported | 106 | no a26 module |
| `runtime/skill_index.rs` | resume | 136 | translation of protocore/runtime/skill_index.py |
| `runtime/terminal_payload_normalize.rs` | a3-only, not ported | 2592 | includes the HTML entity table written by gen_html_entities.py |
| `runtime/tool_dispatch.rs` | dispatch | 1128 | translation of protocore/runtime/tool_dispatch.py |
| `runtime/tool_permission.rs` | dispatch | 863 | translation of protocore/runtime/tool_permission.py |
| `runtime/tool_pool.rs` | a3-only, not ported | 193 | no a26 module |
| `runtime/tool_preconditions.rs` | dispatch | 573 | translation of protocore/runtime/tool_preconditions.py |
| `runtime/typed_hooks.rs` | a3-only, not ported | 150 | no a26 module |
| `runtime/usage_ledger.rs` | policies | 115 | translation of protocore/runtime/usage_ledger.py |
| `tests_support/adapters.rs` | providers | 1880 | translation of protocore/tests_support/adapters.py; `InMemoryLLMProvider`, `InMemoryBlobStore`, `InMemoryEventStream` and `InMemoryHookManager` are ported to `src/tests_support/adapters/` |
| `tools/memory.rs` | tools | 855 | translation of protocore/tools/memory.py; the inputs and their checks are ported to `src/tools/memory.rs` |

## Removed items

Public items of the a3 files removed from here that `src/` does not define under
the same name.

| File (under `src/`) | Items | Replaced by, or why there is none |
|---|---|---|
| `runtime/compact_checkpoint.rs` | `DEFAULT_TRACKED_TOOL_NAMES` | `tracked_tool_names`: at the pin the names come from the runtime constants and the tool roles |
| `runtime/context/compaction.rs` | `CompactionExhaustedError` | `CompactionError`: its `Exhausted` variant |
| `runtime/context/compaction.rs` | `SkipReason`, `_tool_name_by_call_id`, `build_summary_schema` | not at the pin: its `compaction.py` has none of them |
| `runtime/context/session_memory.rs` | `FILE_WRITE_TOOLS`, `CONTENT_ARG_KEYS`, `_arg_by_keys` | `string_argument`: the pin reads a write's path and content by the argument slot of the tool's role, not by a list of tool names and keys |
| `runtime/context/session_memory.rs` | `_message_tokens`, `estimate_messages_tokens` | `estimate_message_tokens`: the pin sizes session memory with the one shared estimate |
| `runtime/context/session_memory.rs` | `ArtifactLedger`, `CONTENT_SNAPSHOT_MAX_CHARS`, `END_OF_SUMMARY_MARKER`, `FoldResult`, `SERIALIZE_TOOL_ARGS_MAX_CHARS`, `SERIALIZE_TOOL_RESULT_MAX_CHARS`, `SUMMARY_SYSTEM`, `SessionMemory`, `_cap_running_summary`, `_is_file_write_tool`, `_parse_args`, `_serialize_message`, `_serialize_turns`, `_summary_message`, `_tag_seeded`, `_tag_seeded_reference`, `_tail_by_budget`, `bound_catchup_source`, `build_seed`, `build_summary_user_message`, `extract_artifacts`, `fold_run`, `render_ledger`, `running_summary_needed`, `summary_fold_threshold_tokens` | not translated: session memory is library code a host calls between runs, which the turn never reaches, and the facade keeps the pin's own `session_memory.py` (`pin_python_modules` of the context-manager area) |
| `runtime/result_eviction.rs` | `EVICTABLE_TOOLS` | `evictable_tool_names`: at the pin the names come from the runtime constants and the tool roles |
| `runtime/tool_registry.rs` | `ToolView` | not at the pin: its `tool_registry.py` has no view type |
| `runtime/tool_result_split.rs` | `split_result`, `llm_content_only` | `project_result_content`: the pin's `tool_result_split.py` projects the content by a plan (`split_plan`) |
| `runtime/tool_retrieval.rs` | `BM25_B`, `BM25_K1`, `DEFAULT_MAX_QUERY_TERMS`, `FALLBACK_MIN_PREFIX_LEN`, `FALLBACK_MIN_TOKEN_LEN`, `STOPWORDS_EN`, `STOPWORDS_RU`, `ToolRetrievalCandidate`, `WORD_RE`, `bm25_score`, `build_candidate`, `compute_avgdl`, `compute_idf`, `reduce_query`, `retrieve_tools`, `tokenize`, `tokens_match` | `ToolIndex`: the pin's `tool_retrieval.py` replaced the a3 BM25 functions with the analysed catalogue, the lexicon and the tool index |
| `runtime/wire_format.rs` | `PlaceholderFieldError` | `WireFormatError` |
| `runtime/wire_format.rs` | `VARIANT_RERUN`, `VARIANT_SNAPSHOT` | `CompactionVariant` |
| `runtime/wire_format.rs` | `parse_pattern` | `parse_compacted_placeholder` |
