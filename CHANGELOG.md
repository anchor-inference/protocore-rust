# Changelog

## Unreleased

Changes after the figures of 2.0.0a26 below were taken.

### PyO3 0.30

The binding builds on PyO3 0.30.1 (pythonize 0.30.0), the line that supports Python 3.15.
`#[pyclass]` takes no `skip_from_py_object` (no pyclass has `FromPyObject` unless it asks).
Every pyclass instance is an object of the collector since 0.30, so `import protocore`
leaves 1 078 more tracked objects (the descriptors, `FieldInfo` and native methods of the
native models); `test_bridge_gc_footprint.py` takes the new ceiling and the bench's collector
targets hold.

### Python 3.15

CPython 3.15.2 is in the gate's matrix, the golden checks and the release wheel's smoke legs
(cp315, x86_64 and aarch64); the one abi3 wheel serves 3.12 to 3.15. The text analysis reads
Unicode 17.0 there, the shell policy has its own deny table, `json.loads`'s refusal of an
escape that ends the document, a frozen slotted dataclass's refusal of an unknown name and
the field serializer's `exclude_computed_fields` answer as the running interpreter and its
Pydantic (2.14 from 3.15) answer them. The gate's lock carries pydantic 2.14.4, markupsafe
3.0.4 and PyYAML 6.0.4 for 3.15 alone, and uv moves to 0.13.9 to install it.

### Seeds-first compaction (pin 2.0.0b9)

A routine compaction pass takes the turns a session seed carried in before the run's own results:
tier 2, the fold and the floor work through seeded spans first, oldest first, the newest
`compaction_seed_min_keep_turns` turns and the newest seeded answers (up to
`compaction_seeded_answers_protected_share` of the window) stay as they were said, the target is
measured with every seeded turn counted as fixed and a pass held at the trigger by them aims
`compaction_seeded_target_margin_ratio` under it, and the prompt the turn measured is part of the
pass (`PassRequest::measured_prompt_tokens`). The ledger keeps an earlier run's words, values, files,
failures and plan apart from this run's, reads the seed's own masks only where the seed marked them
(`SESSION_SEED_MASK_METADATA_KEY`) and gives the operator's earlier words a floor
(`compaction_ledger_seeded_quote_min_tokens`); the seed marks its answers
(`SESSION_SEED_ANSWER_METADATA_KEY`). `session_seed.py` is the pin's Python.

### Models, snapshots and the gate since 2.0.0b2

- A JSON text nested past the reference's reader (200 levels) is its `json_invalid` for every native model,
  `ConstantGroup` and a subclass, as `str`, `bytes` and `bytearray` (an array past 200 was a `model_type`
  refusal); `model_dump_json` of a field nested 127 levels or more answers (it was a `ValueError`), and a field
  the pin validates at 200 levels is accepted at 200 (it was refused at 199 and 200). A field nested past 254
  levels that the model holds as a document is refused loudly where the pin keeps it (deviation 26); 10 000 and
  100 000 containers end in a named error from every use of a model.
- A subclass of a native model with an `__init__` of its own: the body runs before the
  validation, with positional arguments, changed keywords and the pin's order of the
  validators, `model_post_init` and the `after` validators; `super().__init__()` hands the
  built instance to the body, which holds nothing of the input; deviation 25 lists what is left.
- The body of such an `__init__` is given its instance by `super().__init__()` at any depth of
  the call and from another thread, a Python without `ctypes` (before 3.13) refuses the class
  when it is made, `object.__setattr__` through a reference kept from before the call reaches the
  instance, the JSON of its `model_validate_json` is read by the pin's own reader, and the native
  model's `__init__` it needs costs one frame and goes with the last such class.
- An integer past 64 bits in a `dict[str, Any]` field (a message's `metadata`, a block's, a
  record's) is kept, dumped, written as JSON, copied, snapshotted and resumed as the pin does.
- The errors of a subclass's validators and fields are one `ValidationError` in the order of the
  fields; a rebuild of an existing subclass of `LoopConstants` reaches `L()`; `model_validate` of a
  history is no slower than the pin's.
- The keys of every dictionary a message hands out (`metadata`, a block's, an image's, a reasoning
  item), moved in place, reach the snapshot, the dumps and the request in the host's order.
- `model_validate_json` of every native model reads `bytes` and `bytearray` and refuses any other input as the pin does;
  `model_validate_strings` words its refusals in the pin's order.
- A class with an `__init__` of its own freed by the collector while the next one is made no longer
  takes the native model's `__init__` off the new class (every construction of it failed with
  `TypeError`); the body's frames are found by the frame that runs it, so a call of
  `super().__init__()` from inside another construction reaches them, and a call from where no
  stack leads (a greenlet) warns; a name written through `self` and through a kept reference in the
  same window is said (deviation 25).
- Every document the binding hands to Python goes through one function that gives an integer past 64
  bits back (`pythonize::pythonize` is denied elsewhere); the check of `Display` for `Value` builds
  the wheel's configuration as well, offline, and takes seconds when nothing changed (it was a minute).
- A model refused for a list nested 1 000 levels deep no longer ends a thread with a stack of 256 KiB
  on 3.13 (the reference's wording of the refusal walked the value through a generator per level); at
  every stack down to 256 KiB, what the wheel's own code does with a deep value is a refusal or an
  answer, and what ends such a thread is the interpreter's own (the `repr` and the freeing of a list
  nested thousands deep), with the pin as with the wheel.
- A class with an `__init__` of its own that is made while the collector frees a dead sibling at the one
  point between finding the set of classes over the native model and adding to it is counted too (the
  registry keeps the emptied set), so the shim stays under it; the collector's threshold swept to 32
  lost the class in 200 rounds of 200 on 3.12 and 3.13.
- A document of 254 levels written as JSON (`model_dump_json` of `ToolResult.metadata`) no longer ends a
  thread of 256 KiB: every read of a Python object into serde data in the crate runs on a heap segment
  when the thread is short of stack. What still ends such a thread at that size is `pydantic_core`'s
  serializer over `ToolCall.arguments` from 170 levels (168 on 3.14), as for the pin, and the interpreter's
  own `repr`/freeing of a list nested thousands deep (deviation 26).
- The tests of the held `ToolCall.arguments` and of the depth the serializer allows take the pin's behaviour from the pin on the
  interpreter they run on: on 3.15 the pin itself ends a thread of 256 KiB (and 384 KiB) at 150 levels, so the wheel is
  compared with it on the first of a ladder of stacks on which the pin lives, and the words of the depth refusal are read from the
  pin, not written into the test (`Maximum serialization depth exceeded` on `pydantic_core` 2.50).
- The gate's node timeout raises its exception only while the node's own setup, call or teardown runs. An alarm that came while
  pytest wrote a report or a line (the timer repeats, and a loaded host takes long over the report of a failed node) ended the
  session with an `INTERNALERROR`; it now fails the node by its teardown report, or is dropped when the node is over.
- A document of the depth a model holds (254 and 255 levels) no longer ends a thread in a debug wheel: the typed read of a
  document (`serde_json::from_value`), the read of a JSON text (serde's 128 levels), the write of a document through the marker
  serializer and the conversion of a document to Python objects run on a heap segment below `RED_ZONE`, which is now the room
  of the whole walk, not of one level: 1.5 MiB in a debug build (the deepest document takes about 830 KiB there, so a thread of
  640 to 768 KiB, whose room was over the 512 KiB kept, was ended by the read of `ToolCall.arguments`) and 768 KiB in a release
  build (320 to 384 KiB measured, so the walks of a worker of the runtime stay in place); the marker serializer had no guard
  at all and ended a thread of 160 KiB in a release wheel as well. The call of `pydantic_core`'s serializer over
  `ToolCall.arguments` is made on a segment too: the wheel writes 255 levels in a thread of 256 KiB where the pin ends it from 170
  (deviation 26 says so).
- A failing look in `QueryEngine.sync` keeps the watch of the messages and reports the first error.
- The reference result of the gate is cached by the runner's files too; the ceilings of tracked
  objects at import are per interpreter (3.15 included); `export/gate/requirements.lock` is made by
  `export/scripts/gen_requirements_lock.py` from the pin's export and the variants of 3.15, and the
  gate checks it.

### Refusal and wind-down texts (upstream dadf99a, d4a849e)

The native turn does what the upstream core's refusal changes do:

- The refusal of a call the wind-down turns away names the bound the run reached (tool-call budget, turn
  limit, output-token budget, deadline, provider failure, no progress), read from the wind-down's own cause
  (`soft_stop.refusal_reason`, `refusal_message`); a run with no terminal tool is told to answer now. It is
  given whenever the wind-down has withdrawn the tool surface and the tool is not on the surface it kept
  (`terminal_surface`, the artifact sealer included), not only while the per-turn latch is up.
- A tool the repeated-error breaker took out of the run is refused as disabled for the rest of the run after
  the streak that tripped the breaker (`ToolVisibilityPolicy.run_disabled`, derived by
  `effective_tool_policy`, kept in the snapshot as `circuit_breaker_trip_caps`); a tool the host blocked keeps
  the host's wording.
- Refused calls are tallied apart from tool errors: `IRunRefusedCallCounter` through
  `RunScopedState.refused_call_counter` (reported after the snapshot that holds the call ids, attributed to the
  root run), `QueryEngine.refused_tool_calls_count`, `refused_tool_calls_count` on the terminal `message_stop`,
  and the snapshot key `refused_tool_call_ids` (the snapshot has 105 keys; no schema bump).
- The wording is eleven run constants (`soft_stop_refusal_*`, `tool_disabled_refusal_text*`), read through
  `override_text`: a blank text is the default.
- A URL in an error text stops at a quote character, so the quote pairing of the text after it holds
  (`_ERROR_URL_PATTERN`).

### Stop reading a message's stream (upstream c5c40ff, bd26cea)

The native turn does what the upstream core's two stream cuts do:

- `stream_tool_call_cut_enabled` (default on): the turn stops reading a message's stream once the calls the
  admission runs and the first one past them are complete, and closes the provider request. The kept calls are
  answered as before, the first refused one tells the model why; a call whose arguments were cut short is not
  counted; a message that comes while a wind-down is in force, and one that inherits another's count, are read to
  their end. `LLMRequest.close_finished_tool_calls_after` (not part of any digest or manifest of a request) asks the
  adapter to send a call's `tool_use_stop` once the next call begins, when that call and every call before it are
  whole; the native OpenAI-compatible adapter does, and drops the arguments that arrive for a call it closed.
  For an adapter that streams every start first, the frames of calls past the room are held back. The cut is the
  `tool_call_stream_cut` event; `response_received`, `turn_end` and the message's `message_stop` carry
  `stream_cut: true`; the message keeps the provider's finish reason, or `tool_use` when the stream was stopped
  mid-write.
- `reasoning_only_stream_cut_ratio` (default 0, off): a message that has streamed `floor(ratio x max_tokens)`
  reasoning tokens with no answer and no tool call is stopped at the next reasoning delta and goes to the
  reasoning-only recovery, without the note that says the output limit was reached
  (`TurnContext.stream_cut_reason`, `STREAM_CUT_REASONING_ONLY`; the retry's event carries it).
  `ProviderDelta.answer_follows` marks the thinking half of a chunk that also begins the answer or ends the
  message; the native adapter sets it.
- A cut stream is closed under `StreamCutNotice` (`stream_cut_notice()`, `closing_as_stream_cut()`): the adapter
  settles the call with the server's usage or, when it had none, its own estimate (`SpendSettlement.estimated`,
  `UsageObservation.estimated`, `SpendSettlement.finish_reason`), and the run is charged what the adapter settled or
  its own estimate. A host's provider reads the notice in the `finally` of its generator.

### Upstream 2.0.0b1

The native engine does what the upstream core's 2.0.0b1 changed:

- Every tool call gets an id of its own within the conversation as its response
  arrives, before any event, history entry, dispatch or approval reads it: a provider
  id not yet used is kept, a repeat takes the next number of its stem
  (`functions.Write:0` → `functions.Write:3`) or a `_2` suffix. The engine remembers
  every id it has used across compactions and re-arms;
  `QueryEngine.reserve_tool_call_ids` adds the ones a host still shows from before its
  history. A stored transcript with a repeated id is read back whole.
- `merge_queued` reports as `consumed` only the ids a `queue_update` named as placed
  (`note_placed`); items a stop handed back stay in the store.
- A tool whose executor went away raises `ExternalCallPauseRequested`: the call is
  parked as an `external_call` interrupt, its intent `PAUSED_EXTERNAL`, nothing
  written for it; `redispatch_external_calls(engine)` hands every parked external call
  over again once the executor is back.
- The turn's cache hit rate is the cached share of the whole prompt, clamped to one;
  the native OpenAI-compatible provider sums an Anthropic-shaped usage report up to
  the whole prompt.

### Compatibility and performance

- The unchanged upstream suite of the pin (2.0.0b1) passes 4 916 of 4 952 nodes on the wheel
  (29 `source_shape`, 7 `excepted`, 0 `stub`, 0 open); every one of the 963 nodes
  that run a turn passes on the native engine.
- A 3 000-message text turn takes 3.00 ms against 442.7 ms for the pinned core; the
  longest hold of the event loop is 0.95 ms; a repeated snapshot 2.74 ms; anonymous
  memory grows 5.1 % over 20 runs. All four targets pass. Source: the gate run at
  `7316756c`.

### Install

- `protocore-rust` is not published on PyPI. A release is a tag `v<version>`: the
  `release` workflow builds the `manylinux_2_28` wheels for x86_64 and aarch64, the wheels
  for Windows x86_64 (`win_amd64`) and macOS arm64 (`macosx_11_0_arm64`) and x86_64
  (`macosx_10_12_x86_64`) - all `abi3`, CPython 3.12 and later, each smoke-tested on its
  own platform on 3.12 to 3.15 - and the source archive, and attaches them, with
  `SHA256SUMS` and `manifest.json`, to the GitHub Release of the tag, where each has a
  stable address (`.../releases/download/v<version>/<file>`). The Windows and macOS wheels
  are built on hosted runners of each platform (`platforms.yml`,
  `scripts/gate_platform.sh`), where the binding's own tests run too. The README and
  `docs/migration.md` describe installing from those files or from a locally built
  wheel and checking it against `SHA256SUMS` first.
- On macOS and Windows the native clock is the one `time.monotonic()` reads
  (`CLOCK_UPTIME_RAW`; `QueryPerformanceCounter`), so a deadline a host computes from
  Python's clock and one the turn computes agree. On Windows the loop is woken through a
  loopback socket pair, as on the other platforms without the GIL on the worker: the proactor
  loop keeps a receive pending on it, a selector loop reads it with `add_reader`. The
  interpreter functions outside the stable ABI (dictionary and type watchers) are looked up in
  the versioned `python3XY.dll`, so a logger's level is mirrored there too. On macOS the
  bridge's short spin across a handshake does not yield: a yield there (`swtch_pri`) puts the
  thread to the lowest priority for a scheduling quantum (10 ms) whenever another thread wants
  the CPU, so on a loaded machine a spin cost that much or more instead of its 50 us, the
  loop's thread included. On the 3-CPU macOS arm64 runner that made the bridge's lock-order
  test run past its 30 s deadline in 15 of 20 full binding runs; with the fix, in 0 of 19.

- The wheel answers as the distribution `protocore` too: `Provides-Dist: protocore` in its
  metadata, a `protocore-<version>.dist-info` record next to its own (so
  `importlib.metadata.version("protocore")` works and `protocore==<version>` is met),
  and the `testing` extra of the pin. `docs/migration.md` section 5 has the recipe for a
  host whose lock or requirements name `protocore` (uv `override-dependencies`, `uv pip
  --override`, pip with the wheel installed first).
- maturin and auditwheel are installed by the sha256 of every file
  (`export/gate/build_tools.lock`); the binding tests' environment, with the gate's mypy,
  is made by `scripts/gate_binding_env.sh`; `export/scripts/gate_pin_run.py` runs
  files of the pin on an installed wheel with the gate's child hook.

### Python versions

- The wheel behaves the same on CPython 3.12, 3.13 and 3.14: the text of errors the
  interpreter words (unexpected keyword with the 3.13 hint, `__slots__` assignment,
  unhashable keys), class annotations on 3.14, and the binding tests run on all three.

### Errors

- A panic of native code is raised as `RuntimeError` (it was a `BaseException` that
  `except Exception` did not catch). Its text ends with the place of the panic.
- `ValidationError` of a native model is split by field, as Pydantic's is: `missing`,
  `extra_forbidden`, `string_type`, ... with `loc`, `input`, `ctx`, `url`, in the
  pin's order, from the constructor, `model_validate` and `model_validate_json`
  alike. About 75 models used to raise one `value_error` without a location, which
  broke a host that builds an HTTP 422 from `errors()`. Host-typed fields
  (`TurnEvent.payload`, `ToolResult.evidence_records`, ...) are now checked against
  the pin's annotation.
- `TypeError` for a wrong number of positional arguments, a missing argument or an
  unknown keyword is raised as the interpreter words it for the pin's signature;
  the places where the text is still PyO3's are listed in `docs/native.md`.
- A subclass of a native model defined inside a function under
  `from __future__ import annotations` no longer fails with `NameError`.
- `CopiedContainerWarning` is issued only when a builtin list or dict assigned to an
  engine attribute is still referred to elsewhere; a temporary container is taken
  silently. The pin's suite with the warning made an error fails the same nodes as
  without it.
- The turn writes the warning `DIAG query.internal_turn_gap` after a tool round, as
  the pin does.

### Memory and safety of the bridge

- Engines are collected by the cyclic garbage collector: native classes that hold
  Python objects report them to it. A cycle engine - provider, tool or dispatcher -
  engine is freed (200 engines no longer leave about 200 MiB behind). An engine under
  a running turn is not collected.
- A message handed to a provider keeps its identity in the history whether or not the
  host read `engine.history` before.
- No thread of the runtime takes the interpreter's lock to wake a stream
  subscriber; the loop's own queue does it.
- A tool that races with a cancel is asked to stop and waited for instead of being
  dropped in flight (this panicked a debug build).
- Log records written under a native lock are delivered when the lock goes, and a
  drain scheduled on a loop that is gone no longer holds up the next one.
- The structural diff of deeply nested JSON no longer needs memory quadratic in the
  depth.

### Gate and CI

- The gate fails on an open failure, on a regression against the reference, on a
  `must_run` node that did not pass and on a skip the reference does not have; it
  reports RED only for the accepted classes.
- Checks added to CI: dependency audit, a Miri subset, stack-depth, a short fuzz run
  per target, the deep-nesting test on a debug wheel, the pin's suite on a debug wheel.
- Jobs that run repository code on the self-hosted machine run in a container without
  the host's home or the Docker socket, with caches kept apart by trust class; the
  images and tools are pinned by digest and checked.
- Wheels, the source archive and `SHA256SUMS` are verified together before a smoke
  test or a release.

### Documentation

- `docs/native.md`: the accepted deviations are only the loud ones; every difference
  the host is not told about is in "Silent differences the owner decides on".

## 2.0.0a26

Native implementation of the upstream core at `2.0.0a26` (commit `5e0f073`). The
package is `protocore-rust`, the import name `protocore`; the extension module is
`protocore._rs`. Compatibility at the end of this release, measured by running the
unchanged upstream suite against the wheel: 4 878 of 4 915 nodes pass, 29 read the
pin's source text (`source_shape`), 7 fail on an accepted deviation (`excepted`), 1
stops on a stand-in, none fail for no known reason. See
[`docs/native.md`](docs/native.md) and [`docs/migration.md`](docs/migration.md).

### Native turn

- The agent turn runs in Rust: text turns and turns with tools, streaming with every
  kind of delta, tool dispatch (serial, parallel-safe, delegation under the tree-wide
  permit, approval parking, per-tool soft caps, blocking of repeated identical calls),
  terminal handling, and the recovery paths: output-cap recovery, truncated tool
  calls, a context-window rejection answered with a smaller cap or one reactive
  compaction, the length-cut reasoning ladder, the plain-stop answer floor.
- Compaction is native end to end: masking, summarising, folding and the floor, the
  proactive pass, session compaction and the compaction ledger.
- The turn policies (terminal nudge, per-iteration compaction, long-file convergence
  with its forced round, answer floor and the rest of the core set) are applied by
  the native turn; a host can still consult them and replace the parts the turn
  reaches through the host's objects.
- The request the model is asked with is built from a view over the history that is
  not rebuilt each turn, repairs the pairing of tool calls and results as the
  pin does, and is checked against the pin's request after tool rounds.
- `QueryEngine` keeps its state as typed values behind the attributes the pin has.
  Lists the host is handed (`open_intents`, usage rows, continuity
  records) are live, a name the state cannot hold is refused with `UnbuiltError`, and
  every attribute of the pin's re-arm and snapshot lists is classified, both ways,
  against lists recorded from the pin.
- Names of the pin that have no native translation (internal helpers, turn-policy
  classes the native turn applies itself) stay importable and raise
  `protocore._rs.UnbuiltError` on use; `unbuilt_names()` and `unbuilt_hits()` report them.

### Bridge to Python

- One tokio runtime per process, built at the first turn and rebuilt in a child after
  `fork()`; `PROTOCORE_TOKIO_WORKERS` sets its workers (default `min(CPUs, 4)`).
- A turn never runs Python on a worker thread. What the turn needs from the host
  (an event, a tool, a hook, a store, a sync method of a port) is a request that the
  task consuming the turn runs itself, on the loop's thread, in its own context.
  The hand-off uses an `eventfd` wake-up and a short spin (`PROTOCORE_RT_SPIN_US`,
  default 50 µs); a turn with fewer than `PROTOCORE_RT_INLINE_MAX_HISTORY` messages
  (default 3 072) is polled by the consumer's task in its own step, a longer one by
  the runtime only.
- Cancellation, nested awaits, work that outlives its turn, a child run retiring its
  background work, and a loop that is closed or gone end the turn rather than hang it;
  a watchdog finds a closed loop that was never run again.
- Objects marked `protocore.native.thread_safe` may be called on a worker thread.
- Native `tracing` records reach Python `logging` in order, before the event that
  follows them. `protocore._rs.runtime_info()` returns process counters of the bridge.
- Python-by-design modules stay Python: the hook dispatcher, the prompt template
  provider, the `@tool` decorator, the MCP client and the `httpx` OpenAI adapter.

### Native OpenAI-compatible provider

- New crate `protocore-openai` and `protocore.native.openai.NativeOpenAICompatibleProvider`,
  chosen explicitly; the Python adapter is unchanged. Same `EndpointSpec`, same
  arguments, same `LLMResponse`, deltas and errors; the HTTP client (`reqwest`) and
  the SSE reading run on the runtime without the interpreter.
- Parity with the pinned adapter: 206 scenarios against one fake server, all equal;
  the pin's own provider tests pass on it (188 of 189 nodes, one excepted).
- The callbacks (`image_loader`, `on_usage`, `on_failure`, `admission`, `pricing`)
  are awaited in the task that awaits the provider; a reservation is settled or
  released exactly once on every way out, including cancellation and an abandoned
  stream. A host-supplied `httpx.AsyncClient` can be passed as `client=`.
- Proxy and TLS roots are read from the environment as `httpx` reads them
  (`HttpOptions.trust_env`, `proxy`, `ca_file`, `http2`); `socks5` is not supported.
- Counting routes for vLLM and llama.cpp; thinking dialects and effort names;
  `text_tool_calls` (DSML) held back from the reply.

### Snapshot and resume

- `snapshot()` of a live engine and `resume`, `resume_from_snapshot`, `answer_pending`,
  `resume_approved_tool`, `resume_interrupts`, background-wake checks and live
  control are native. Older snapshots (versions 1 and 10) migrate to the current version, 11.
- A snapshot carries the run's continuity records, the live thinking choice, the
  verification lifecycle, the prose-gate latches and identical-call counts, the
  circuit breaker and self-verify state, the request-manifest reference and the
  pinned and stale-trimmed tool results. A snapshot written by `protocore` resumes
  here and the other way round, with the same next request.
- What the native queue or slot cannot hold is refused when it is used
  (`UnbuiltError`, `TypeError`, `OverflowError` or `SnapshotError`, naming the
  field) instead of being dropped.
- Held to the pin: 1 544 recorded snapshot cases, a corpus of 148 payloads, and a
  golden resume file recorded from the pin.

### Compatibility gate

- `scripts/gate.sh` runs the unchanged upstream suite on the pinned package and on
  the wheel and compares them node by node, per area. A pass counts only if it did not
  touch a stand-in (re-run with every stand-in removed), did not read the pin's
  sources, did not start a Python that reported nothing back, and, for a node that
  runs a turn, the native engine drove it (942 of 942 turn nodes).
- Failures are judged by what they say: `excepted` needs the exception's own text
  and a substitute test in the crate or the binding, anything else is `open`.
- The wheel a release ships is built without test features and checked separately;
  its binding tests and the 139 must-run nodes pass.
- Golden files recorded from the pin hold the pure parts: prompts and templates,
  snapshots, window and budgets, tool retrieval and deferral, terminal gates, the
  model catalogue (110 models), Unicode case tables, runtime constants.
- Python 3.13 and 3.14 run through `scripts/gate_matrix.sh`.
- Tests that read the pin's source text and the inventory tests that call
  `inspect.getsource` on engine methods have substitutes that assert the same
  property on the crate (21 of 29 `source_shape` nodes and all 7 `excepted`); the 8
  `source_shape` nodes of two files in the `integration` area have none yet. The
  lists are in `export/source_shape_exceptions.toml` and
  `export/gate/native_exceptions.d/`.

### Performance

- Judged by four approved targets on in-memory adapters (`bench/baseline.json`):
  a 3 000-message text turn takes 2.58 ms against 442.7 ms for the pinned core; the
  longest hold of the event loop is 0.99 ms against 386.7 ms; a repeated snapshot
  4.62 ms against 21.3 ms; anonymous memory grows 5.2 % over 20 runs against 484 %.
  All four targets pass. Source: the gate run at `454259bd`.
- Turn time no longer depends on the length of the history; the request view, the
  facts kept with a history and the snapshot of a shared history are not rebuilt.
- The release profile is tuned for the extension (fat LTO, one codegen unit,
  overflow checks on, `panic = "unwind"`).

### Layout

- Pinned to the upstream core at `5e0f073`, read from a git checkout of that commit.
  The 2.0.0a3 translation moved to `crates/*/legacy-a3/` with an inventory of every
  file and the area that ports it.
- The workspace has three crates: `protocore`, `protocore-openai` and `protocore-py`.
  The binding is laid out as `rt`, `compat`, `types`, `bind`, `engine` and `surface`.
- The Python facade is generated from the pin (`gen_facade.py`): every module and
  `__all__`; `SOURCE_MAP.toml` freezes the kind of every module.
- The extension is `protocore._rs`. The stub package `python/protocore/_native/` is
  gone; `protocore._native` is the facade module the pin declares for its optional
  accelerator.
- `cargo fmt` is enforced, `clippy.toml` refuses taking the GIL or locking a
  `parking_lot` mutex outside their one place, Rust is pinned to 1.98 (edition 2024).
- Documentation: `README.md`, `README.en.md`, `docs/migration.md`; rustdoc of the crates
  builds without warnings, and `protocore-openai` documents every public item.

## Translation of 2.0.0a3 (retired)

Notes of the first translation, at the upstream pin `c326b1a` (package `2.0.0a3`).
That translation is kept under `crates/*/legacy-a3/` for reference and is not built.

### Scaffold

- Local repository created as a translation of the upstream core (`anchor-inference/protocore`) at
  `c326b1a` (package `2.0.0a3`).
- Workspace layout: `crates/protocore` (pure Rust), `crates/protocore-py`
  (PyO3 `protocore._native`), `python/protocore` (import facade).
- Export map of 116 upstream source files, RuntimeConstants catalog of
  524 fields, and the replay helpers under `export/scripts/`.
- GIL-free inner loop is a feature of the mirror: `crates/protocore`
  must not depend on PyO3; Python Protocol adapters are an opt-in
  compatibility lane; in-memory adapters are native, not Python shims.
- Remaining GIL sites are inventoried in `docs/native.md`. Eliminated in
  the crate: history as a native vec (Python proxy), native prompt
  render, native loop logging, `drive()` so a Python host need not
  iterate events. Unavoidable: import / construct / append / read-after.
- Toolchain pin is Rust 1.98.0 (current stable) and edition 2024. The
  previous 1.82 / edition 2021 pin was a conservative starting value,
  not a crate ceiling.
- Workspace crates are current (PyO3 0.29.2, maturin 1.15). Native
  `constants` and `json_utils` export through the extension. RuntimeConstants
  is generated from the 524-field catalog. Upstream unit tests for json
  utils, types serialization, run status, and `tests/unit/contracts/`
  pass on the isolated wheel.

### The runtime a turn stands on

- The collaborators the turn loop reaches for are native: the loop guard,
  result eviction, the skill catalogue, cache-breakpoint placement, the
  tree-wide delegation budget, the narration scan, the provider delta bridge,
  the run-level obligations, the cumulative work ledger, the forced read-back
  gate, the large-file convergence driver, the result split, spans, the
  compaction checkpoint, instruction-file activation, typed hooks and the glue
  that runs them inside a turn.
- The turn loop's own decisions are native — block visibility, the
  provider-advance verdict, retry backoff, the finalization hint, the four
  outbound wire repairs, the run boundary and every question scoped to it —
  and so is the orchestration around them: `protocore.runtime.query` and
  `protocore.runtime.loop_strategies` are on the wheel with their facades.
- `json_utils` gained an encoder that writes the reference's own JSON bytes:
  sorted keys, compact separators and the ASCII escape, which is what a tool
  fingerprint is compared as.
- Frozen models compare by content, hash to match, and survive a defensive
  deep copy; a field typed as an enumeration reads back as that enumeration's
  member rather than as the text it serialises to.

### Everything the reference publishes

- The last eighteen modules landed. Native: the session approval widener, path
  protection, session branching, terminal-answer normalisation, the tool pool,
  the finalization contract and gate, the adaptive safety band, the read
  deduplication cache, background tasks, resilience, and the three memory
  verbs. Python by design: the hook dispatcher and its specs, the prompt
  template provider, and the tool decorator — each is the interpreter's own
  machinery rather than anything this translation has an opinion about.
- Every upstream module is importable from the wheel and matches the surface it
  publishes: `check_surface.py` reports 109 modules and no problems.
- The whole upstream suite is green: 2,960 passed, 16 deselected, nothing
  failed and nothing errored. Every deselection is a named source-shape
  exception answered by a substitute that reads what is installed.
- A caller reaches what the reference lets it reach: a turn's metadata edited
  through the transcript reaches the transcript, a frozen config admits the
  standard escape hatch, a dispatcher and an engine can be built without their
  collaborators, and a message can be copied with an update.
- The package barrel re-exports what the reference's does, and
  `python/protocore/__init__.py` says what the package is: the reference's
  README example runs against it unmodified with byte-identical output, and a
  snapshot written by either implementation resumes on the other and asks the
  model the same thing next turn.

### Every keyword a dump takes

- `model_dump` and `model_dump_json` answer to the keywords the reference
  answers to, and refuse the ones it refuses. `include` and `exclude` reach as
  far in as they are written — by name, by position, through `__all__`, as a
  set, a list, a tuple or a mapping — `exclude_none` drops a model field
  holding nothing while leaving a free-form mapping's entries alone,
  `exclude_defaults` measures each field against what it defaults to,
  `exclude_unset` answers out of what the caller supplied, and `by_alias` names
  the same fields because none of these models declares an alias.
  `model_dump_json` also takes `indent` and `ensure_ascii`. A keyword that is
  not one of the reference's is a `TypeError`, and so is a positional argument;
  before this every keyword was accepted and discarded, so a dump written to
  keep a field out emitted it.
- The filtering lives in one place: the models hand `compat.rs` the value they
  serialise and the record of what a caller supplied, and it decides what to
  delete. A model that writes out in full every time states its own defaults
  for the measurement; one whose bag lives as a Python mapping hands that over
  too, so a full bag is not read as an empty one.
- Constructors, validators and copies keep the record `exclude_unset` answers
  out of, nested models included. A value the runtime assembled for itself has
  no caller and no record, and says so rather than answering with every field.
- A verification model's `model_dump_json` writes its fields in the order the
  model declares them. It used to write the ordered encoding that a digest is
  compared as, which is still what the digest and the repr are built from.
- `export/analysis/dump_matrix.py` is the two-sided check: every model against
  every keyword, printed in one stable form, run under both implementations and
  diffed.

### Everything a model says about itself

- Every model carries all seven of the methods the reference's base class gives
  it. `model_fields`, `model_json_schema`, `model_copy` and
  `model_validate_json` were on some classes and not others — 263 gaps across
  97 of them — and a host that reached for one on a class that had not needed
  it yet got an `AttributeError`.
- What each model declares is read off the module that declares it and spliced
  into the binding that answers for it: the fields in declaration order, what
  each is annotated as, whether a caller must supply it, the description it
  states and the default it falls back to. `model_fields` answers out of that,
  and `FieldInfo.annotation` is the type itself, read in the namespace of the
  module that wrote the annotation, rather than a description of it.
  `rebuild_annotation()` puts the field's bounds back on that type, which is the
  whole of what the field accepts and the one thing a caller checking an
  override has to check against.
- `model_json_schema` is derived the same way, key for key: titles from field
  names, `$defs` for every model and enumeration a schema names, an optional as
  a two-branch union, a constraint as its JSON-Schema bound. All 98 models,
  `RuntimeConstants` included, produce the document the reference produces.
- A native type declared on a pydantic model or on an HTTP endpoint is now
  described as well as checked. Before, generating a schema for one raised
  outright, which took an HTTP service's whole OpenAPI document down with it;
  the consumer's 268 paths and 407 component schemas now render identically
  against either implementation.
- `model_copy` takes a native model instance in its update. It converted the
  update through a walk that only knew plain data, so replacing a message's
  content blocks with the block models a caller had just built was refused.
- `model_validate_json` on four classes handed the text on unparsed and so
  refused every document it was given. On a call, and on a copied memory
  record, the record of what was supplied was dropped, so a later
  `exclude_unset` had nothing to answer out of.
- `export/analysis/model_api_matrix.py` is the two-sided check for the
  declaration side, the way `dump_matrix.py` is for the dump keywords: every
  model's schema and every field's annotation, requiredness, description,
  default and rebuilt annotation, printed in one stable form, run under both
  implementations and diffed. `dump_matrix.py` now also copies each model and
  reads one back out of its own text.

### What a model holds, and what a caller may reach for

- A dump asked for without naming a form hands back what the fields hold: a
  stamp as a `datetime`, a member of an enumeration as that member, a sequence
  in the container its declaration names. The JSON form goes on flattening those
  exactly as before — a caller reads that byte for byte — and the declarations
  that decide it are the ones already carried for the model catalog, so a
  field's type answers this rather than a list kept beside it.
- A model can now be printed, read as text, and put away. Every declared field
  in declaration order, as the reference writes one, so a log line carrying a
  model carries its content instead of an address; and `pickle` round-trips a
  model, which it could not before, so one survives a queue or a cache.
- A non-finite float is refused where the reference declares it refused — a
  turn's metadata, a tool result's metadata, an event's payload — with the
  reference's own wording against the field it belongs to. Everywhere else it is
  accepted and written out as the same `null` the reference writes. It was
  refused everywhere, at construction, so a field the reference lets one into
  raised instead.
- A selector of the wrong shape is reported the way the model reports it: the
  one model that wraps its own serialisation reads the selectors from inside
  that function, so the error names the function and carries the type error,
  where a keyword the method does not take is refused before the serialiser is
  reached and stays plain. `export/analysis/dump_matrix.py` is now byte-identical
  in both directions, which it was not before.
- Six models and one event compared by address where the reference compares
  content; a moment handed over as itself was read through a float and came back
  a few nanoseconds out; and a stamp minted for an event carried more precision
  than the reference can state. `protocore.__version__` is the reference's own
  string, character for character.

### Every name the reference writes with a leading underscore

- The export keeps upstream identifiers as they are written, so a consumer that
  reads one off the reference has to be able to read it off this package. All
  219 of the underscored ones were unreachable; every one of them now reads back
  exactly what the reference reads back, value for value across 109 modules.
- They are published where the behaviour is. A helper the runtime carries is
  exposed under the name it has upstream, and the constants beside it come from
  the same place the runtime reads them from — so the tokenizer, the deny list,
  the dispatcher's streak keys, the resilience tables, the verification
  lifecycle's transitions and the session memory's serialisation cannot drift
  from the code that decides with them.
- Every pattern among them is stated once, in the crate, next to what matches
  with it, and compiled on both sides from that one text. Two are not: the
  prefix a model writes before its answer and the sentence split are written
  with a look-around, which the engine the runtime matches with does not have —
  the runtime recognises each by scanning, and the facade states the pattern and
  says so. The contract block is compiled in the facade too, but out of the two
  tags the native parse is anchored on.
- Four kinds of value have no native counterpart at all and are written out in
  the facade: a module logger, a typing literal, the tolerant mapping a
  tenant-overridable message is formatted through, and the cancel race a host
  driving its own tool invocation needs. Each says in its comment what the
  runtime does instead.
- `export/scripts/check_surface.py` walks the underscored names too, and its
  `ALLOWED_ABSENT` map is empty: nothing the reference publishes is missing.

### A model as a base, and a type a checker can read

- Every class the reference writes in Python can be derived from here. 178 of the
  202 types the extension publishes were not a base at all: `class Sub(Message)`
  raised `TypeError`, and a host that derives from a model to attach its own
  serialisation had nowhere to stand. They are bases now, and a frozen model stays
  frozen through one — a subclass instance refuses an assignment with the same
  error its base raises, so nothing is loosened by making the type extensible.
  Six are left as they were: the five awaitables and the event fanout the
  extension keeps for itself, which the reference does not publish. An
  enumeration is still not a base, because Python does not extend one that has
  members.
- 92 stubs sit beside the extension modules, written from the declaration the
  reference makes for each name — the same bases, the same fields, the same
  signatures, the same defaults — by `export/scripts/gen_native_stubs.py`, which
  also reports a stale or unreadable one with `--check`. `py.typed` was shipped
  with nothing behind it: a fifty-line consumer under `mypy --strict` was told
  three things the reference never told it. The same file now reports the same
  thing under both interpreters, character for character.
- Every facade module names every upstream declaration in its `__all__`; 54 were
  short of it, `protocore.contracts.types` by 23 names. A name imported out of
  the extension and bound again reads to a checker as a private binding, so an
  import the reference accepts was refused.
- `export/scripts/check_surface.py` now reads three more things: that a module's
  `__all__` names everything the module declares, that a class the reference
  writes in Python is a base here and an enumeration is not, and that a subclass
  of a frozen model refuses an assignment the way its base does. Each was a class
  of divergence the walk could not see, and each was real when it was added.

### A cancelled turn ends rather than crashing

- A cancellation raised into a turn now travels out of it. The stream's
  catch-all answered every failure the turn could raise, where the reference
  writes `except Exception` and a cancellation is not one: a subagent stopped by
  its own deadline was written down as an internal crash, and the run finished
  `failed` with no record of why it was stopped. The catch-all now hands back
  anything outside `Exception` untouched, the way the reference leaves it
  uncaught.

### A serialiser a subclass declares, and a config that keeps what it was handed

- A `@field_serializer` written on a class deriving from a model now runs. Every
  dump already went through one helper; that helper reads pydantic's decorators
  off the class the instance was actually built as — out of the declaring
  class's own dictionary, since the record pydantic's metaclass assembles does
  not exist on a class deriving from an extension type — and applies them to the
  fields they name, after the include/exclude plan so a field a caller left out
  stays out. Plain and wrapping serialisers, all four `when_used` values, `*`,
  and the argument a serialiser asks about the call are all answered, in
  `model_dump`, `model_dump(mode="json")` and `model_dump_json` alike. A model
  built as one of this package's own classes is untouched: the class is compared
  before anything is read, and the dump and model matrices are byte for byte
  what they were.
- A dump this package takes to read a model back out of an object does not run
  those serialisers. The reference never reads a model back through its own
  serialisation — it keeps the object it was handed — so a class that respells a
  field would otherwise be validated against the respelling rather than against
  what it holds, and `EvidenceRecord(origin=<a subclass that respells run_id>)`
  would be refused.
- `QueryEngineConfig` hands back the constants and the visibility policy it was
  handed, and hands back the same object every time. The reference declares it
  as a frozen dataclass, which keeps what it is given rather than validating it
  into a value of its own; here each read built a fresh wrapper, so a caller
  that put the same snapshot in the helper bag and in the config found the two
  were not the same object. Both are frozen, so holding one beside the value
  read out of it cannot let the two come apart.

### The serialiser answers what pydantic's answers

- A serialiser is Python, and Python written against a model that is not frozen
  may write to the very instance being dumped. The borrow of the model is now
  given up before one runs: everything that reads the model is done by then, and
  a serialiser that assigns to a field of its own model answers instead of
  raising `RuntimeError: Already borrowed`.
- Reading a ledger back out of a report asked it for its document without saying
  the ask was a read-back, so a class that respells a field was validated as the
  respelling. The two asks are now named apart — a document asked for to answer
  a caller, and one asked for to read a value back — and a value a serialiser
  itself hands back is neither, so a model among its answers is written out with
  its own serialisers rather than without them.
- Four more of pydantic's answers are now this package's. A serialiser that
  states a default for the argument it is told about, or that gathers what it is
  given, is no longer read as asking to be told. A failure raised inside one
  reaches a caller as `PydanticSerializationError`, naming the function and the
  failure inside it, rather than raw. `exclude_defaults` keeps a field a
  serialiser respells, because what a default is measured against is the model's
  value and the serialiser is what decides the answer. And a serialiser is told
  nothing about a selection stated over the whole model, is told nothing rather
  than `False` about a naming nobody asked for, and has a model it answers with
  written out as a mapping in python mode.

### A type that states its shape

- Every class the wheel publishes now carries the annotations its class body
  states — 1,256 of them across 154 classes, `RuntimeConstants`'s 524 included —
  spelled the way the declaring module spells them and in the order it writes
  them. A caller can read a class rather than a value of one: `get_type_hints`
  reads `__annotations__`, a framework deciding how to build a request body
  reads it, and so does anything walking a declared shape. An extension type has
  no class body for the interpreter to build them out of, so they are read off
  the declarations by `export/scripts/gen_model_meta.py`, carried in the model
  catalog beside the fields and the schemas, and written onto each type when the
  extension is imported.
- That generator gained a `--check` mode which fails when the catalog and the
  tree disagree, so the declarations cannot quietly become a second, hand-held
  copy of themselves.
- Every module in the tree begins `from __future__ import annotations`, so an
  annotation is text, and a reader resolves that text in the namespace of the
  module that declares the class. The facade modules now bind the names their
  annotations are written in, the way the modules the declarations were read
  from bind them, and `typing.get_type_hints` answers on the wheel what it
  answers on the reference — class for class, over every class in the tree.
- `check_surface.py` asks all three questions: whether the annotation is
  carried, whether it is carried as the class states it, and whether every name
  it is written in is bound where a reader will look for it.
- One reading still differs, and it is not about what is carried.
  `BackgroundPool` annotates a field `list[BackgroundTask]` and also publishes a
  member named `list`, which is what the name resolves to; both implementations
  refuse to subscript it, and the refusal names a `function` on the reference
  and a `method_descriptor` here, because that is what a compiled method is.
