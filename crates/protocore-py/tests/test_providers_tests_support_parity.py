# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``protocore.tests_support`` against the pin: a host subclasses the adapters.

A host builds its durable stores over the in-memory adapters and reaches into
their state: it loads records into ``self._store``, sets ``self._counter``,
calls the module's ``_token_jaccard`` and the adapter's ``_bucket``, and
appends to ``self._calls`` of the scripted provider.
``test_providers_tests_support_probe.py`` plays those scenarios, and the
``vars()`` of every adapter before and after one operation, on the pinned
checkout (reference interpreter) and on the wheel; each answer must be the pin's.
"""
from __future__ import annotations

import inspect
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_providers_tests_support_probe.py")
ROOT = Path(__file__).resolve().parents[3]


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def _reference_python() -> str:
    made = ROOT / "target" / "gate" / "venv-reference" / "bin" / "python"
    return os.environ.get("PROTOCORE_REFERENCE_PYTHON") or (str(made) if made.exists() else sys.executable)


def _answers(python: str, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(_reference_python(), str(tree)), _answers(sys.executable)


def _cases() -> list[str]:
    sys.path.insert(0, str(PROBE.parent))
    try:
        import test_providers_tests_support_probe as probe
    finally:
        sys.path.pop(0)
    return list(probe.CASES)


def test_every_scenario_is_played_on_both(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert set(pin) == set(wheel) == set(_cases())
    died = {k: v[-1] for k, v in {**pin, **wheel}.items() if v and v[-1][0] == "died"}
    assert not died, died


def test_a_memory_built_over_the_in_memory_one_keeps_the_pins_state(answers: tuple[dict, dict]) -> None:
    # Records loaded into self._store, the next id taken after self._counter,
    # _bucket and _token_jaccard read before the base write.
    pin, wheel = answers
    assert wheel["memory_subclass"] == pin["memory_subclass"]


def test_a_workspace_built_over_the_in_memory_one_keeps_the_pins_state(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert wheel["workspace_subclass"] == pin["workspace_subclass"]


def test_the_runtime_bundle_is_the_pins_dataclass(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert wheel["runtime_fields"] == pin["runtime_fields"]


@pytest.mark.parametrize("case", [c for c in _cases() if c.startswith("vars:")])
def test_every_adapter_holds_the_pins_attributes(answers: tuple[dict, dict], case: str) -> None:
    # vars() of a new instance, after one operation and of a subclass: the
    # same names, each holding a value of the same type.
    pin, wheel = answers
    assert wheel[case] == pin[case]


def test_the_package_modules_are_the_pins_files() -> None:
    import protocore.tests_support
    import protocore.tests_support.adapters
    import protocore.tests_support.runtime

    tree = _pinned_tree() / "protocore" / "tests_support"
    for module in (protocore.tests_support, protocore.tests_support.adapters, protocore.tests_support.runtime):
        assert inspect.getsource(module) == (tree / Path(module.__file__).name).read_text(encoding="utf-8")


def test_a_scripted_provider_subclass_appends_to_the_calls_it_reads_back() -> None:
    # A host's provider that records the request itself, as the pin's own
    # stream_with_tools does, and is read back through calls.
    import asyncio

    from protocore.contracts.llm import LLMRequest
    from protocore.tests_support.adapters import InMemoryLLMProvider

    class Slow(InMemoryLLMProvider):
        async def stream_with_tools(self, request):  # type: ignore[override]
            self._calls.append(request)
            if False:  # pragma: no cover
                yield None

    provider = Slow()
    request = LLMRequest.model_validate({"messages": [], "model": "m"})

    async def drain() -> None:
        async for _ in provider.stream_with_tools(request):
            pass

    asyncio.run(drain())
    assert provider.calls == (request,)
    assert provider._calls == [request]
