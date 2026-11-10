# Native port: area `dispatch`

Tool dispatch, permissions, preconditions, intent and outcomes.

Written by this area only (`export/owners.d/dispatch.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Built and answering the pin:

- **Permission gate** (`crates/protocore/src/runtime/tool_permission.rs`). Every
  stage of `ToolPermissionGate.check` is a function of the crate: the whitelist
  (`whitelist_stage` / `whitelist_with`: blocked, the visible set with pinned and
  forced-pinned, the never-delegated refusal of a child run, the subagent
  narrowing), the classification (`classify_with`), the shell, host-allowlist and
  path policies at the level of the text they read (`decide_with`, `decide_host`,
  `decide_path`), the hook projection (`project_hook_facts` /
  `project_hook_result`), the fail-closed decision of a raising hook
  (`hook_failed`) and the settlement (`settle_hook_decision`: a satisfied pre-tool
  approval, a covering session grant). The three policies implement the
  `IToolSafetyPolicy` port; `ToolPermissionGate::check` runs the stages over the
  ports and `ToolPermissionGate::for_ports` builds the dispatcher's gate from
  `Ports.tool_safety_policies` / `tool_safety_policies_default` (`None` = the
  defaults, an empty sequence = none). `ToolPermissionDecision` is the port
  contract's type (it replaced the stand-in in `ports/contract.rs`).
- **URL hosts** (`url_hostname`): `urlparse(url).hostname` as Python 3.12–3.14
  compute it for an ASCII network location without brackets (leading C0/space
  stripped, tab/CR/LF removed, scheme split by `scheme_chars`, netloc up to `/?#`,
  user info dropped, port cut, the part before `%` lowercased); an unbalanced
  bracket is the reference's `ValueError("Invalid IPv6 URL")`. A bracketed or
  non-ASCII network location is `UrlHost::Deferred`: it needs the interpreter's
  `ipaddress` and NFKC tables, so the caller reads it (the binding asks
  `urllib.parse.urlparse`; the crate without a `host_reader` raises a
  `ValueError` naming the URL rather than answer differently).
- **Session grants** (`runtime/permission_widen.rs`): `has_metachar_or_env`,
  `preview_widen`, `grant_covers` (a `multiplexer_verb` grant whose value has
  fewer than two words raises the reference's `IndexError` exactly where the
  short-circuit reaches the index), `apply_widen`, with Python's whitespace
  (`text_analysis::pystr`).
- **Child capabilities** (`runtime/child_capabilities.rs`):
  `narrow_child_capabilities` / `narrow_declared`, `stricter_permission_mode`.
- **Binding** (`crates/protocore-py/src/bind/dispatch/`): all names of
  `runtime.tool_permission`, `runtime.permission_widen`,
  `runtime.child_capabilities`. The host's objects are read as the reference
  reads them (the tool's `name` and `side_effect_class`, the visibility sets, the
  arguments through the facade's `tool_arguments` readers, `roles_of` /
  `names_with` of a host's own role map), and every call the reference makes on a
  host object is made on it: a policy's `applies_to` / `evaluate`, the shell
  policy object's `evaluate`, the hook manager's `invoke`, and the gate's own
  `classify` / `_project_hook_result` / `_default_policies`, so a subclass's
  override is the one called. `check` is a native coroutine
  (`bind::adapters::then`): nothing runs before the first `send`, the hook's
  awaitable is awaited in the caller's task, an `Exception` from it (raised by the
  call or by the await) is logged through `_logger.warning(..., exc_info=exc)` and
  denies, anything else propagates. `_warn_once` keeps its keys in the module's
  `_warned_undeclared_slots` set. The frozen dataclasses are native
  (`native_dataclass!`); `HttpDnsAllowlistPolicy` uses `post_init_dataclass!`
  (`bind/dispatch/post_init.rs`), which runs the reference's `__post_init__`
  (both host sets lowercased with `str.lower`).

- **Outcome store** (`runtime/tool_outcomes.rs`): `OutcomeBook` (the
  dict of `InMemoryToolOutcomeStore._records` over any record type: a
  finished record is never overwritten, the first finish wins, insertion
  order kept), `InMemoryToolOutcomeStore` (the `ToolOutcomeStore` port),
  `new_invocation_id`, `unanswered_tool_use_positions` /
  `unanswered_tool_uses`, `result_position` /
  `place_result_in_source_order` over any `PairingView`.
- **Durable intent** (`runtime/intent.rs`): `IntentRecord` and its
  lifecycle (`mark_*`, `settle_*`), the fingerprint (`json.dumps(...,
  ensure_ascii=False, sort_keys=True)` of the arguments, SHA-256, 32 hex
  digits), `replay_policy_for`, `repeat_is_safe_for`, `commit_intent`,
  `intent_from_dict` over an `IntentSource`, `assert_pause_matches`,
  `find_intent`, `orphaned_intents`, `should_dispatch`. The run's records
  are `EngineState.open_intents` (a re-arm keeps them), written by the
  snapshot (`to_dict`) and read back by a resume (`from_dict`).
- **Tool preconditions** (`runtime/tool_preconditions.rs`): the
  resolution of `{param}` placeholders (`\w` as `re` reads it, path
  fields normalised), the check, the satisfaction entries, the masking,
  `derive_satisfied_from_messages`.
- **Run tool preconditions** (`runtime/run_tool_preconditions.rs`): the
  progress rules over `RunPreconditionState`, the engine's slot (a re-arm
  clears it, as the pin's attributes are not preserved); the snapshot
  writes it and a resume reads it back.
- **Turn seams** (`query/dispatch.rs`): `replay_recorded_tool_outcomes`
  and `discard_answered_tool_outcomes` with a store (`query.py:11349`,
  `:11433`).
- **Binding** of the four modules (`bind/dispatch/{outcomes,intent,
  preconditions,run_preconditions,common}.rs`). The store keeps the host's
  record objects and copies them with `model_copy`; `IntentRecord` is the
  mutable slotted dataclass over Python fields (the crate decides the
  transitions and writes back only what changed); a fingerprint's payload
  is the interpreter's own `json.dumps(..., default=str)` (with `repr` when
  it raises), so any Python value digests as in the pin. The precondition
  functions read a host's engine through its attributes; on the native
  engine the four `_tool_precondition_*` attributes are slots over the
  crate's state.

Checks: `crates/protocore-py/tests/test_dispatch_permission.py` loads the pin's
`tool_permission.py` and `permission_widen.py` and runs them beside the wheel's over
the same contracts: 9 702 gate decisions (two role maps, seven tools, 21 argument
sets with 13 URLs, three visibility policies, whitelist / child run / seven hook
answers / approval skip) compared on outcome, reason, stage, input copy, token and
the hook calls; grants and widening over 24 commands × 9 grants with the
exceptions. `test_dispatch_child.py` compares 1 152 narrowings. Crate unit tests
in the three modules.

## Where it stops

- `query/dispatch.rs::dispatch_tool_calls` (the tool round,
  `query.py:4151-4797`), `interrupt_parked_event` and
  `query/helpers.rs::synthesize_missing_tool_results` are `Unbuilt`;
  `settle_interrupted_tool_intents` answers only a run with no open intent.
  `runtime/tool_dispatch.rs` (`ToolDispatcher`) and the `$regex` matcher
  are not translated.
- `engine.open_intents` has no Python attribute yet (the pin's list is
  live and keeps the identity of its records); the query-module functions
  the tests call directly (`_replay_recorded_tool_outcomes`, …) are the
  facade's stand-ins (engine-surface's module).
- The crate's `ToolPermissionGate::check` takes the tool's own
  `side_effect_class` as an argument (`CheckArgs::declared_side_effect_class`):
  the `Tool` port has no such property, so the dispatcher will read it off the
  host object.

## Known differences

- `InMemoryToolOutcomeStore.list_run` returns the stored record objects
  as the pin does; arguments of the store's methods are read when the
  coroutine runs, except `discard`'s ids, read at the call.
- `tool_preconditions` reads a call's arguments through `items()` once
  (a mapping without `items` raises even with no placeholder).
- `derive_satisfied_from_messages` decodes `arguments_json` with the
  crate's lenient `json.loads` (`NaN` becomes `null`, a value no path
  field holds).

- `HttpDnsAllowlistPolicy` in the crate lowercases a host with Rust's full
  lowercase mapping (`py_lower`), the same mapping as `str.lower` but of Rust's
  Unicode version; the binding lowercases its sets with `str.lower` itself and
  reads deferred hosts with `urllib`, so only a non-ASCII host read natively could
  differ.
- `has_metachar_or_env`, `preview_widen`, `grant_covers`, `apply_widen` take a
  `str` command; a lone surrogate in it raises `UnicodeEncodeError` instead of
  being matched.
- `stricter_permission_mode` and `narrow_child_capabilities` read modes and
  tool names as `str` (a non-`str` raises `TypeError`).

## Files

Every file this area owns matches a pattern of `export/owners.d/dispatch.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/dispatch.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/dispatch.toml`, `export/gate/log_messages.d/dispatch.toml`,
`export/gate/gate.d/dispatch.toml` (its checks) and `export/facade/native.d/dispatch.toml` (the
names the extension builds for its modules).
