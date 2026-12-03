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
| `compaction.py` tier 1 | `runtime/context/compaction.rs` | `context_core.jsonl` (`tiers`), `ctx_tier1_name_walks.rs` |
| `compaction.py` units, operator turns, span rendering (`:1134-1615`) | `compaction/units.rs` | `context_core.jsonl` (`tiers`, `clip_middle`) |
| `compaction.py` summariser exchange (`:1420-1860`) | `compaction/summariser.rs` | `context_core.jsonl` (`tiers`), `ctx_compaction.rs` |
| `compaction.py` tier 2 (`:1862-2361`) | `compaction/tier2.rs` | `context_core.jsonl` (`tiers`), `ctx_compaction.rs` |
| `compaction.py` tier 2b, the fold (`:2364-2744`) | `compaction/fold.rs` | `context_core.jsonl` (`tiers`), `ctx_compaction.rs` |
| `compaction.py` floor, ledger placement, event payload (`:2747-3081`) | `compaction/floor.rs` | `context_core.jsonl` (`tiers`, `floor`) |
| `runtime/request_budget.py` | `runtime/request_budget.rs`, over `tool_surface` | `request_budget.jsonl` |
| `query.py:1693` `build_llm_request` | `runtime/query/request.rs` | `ctx_outbound.rs` |
| `query.py:1159` `_llm_history` | `runtime/query/request.rs` (`llm_history`) | `llm_history.jsonl`, `ctx_llm_history.rs` |

The tiers' golden cases (`kind` `tiers`, `floor`, `clip_middle`) are recorded
on the pin with a scripted summariser (its reply is a function of the request:
markers in the span choose a transport error, a context-window refusal, a
timeout, an empty, JSON, truncated, unheaded or verbose reply) and a
content-addressed blob store (a tenant `down` refuses writes); each case runs
tier 1, tier 2, a forced retry, the fold, the floor, the ledger's placement and
the event payload in sequence over one seeded session, and
`tests/ctx_golden_tiers.rs` replays them over the same scripts as ports,
comparing every history, result, state, request and stored blob.

Ports: the summariser is `CompactionModel.llm` (`LlmProvider::complete_text`),
its deadline `exec::timeout::timeout_task` on the loop's timer (a ladder's
`deadline_for` replaces the per-call seconds), a batch is a fail-fast
`gather` over `Detach` (the first raise ends the pass with nothing committed,
as `asyncio.gather` does), a cancelled drive cancels the batch. The originals
go through `CompactionStore.blob_store`.

Bound to Python (`export/facade/native.d/context.toml`): `Carrier`
and the carrier's functions; the ledger's identifier and line readers and
ranks; the placeholder frame (`render_/parse_/is_compacted_placeholder`);
result eviction (`tool_names_by_call_id`, `tool_name_for_result`,
`pins_invalidated_by_writes`, `is_pinned_result`, `evict_history_for_llm`,
`apply_line_cap`, `evictable_tool_names`); tool image retention;
`TokenEstimator` and the module estimates; `render_span_for_summary`,
`summariser_input_cap`, `_strip_injection_patterns`,
`_message_text_for_estimation`; `near_limit`, `worst_case_ratio`. A model
crosses through its JSON dump (`model_dump(mode="json")` in,
`model_validate` out, `bind/context/models.rs`), because the types area's
classes keep their crate value private; a message the crate hands back
unchanged is the caller's own object. `TokenEstimator` is the crate's
estimator: a native `Message` is read as its own allocation (no dump), keyed
by its address and held by a weak reference, so no estimate keeps a message
alive; every operation is O(1).

The tiers (`run_tier1_truncation`, `run_tier2_summarisation`,
`run_tier3_fold`, `run_floor`) are native coroutines over the bridge's
trampoline (`bind/context/tiers.rs`, `rt::host_awaitable`): the host's
summariser, blob store, template provider and `record_request` reach the
tier through the compat adapters (`compat::detect`), in the awaiting task;
the history list is rewritten in place, `CompactionState` and `Ledger` are
written back when the tier returns. The result classes are the pin's
dataclasses (`dataclass_python`). A tier that raises leaves the ledger as it
was; the reference keeps what earlier batches absorbed.

`engine.compaction_state` is the engine's own state: its
`summarised_turn_ids`, `blob_refs_created` and `failed_anchor_keys` are live
views that answer as the pin's `set`, `list` and `dict` (`isinstance`, every
method and operator, copies and pickles as the builtin); `type(x)` is the
view's class, so `json.dumps` of one is refused (deviation 15 in
[`../native.md`](../native.md); `test_ctx_compaction_state_views.py`).

What still waits: `LLMRequest`, `LLMResponse` and `BlobMetadata` have no
Python class yet (types area), so a summariser call of the host fails with
`UnbuiltError` and the tier counts it as a transport failure; and a native
coroutine of the bridge counts in `drives_total` without `drives_native`,
so the gate reads every tier call as a turn that was not native.

## The request view after a tool round

`request::llm_history(engine, cx, history)` is `_llm_history` (`query.py:1159-1227`) line by
line: `evict_history_for_llm` (pinned results from the engine state's
`pinned_tool_result_ids`), `apply_checkpoint` over the state's `compact_checkpoint`,
`trim_stale_results` when `tool_result_stale_trim_enabled` (the sticky set is the state's
`trimmed_tool_result_ids`, read and replaced on every build, seeded from the config and carried
by the snapshot), `retain_recent_tool_images` when `tool_result_image_keep` is set, and the
split's `project_result_content` per result when `tool_result_split_enabled`. Templates render
through `engine.prompt_text` (the config's provider, else the bundled one). It returns the view
and the evicted call ids; `RoundContext::built` (`query/mod.rs`) takes the view as the round's
history and the evicted ids for `TOOL_RESULT_EVICTED`.

`request::repair_outbound_tool_pairing` is `_repair_outbound_tool_pairing` (`query.py:13036`), the
wire's pairing repair that `drive_one_stream` runs on every request after the system message
(`query.py:5017`): each kept call is followed at once by a new tool message with its first real
result or an `is_error` placeholder (`tool_result_pairing_repair`), results elsewhere are dropped,
duplicate call ids keep their first occurrence. The golden records it after every step
(`repaired`), and a case of its own covers orphans on both sides, a result out of position,
duplicates and two results in one message; the tool messages it builds are stamped now, so
their `created_at` is not compared.

The passes run one after another as in the pin, each sharing the messages it does not rewrite;
`OutboundPipeline` is not used here, because the trim plans over the evicted texts and the
checkpoint changes which messages there are, so the passes cannot be planned over the history
alone. A result the split keeps whole is decided by `split_plan` on its length and not copied.

The golden (`export/gate/golden_cases/llm_history.py` → `export/gate/golden/llm_history.jsonl`,
`--check`) records the pin's `_llm_history` over 18 cases (defaults, every pass alone, the
sticky trim across two requests, a trim seeded by the config, pinned results, eviction by names
and by roles, a checkpoint, the passes together, the session's next run); `tests/ctx_llm_history.rs`
compares every message's JSON text, the evicted ids and the trim set after each step. The
checkpoint's summary message is stamped when it is built; its `created_at` is not compared.

## The hot path

- A request is built from the engine's `HistorySnapshot` without copying a
  message: `LLMRequest.messages` holds the history's `Arc<Message>`s.
- `_llm_history` does not rebuild the list either: `evicted_history` is the
  history itself when no result is evicted (the same messages in the same
  order when some are), and the passes read it leaf by leaf (`iter_shared`).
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
- `MAX_TOKEN_ESTIMATE_CACHE_ENTRIES` bounds the estimator's entries as in the
  reference (`len()`), and past the bound the reference re-walks every message
  of a pass. Beside the bounded entries the estimator keeps the estimate of
  every message still alive (weakly; dead records are swept once they
  outnumber the live ones), so an unchanged message is walked once while it
  lives at any history length. An estimator bounded to zero remembers nothing.
- `estimate_history_tokens_both` sizes a history once for both the calibrated
  and the uncalibrated sum; with `estimate_request_prompt_tokens_from` and
  `fit_request_to_prompt_tokens` a request build walks its history once.
- `pins_invalidated_by_writes` adds a path's results to the invalidated set
  once: a later write of the same path adds only the results after them.
- What is still O(n) per request: the eviction plan (the tool-name map and the
  pin invalidation pass) and the estimate sum. These are about 0.8 µs per message.

Measured with `cargo test --release -p protocore --test ctx_outbound -- --ignored --nocapture`.

The estimate memo holds `MAX_TOKEN_ESTIMATE_CACHE_ENTRIES` (4096, the pin's
value) messages. Past that a warm estimate of the whole history misses on
every message it evicted (least recently used first: a walk from the oldest message evicts each entry just before it is needed again), so a warm build
at 5k messages costs ~17 ms and at 8k ~33 ms, against ~2.6 ms at 3k; the
tiers' planning (`tier2_has_work`) pays the same.

## Seeds first, and the ledger of earlier runs

A routine pass takes the turns a session seed carried in before the run's own
results (`compaction_seeded_turns_first_enabled`, `compaction_seed_min_keep_turns`).
The selectors are `compaction/units.rs` (`seed_protected_indices`,
`seeded_answer_indices`, `is_seeded_turn_start`, `is_operator_words`,
`seeds_eligible`, `expected_summary_tokens`); tier 2 (`tier2.rs`) orders its jobs
seeded first, never batches a seeded and an own span together and sizes a batch by
what a summary is expected to free; the fold (`fold.rs`) tries seeded spans first
and the run's own only when every seeded one failed, and leaves the ledger alone
whatever its seed tag; the floor (`floor.rs`) removes seeded units first and keeps
the newest answers as they were said. The manager's pass (`manager.rs::run_pass`)
measures the target with the seeded turns counted as fixed, aims a margin under the
trigger where they alone hold the fixed part at it, and takes the prompt the turn
measured (`PassRequest::measured_prompt_tokens`, the engine's `prompt_tokens_now()`)
into the fixed part; a reactive pass takes none of this.

The ledger (`ledger.rs`) keeps an earlier run's words, identifiers, files,
failures and plan apart from this run's (`OperatorQuote::seeded`, `seeded_dropped`,
`files_seeded`, `errors_seeded`, `plan_at`, `earlier_open`, `own_content`), reads the
seed's own masks through `wire_format.rs::parse_seed_mask` (only in a seeded output
the seed marked, `SESSION_SEED_MASK_METADATA_KEY`), and a ledger read only from
seeded messages is tagged as seeded when it is put back. The state's JSON is the
pin's, key for key. The containers of `Ledger` (`operator`, `files`, `identifiers`,
`errors`, `open_items`, `earlier_open`) read off a binding object are views whose
changes are written back, as the pin's fields are the containers themselves.
`session_seed.py` and `session_memory.py` stay the pin's Python.

Goldens: `context_core.jsonl` (`seeds_first`, `seeded_ledger`) and
`wire_format.jsonl` (`mask_render`, `mask_parse`), replayed by
`ctx_golden_tiers.rs` and `golden_wire_format.rs`;
`test_ctx_seeds_first.py` compares whole passes with the pin.

The calls of one summariser batch go out together whatever each unit's reads cost: a
unit whose original is read back from the blob store is ready turns of the host's loop
after one that is not, and a call that went out and was answered before the others were
ready would make one batch several rounds of calls (the pin's tasks do not suspend
before the call, so its batch is one round). Every unit of a batch waits at a meeting
(`summariser.rs::Rendezvous`) after it has built and recorded its request, until each
unit has done the same or has left without a call; tier 2 and the fold both use it.
`ctx_batch_rounds.rs` counts rounds with a store that yields on every call, and
`test_ctx_seeds_first.py` runs the pin's own node with a summariser that waits for real.

A ledger a host or a seed persisted with a value `int()` or `float()` refuses
(`"operator_dropped": "many"`, a list where a count is) is refused with the
error the pin raises (`ValueError` / `TypeError`, its text), from
`Ledger.from_dict`, `ledger_from_history` and the pass that reads the
history's ledgers; assigning such a value to a field of a `Ledger` of the
wheel raises at the assignment, where the pin's dataclass stores it and
raises at the next read. Counts a host put at the end of `i64` saturate where
the pin's integers have no end (`ctx_ledger_values.rs`).

## The seeded-turn re-mask

A session seed carries its newest earlier turns uncut and tags every message
of them with the form the next seed carries it in
(`SESSION_SEED_MASKED_FORM_METADATA_KEY`). `compaction/remask.rs` is the pin's
`_masked_form`, `is_seeded_full`, `remask_surplus_tokens` and
`remask_seeded_turns`; tier 1 re-masks first (`run_tier1_named`), its gate
(`tier1_has_work`) answers yes for any tagged message, and the manager's pass
takes the tag's surplus out of the fixed part, re-masks before tier 1 and moves
the protected tail up by the messages the re-mask removed
(`manager.rs::run_pass`).

Cost for a history without the tag: one look at each message's metadata where
the pin looks (an empty map answers at once), only inside a compaction pass
and its gate, never on a round that does not compact. The turn's
`inline_host_calls` do not change.

A masked form `Message` refuses is raised as the pin raises it: the binding's
functions, tier 1, the host manager's pass and a pass inside a native turn
raise the facade model's own `ValidationError` for the same document (the
crate's error carries it, `MaskedFormError::of`; a native turn turns it into
the exception in `engine/turn.rs::failure`). The messages the re-mask
replaced before the one that does not validate stay replaced in the caller's
list, as the pin's in-place loop leaves them: tier 1 and the host manager's
pass write the history back before they raise.

## A replaced `tool_names_by_call_id`

The pin's eviction and tier 1 look `tool_names_by_call_id` up in their module when they
run (`result_eviction.py:273`, `compaction.py:1024`). The binding does the same
(`replaced_tool_names` in `bind/context.rs`): when `protocore.runtime.result_eviction` (for
`evict_history_for_llm`) or `protocore.runtime.context.compaction` (for tier 1) holds another
object than the extension's own, it calls that object once with the host's history list and
hands the map to the crate (`EvictionPlan::with_names`, `run_tier1_named`) in place of a walk.
Both upstream nodes of `test_tool_name_lookup_cost.py` that count walks pass on the wheel as
a result, and `tests/test_ctx_replaced_names.py` covers the substitution. The native
exceptions below stay: the gate's scanner still classes these patches as native.

## Native exceptions

`export/gate/native_exceptions.d/context.toml`:
`test_eviction_walks_the_transcript_for_names_once_per_pass` patches
`result_eviction.tool_names_by_call_id` to count walks. The crate counts them
itself with `tool_name_walks()`, and `tests/ctx_tool_name_walks.rs` asserts one
walk per pass. Its tier-1 twin, `test_tier1_walks_the_transcript_for_names_once_per_pass`,
is answered by `tests/ctx_tier1_name_walks.rs`.
`test_request_fitting_wires_default_margin_into_the_hard_ceiling` patches
`request_budget.estimate_request_prompt_tokens`; the crate fits through
`fit_request_to_prompt_tokens`, which takes the estimate as an argument
(`tests/ctx_request_fit.rs`). The patches of `context.manager.run_tier*` /
`run_floor` and of `estimate_request_prompt_tokens` inside a turn are in the
subsets of the areas that own those tests (context-manager, stream).

## Files

Every file this area owns matches a pattern of `export/owners.d/context.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/context.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/context.toml`, `export/gate/log_messages.d/context.toml`,
`export/gate/gate.d/context.toml` (its checks: the three golden files asked of the pin again)
and `export/facade/native.d/context.toml` (the names the extension builds for its modules).
The golden generators are `export/gate/golden_cases/{context_core,request_budget,wire_format}.py`,
with their shared helpers in `_context_golden.py`.
