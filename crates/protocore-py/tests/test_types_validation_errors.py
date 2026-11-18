# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Every model refuses a bad input with the pin's ``ValidationError``.

A host builds its answer to a bad request out of ``errors()`` (a 422 with a
line per field), so the lines are part of the contract: the same list in the
same order, each with the same ``type``, ``loc``, ``msg``, ``input``, ``ctx``
and ``url``, the same ``title`` and the same ``str()``.

``test_types_validation_errors_probe.py`` makes the bad inputs out of the pin's
own models - every model its modules declare, each required field left out,
an unknown field, every field given each value of a palette (``None`` among
them), a nested model one and two levels down, everything wrong at once - and
answers them through the constructor, ``model_validate`` and
``model_validate_json``, once on the pin and once on the wheel, in this
interpreter (so with the same Pydantic, whose version the urls name).
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_validation_errors_probe.py")


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _run(*args: str) -> None:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]


@pytest.fixture(scope="module")
def answers(tmp_path_factory) -> tuple[dict, dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    work = tmp_path_factory.mktemp("validation-errors")
    cases, pin, wheel = work / "cases.json", work / "pin.json", work / "wheel.json"
    _run("cases", str(tree), str(cases))
    _run("answer", str(tree), str(cases), str(pin))
    _run("answer", str(cases), str(wheel))
    return (json.loads(cases.read_text()), json.loads(pin.read_text()), json.loads(wheel.read_text()))


def test_every_model_of_the_pin_is_a_native_model_and_has_cases(answers) -> None:
    cases, pin, wheel = answers
    assert pin["models"] == wheel["models"]
    assert wheel["native"] == wheel["models"], "a model the facade does not make natively"
    assert len(wheel["native"]) >= 100
    assert not cases["skipped"], cases["skipped"]
    with_cases = {case["model"] for case in cases["cases"]}
    assert with_cases == set(cases["models"])
    kinds = {case["case"].split(":")[0] for case in cases["cases"]}
    assert {"empty", "unknown", "missing", "value", "nested", "nested2", "all-wrong", "after",
            "after+wrong"} <= kinds
    # Every field the pin validates after its type has a case its validator refuses.
    after = {(case["model"], case["case"].split(":")[1]) for case in cases["cases"]
             if case["case"].startswith("after:")}
    assert len(after) >= 18, sorted(after)
    assert len(pin["answers"]) > 20000


def _short(answer: object) -> object:
    if not isinstance(answer, dict) or "errors" not in answer:
        return answer
    return answer["str"]


def test_every_refusal_is_the_pin_s(answers) -> None:
    _cases, pin, wheel = answers
    wrong = [key for key, expected in pin["answers"].items() if wheel["answers"].get(key) != expected]
    detail = {key: {"pin": _short(pin["answers"][key]), "wheel": _short(wheel["answers"].get(key))}
              for key in wrong[:20]}
    assert not wrong, f"{len(wrong)} of {len(pin['answers'])} differ:\n" + json.dumps(detail, indent=1)[:8000]


def test_every_case_is_refused_by_the_pin(answers) -> None:
    _cases, pin, _wheel = answers
    assert "accepted" not in pin["answers"].values()


# ------------------------------------------------------------ the error path


def test_a_valid_input_never_makes_the_mirror() -> None:
    """Valid inputs are read by serde alone; the Pydantic mirror is made for a refusal only."""
    code = """
import sys
from protocore.contracts.attempt_ledger import AttemptLedger, DeliverableDeclaration
from protocore.contracts.types import Message
for _ in range(3):
    DeliverableDeclaration(path="a")
    AttemptLedger.model_validate({"run_id": "r", "attempts": [{"agent_id": "a"}]})
    Message.model_validate_json('{"role": "user", "content": "hi"}')
print("protocore._rs_model_refusal" in sys.modules)
try:
    DeliverableDeclaration()
except Exception:
    pass
print("protocore._rs_model_refusal" in sys.modules)
"""
    out = subprocess.run([sys.executable, "-P", "-c", code], capture_output=True, text=True,
                         env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
    assert out.returncode == 0, out.stderr[-4000:]
    assert out.stdout.split() == ["False", "True"]


def test_a_refusal_is_the_same_every_time_and_leaves_the_input_alone() -> None:
    import copy

    import pydantic
    from protocore.contracts.attempt_ledger import AttemptLedger

    given = {"run_id": "r", "attempts": [{"agent_id": 5}, 7], "zz": [1]}
    kept = copy.deepcopy(given)
    seen = []
    for _ in range(3):
        with pytest.raises(pydantic.ValidationError) as caught:
            AttemptLedger(**given)
        seen.append((caught.value.title, caught.value.errors(), str(caught.value)))
    assert seen[0] == seen[1] == seen[2]
    assert [line["loc"] for line in seen[0][1]] == [("attempts", 0, "agent_id"), ("attempts", 1), ("zz",)]
    assert given == kept


def test_a_subclass_names_itself_when_validated() -> None:
    import pydantic
    from protocore.contracts.attempt_ledger import DeliverableDeclaration

    class Declared(DeliverableDeclaration):
        pass

    # The constructor is not handed its class (that costs every valid call),
    # so a refusal there names the native class, as it did before.
    for call in (lambda: Declared.model_validate({"zz": 1}),
                 lambda: Declared.model_validate_json('{"path": 5}')):
        with pytest.raises(pydantic.ValidationError) as caught:
            call()
        assert caught.value.title == "Declared"
        assert all(line["type"] != "value_error" for line in caught.value.errors())


def test_a_host_field_of_the_wrong_type_is_refused() -> None:
    """A field the native value does not hold is still checked against the pin's annotation."""
    import pydantic
    from protocore.contracts.types import ToolResult
    from protocore.runtime.events.envelope import TurnEvent

    with pytest.raises(pydantic.ValidationError) as caught:
        TurnEvent(type="message_start", run_id="r", payload=None)
    assert [(line["type"], line["loc"]) for line in caught.value.errors()] == [("dict_type", ("payload",))]
    with pytest.raises(pydantic.ValidationError) as caught:
        ToolResult(tool_call_id="c", content="x", evidence_records=5)
    assert [(line["type"], line["loc"]) for line in caught.value.errors()] == [
        ("tuple_type", ("evidence_records",))]
    assert ToolResult(tool_call_id="c", content="x", evidence_records=[]).evidence_records == ()
