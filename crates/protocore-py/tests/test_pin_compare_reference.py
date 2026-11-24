# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The pin is asked on the Python version the wheel runs on, never on another.

What CPython writes (the type in an ``AttributeError`` is ``__name__`` up to
3.12 and ``module.qualname`` from 3.13) differs between versions, so a probe
of the pin on another version agrees or disagrees with the wheel by accident.
"""
from __future__ import annotations

import subprocess
import sys

from pin_compare import reference_python


def test_the_reference_interpreter_is_this_version() -> None:
    out = subprocess.run(
        [reference_python(), "-c", "import sys; print(*sys.version_info[:2])"], capture_output=True, text=True, check=True
    )
    assert tuple(map(int, out.stdout.split())) == sys.version_info[:2]
