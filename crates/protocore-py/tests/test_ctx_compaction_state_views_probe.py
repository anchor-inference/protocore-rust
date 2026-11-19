# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions ``test_ctx_compaction_state_views.py`` asks of an engine's compaction state.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. For each field of
``engine.compaction_state`` that holds a collection (``summarised_turn_ids``,
a ``set``; ``blob_refs_created``, a ``list``; ``failed_anchor_keys``, a
``dict``) it asks ``isinstance`` against the builtins and the abstract
collections, every method and operator of the builtin, the copies, a pickle,
``json.dumps``, and whether a change in place is the engine's. Collected by
pytest it asks nothing.
"""
from __future__ import annotations

import collections.abc as abc
import copy
import json
import pickle
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def _engine() -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 rc=LoopConstants()),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def plain(value: Any) -> Any:
    """``value`` as JSON: a collection by its kind and members, anything else as it is or as its text."""
    if isinstance(value, abc.Set):
        return ["set", sorted(value)]
    if isinstance(value, abc.Mapping):
        return ["dict", sorted(value.items())]
    if isinstance(value, (list, tuple, abc.Sequence)) and not isinstance(value, str):
        return [type(value).__name__ if type(value) is tuple else "list", list(value)]
    if value is None or isinstance(value, (bool, int, str)):
        return value
    return repr(value)


def answer(call: Callable[[], Any]) -> Any:
    try:
        return ["ok", plain(call())]
    except Exception as error:  # noqa: BLE001 - the kind of refusal is the answer
        return [type(error).__name__]


KINDS = [set, frozenset, list, tuple, dict, abc.Set, abc.MutableSet, abc.Sequence, abc.MutableSequence,
         abc.Mapping, abc.MutableMapping, abc.Iterable, abc.Collection, abc.Hashable]

SET_CALLS: dict[str, Callable[[Any], Any]] = {
    "union": lambda x: x.union({"z"}, ["y"]), "or": lambda x: x | {"z"}, "ror": lambda x: {"z"} | x,
    "intersection": lambda x: x.intersection({"a", "z"}), "and": lambda x: x & {"a"}, "rand": lambda x: {"a"} & x,
    "difference": lambda x: x.difference({"a"}), "sub": lambda x: x - {"a"}, "rsub": lambda x: {"a", "z"} - x,
    "symmetric_difference": lambda x: x.symmetric_difference({"a", "z"}), "xor": lambda x: x ^ {"a", "z"},
    "issubset": lambda x: x.issubset({"a", "b", "c"}), "issuperset": lambda x: x.issuperset({"a"}),
    "isdisjoint": lambda x: x.isdisjoint({"z"}), "le": lambda x: x <= {"a", "b"}, "lt": lambda x: x < {"a", "b", "c"},
    "ge": lambda x: x >= {"a"}, "gt": lambda x: x > {"a"}, "eq": lambda x: x == {"a", "b"},
    "eq_frozen": lambda x: x == frozenset({"a", "b"}), "ne": lambda x: x != {"a"}, "len": len,
    "contains": lambda x: "a" in x, "copy": lambda x: x.copy(), "sorted": sorted, "set": set,
    "or_list": lambda x: x | ["z"],
}
SET_WRITES: dict[str, Callable[[Any], Any]] = {
    "add": lambda x: x.add("z"), "discard": lambda x: x.discard("a"), "remove": lambda x: x.remove("a"),
    "remove_missing": lambda x: x.remove("q"), "clear": lambda x: x.clear(),
    "update": lambda x: x.update({"y"}, ["z"]), "intersection_update": lambda x: x.intersection_update({"a"}),
    "difference_update": lambda x: x.difference_update({"a"}, ["b"]),
    "symmetric_difference_update": lambda x: x.symmetric_difference_update({"a", "z"}),
    "ior_list": lambda x: x.__ior__(["z"]) is NotImplemented or None, "iand": lambda x: x.__iand__({"a"}) and None,
    "isub": lambda x: x.__isub__({"a"}) and None, "ixor": lambda x: x.__ixor__({"a", "z"}) and None,
}

LIST_CALLS: dict[str, Callable[[Any], Any]] = {
    "add": lambda x: x + ["z"], "radd": lambda x: ["z"] + x, "mul": lambda x: x * 2, "rmul": lambda x: 2 * x,
    "eq": lambda x: x == ["a", "b"], "eq_tuple": lambda x: x == ("a", "b"), "lt": lambda x: x < ["b"],
    "le": lambda x: x <= ["a", "b"], "gt": lambda x: x > ["a"], "ge": lambda x: x >= ["a", "b"],
    "index": lambda x: x.index("b"), "count": lambda x: x.count("a"), "slice": lambda x: x[::-1],
    "item": lambda x: x[-1], "copy": lambda x: x.copy(), "reversed": lambda x: list(reversed(x)),
    "contains": lambda x: "a" in x, "len": len, "add_tuple": lambda x: x + ("z",),
}
LIST_WRITES: dict[str, Callable[[Any], Any]] = {
    "append": lambda x: x.append("z"), "extend": lambda x: x.extend(["y", "z"]), "insert": lambda x: x.insert(0, "z"),
    "pop": lambda x: x.pop() and None, "remove": lambda x: x.remove("a"), "reverse": lambda x: x.reverse(),
    "sort": lambda x: x.sort(reverse=True), "clear": lambda x: x.clear(), "setitem": lambda x: x.__setitem__(0, "z"),
    "setslice": lambda x: x.__setitem__(slice(0, 1), ["y", "z"]), "delitem": lambda x: x.__delitem__(0),
}

DICT_CALLS: dict[str, Callable[[Any], Any]] = {
    "or": lambda x: x | {"z": 9}, "ror": lambda x: {"z": 9} | x, "eq": lambda x: x == {"a": 1, "b": 2},
    "get": lambda x: x.get("a"), "get_missing": lambda x: x.get("q", 0), "keys": lambda x: list(x.keys()),
    "values": lambda x: list(x.values()), "items": lambda x: list(x.items()), "copy": lambda x: x.copy(),
    "item": lambda x: x["a"], "missing": lambda x: x["q"], "contains": lambda x: "a" in x, "len": len,
    "reversed": lambda x: list(reversed(x)), "dict": dict,
}
DICT_WRITES: dict[str, Callable[[Any], Any]] = {
    "setitem": lambda x: x.__setitem__("z", 3), "delitem": lambda x: x.__delitem__("a"),
    "pop": lambda x: x.pop("a") and None, "popitem": lambda x: x.popitem() and None,
    "setdefault": lambda x: x.setdefault("z", 4) and None, "update": lambda x: x.update({"z": 5}, y=6),
    "ior": lambda x: x.__ior__({"z": 7}) and None, "clear": lambda x: x.clear(),
}

FIELDS: dict[str, tuple[Any, dict, dict]] = {
    "summarised_turn_ids": ({"a", "b"}, SET_CALLS, SET_WRITES),
    "blob_refs_created": (["a", "b"], LIST_CALLS, LIST_WRITES),
    "failed_anchor_keys": ({"a": 1, "b": 2}, DICT_CALLS, DICT_WRITES),
}


def main() -> None:
    out: dict[str, Any] = {}
    for field, (start, calls, writes) in FIELDS.items():
        def fresh(field: str = field, start: Any = start) -> tuple[Any, Any]:
            engine = _engine()
            view = getattr(engine.compaction_state, field)
            view.clear()
            if isinstance(start, dict):
                view.update(start)
            elif isinstance(start, set):
                for item in sorted(start):
                    view.add(item)
            else:
                view.extend(start)
            return engine, getattr(engine.compaction_state, field)

        _, view = fresh()
        for kind in KINDS:
            out[f"{field}:isinstance:{kind.__module__}.{kind.__qualname__}"] = isinstance(view, kind)
        out[f"{field}:class"] = view.__class__.__name__
        out[f"{field}:repr"] = answer(lambda: eval(repr(view)))  # noqa: S307 - a repr of str/int data
        out[f"{field}:json"] = answer(lambda: json.loads(json.dumps(view, sort_keys=True)))
        for name, make in (("copy.copy", copy.copy), ("copy.deepcopy", copy.deepcopy),
                           ("pickle", lambda v: pickle.loads(pickle.dumps(v)))):
            out[f"{field}:{name}"] = answer(lambda make=make: [type(make(view)).__name__, plain(make(view))])
        out[f"{field}:hash"] = answer(lambda: hash(view))
        for name, call in calls.items():
            _, view = fresh()
            made = answer(lambda: call(view))
            out[f"{field}:call:{name}"] = made
            if made[0] == "ok" and not isinstance(call(view), (bool, int, str)):
                out[f"{field}:call:{name}:type"] = type(call(view)).__name__
        for name, write in writes.items():
            engine, view = fresh()
            done = answer(lambda: write(view))
            out[f"{field}:write:{name}"] = [done[0], plain(getattr(engine.compaction_state, field))]
        if field == "summarised_turn_ids":
            # Which member `set.pop` takes is the hash order's: one of them, gone from the state.
            engine, view = fresh()
            taken = view.pop()
            left = getattr(engine.compaction_state, field)
            out[f"{field}:write:pop"] = [taken in start, taken not in left, len(left)]
        # An operator in place keeps the object the engine holds.
        engine, view = fresh()

        def in_place(view: Any = view, field: str = field) -> None:
            if field == "summarised_turn_ids":
                view |= {"z"}
            elif field == "blob_refs_created":
                view += ["z"]
            else:
                view |= {"z": 1}

        out[f"{field}:inplace"] = [answer(in_place)[0], plain(getattr(engine.compaction_state, field))]
    print(json.dumps(out, sort_keys=True))


if __name__ == "__main__":
    main()
