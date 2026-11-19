# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The crate's text analysis answers as the interpreter the wheel runs on.

Its tables and its translation of ``re`` patterns differ between
interpreters as the pin's ``str`` and ``re`` do; the extension names the
running one when it is imported.
"""
from __future__ import annotations

import sys

import pytest

import protocore._rs as rs

if not hasattr(rs, "_text_analysis_python_minor"):
    pytest.skip("a wheel without the test aids", allow_module_level=True)


def test_the_text_analysis_answers_as_the_running_interpreter() -> None:
    assert rs._text_analysis_python_minor() == sys.version_info.minor
