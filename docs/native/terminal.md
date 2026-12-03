# Terminal area

How a turn ends: the terminal finalize gate, the forced terminal call, the
soft stop, long-file convergence, delegated-answer narration, candidate
delivery and pending reads (`runtime/query/terminal.rs` and the runtime
modules listed in `export/owners.d/terminal.toml`).

## What is built

| Module | Crate | Binding |
|---|---|---|
| `runtime/answer_narration.py` | `runtime::answer_narration` — the measure in characters; the reference's pattern text (`*_PATTERN`) compiled under `regex` with `(?i)`; the look-behind split by hand | `NarrationSpan` (native frozen dataclass, `found`), `leading_narration_span`, `_is_state`, `_is_intent`, the eleven patterns as `re.Pattern` of the reference's own text and flags |
| `runtime/candidate_delivery.py` | `runtime::candidate_delivery::CandidateDeliveryGate` | the frozen dataclass by hand (its `__post_init__` check), `_HELD_CANDIDATE_EVENT_TYPES` (lazy, of the leaves area's `EventType`) |
| `runtime/forced_terminal.py` | `runtime::forced_terminal` over `PerTurnState` (`_terminal_call_forced*`, which `_reset_per_turn_state` puts back) | every name; `is_armed` / `request_mode` read a foreign object's attributes as the pin does |
| `runtime/pending_reads.py` | `runtime::pending_reads::PendingReadsState`, the engine's slot | every name |
| `runtime/soft_stop.py` | `runtime::soft_stop::SoftStopState`, the engine's slot; `_run_cause` is `EngineState::run_cause` | every name |
| `runtime/longfile_convergence.py` | `runtime::longfile_convergence::LongfileState`, the engine's slot; the stall clock stays `EngineState` (`turns_since_last_byte_adding_mutation`, `longfile_turn_added_bytes`) | every name; `_SafeFormatDict` is a `dict` subclass made with `type()` |
| `runtime/query.py` (end of a turn) | `runtime::query::terminal`: the seams of the skeleton | — |

The predicates of a run's end that walk this run's messages -
`_run_did_non_terminal_work`, `_has_visible_assistant_prose_after_work`,
`_history_has_terminal_tool_result`, `soft_stop._has_notice` and the count
`leave` takes out - read a fact kept with the history (`RunActivity` in
`runtime/query/terminal.rs`, `Notices` in `runtime/soft_stop.rs`;
`ports::history::HistoryFact`): a round takes the messages it appended, not
the history. The state is an index - the last position of each tool's
blocks, of a refusal, the assistant's prose by length, the successful
terminal results - which a predicate reads for the terminal tool and the
floor it is asked with; a result taken before its call is named when it is
asked, as the map built over the whole run names it. The passes stay as
`*_by_pass`, and `tests/terminal_run_activity.rs` holds the kept answers to
them on random histories, after anything done to the list.

Engine attributes (`crate::engine::slot_attrs`, `bind/terminal/slots.rs`):
`_terminal_call_forced`, `_terminal_call_forced_attempts`,
`_terminal_call_forced_mode`, `_soft_stop_cause`, `_soft_stop_stage`,
`_run_cause`, `_pending_read_paths`, `_pending_reads_satisfied`,
`_pending_reads_abandoned`, `_pending_reads_forced_attempts`, the twelve
`_longfile_*` of the state, `_longfile_roles_warned`,
`_longfile_force_next_tool`, `_longfile_turn_added_bytes`,
`_turns_since_last_byte_adding_mutation`.

Seams of the turn (`runtime/query/terminal.rs`): `forcing_this_request`,
`maybe_inject_pre_terminal_self_verify` (`:8038`),
`forcing_terminal_call`, `drop_calls_a_forced_turn_does_not_admit`
(`query.py:9724-9750`), `finalise_or_verify_first` (`:1078`, `:8038`),
`soft_stop_leave`, `soft_stop_finalize`, `enter_soft_stop` (`:346`),
`soft_stop_turn_budget` (`:383`), `complete_run_on_preserved_answer`
(`:8522`), `has_visible_assistant_prose_after_work` (`:8422`).

Golden: `export/gate/golden_cases/terminal.py` records 534 answers of the
pin (narration on whole texts and on every fifth prefix of a stream, path
matching, declared paths, the continue message's `format_map`, the finalize
floor, the wind-down notice, outcome and narrowed policy);
`crates/protocore/tests/terminal_golden.rs` replays them; the gate runs
`--check` (`export/gate/gate.d/terminal.toml`).

A consultation the host drives (a native policy's `apply(turn)`, the
policies of `_CORE_TURN_POLICIES` among them) writes into the host's
`TurnContext` as it goes, as the pin's policies do: before each event
reaches the consumer the binding writes the flags in place and the outcome -
in place while it is the same outcome, as a new `TurnPolicyOutcome` assigned
to `turn.outcome` where the crate assigns one; the crate reports the state
before each event (`terminal::apply_*_reporting`,
`TurnPolicyRegistry::apply_observed`). Its events are the policy's as the
pin's generator yields them: the run's projection (the outcome stamped on
the terminal `message_stop`) belongs to the run, not to a consultation.
A consumer that closes the generator keeps what was written before the
event it had (`test_terminal_consultation_writes.py`).

## Boundary

- The module functions that take an `engine` take the native engine; any
  other object is a `TypeError` (the pin would read its attributes).
- The binding's module calls work on a copy of the slot taken out and
  stored back (`pending_reads::with_state`, `longfile_convergence::with_state`):
  no native lock is held while they log, so a record reaches `logging` at
  once. Inside the turn the same functions run on the state under the
  turn's own lock (`*_in` of `forced_terminal`, the `LongfileState` /
  `PendingReadsState` methods).

## Where it stops

- The self-verify turn (`finalise_or_verify_first`) calls
  `QueryEngineConfig::pre_terminal_self_verify_call`
  (`query::terminal::SelfVerifyTrigger`), which the engine-surface binding
  makes of the host's trigger with the engine object. Until it does, a
  config with `pre_terminal_self_verify_enabled` and a trigger raises
  `Unbuilt` at the terminal result. Latch and counter:
  `query::terminal::SelfVerifyState` (`_pre_terminal_self_verify_used`,
  `_self_verify_extra_turns_used`; the counter is shared with the
  pre-dispatch verify of the dispatch area).
- The turn's voluntary completion (`query/mod.rs`, integration) does not yet
  call `soft_stop_finalize` nor name `stop_reason="soft_stop"` under a
  wind-down (`_emit_voluntary_completion`, `query.py:1038`).
- `legacy-a3/src/runtime/{answer_narration,candidate_delivery,soft_stop}.rs`
  are ported; `export/scripts/check_legacy.py` asks for their deletion,
  which is the integration area's (the legacy tree).
- The snapshot's restore of these slots is the resume area's
  (`query_engine/snapshot.rs` writes the defaults).
- Most of the subset's nodes drive a whole turn; on the wheel they stop at
  `UnbuiltError` of other areas (the tool surface with registered tools,
  `QueryEngine.snapshot`, `begin_evidence_collection`, `total_usage`,
  `runtime.query` private functions).

## Known differences

- `report_refusals` reads the host's object of the run state before it
  reads the counter (`pull_from_host`), because a counter the host set on its
  `run_state` is on the host's object and the crate's handle does not have it
  yet; the pin reads the attribute. The read is as telemetry as the report:
  an error of it (not a cancellation) is logged and not raised, and the
  refusals stay owed - `_refused_calls_unreported` is spent only once the
  read went through - so the next report carries them
  (`terminal_refused_call_tally.rs`).
- The wording of the refusal of a tool the breaker disabled
  (`tool_disabled_refusal_text`, `..._no_count`) is read once by the caller of
  the gate (`DisabledWording`: the dispatcher's constants, or the texts the
  binding read off `ctx.run_state.rc`) and handed to it, where the pin's gate
  reads `ctx.run_state.rc` when it refuses. The text is the same, and a context
  without a run state, or a state without constants, gets the defaults on both
  sides. `override_text(rc, name)` of the wheel answers the pin's way: `rc`
  is duck-typed, a blank text is the default, a name the constants do not
  declare is a `KeyError` (`test_terminal_refusal_tally.py`).
- `_end_message_with_results` of the wheel (`bind/query_a/end_message.py`) is
  a Python async generator over the names of `protocore.runtime.query`; the
  turn never runs it - it runs `query::end_message_with_results`, the same
  steps natively - and `_MessageEnd` is the native class both take. The Python
  one is there because the facade publishes every name the pin declares and
  the pin's is an async generator function (`inspect.isasyncgenfunction`
  holds, `aclose` reaches the policy it is in): a host that calls the name
  gets the pin's shape.

- `continue message`: the crate renders `str.format_map` itself — fields,
  `{{`/`}}`, `!s`/`!r`, `[[fill]align][width][,|_]`; any other form of the
  mini-language (attribute or index access, a precision, a type) is a
  `ValueError` naming the field rather than a different text.
- `_longfile_force_next_tool` set to a non-string reads back as `None`
  (the crate keeps only that it is not a name); `take_force_next_tool`
  leaves the attribute absent where the pin leaves it `None`.
- `_parse_byte_result` on a payload integer beyond `i64` treats it as no
  bytes.
- The live sets are sets to `isinstance` and answer every operation and
  method of a `set`; `type(x)` is the extension's class, not `set`
  (accepted deviation 12 of [`../native.md`](../native.md)).
