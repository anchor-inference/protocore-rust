# Native port: area `window`

The history window: caching, trimming, splitting, persistence.

Written by this area only (`export/owners.d/window.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

All eight modules of the area are translated at the pin and bound; the facade
has no stand-in left in them (46 names built by the extension, `HistoryDelta`
copied from the pin as a field-only dataclass).

| Module | Crate (`crates/protocore/src/runtime/`) | Binding (`crates/protocore-py/src/bind/window/`) |
|---|---|---|
| `prompt_caching` | `placements` over roles, `apply_system_and_3` over a `HistorySnapshot` (walks back from the end, stops at the quota) | `caching.rs`: reads `msg.role is MessageRole.system` only; returns the facade's `CacheBreakpoint`s carrying `cache_ttl` as given |
| `tool_result_split` | `split_plan`, `project_result_content`, the code-point helpers `py_len`/`py_head`/`py_tail_from` | `split.rs`: `ResultProjection` (frozen slotted dataclass shape); the head is cut from the Python string, an uncut text is the same object |
| `stale_result_trim` | `plan_stale_trim` (the decision and the new texts), `apply_trim_plan` (shares every message it does not rewrite), `trim_stale_results`, the helpers | `trim.rs`: messages read by `model_dump_json`; untouched messages are the caller's objects; a rewritten one is `model_copy(update=...)` of the block and the message, as the pin builds it |
| `compact_checkpoint` | `tracked_tool_names`, `CompactCheckpoint` (`to_dict`/`from_dict` over JSON), `build_checkpoint` (an `IndexError` where the pin raises one), `apply_checkpoint` (the retained tail shared), `overflow_should_compact` | `checkpoint.rs`: `CompactCheckpoint` (mutable slotted dataclass shape, unhashable, fields hold any Python object, `from_dict` by the pin's rules over Python values; one an engine holds is that engine's checkpoint, `SharedCheckpoint`, its fields typed and `file_op_facts` a live list over it) |
| `untrusted_output` | `fence_id`, `fence_untrusted_output` (bundled templates or a renderer), `wants_fence`, `fence_untrusted_result` | `fence.rs`: a host renderer is called as `render(name, **context)`; the fenced outcome is `dataclasses.replace` |
| `tool_result_entry_cap` | split around the one await: `entry_cap_plan`, `blob_put_request`, `finish_cap` (writes the pin's `DIAG` warning to `protocore.runtime.tool_result_entry_cap`), and `cap_fresh_result` over the `BlobStore` port | `entry_cap.rs`: a native coroutine that awaits the host's `blob_store.put(...)` on the caller's loop |
| `manifest_diff` | `changed_parts`, `volatile_suffix`, `stable_len` (Python's slice rules), `first_difference`, `conclude`, `ManifestDiff::describe`, `diff_request_manifests` over `json_utils` values (Python's `==`) | `manifest.rs`: manifests read by `model_dump_json`; bodies stay Python objects (`json.loads`, Python's `!=`); `ManifestDiff` (frozen slotted dataclass shape) |
| `history_persist` | `delta_shape` / `history_delta` (the marker's weak pointers compared by address), `persist_history` over `PersistEngine` + `HistoryStore`, `history_rewrite`, `WriteChain` (the rules of `history_persist.py:236-290`), `OrderedHistoryPersister` for a Rust host (one spawned task per hand-over) | `persist.rs`: `persist_history` over the engine's attributes; `HistoryPersister` (subclassable); `OrderedHistoryPersister` keeps the pin's `asyncio.Task`s (`create_task(..., name=)`, `_tasks.discard` done-callbacks, `pending`), their coroutines native (`bind/leaves/coro.rs`), every rule asked of `WriteChain` |

No history is copied: the crate's functions take `&HistorySnapshot` and
return a new snapshot that shares every message they do not rewrite (`Arc`).

### Checks

- `crates/protocore/tests/golden_window.rs` replays
  `export/gate/golden/window.jsonl` — 140 cases recorded on the pin by
  `export/gate/golden_cases/window.py` (`--check` in `gate.d/window.toml`):
  placements, projections, 17 trim scenarios (sticky, pins and their lifting by
  writes, carried lines, the split interplay, placeholders, unicode), checkpoints,
  fences, the entry cap with a recorded blob store, 17 manifest diffs, the
  persist marker's decisions, history rewrites, and the ordered persister's
  writes on an event loop.
- `crates/protocore-py/tests/test_window_modules.py` asks the wheel's modules the
  same questions (120 tests) with stand-ins for other areas' objects, plus the
  dataclass shapes, the coroutines, logging, cancellation and the refusal off a
  running loop.
- `crates/protocore/tests/window/run_overlay.sh WHEEL OUT -n 4 tests` runs the
  pin's whole suite with the window's 46 names swapped for the extension's
  (`window_overlay.py`, every importing module rebound): 4 776 passed, 139
  skipped — the pin's own Pydantic models through the native functions,
  including the subset this area answers for and the persistence, untrusted and
  entry-cap tests of other areas.
- Timings: `cargo test --release -p protocore --test window_bench -- --ignored
  --nocapture` against `crates/protocore/tests/window/bench_reference.py` on the
  pin (same histories).

## Where it stops

- **Python objects of other areas.** `Message`, the blocks, `CacheBreakpoint`,
  `RequestManifest`, `LLMRequest`, `build_request_manifest` are the types area's
  (stand-ins in the wheel until it lands); `DispatchOutcome` is the dispatch
  area's. The subset's 56 remaining nodes construct them and wait for the types
  area. The binding reads them through what the pin's models answer
  (`model_dump_json`, `model_copy(update=...)`, attributes, `dataclasses.replace`),
  so it needs nothing more from them; a native `Message` that hands its `Arc`
  over would remove the dump per message (`convert::message_of` is the one place
  to change).
- **Dataclass shape.** `ResultProjection`, `ManifestDiff` and
  `CompactCheckpoint` take `__dataclass_fields__`, `__dataclass_params__` and
  `__match_args__` from a dataclass `dataclasses.make_dataclass` builds with the
  same fields (`bind/window/dataclass.rs`), until the types area's dataclass
  emulation exists.
- **Role maps.** A role map that is not the native `ToolRoleMap` is read by its
  `roles` and `argument_aliases` mappings.
- **The Rust host's persister and `pending`.** The crate's
  `OrderedHistoryPersister` drops a task from `pending` when it ends; asyncio
  runs the done-callback a loop iteration later, so right after a `flush` the
  pin may still count one. The binding's persister uses asyncio tasks and keeps
  the pin's count; the golden replay of the Rust persister leaves `pending` out.
- **Not cached:** the pointer of a trimmed result is rendered on every build, as
  the pin renders it (a host renderer sees every call).
- **The engine.** `persist_history` and the persister read the engine through
  its Python attributes (`persisted_history_marker`, `history`,
  `session_state_changed`, `persisted_history_epoch`, `note_*`,
  `forget_persisted_history`); the native turn calls the crate's
  `persist_history` through `PersistEngine`, which the engine area implements.

## Files

Every file this area owns matches a pattern of `export/owners.d/window.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/window.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/window.toml`, `export/gate/log_messages.d/window.toml`,
`export/gate/gate.d/window.toml` (its checks) and `export/facade/native.d/window.toml` (the
names the extension builds for its modules).
