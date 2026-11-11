# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Every call an adapter makes, checked against the Protocols of the pin.

``protocore._rs.compat.call_shapes()`` lists the calls the adapters make:
the Protocol, the method, sync or async, the positional arguments and the
keywords. The facade carries the pin's Protocol and ABC classes verbatim, so
each shape is bound against the pin's own signature here: a renamed
parameter, a keyword passed positionally or an ``async def`` called as a
``def`` fails this file.
"""
from __future__ import annotations

import asyncio
import importlib
import inspect

import pytest

from protocore._rs import compat

SHAPES = compat.call_shapes()

#: Methods of a port's Protocol the adapters do not call yet, and why.
NOT_CALLED = {
    ("protocore.contracts.background.IWorkPool", "launch"):
        "start(task_id) needs a native WorkHandle as a Python object",
    ("protocore.contracts.middleware.ILifecycleRegistry", "register"):
        "the handler needs a native handler as a Python callable",
    ("protocore.contracts.middleware.ILifecycleRegistry", "around"):
        "next_ needs a native continuation as a Python callable",
    ("protocore.contracts.tools.Tool", "always_load"): None,
    ("protocore.contracts.tools.Tool", "tool_group"): None,
    ("protocore.contracts.tools.Tool", "tool_roles"): None,
    ("protocore.contracts.tools.Tool", "is_concurrent_safe"): None,
    ("protocore.contracts.tools.Tool", "is_destructive"): None,
    ("protocore.contracts.tools.Tool", "should_defer"): None,
    ("protocore.contracts.tools.Tool", "default_timeout_ms"): None,
    ("protocore.contracts.tools.Tool", "side_effect_class"): None,
    ("protocore.contracts.tools.Tool", "child_run_count"): None,
    ("protocore.contracts.tools.Tool", "is_background_call"): None,
}

#: Protocol classes whose members are not port methods.
NOT_METHODS = {"__init__", "__class_getitem__"}


def _resolve(qualname: str):
    module, _, name = qualname.rpartition(".")
    return getattr(importlib.import_module(module), name)


def _member(proto, method):
    for klass in inspect.getmro(proto):
        if method in vars(klass):
            return vars(klass)[method]
    return None


@pytest.mark.parametrize(
    "protocol,method,kind,pos,kw",
    SHAPES,
    ids=[f"{p.rsplit('.', 1)[1]}.{m}" for p, m, *_ in SHAPES],
)
def test_a_shape_binds_to_the_pins_signature(protocol, method, kind, pos, kw):
    proto = _resolve(protocol)
    member = _member(proto, method)
    if member is None:
        # An attribute the pin reads with getattr and the ABC does not
        # declare (`Tool.always_load`, `tool_group`, ...).
        assert (protocol, method) in NOT_CALLED, f"{protocol}.{method} is not in the pin"
        return
    if kind == "attr":
        # A property, or a class attribute the pin reads with getattr
        # (`Tool.output_trust`).
        assert isinstance(member, property) or not callable(member), (
            f"{method} is not a property of the pin"
        )
        return
    func = member
    assert callable(func)
    is_async = inspect.iscoroutinefunction(func)
    if kind == "async":
        assert is_async, f"{protocol}.{method} is not async in the pin"
    else:
        assert not is_async, f"{protocol}.{method} is async in the pin, the adapter calls it as {kind}"
    sig = inspect.signature(func)
    sig.bind(object(), *[object() for _ in pos], **{k: object() for k in kw})
    names = [p for p in sig.parameters if p != "self"]
    assert list(pos) == names[: len(pos)], "positional arguments out of the pin's order"


def _port_methods(proto):
    out = set()
    for klass in inspect.getmro(proto):
        if klass is object or klass.__module__ == "typing" or klass.__name__ in ("ABC", "Generic", "Protocol"):
            continue
        for name, value in vars(klass).items():
            if name.startswith("_") or name in NOT_METHODS:
                continue
            if callable(value) or isinstance(value, property):
                out.add(name)
    return out


@pytest.mark.parametrize("protocol", compat.port_protocols())
def test_every_method_of_a_port_is_called_through_a_shape(protocol):
    proto = _resolve(protocol)
    if proto is asyncio.Event:
        expected = {"is_set", "wait"}
    else:
        expected = _port_methods(proto)
    called = {m for p, m, *_ in SHAPES if p == protocol}
    # IWorkPool extends IBackgroundTaskPool, IProvenanceMemory extends IMemory.
    for base in inspect.getmro(proto)[1:]:
        name = f"{base.__module__}.{base.__qualname__}"
        called |= {m for p, m, *_ in SHAPES if p == name}
    if protocol.endswith("ICoreConstantsProvider"):
        called |= {m for p, m, *_ in SHAPES if p.endswith("RuntimeConstantsProvider")}
    missing = {m for m in expected - called if (protocol, m) not in NOT_CALLED}
    assert not missing, f"{protocol}: not adapted {sorted(missing)}"
