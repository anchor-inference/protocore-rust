#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The probe of ``gate_member_parity.py``, run in an interpreter that imports a ``protocore``.

    python -P _gate_member_probe.py inventory          # on the pin: every name, as JSON
    python -P _gate_member_probe.py lookup FILE        # on the wheel: what of FILE's names does not resolve

``inventory`` walks every module of the package (but the test aids and the
extension's own) and, for every public class a module defines, collects the
names of the class's dictionary and of every base inside the package, plus
the public names of ``pydantic.BaseModel`` for a model; a name is kept when
``getattr(cls, name)`` answers on the pin. Then, for the objects a host
builds itself (``OBJECTS``), the same names plus the instance's dictionary
and slots, kept when ``getattr(obj, name)`` answers.

``lookup`` asks the same of the classes and objects of the package it
imports and prints what does not answer, with the error; what
``protocore._rs.unbuilt_steps()`` refuses, and what each of those names
does when it is tried (``refusals``): a class statement defining it on a
subclass, and, for a row with ``instance``, a write of it onto an object
built as a host builds one; which classes cannot be subclassed (and whether
their objects have no dictionary); and which built objects carry a
dictionary.
"""
from __future__ import annotations

import importlib
import inspect
import json
import pkgutil
import sys
import warnings

SKIPPED = ("._rs", "._native", ".testing")


def _classes() -> dict[str, type]:
    import protocore

    out: dict[str, type] = {}
    for info in pkgutil.walk_packages(protocore.__path__, "protocore."):
        if any(part in info.name for part in SKIPPED):
            continue
        try:
            module = importlib.import_module(info.name)
        except Exception:  # noqa: BLE001 - a module that does not import has no classes to hold
            continue
        for name, value in vars(module).items():
            if inspect.isclass(value) and not name.startswith("_") and value.__module__ == info.name:
                out[f"{info.name}.{name}"] = value
    return out


def _class_names(cls: type) -> set[str]:
    import pydantic

    names: set[str] = set()
    for klass in cls.__mro__:
        module = getattr(klass, "__module__", "") or ""
        if module == "protocore" or module.startswith("protocore."):
            names.update(vars(klass))
        elif klass is pydantic.BaseModel:
            names.update(name for name in vars(klass) if not name.startswith("_"))
    return {name for name in names if not (name.startswith("__") and name.endswith("__"))}


def _answer(obj: object, name: str) -> str | None:
    try:
        getattr(obj, name)
    except BaseException as exc:  # noqa: BLE001 - what the lookup raised is the answer
        return f"{type(exc).__name__}: {str(exc).splitlines()[0][:200] if str(exc) else ''}"
    return None


def _objects() -> dict[str, object]:
    """The objects a host builds itself, keyed by what the inventory calls them."""
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.tool_roles import EMPTY_TOOL_ROLE_MAP
    from protocore.hooks.manager import HookManager
    from protocore.providers.chain import ChainRung, ListProviderChain
    from protocore.providers.context_window import ContextWindowResolver
    from protocore.runtime.context.compaction import CompactionState
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.runtime.tool_dispatch import ToolDispatcher
    from protocore.runtime.tool_permission import ToolPermissionGate
    from protocore.runtime.tool_registry import ToolRegistry
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    config = QueryEngineConfig(run_id="r", tenant_id="t", account_id="t", session_id="s", model_name="m",
                               rc=LoopConstants(model_context_window=200_000))
    engine = QueryEngine(config=config, llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
                         event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
                         skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())
    registry = ToolRegistry()
    return {
        "QueryEngine": engine,
        "QueryEngineConfig": config,
        "ContextManager": engine.context_manager,
        "RunScopedState": engine.run_state,
        "TokenUsage": engine.total_usage,
        "CompactionState": CompactionState(),
        "ToolRegistry": registry,
        "HookManager": HookManager(),
        "ToolDispatcher": ToolDispatcher(registry=registry,
                                         permission_gate=ToolPermissionGate(roles=EMPTY_TOOL_ROLE_MAP)),
        "ListProviderChain": ListProviderChain([ChainRung(name="a", model="m", provider=InMemoryLLMProvider())]),
        "ContextWindowResolver": ContextWindowResolver(),
    }


def _object_names(obj: object) -> set[str]:
    names = _class_names(type(obj))
    names.update(getattr(obj, "__dict__", None) or {})
    for klass in type(obj).__mro__:
        slots = getattr(klass, "__slots__", ()) or ()
        names.update([slots] if isinstance(slots, str) else slots)
    return {name for name in names if not (name.startswith("__") and name.endswith("__"))}


def inventory() -> dict:
    import pydantic

    found = sorted(_classes().items())
    classes = {qualname: sorted(n for n in _class_names(cls) if _answer(cls, n) is None)
               for qualname, cls in found}
    own = {name for name in vars(pydantic.BaseModel) if not name.startswith("_")}
    from_pydantic = {}
    for qualname, cls in found:
        if not (isinstance(cls, type) and issubclass(cls, pydantic.BaseModel)):
            continue
        ours = set()
        for klass in cls.__mro__:
            module = getattr(klass, "__module__", "") or ""
            if module == "protocore" or module.startswith("protocore."):
                ours.update(vars(klass))
        taken = sorted(n for n in classes[qualname] if n in own and n not in ours)
        if taken:
            from_pydantic[qualname] = taken
    objects = {key: sorted(n for n in _object_names(obj) if _answer(obj, n) is None)
               for key, obj in _objects().items()}
    return {"classes": classes, "objects": objects, "from_pydantic": from_pydantic}


def _tried(do) -> str:
    """``refused`` when ``do()`` raised ``UnbuiltError``, ``taken`` when it
    answered, else the error it raised."""
    from protocore._rs import UnbuiltError

    try:
        do()
    except UnbuiltError:
        return "refused"
    except BaseException as exc:  # noqa: BLE001 - what it raised is the answer
        return f"{type(exc).__name__}: {str(exc).splitlines()[0][:200] if str(exc) else ''}"
    return "taken"


def _refusals(rows: list[dict]) -> dict:
    """Each name of the table, tried: defined by a subclass's class statement,
    and, for a row with ``instance``, written onto a fresh object of the class."""
    subclass: dict[str, dict[str, str]] = {}
    written: dict[str, dict[str, str]] = {}
    built = _objects()
    for row in rows:
        module, _, name = row["class"].rpartition(".")
        cls = getattr(importlib.import_module(module), name)
        for step in row["names"]:
            subclass.setdefault(row["class"], {})[step] = _tried(
                lambda: type("_GateProbe", (cls,), {step: lambda self, *a, **k: None}))
            if not row["instance"]:
                continue
            obj = built.get(name)
            if obj is None:
                written.setdefault(row["class"], {})[step] = "no object of the class is built"
                continue
            sentinel = object()
            answer = _tried(lambda: setattr(obj, step, sentinel))
            if answer == "refused" and (getattr(obj, "__dict__", None) or {}).get(step) is sentinel:
                answer = "written into the dictionary despite the refusal"
            written.setdefault(row["class"], {})[step] = answer
    return {"subclass": subclass, "object": written}


def lookup(pinned: dict) -> dict:
    classes: dict[str, dict[str, str]] = {}
    for qualname, names in pinned["classes"].items():
        module, _, name = qualname.rpartition(".")
        try:
            cls = getattr(importlib.import_module(module), name)
        except BaseException as exc:  # noqa: BLE001
            classes[qualname] = {"<class>": f"{type(exc).__name__}: {exc}"}
            continue
        missing = {n: why for n in names if (why := _answer(cls, n)) is not None}
        if missing:
            classes[qualname] = missing
    objects: dict[str, dict[str, str]] = {}
    built = _objects()
    for key, names in pinned["objects"].items():
        missing = {n: why for n in names if (why := _answer(built[key], n)) is not None}
        if missing:
            objects[key] = missing
    try:
        from protocore._rs import unbuilt_steps
    except ImportError:
        steps: dict[str, dict[str, bool]] = {}
        refusals: dict = {"subclass": {}, "object": {}}
    else:
        steps = {}
        rows = unbuilt_steps()
        for row in rows:
            for name in row["names"]:
                steps.setdefault(row["class"], {})[name] = row["instance"]
        refusals = _refusals(rows)
    sealed = {}
    for qualname in pinned["classes"]:
        module, _, name = qualname.rpartition(".")
        try:
            cls = getattr(importlib.import_module(module), name)
            type("_Probe", (cls,), {})
        except TypeError as exc:
            if "acceptable base type" in str(exc):
                sealed[qualname] = cls.__dictoffset__ == 0
        except BaseException:  # noqa: BLE001, S110 - only a refused base counts here
            pass
    has_dict = {key: hasattr(obj, "__dict__") for key, obj in built.items()}
    return {"classes": classes, "objects": objects, "steps": steps, "refusals": refusals, "sealed": sealed,
            "has_dict": has_dict}


def main() -> int:
    warnings.simplefilter("ignore")
    if sys.argv[1:2] == ["inventory"]:
        json.dump(inventory(), sys.stdout, indent=1, sort_keys=True)
    elif sys.argv[1:2] == ["lookup"] and len(sys.argv) == 3:
        with open(sys.argv[2], encoding="utf-8") as fh:
            json.dump(lookup(json.load(fh)), sys.stdout, indent=1, sort_keys=True)
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
