# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Cycles through the extension's upcaster registry are collected, as the pin collects them.

The registry keeps the host's steps; a registry registered as its own step, or
a step that holds the registry, is a cycle through it. The facade's
``protocore.contracts.snapshot.UpcasterRegistry`` is the pin's Python class;
these tests are of the native one, ``protocore._rs.contracts.snapshot``.
"""
from __future__ import annotations

import gc
import weakref

from protocore._rs.contracts.snapshot import UpcasterRegistry


def _registries() -> int:
    gc.collect()
    return sum(1 for o in gc.get_objects() if type(o) is UpcasterRegistry)


def test_a_registry_registered_as_its_own_step_is_collected() -> None:
    before = _registries()
    r = UpcasterRegistry(2)
    r.register(1, r)
    del r
    assert _registries() == before


def test_a_registry_whose_step_holds_it_is_collected() -> None:
    class Step:
        def __call__(self, payload):  # noqa: ANN001 - an upcaster
            return payload

    step = Step()
    gone = weakref.ref(step)
    r = UpcasterRegistry(3)
    r.register(1, step)
    step.registry = r
    r.register(2, lambda payload: payload)
    del r, step
    gc.collect()
    assert gone() is None


def test_a_registry_keeps_its_steps_until_it_is_cleared() -> None:
    r = UpcasterRegistry(2)
    r.register(1, lambda payload: {**payload, "schema_version": 2})
    gc.collect()
    assert r.upgrade({"schema_version": 1}) == {"schema_version": 2}
