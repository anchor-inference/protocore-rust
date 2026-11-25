# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A class with an ``__init__`` of its own, made on an interpreter that has no ``ctypes``: the question.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it (the installed wheel, or the
pinned checkout when its path is the first argument), makes ``ctypes`` unimportable, makes the class and
builds an instance, and prints one JSON object: what happened. ``test_types_custom_init_frames.py`` runs it
on the reference interpreter and on the wheel.
"""
from __future__ import annotations

import json
import sys

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

from protocore.contracts.types import Message


def main() -> dict:
    # What a build of Python without libffi does: no ``ctypes``.
    for name in [name for name in sys.modules if name == "ctypes" or name.startswith("ctypes.")]:
        del sys.modules[name]
    sys.modules["ctypes"] = None  # type: ignore[assignment]
    out: dict = {}
    try:
        class Mine(Message):
            def __init__(self, **data):
                super().__init__(**data)
                out["type is class"] = type(self) is Mine

        out["class"] = "made"
    except Exception as error:  # noqa: BLE001 - the answer is the error
        out["class"] = [type(error).__name__, "ctypes" in str(error)]
        return out
    out["built"] = Mine(role="user").role.value
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
