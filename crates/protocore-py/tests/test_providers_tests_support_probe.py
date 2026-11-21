# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Scenarios over ``protocore.tests_support`` that a host's tests play, run as a
script on one interpreter: the pin's (the pinned checkout first on the path,
``argv[1]``) or the wheel's. It prints one JSON object, scenario -> what it
observed; ``test_providers_tests_support_parity.py`` compares the two.

* ``memory_subclass`` - a durable memory as a host writes it over
  ``InMemoryMemory``: records loaded into ``self._store``, the id counter set
  through ``self._counter``, the base write and delete reached through
  ``super()``, the bucket and ``_token_jaccard`` read to decide whether a write
  would merge a reversal, the store read back record by record;
* ``workspace_subclass`` - the same over ``InMemoryWorkspace``: units loaded
  into ``self._store`` keyed as the adapter keys them, ``self._counter`` set,
  every mutation followed by a rewrite of the host's table from ``_store``;
* ``vars:<class>`` - for every adapter, the names and the types of the values
  of ``vars()`` on a new instance and after one operation, and whether a
  subclass can be made and built.

Not a test module: it defines no test and pytest collects none from it.
"""
from __future__ import annotations

import asyncio
import json
import re
import sys
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

CASES = (
    "memory_subclass",
    "workspace_subclass",
    "runtime_fields",
    *(f"vars:{name}" for name in (
        "InMemoryAgentDispatch", "InMemoryBlobStore", "InMemoryEventStream", "InMemoryHookManager",
        "InMemoryLLMProvider", "InMemoryMemory", "InMemoryRequestManifestSink", "InMemoryRunStore",
        "InMemorySearchIndex", "InMemorySessionStore", "InMemorySkillStore", "InMemoryTodoStorage",
        "InMemoryToolRegistry", "InMemoryWorkHandle", "InMemoryWorkPool", "InMemoryWorkspace",
        "ReplayLLMProvider",
    )),
)


def _shape(obj: Any) -> dict[str, str] | str:
    try:
        return {k: type(v).__name__ for k, v in sorted(vars(obj).items())}
    except TypeError as exc:
        return f"vars() refused: {exc}"


async def _memory_subclass() -> list:
    from protocore.contracts.memory import MemoryRecord, MemoryScope, MemoryWriteDecision
    from protocore.tests_support.adapters import InMemoryMemory, _token_jaccard

    memory_id = re.compile(r"^mem-(\d+)$")
    stamps = {"created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-02T00:00:00Z"}
    rows = [
        {"tenant_id": "t", "id": "mem-000003", "record": {"id": "mem-000003", "tenant_id": "t", "scope": "global",
                                                          "scope_key": "", "kind": "fact",
                                                          "text": "Deploys run scripts/deploy.sh on main.", **stamps}},
        {"tenant_id": "t", "id": "mem-000063", "record": {"id": "mem-000063", "tenant_id": "t", "scope": "global",
                                                          "scope_key": "", "kind": "preference",
                                                          "text": "The operator wants plain prose.", **stamps}},
    ]
    table: dict[tuple[str, str], str] = {}
    out: list = []

    class Durable(InMemoryMemory):
        def __init__(self) -> None:
            super().__init__()
            self._db = table

        async def load(self) -> None:
            for row in rows:
                self._store[(row["tenant_id"], row["id"])] = MemoryRecord.model_validate(row["record"])
            self._counter = max((int(m.group(1)) for row in rows if (m := memory_id.match(row["id"]))), default=0)

        def _would_merge(self, tenant_id: str, scope: Any, scope_key: str, text: str, kind: str) -> float:
            key = "" if scope is MemoryScope.global_ else scope_key
            best = 0.0
            for record in self._bucket(tenant_id, scope, key, kind):
                best = max(best, _token_jaccard(record.text, text))
            return best

        async def write(self, tenant_id: str, scope: Any, scope_key: str, text: str, **kwargs: Any):  # type: ignore[override]
            out.append(("would-merge", round(self._would_merge(tenant_id, scope, scope_key, text,
                                                                kwargs.get("kind", "fact")), 6)))
            before = dict(self._store)
            result = await super().write(tenant_id, scope, scope_key, text, **kwargs)
            if result.decision is MemoryWriteDecision.merged and (tenant_id, result.record.id) in before:
                merged = result.record.model_copy(update={"metadata": {**result.record.metadata, "merged": True}})
                self._store[(tenant_id, merged.id)] = merged
                result = result.model_copy(update={"record": merged})
            self._db[(tenant_id, result.record.id)] = result.record.text
            return result

        async def delete(self, tenant_id: str, memory_id: str, **kwargs: Any) -> bool:  # type: ignore[override]
            deleted = await super().delete(tenant_id, memory_id, **kwargs)
            if deleted:
                self._db.pop((tenant_id, memory_id), None)
            return deleted

        def records(self, tenant_id: str) -> list:
            return sorted((rec.id, rec.kind, rec.text, sorted(rec.metadata)) for (t, _), rec in self._store.items()
                          if t == tenant_id)

    store = Durable()
    out.append(("fresh", _shape(store)))
    await store.load()
    out.append(("loaded", store._counter, sorted(map(list, store._store))))
    for text, kind in (("A new fact about the courier.", "fact"),
                       ("A new fact about the courier van.", "fact"),
                       ("Deploys run scripts/deploy.sh on main.", "fact"),
                       ("Deploys run scripts/deploy.sh on main, always.", "fact"),
                       ("The operator wants plain prose.", "preference")):
        result = await store.write("t", MemoryScope.global_, "", text, kind=kind)
        out.append(("write", text, result.decision.value, result.record.id, sorted(result.record.metadata)))
    out.append(("counter", store._counter))
    out.append(("deleted", await store.delete("t", "mem-000003"), await store.delete("t", "mem-000999")))
    store._counter = 100
    result = await store.write("t", MemoryScope.session, "s-1", "Courier pickups are at noon.")
    out.append(("after-counter", result.record.id, store._counter))
    hits = await store.recall("t", "courier", scopes=[MemoryScope.global_, MemoryScope.session],
                              scope_keys={MemoryScope.session: "s-1"})
    out.append(("recall", [(h.record.id, round(h.score, 6)) for h in hits]))
    out.append(("records", store.records("t")))
    out.append(("table", sorted(map(list, store._db.items()))))
    out.append(("jaccard", _token_jaccard("a b c", "b c d"), _token_jaccard("", "")))
    out.append(("shape", _shape(store)))
    return out


async def _workspace_subclass() -> list:
    from protocore.contracts.workspace import WorkspaceLifecycle, WorkspaceScope, WorkspaceUnit
    from protocore.tests_support.adapters import InMemoryWorkspace

    table: dict[str, str] = {}
    out: list = []

    class Durable(InMemoryWorkspace):
        def __init__(self) -> None:
            super().__init__()
            self._db = table

        def load(self, units: list) -> None:
            for key, unit in units:
                self._store[key] = unit
            self._counter = len(units)

        def _sync_all(self) -> None:
            self._db.clear()
            for key, unit in self._store.items():
                self._db[json.dumps(list(key))] = unit.model_dump_json(include={"path", "version", "summary"})

        async def write(self, *args: Any, **kwargs: Any):  # type: ignore[override]
            outcome = await super().write(*args, **kwargs)
            self._sync_all()
            return outcome

        async def delete(self, *args: Any, **kwargs: Any) -> bool:  # type: ignore[override]
            deleted = await super().delete(*args, **kwargs)
            if deleted:
                self._sync_all()
            return deleted

        async def clear_scope(self, *args: Any, **kwargs: Any) -> int:  # type: ignore[override]
            removed = await super().clear_scope(*args, **kwargs)
            self._sync_all()
            return removed

    ws = Durable()
    out.append(("fresh", _shape(ws)))
    first = await ws.write("t", WorkspaceScope.session, "s-1", "notes/a.md", b"alpha beta", summary="first")
    key = next(iter(ws._store))
    out.append(("key", [type(part).__name__ for part in key], list(key)))
    unit = ws._store[key]
    other = Durable()
    other.load([(key, unit), (("t", "session", "s-1", "notes/b.md") if isinstance(key[1], str) else
                              (key[0], WorkspaceScope.session, "s-1", "notes/b.md"),
                              unit.model_copy(update={"path": "notes/b.md"}))])
    out.append(("loaded", other._counter, sorted(json.dumps(list(map(str, k))) for k in other._store)))
    read = await other.read("t", WorkspaceScope.session, "s-1", "notes/b.md")
    out.append(("read-loaded", read.path, read.version, read.summary))
    outcome = await other.write("t", WorkspaceScope.session, "s-1", "notes/a.md", b"alpha beta gamma",
                                expected_version=first.unit.version)
    out.append(("rewrite", outcome.decision.value, outcome.unit.version, other._counter))
    outcome = await other.write("t", WorkspaceScope.session, "s-1", "notes/c.md", b"gamma", lifecycle=WorkspaceLifecycle.durable)
    out.append(("new", outcome.decision.value, outcome.unit.path, other._counter))
    hits = await other.search("t", "gamma", scopes=[WorkspaceScope.session], scope_keys={WorkspaceScope.session: "s-1"})
    out.append(("search", [(h.unit.path, round(h.score, 6)) for h in hits]))
    out.append(("deleted", await other.delete("t", WorkspaceScope.session, "s-1", "notes/b.md")))
    out.append(("table", sorted(table.items())))
    out.append(("cleared", await other.clear_scope("t", WorkspaceScope.session, "s-1"), len(other._store), dict(table)))
    other._counter = 41
    await other.write("t", WorkspaceScope.task, "k-1", "x.txt", b"x")
    out.append(("counter", other._counter, sorted(u.path for u in other._store.values())))
    out.append(("unit-type", type(unit).__name__, isinstance(unit, WorkspaceUnit)))
    out.append(("shape", _shape(other)))
    return out


async def _runtime_fields() -> list:
    import dataclasses

    from protocore.tests_support.runtime import InMemoryRuntime, build_in_memory_runtime

    rt = build_in_memory_runtime()
    return [dataclasses.is_dataclass(InMemoryRuntime),
            [(f.name, type(getattr(rt, f.name)).__name__) for f in dataclasses.fields(rt)],
            hasattr(InMemoryRuntime, "__slots__"), _shape(rt)]


async def _one_operation(name: str, obj: Any) -> Any:
    """One ordinary call of the adapter's own surface; what it returned, by type."""
    from protocore.contracts.background import WorkSpec
    from protocore.contracts.hooks import HookSpec
    from protocore.contracts.memory import MemoryScope
    from protocore.contracts.search import IndexDoc
    from protocore.contracts.types import (
        Event,
        HookEvent,
        Message,
        MessageRole,
        Run,
        Session,
        SubagentDef,
        TextBlock,
        Todo,
    )
    from protocore.contracts.workspace import WorkspaceScope

    if name == "InMemoryAgentDispatch":
        return obj.register(SubagentDef(id="a", tenant_id="t", name="a", description="d", system_prompt="p"))
    if name == "InMemoryBlobStore":
        return await obj.put("t", b"x")
    if name == "InMemoryEventStream":
        return await obj.emit(Event(run_id="r", name="e"))
    if name == "InMemoryHookManager":
        return await obj.register(HookSpec(id="h", tenant_id="t", event=HookEvent.pre_tool_use, executor="http"))
    if name == "InMemoryLLMProvider":
        return obj.queue_response(text="x")
    if name == "InMemoryMemory":
        return await obj.write("t", MemoryScope.global_, "", "a fact")
    if name == "InMemoryRequestManifestSink":
        return obj.manifests
    if name == "InMemoryRunStore":
        return await obj.create(Run(id="r", tenant_id="t", session_id="s"))
    if name == "InMemorySearchIndex":
        return await obj.index(IndexDoc(doc_id="d", tenant_id="t"))
    if name == "InMemorySessionStore":
        await obj.create(Session(id="s", tenant_id="t"))
        return await obj.append_message("s", "t", Message(role=MessageRole.user, content_blocks=[TextBlock(text="x")]))
    if name == "InMemorySkillStore":
        return obj.put_file("a", "s", "f.md", b"x")
    if name == "InMemoryTodoStorage":
        return await obj.write("s", "t", [Todo(content="c")])
    if name == "InMemoryToolRegistry":
        return obj.declare_group("g", description="d")
    if name == "InMemoryWorkHandle":
        return await obj.wait()
    if name == "InMemoryWorkPool":
        return await obj.launch(WorkSpec(session_id="s", kind="shell", label="l"), _start(obj))
    if name == "InMemoryWorkspace":
        return await obj.write("t", WorkspaceScope.session, "s", "a.md", b"x")
    if name == "ReplayLLMProvider":
        return obj.exhausted
    raise AssertionError(name)


def _start(pool: Any) -> Any:
    from protocore.tests_support.adapters import InMemoryWorkHandle

    async def start(task_id: str) -> Any:
        async def run() -> int:
            return 0

        return InMemoryWorkHandle(task_id=task_id, pool=pool, run=run())

    return start


async def _build(name: str, cls: type) -> Any:
    from protocore.tests_support.adapters import InMemoryWorkPool

    if name == "InMemoryWorkHandle":
        async def run() -> int:
            return 7

        return cls(task_id="w-1", pool=InMemoryWorkPool(), run=run())
    if name == "ReplayLLMProvider":
        return cls([])
    return cls()


async def _vars(name: str) -> list:
    import protocore.tests_support.adapters as adapters

    cls = getattr(adapters, name)
    out: list = [type(cls).__name__, cls.__module__]
    obj = await _build(name, cls)
    out.append(("new", _shape(obj)))
    try:
        result = await _one_operation(name, obj)
        out.append(("op", type(result).__name__))
    except Exception as exc:  # noqa: BLE001 - what the call raised is the observation
        out.append(("op raised", type(exc).__name__, str(exc)))
    out.append(("after", _shape(obj)))
    sub = type("Sub", (cls,), {"__init__": lambda self, *a, **k: (cls.__init__(self, *a, **k),
                                                                     setattr(self, "extra", 1))[0]})
    built = await _build(name, sub)
    out.append(("subclass", _shape(built)))
    return out


async def _play() -> dict:
    out: dict[str, Any] = {}
    for case in CASES:
        try:
            if case == "memory_subclass":
                out[case] = await _memory_subclass()
            elif case == "workspace_subclass":
                out[case] = await _workspace_subclass()
            elif case == "runtime_fields":
                out[case] = await _runtime_fields()
            else:
                out[case] = await _vars(case.split(":", 1)[1])
        except Exception as exc:  # noqa: BLE001 - a scenario that dies is reported, not hidden
            out[case] = [("died", type(exc).__name__, str(exc))]
    return out


if __name__ == "__main__":
    print(json.dumps(asyncio.run(_play()), default=repr, sort_keys=True))
