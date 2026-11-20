# Native port: area `integration`

The integrator: shared files (workspace manifests, every mod.rs that is not an area's package, lib.rs, #[pymodule]), the turn's Rust skeleton (runtime/query, runtime/query_engine), the source map, the legacy tree.

Written by this area only (`export/owners.d/integration.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `crates/protocore/src` has one module per upstream module the crate
  translates (`export/SOURCE_MAP.toml`), plus `ports` and `exec`. Most are
  empty: a doc line naming their source. `constants`, `json_utils`, `events`,
  `runtime::chain_parser`, `runtime::loop_state` and `safety` carry the
  previous translation (2.0.0a3). `constants`, `events`, `runtime::loop_state`
  and `json_utils` are behind the pin, and their `cargo test` cases check the
  a3 behaviour; `chain_parser` and `safety` did not change upstream
  (`crates/protocore/legacy-a3/INVENTORY.md` names the owner of each).
- The rest of the previous translation, the turn included, is in
  `crates/*/legacy-a3/src/`, outside the build; `legacy-a3/INVENTORY.md`
  names the area that ports each file.
- `crates/protocore` depends on neither `pyo3` nor `reqwest` (`cargo tree -p protocore`).

### The history is read after a look

`EngineState.history` is a `LiveHistory` (`runtime/query_engine/state.rs`):
`push` and `set` write it, `len` counts it, and a message is read only
through `read(&fresh)` with a `HistoryFresh`, which nothing but
`QueryEngine::fresh()` makes. `fresh()` runs the look the host set with
`QueryEngine::look_before_history` - the binding puts the messages Python
changed in place into the list there
([`engine-surface.md`](engine-surface.md), "A message changed in place") -
and is called before the engine's lock is taken, never under it.
`QueryEngine::history()` does both. A new read of `s.history` inside a
`with_state` closure therefore has to take a `fresh` first, or it does not
compile, and the proof is not `Send`, so a turn cannot keep one across an
await. `held_for_look()` (hidden from the documented surface) is for the
look itself.

## Files

Every file this area owns matches a pattern of `export/owners.d/integration.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/integration.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/integration.toml`, `export/gate/log_messages.d/integration.toml`,
`export/gate/gate.d/integration.toml` (its checks) and `export/facade/native.d/integration.toml` (the
names the extension builds for its modules).

## Unsafe code, dependencies, fuzzing

* **Unsafe code.** The workspace denies `unsafe_op_in_unsafe_fn` and clippy's
  `undocumented_unsafe_blocks` and `missing_safety_doc`
  (`[workspace.lints]`): every unsafe block carries a `// SAFETY:` comment with
  the invariant it rests on, every unsafe function a `# Safety` section.
  `protocore-openai` forbids unsafe code; `protocore` denies it, with one
  allowed call (`clock_gettime`, `exec::clock`). In the binding, the calls into
  the interpreter PyO3 has no safe form of are behind safe functions of
  `rt::pyobj` (`generic_setattr`, `refcnt`) and `rt::depth` (`Level`).
* **Panics.** `panic = "unwind"` in every profile. A turn's future, and the
  work it leaves running, run under `catch_unwind` (`rt/drive.rs`): a panic
  ends that turn with `PanicException` and nothing else
  (`crates/protocore-py/tests/test_rt_panic.py`); a `#[pyfunction]` or a
  method panics into `PanicException` through PyO3. `PanicException` is made
  a subclass of `RuntimeError` when the module loads (`rt/panic.rs`), so a
  host's `except Exception` catches it, and the panic hook adds
  ` (panicked at file:line:col)` to its text; the wake-up relay thread
  catches a job's panic. No `extern "C"` function is written by hand.
* **Dependencies.** `deny.toml` (the gate's; the CI job `lint` runs
  `cargo deny --locked check`). `stacker` (with `psm`) is the one dependency
  this hardening added; its licenses are in `THIRD_PARTY_LICENSES`.
* **Fuzzing.** `fuzz/` is a cargo-fuzz workspace of its own, outside the
  main build: `json_stream` (every `json_utils` parser, whole and in chunks,
  repair and the literal reader), `template_render` (bundled templates and
  filter bodies over a context from the input), `snapshot_resume`
  (`migrate_snapshot` and a resume of a fresh engine from a patched real
  snapshot) and `sse_stream` (a provider's body through lines, SSE, JSON
  chunks and the stream assembler). `cargo +nightly fuzz run -O <target>`
  from `fuzz/`; a crash found is fixed with its input as a test of the area.

## Seams of the turn

`runtime/query/mod.rs` carries the orchestration of `query.py` step by step:
`drive_run` (`QueryEngine.run` after admission, `driving_turn`), `query_raw`
(`_query_raw`, `:2336`), `drive_turn` (`_drive_turn`, `:2368-2750`) and
`stream_one_assistant_message` (`_stream_one_assistant_message`,
`:3559-4879`): the iteration loop with its policy seams, the inner stream
loop with its in-place recoveries, the history append, the tool round, the
finish. Every branch of another area is a call of a seam in that area's
file, named as the reference function. A seam whose reference is a no-op for
the run in front of it answers so; otherwise it raises `TurnError::Unbuilt`
(a stub for the gate). Seam signatures change only additively.

| seam | area | `query.py` |
|---|---|---|
| `stream::drive_one_stream`, `StreamAttemptResult`, `AttemptEnd` | stream | `_drive_one_stream` 4952-5770, `_StreamAttemptResult` 4882 |
| `stream::split_answer_text_blocks` | stream | 3512 |
| `stream::strip_stream_repeat` | stream | 1254 (not yet offered at `stream_settled`) |
| `recovery::persist_partial_attempt_to_history` | stream | 3315, called 3806 and as `record_partial_attempt` |
| `recovery::rebuild_context_for_recovery` | stream | 6434, every `rebuild_context` |
| `recovery::output_cap_policy` | stream | `OutputCapRecoveryPolicy` of the core set, 13813 |
| `recovery::{advance_provider_chain, handle_context_window_exceeded, policy_fallback_event, policy_transient_retry_event, transient_retry_permitted, await_transient_retry_backoff, draw_transient_retry, charge_empty_round, append_thinking_continue_prompt, policy_continue_prompt_event, step_reasoning_after_cut, append_reasoning_cut_nudge, policy_reasoning_cut_event}` | stream | primitives of `_CORE_TURN_POLICIES` 13710 (3271, 5956, 566, 633, 8550, 8563, 618, 513, 388, 492, 405, 425, 439) |
| `compaction_round::manual_compact_checkpoint` | stream | 2478-2519 |
| `compaction_round::calibrate_near_compaction_trigger` | stream | 5885, called 2528 and 4834 |
| `compaction_round::run_compaction` | stream | 2856, called 2533 |
| `dispatch::dispatch_tool_calls`, `DispatchRound` | dispatch | inline tool round 4151-4797 |
| `dispatch::interrupt_parked_event` | dispatch | 11018, called 4805 |
| `dispatch::replay_recorded_tool_outcomes` | dispatch | 11349, called 2382 and 2452 |
| `dispatch::settle_interrupted_tool_intents` | dispatch | 11197, called 2454 |
| `dispatch::discard_answered_tool_outcomes` | dispatch | 11433, called 2457 and 3598 |
| `helpers::synthesize_missing_tool_results` | dispatch | 13199, every terminal |
| `terminal::forcing_this_request`, `terminal::forcing_terminal_call` | terminal | `_forced_terminal.request_mode`, 3800, 3841 |
| `terminal::drop_calls_a_forced_turn_does_not_admit` | terminal | 9738 |
| `terminal::finalise_or_verify_first` | terminal | 1078 (for the tool round) |
| `terminal::soft_stop_leave`, `soft_stop_finalize` | terminal | `query_engine.py` 2140-2151, 1047 |
| `terminal::{enter_soft_stop, soft_stop_turn_budget, complete_run_on_preserved_answer, has_visible_assistant_prose_after_work}` | terminal | 346, 383, 8522, 8422 |
| `resume::{resume, resume_interrupts, answer_pending, resume_approved_tool}`, `ResumeArgs` | resume | 2067, 12616, 12761, 12815 |
| `resume::restore_queued_items`, `RestoredQueue` | resume | `live_control.py` 182, called 2388 and 2718 |
| `resume::{reload_live_control, persist_live_control}` | resume | 1585, 1593 |
| `resume::{inject_steer_into_history, inject_follow_up_into_history}` | resume | 1635, 1644 |
| `resume::restored_model_change_event` | resume | 2434-2439 |
| `background::background_wake_events` | resume | 1548 / 1477, called 3599 and 4859 |
| `skills::{populate_discovered_rules, run_catalogue_blocks, rule_bodies_for_prompt, load_triggered_skill_bodies}` | resume | 1387, 13277, 2609-2618, 13451 |

The loop's own pieces stay here: `cancel_checkpoint` (1097),
`complete_via_terminal_tool` (1115), `turn_budget_after` (985), the
`consult` of a coordinate (`_turn_at` + `policies.apply`, 933),
`emit_llm_terminal` (6300), `hook_denied_stop` (2293), `RoundContext` (the
context bundle: the view of `request::llm_history`, the context area's
`_llm_history` 1159, and `build_context`; the first build of a turn emits
`TOOL_RESULT_EVICTED` with the evicted ids, 2637). When the host replaced
`build_context` on the engine's manager (`EngineHost::host_build_context`,
settled when the turn opens), `RoundContext::built` hands the view, the tool
surface and the skill index block to `EngineHost::host_build_context_call`
and the round is the bundle it returned, estimated over its own messages.
`EngineState::reset_recovery_state` resets the fields the native state has;
an area adding a recovery latch resets it there.

## The core set of turn policies

The pin builds its set once (`_CORE_TURN_POLICIES`, `query.py:13714-13895`,
in the order of `TURN_POLICY_ORDER`) from 13 policies, each handed the loop
primitives it borrows. The native turn assembles twelve of them in
`skeleton_core_policies` (`runtime/query/mod.rs`) unless the host installs a
set of its own (`EngineSeams::core_policies`).

`policies::PIN_CORE_SET` is the pin's set as the crate holds it - name, the
line of `query.py` the constructor stands on, coordinates - and
`export/gate/golden/core_policy_set.jsonl` is the same set recorded on the
pinned package by `export/gate/golden_cases/core_policy_set.py` (`--check`).
`policies::NOT_BUILT` lists every policy of the pin the native set does not
build, with a test of whether the pin's policy would act at a coordinate.
`consult` asks it first at every coordinate: where an unbuilt policy of the
pin would act and no policy of that name is installed, the consultation is
`Unbuilt`, not "carry on". `tests/integration_core_policy_set.rs` fails when
the pin's set and the crate's copy differ, when a policy of the pin is
neither built nor in `NOT_BUILT`, or when a built policy answers at other
coordinates than the pin's.

| name in `TURN_POLICY_ORDER` | policy of the pin | native | notes |
|---|---|---|---|
| `longfile_convergence` | `LongFileConvergencePolicy` | yes |  |
| `run_ceilings` | `RunCeilingsPolicy` | yes |  |
| `empty_model_turn` | `EmptyModelTurnPolicy` | yes |  |
| `truncated_tool_call_recovery` | `TruncatedToolCallRecoveryPolicy` | yes |  |
| `output_cap_recovery` | `OutputCapRecoveryPolicy` | yes | the salvage primitives are `query::terminal::truncation_salvage`; landing a salvaged partial (`_salvage_truncated_write_to_disk`) and the dispatch/park callbacks are dispatch's and refuse loudly |
| `terminal_nudge` | `TerminalNudgePolicy` | yes | over `query::terminal::terminal_nudge_policy` (the 14 primitives of `ForcedTerminalCall`); `NOT_BUILT` is empty |
| `answer_floor` | `AnswerFloorPolicy` | yes | latches `finalize_prose_gate_used`, `pointer_answer_repair_attempts`, `pointer_answer_repair_released` live in the engine state and the snapshot |
| `empty_completion_guard` | `EmptyCompletionGuardPolicy` | yes |  |
| `terminal_tool_finish` | `TerminalToolFinishPolicy` | yes | pairs the abandoned calls, seals the run `COMPLETED` |
| `per_iteration_compaction` | `PerIterationCompactionPolicy` | yes | over `compaction_round::run_compaction_into` |
| `stream_loop_guard` | `StreamLoopGuardPolicy` | yes | with the guard off it counts identical calls (`identical_tool_counts`, `loop_guard_nudge_count`, both in the snapshot); `drive_one_stream` still refuses `loop_guard_enabled` loudly, so the repeated-tail probe is never reached |
| `provider_failure` | `ProviderFailurePolicy` | yes |  |
| `cancellation` | `CancellationPolicy` | yes |  |

A turn error that crosses a policy (a `PolicyStop`, a turn-state method, a
seam callable) goes through the one conversion `From<TurnError> for
PortError` / `PolicyStop` (`query_engine/mod.rs`), which carries the original
and reads it back: a close stays a close, a cancellation a cancellation, an
illegal transition `InvalidStateTransitionError`; only `TurnError::Unbuilt`
is `UnbuiltError`.

## The engine's own pieces

- **Context manager.** `QueryEngine::context_manager()` is the run's
  `ContextManager`, built in `QueryEngine::new` as `QueryEngine.__init__`
  builds it (`query_engine.py:1838-1849`): the config's rc, the blob store,
  the summariser (`compaction_provider`, else the run's provider), the
  prompt provider (the config's, else the bundled one) and the tool roles,
  then the `discovered_tools` seed cut to the cap. A calibration updates its
  rc (`update_rc`, `:4462`); a re-arm evicts what is over the cap (`:2684`);
  `set_context_manager` is a host's replacement.
  With `compaction_providers` the summariser is a `SummariserLadder` over
  them, falling back to the run's provider as the drive's ports have it, its
  per-call deadline on the engine's timer (`EngineTimer`, which follows
  `set_timer`).
- **Provider swap.** `replace_llm` swaps the engine's port and config, then
  tells the host (`EngineHost::provider_replaced`), whose own `engine.llm` /
  `engine.config` objects follow (`query.py:3306-3307`). The hook runs on
  the drive's thread with no lock held.
- **Reasoning effort and settle.** `_classify_reasoning_effort` and
  `_maybe_run_settled_event` run through the policies area's
  `effort_classifier` / `run_settled` over `EffortHost` / `SettledHost`,
  implemented for `QueryEngine` in `query/mod.rs`. The state carries
  `live_reasoning_effort`, `classified_reasoning_effort`,
  `reasoning_effort_classified`, `run_settled_emitted` and the tool-call
  ledger (`record_tool_call`, `:2421`); `effective_reasoning_effort` reads
  live, then classified, then the config (the recovery override of the
  reference is never set natively). The snapshot writes and a resume reads
  them as the reference does (`query_engine.py:4125-4167`).
- **Usage of a failed attempt.** `_policy_commit_usage` does nothing while
  `usage_ledger_enabled` is off, as `commit_usage` does; with it on the turn
  raises `Unbuilt` (the native engine keeps no usage rows yet).

- **Tool surface.** Each message's context carries the definitions
  `tool_deferral::build_tool_surface` gives (`RoundContext.tools`); the
  request sends them and the advertisement names them. The forced-tool slot
  (a precondition, a forced terminal call, a convergence hint, a read-back)
  is refused over a surface with tools until the stream area builds it.
- **Loop strategy.** `run_mode="deep"` runs `DeepStrategy.prepare_turn`
  (`query/strategy.rs`): the plan call under the shared idle watchdog, its
  usage the run's; a recorded planning turn rebuilds the context. Refused:
  the outbound pairing repair over a history with tool calls, a manifest
  sink.
- **A prepared turn.** `QueryEngine::drive_prepared` is `_query`
  (`query.py:2249`): the per-turn reset at the call, then `_query_raw`
  without admission, snapshots or a bound drive.
- **Deferral state.** `EngineState.deferral` (`DeferralState`) holds what
  `tool_deferral` keeps on the engine across a re-arm; the constructor seeds
  the rules mark, the seeded tool names and the pending seed groups.

Still refused by the skeleton: a run catalogue block in the system prompt.
