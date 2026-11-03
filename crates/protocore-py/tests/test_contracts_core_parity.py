# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The contracts-core models and functions against the pin.

``test_contracts_core_probe.py`` asks the same questions of the pinned
checkout (its own Pydantic models) and of the wheel (native classes); every
answer must be the pin's. A model joins the matrix by one entry of the probe's
``MODELS``; the tests below need no change.

Where the wheel differs from the pin, the difference is loud and listed here:

* ``KNOWN_LOUD``: ``model_construct`` with a value the native field does not
  hold as given (a list for a set field) raises ``TypeError`` naming
  ``model_construct`` (the base's rule, ``docs/native/types.md``).
* a JSON dump of a mirrored ``metadata`` holding an object JSON cannot write is a
  ``PydanticSerializationError`` worded with an extra prefix (the base; same on ``Message``).
* ``RetryBudgetState``: assigning its read-only ``suppress_threshold`` is a ``ValueError`` (not ``AttributeError``);
  ``max_tokens=inf`` is refused (``ValidationError``) where Pydantic takes it (``KNOWN_DIFFERENT``).
* a datetime parsed from text carries ``datetime.timezone.utc`` (the probe reads ``repr`` with ``TzInfo(0)`` as that),
  where Pydantic gives ``pydantic_core.TzInfo`` (same offset; the class differs).
* ``AttemptLedger``: a dict of models is read back as new, equal models (``KNOWN_DIFFERENT``), and
  setting an undeclared ``_name`` is refused (``KNOWN_DIFFERENT``).
* ``del dc.<field>`` on a native dataclass raises ``AttributeError`` (property has no deleter) and
  ``frozen_dc.<unknown> = 1`` raises ``TypeError: super(type, obj)`` instead of ``FrozenInstanceError``
  (the dataclass base; same on ``llm.CacheBreakpoint``).
* ``del model.<field>`` raises ``TypeError`` ("a native model holds every field it declares") where
  Pydantic deletes the field.
* ``del state.<field>`` on ``RunScopedState`` raises ``AttributeError`` where the pin's dataclass
  puts the field back to its class default.
* An ``AttributeError`` / ``TypeError`` the interpreter words with the class name says
  ``protocore.contracts.x.Class`` for a native class (its ``tp_name``) where the pin says ``Class``;
  the probe compares the short name.
* the wording of an argument error of a native function (PyO3 omits "keyword-only" and pluralises
  "1 positional arguments"); the probe compares the rest.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_contracts_core_probe.py")


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _answers(*args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


def _is_loud(name, pin, wheel) -> bool:
    if name.endswith(".delattr_field"):
        # the pin's dataclass lets a field go back to its class default; the native one refuses
        return wheel[:2] == ["raised", "AttributeError"] and "deleter" in wheel[2]
    if name.endswith(".delattr"):
        # a Pydantic model lets a field be deleted; a native one holds every field it declares
        # (a native dataclass's property has no deleter)
        return (wheel[:2] == ["raised", "TypeError"] and "cannot delete field" in wheel[2]) or (
            wheel[:2] == ["raised", "AttributeError"] and "no deleter" in wheel[2])
    if name.endswith(".setattr.unknown"):
        # a frozen native dataclass: base gap, reported to the types area (FrozenInstanceError expected)
        return wheel[:2] == ["raised", "TypeError"] and "super(type, obj)" in wheel[2]
    return (isinstance(wheel, list) and wheel[:2] == ["raised", "TypeError"] and "model_construct" in wheel[2]
            and not (isinstance(pin, list) and pin[:1] == ["raised"]))


# Models with a field the pin freezes with ``freeze_json`` (a ``MappingProxyType``); the model base does
# not build that read yet, so the native class answers with a dict and the pin's own copy/pickle error is
# not reproduced. They are asked in ``test_frozen_json_fields`` (strict xfail), not in the main matrix.
FROZEN_JSON_MODELS: tuple[str, ...] = ()


# Questions of the ledger methods whose pin answer is the ``mappingproxy`` pickle/deepcopy error.
FROZEN_JSON_QUESTIONS: tuple[str, ...] = ()


def _pending(name: str) -> bool:
    return name.split(".", 1)[0] in FROZEN_JSON_MODELS or name.startswith(FROZEN_JSON_QUESTIONS)


# Differences that are answered, not silent: the wheel's exact answer is pinned here and listed above.
KNOWN_DIFFERENT = {
    # ``model_validate_json`` of text holding ``NaN`` / ``Infinity`` in a JSON-object field the pin canonicalises
    # (``requirements``, ``metadata``): Pydantic reads the token and the field's validator refuses it
    # (``ValidationError``); the base reads the text as JSON that has no such number and keeps ``null``.
    # Python values are refused (the hooks of ``evidence.rs``); the JSON-text path is the base's (types area).

    # Assigning a read-only property of a mutable model: Pydantic raises ``AttributeError`` (the property has
    # no setter), the base's ``__setattr__`` refuses the name as no field (``ValueError``); both refuse.
    "rb.assign.threshold": ["raised", "ValueError", '"RetryBudgetState" object has no field "suppress_threshold"'],
    # A non-finite float is refused by the base's model validation (``reject_non_finite_in``); Pydantic's ``float``
    # field takes ``inf`` (here ``max_tokens=inf``).
    "rb.full.bad.10": ["raised", "ValidationError"],
    # A dict of models given to ``AttemptLedger`` is read back as new models (a list given for
    # ``attempts`` / ``verifications`` keeps the caller's own); the models are equal, not the same objects.
    "al.share_models": False,
    # Setting an undeclared ``_name`` on a model with a private attribute: Pydantic stores it, the base refuses it.
    "al.private.unknown": ["raised", "ValueError", '"AttemptLedger" object has no field "_other"'],
}


# The questions behind that entry: the pin refuses (``ValidationError``) a JSON text holding ``NaN`` / ``Infinity``
# in ``requirements`` / ``metadata``; the wheel accepts it and keeps ``null`` in its place.
NAN_IN_JSON_TEXT = {"requirements_manifest.bad3.validate_json", "requirements_manifest.bad7.validate_json",
                    "evidence_record.bad5.validate_json", "evidence_record.bad6.validate_json"}


def _nan_in_json_text(name, pin, wheel) -> bool:
    return name in NAN_IN_JSON_TEXT and pin == ["raised", "ValidationError"] and isinstance(wheel, list) and wheel[:1] == ["accepted"]


def _wrong(answers, keep, pending: bool = False) -> dict:
    pin, wheel = answers
    return {n: {"pin": pin[n], "wheel": wheel.get(n)} for n in pin
            if keep(n) and _pending(n) == pending and pin[n] != wheel.get(n)
            and not (n in KNOWN_DIFFERENT and wheel.get(n) == KNOWN_DIFFERENT[n])
            and not _nan_in_json_text(n, pin[n], wheel.get(n))
            and not (n.endswith((".construct_unvalidated", ".delattr_field", ".delattr", ".setattr.unknown")) and _is_loud(n, pin[n], wheel.get(n)))}


def test_the_probe_asks_the_same_questions_of_both(answers) -> None:
    pin, wheel = answers
    # (a pickle the pin refuses and the wheel does not is asked on one side only: see FROZEN_JSON_MODELS)
    assert sorted(n for n in pin if not _pending(n)) == sorted(n for n in wheel if not _pending(n))
    assert len(pin) > 300


def test_every_answer_is_the_pin_s_except_what_is_listed(answers) -> None:
    wrong = _wrong(answers, lambda n: not n.startswith("seq."))
    assert not wrong, json.dumps(wrong, indent=1)[:6000]


@pytest.mark.parametrize("part", [
    "dump.", "json", "copy.", "hash", "pickle.", "validate.", "get.", "eq.", "repr.", "fields", "bad", "setattr",
    "schema.",
])
def test_every_group_of_questions_is_asked_and_answered(answers, part: str) -> None:
    pin, _ = answers
    names = [n for n in pin if f".{part}" in n or n.split(".", 1)[-1].startswith(part)]
    assert names, part
    wrong = _wrong(answers, lambda n: n in names and not n.startswith("seq."))
    assert not wrong, json.dumps(wrong, indent=1)[:6000]


def test_a_sequence_is_not_a_mapping(answers) -> None:
    wrong = _wrong(answers, lambda n: n.startswith("seq."))
    assert not wrong, json.dumps(wrong, indent=1)[:3000]


def test_the_functions_of_llm_answer_as_the_pin(answers) -> None:
    wrong = _wrong(answers, lambda n: n.startswith(("llm.", "tool_registry.")))
    assert not wrong, json.dumps(wrong, indent=1)[:6000]
    pin, _ = answers
    assert sum(n.startswith("llm.classify.") for n in pin) >= 30
    assert pin["llm.classify.chain_deep"][1] == "timeout"
    assert pin["llm.classify.chain_too_deep"] is None


def test_the_models_are_native_and_not_pydantic() -> None:
    import pydantic

    from protocore.contracts.tool_registry import ToolGroup, ToolVisibilityPolicy

    for cls in (ToolGroup, ToolVisibilityPolicy):
        assert not issubclass(cls, pydantic.BaseModel)
        assert cls.__module__ == "protocore.contracts.tool_registry"
