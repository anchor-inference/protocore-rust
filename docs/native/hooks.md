# Native port: area `hooks`

Hooks, safety, ingress.

Written by this area only (`export/owners.d/hooks.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

| Module | Crate | Binding | Facade names from the extension |
| --- | --- | --- | --- |
| `protocore.safety.shell` | `safety/shell.rs`, `safety/patterns.rs` (generated) | `bind/hooks/shell.rs` | `DefaultShellSafetyPolicy`, `_CMDPOS`, `_DENY_PATTERNS`, `_COMPILED`; `ShellPolicyDecision` is the pin's dataclass (`dataclass_python`) |
| `protocore.hooks.manager` | `hooks/manager.rs` | `bind/hooks/manager.rs` | `HookManager`, `refuse_lifecycle_when_disabled`, `point_payload_unchanged`, `_failure`, `_unreadable`, `_read_decision`, `_logger` |
| `protocore.ingress` | `ingress.rs` | `bind/hooks/ingress.rs` | `parse_envelope`, `serialize_envelope` (`EnvelopeParseError` stays the facade's class) |

The upstream subset (`test_shell_safety.py`, `test_hook_manager.py`,
`test_ingress.py`, 123 nodes) passes where it does not reach a stand-in of
another area: 99 passed, 24 stub. Every stub node runs into a class of
`protocore.contracts.middleware` (`LifecycleContext`, `LifecycleScope`,
`LifecycleDisposer`, ...) or `protocore.contracts.types.AgentEnvelope`, which
the extension does not build yet. With the pin's classes in their place, all
123 pass on the wheel (the binding's tests do exactly that).

## Shell safety: the pin's `re`, not the engine's

The deny list is written for Python's `re` with `re.IGNORECASE`. Handing it to
a Rust engine as written lets the engine decide what `\s`, `\w`, `\b`, case
folding and `$` mean, and it decides differently: the translation of the
previous revision allowed 421 commands of the probe corpus that the pin
denies (`sudo\u0301 id`, `doa\u017f id`, a separator from `\x1c`-`\x1f`, ...).

So the crate does not interpret the patterns.
`export/scripts/gen_shell_patterns.py` parses each one with the pinned
interpreter's own parser (`re._parser`) and asks that interpreter, for every
atom (a literal, a class, an escape, `.`), which code points it matches - with
the pattern's flags, over every code point. The atom becomes that explicit
set; `\b`/`\B` become lookarounds over the explicit `\w` set; `$` without
`MULTILINE` becomes `(?=\n?\z)`. No flag is left for the engine to apply.
The answer depends on the Unicode database, so there is one table per
interpreter the pin supports (3.12, 3.13, 3.14); the binding picks the
running one's and refuses an interpreter it has no table for. The generator
also checks that every atom treats each lone surrogate as it treats U+FFFD,
which is what the binding hands the crate in place of one.

Each rule also carries its lookaround-free form for the linear-time engine
(`regex`): a superset of the rule, so a miss there is a miss and only a hit
runs the backtracking engine (`fancy-regex`).

Checks: `shell_patterns` (the table is what the three interpreters give) and
`golden_shell_safety` (the decisions on the probe corpus are the pin's) in
`export/gate/gate.d/hooks.toml`; `crates/protocore/tests/hooks_shell_golden.rs`
replays the corpus on all three tables, `test_hooks_shell.py` on the wheel.

## The lifecycle registry

`hooks::HookManager` is the reference's registry: order (priority, then
registration), the failure policy of every kind, per-registration timeouts,
the `around` chain with `next` awaited any number of times, and cancellation
that always propagates. It implements the port `LifecycleRegistry`.

The port's `AroundNext` fails with a `LifecycleFailure`, which cannot carry
the exception the work raised; the reference lets that exception travel
through `await next_(ctx)` as itself. `raise_through_next` (called by an
implementation of `next` when it fails) and `capture_next_error` (around the
await of a `next`) carry the real error beside the failure, on the thread
that polls. The manager does both, and so does the binding.

In the binding, `dispatch`/`around` are native coroutines (the bridge's
`host_awaitable`); a Python handler is called inline in the awaiting task,
its awaitable wrapped in `asyncio.wait_for` when the registration has a
timeout - where the reference applies it. A Python handler is found through
a task-local drive: it can run only inside the binding's `dispatch`/`around`
(a Rust caller of the port with Python handlers gets a `RuntimeError` naming
that). Contexts and outcomes cross as JSON: a payload holding a value JSON
cannot carry is refused with a `TypeError`.

## Ingress

The crate has the whole parse (`parse_envelope`, `parse_envelope_bytes`,
`serialize_envelope`). The binding keeps the reference's steps with the
objects that answer for them in the wheel: Python's decode (its
`UnicodeDecodeError` text), the extension's `parse_complete_json`, the
facade's `AgentEnvelope.model_validate`, `json.dumps` with the reference's
arguments; only an `OutputParserException` or a `ValidationError` becomes an
`EnvelopeParseError`, chained from it.

## Where it stops

- `legacy-a3/src/ingress.rs` (crate and binding) and the binding's
  `legacy-a3/src/safety/shell.rs` are superseded by this area's files; their
  deletion is the integrator's (`legacy-a3/**` is not this area's).
- Nothing reaches the engine yet: the turn's call sites of the registry
  (`tool_dispatch`, `correctness_bind`) belong to the areas that port them.
