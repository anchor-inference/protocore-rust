# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""End-to-end scenarios: a real endpoint, the engine driven as a host drives it.

``pytest tests/e2e`` runs the scenarios that need no model (an in-process
fake server on a real socket). The ones marked ``live`` talk to a model
server and run only when ``PROTOCORE_LIVE_BASE_URL`` names one (an
OpenAI-compatible ``.../v1``; ``PROTOCORE_LIVE_MODEL`` the model,
``PROTOCORE_LIVE_WINDOW`` its window). The directory is outside the default
``testpaths``, so a plain ``pytest`` does not collect it.

The same files run on the upstream package (``pip install protocore``):
there the ``native`` parameters are skipped. ``PROTOCORE_E2E_OUT`` names a
directory each scenario appends its measured outcome to (``results.jsonl``),
which is how two installations are compared.
"""
from __future__ import annotations

import json
import os
import sys
import time
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))

from _harness import PROVIDER_KINDS, NativeOpenAICompatibleProvider, implementation  # noqa: E402

LIVE_ENV = "PROTOCORE_LIVE_BASE_URL"


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line("markers", f"live: talks to the model server named by {LIVE_ENV}")


def pytest_collection_modifyitems(config: pytest.Config, items: list[pytest.Item]) -> None:
    if os.environ.get(LIVE_ENV):
        return
    skip = pytest.mark.skip(reason=f"{LIVE_ENV} is not set")
    for item in items:
        if "live" in item.keywords:
            item.add_marker(skip)


@pytest.fixture
def live_url() -> str:
    return os.environ.get(LIVE_ENV, "")


@pytest.fixture(params=PROVIDER_KINDS)
def provider_kind(request: pytest.FixtureRequest) -> str:
    if request.param == "native" and NativeOpenAICompatibleProvider is None:
        pytest.skip("the upstream package has no native provider")
    return str(request.param)


@pytest.fixture
def record(request: pytest.FixtureRequest):
    """``record(**outcome)``: append the scenario's outcome to ``results.jsonl``."""
    out = os.environ.get("PROTOCORE_E2E_OUT")

    def write(**outcome: Any) -> None:
        if not out:
            return
        Path(out).mkdir(parents=True, exist_ok=True)
        line = {"test": request.node.nodeid, "implementation": implementation(), "time": time.time(), **outcome}
        with open(Path(out) / "results.jsonl", "a", encoding="utf-8") as fh:
            fh.write(json.dumps(line, default=str) + "\n")

    return write
