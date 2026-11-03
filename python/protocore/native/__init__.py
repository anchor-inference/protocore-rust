# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Entry points of the native turn that the pinned core does not have.

Nothing of the pin imports this package: its modules keep their own
``__all__``. What lives here:

* ``runtime_info()`` - what the bridge has done in this process (the runtime,
  turns, wake-ups of loops, GIL entries on runtime threads);
* ``HostLoopClosed`` / ``DriveClosed`` - what a turn ends with when its loop
  closed, or nobody consumes it any more, while it waited for the host;
* ``run_generator`` / ``run_coroutine`` - the Python shape of a native turn
  and of a native coroutine;
* ``drive(engine, msg)`` - the production entry without ``async for``, and
  ``thread_safe(obj)`` - a host object whose sync methods may be called off
  the loop's thread; both are stand-ins until the extension builds them.

The number of runtime threads is read from ``PROTOCORE_TOKIO_WORKERS`` (a
property of the process, not a runtime constant), at the first turn.
"""
from __future__ import annotations

from protocore._rs import _Unbuilt
from protocore._rs import native as _ext
from protocore.native._drive import run_coroutine, run_generator

HostLoopClosed = _ext.HostLoopClosed
DriveClosed = _ext.DriveClosed
runtime_info = _ext.runtime_info


def _built(name: str) -> object:
    """The extension's ``name`` once a later part of the port builds it."""
    found = _ext.__dict__.get(name)
    return found if found is not None else _Unbuilt(f"protocore.native.{name}")


drive = _built("drive")
thread_safe = _built("thread_safe")

__all__ = [
    "DriveClosed",
    "HostLoopClosed",
    "drive",
    "run_coroutine",
    "run_generator",
    "runtime_info",
    "thread_safe",
]
