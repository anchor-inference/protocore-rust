# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""How ``tool_surface_tokens`` costs a definition, and through which name.

The reference's module costs every definition of a digest it has not seen with
the ``estimate_tokens`` it imported, so a host that replaced that name sees
one call per definition, once per digest and ratios. The binding reads the
name off the module when the cache misses and calls what it finds.
"""
from __future__ import annotations

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime import token_counting, tool_surface


class _Tool:
    def __init__(self, name: str) -> None:
        self.name = name
        self._text = '{"name": "%s", "description": "%s tool of this test"}' % (name, name)

    def model_dump_json(self) -> str:
        return self._text


def _surface(*names: str) -> tool_surface.ToolSurface:
    return tool_surface.read_tool_surface([_Tool(name) for name in names])


@pytest.fixture(autouse=True)
def _fresh() -> None:
    tool_surface.forget_tool_surfaces()


def test_a_replaced_estimator_is_called_once_per_definition_of_a_new_digest(monkeypatch: pytest.MonkeyPatch) -> None:
    rc = LoopConstants()
    surface = _surface("alpha_est", "bravo_est")
    expected = sum(token_counting.estimate_tokens(text, rc) for text in surface.definitions)
    calls: list[tuple[str, object]] = []

    def counted(text: str, constants: LoopConstants) -> int:
        calls.append((text, constants))
        return token_counting.estimate_tokens(text, constants)

    monkeypatch.setattr(tool_surface, "estimate_tokens", counted)
    assert tool_surface.tool_surface_tokens(surface, rc) == expected
    assert [text for text, _ in calls] == list(surface.definitions)
    assert all(constants is rc for _, constants in calls)
    # The digest is costed now: the same surface, and one rebuilt from equal definitions, cost nothing more.
    assert tool_surface.tool_surface_tokens(surface, rc) == expected
    assert tool_surface.tool_surface_tokens(_surface("alpha_est", "bravo_est"), rc) == expected
    assert len(calls) == 2


def test_a_replacement_decides_the_cost(monkeypatch: pytest.MonkeyPatch) -> None:
    surface = _surface("alpha_fixed", "bravo_fixed", "charlie_fixed")
    monkeypatch.setattr(tool_surface, "estimate_tokens", lambda text, constants: 7)
    assert tool_surface.tool_surface_tokens(surface, LoopConstants()) == 21


def test_other_ratios_are_costed_again(monkeypatch: pytest.MonkeyPatch) -> None:
    surface = _surface("alpha_ratio")
    calls: list[str] = []
    monkeypatch.setattr(tool_surface, "estimate_tokens", lambda text, constants: calls.append(text) or 1)
    tool_surface.tool_surface_tokens(surface, LoopConstants())
    tool_surface.tool_surface_tokens(surface, LoopConstants())
    assert len(calls) == 1
    tool_surface.tool_surface_tokens(surface, LoopConstants(token_count_chars_per_token_latin=2.0))
    assert len(calls) == 2


def test_an_error_from_the_replacement_comes_out_and_costs_nothing(monkeypatch: pytest.MonkeyPatch) -> None:
    surface = _surface("alpha_err")
    rc = LoopConstants()

    def broken(text: str, constants: LoopConstants) -> int:
        raise RuntimeError("no estimate today")

    monkeypatch.setattr(tool_surface, "estimate_tokens", broken)
    with pytest.raises(RuntimeError, match="no estimate today"):
        tool_surface.tool_surface_tokens(surface, rc)
    monkeypatch.undo()
    assert tool_surface.tool_surface_tokens(surface, rc) == token_counting.estimate_tokens(surface.definitions[0], rc)


def test_a_cached_digest_does_not_read_the_name(monkeypatch: pytest.MonkeyPatch) -> None:
    surface = _surface("alpha_cached")
    rc = LoopConstants()
    expected = tool_surface.tool_surface_tokens(surface, rc)
    monkeypatch.setattr(tool_surface, "estimate_tokens", lambda *args: pytest.fail("a cached digest was costed again"))
    assert tool_surface.tool_surface_tokens(surface, rc) == expected


def test_the_estimator_of_token_counting_is_what_runs_when_nothing_is_replaced() -> None:
    assert tool_surface.estimate_tokens is token_counting.estimate_tokens
    surface = _surface("alpha_plain")
    rc = LoopConstants()
    assert tool_surface.tool_surface_tokens(surface, rc) == token_counting.estimate_tokens(surface.definitions[0], rc)
