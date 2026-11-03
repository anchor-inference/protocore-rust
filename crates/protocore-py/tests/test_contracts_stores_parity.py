# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native store contracts answer as the pin's do.

``test_contracts_stores_probe.py`` asks the same questions of both
implementations (the pinned checkout under its own interpreter path, and the
installed wheel): for every model of ``protocore.contracts.{memory,
workspace,search,skills}`` the dump keywords, selections, shallow and deep
copies, ``==``, ``hash``, ``pickle`` at every protocol, ``model_validate`` /
``model_validate_json`` and the errors a bad input raises, line by line; for
``background`` the three dataclasses and the functions. Each answer of the
wheel must be the pin's. The few that are not are the base's known limits,
asserted below as the limit they are, so a change in either direction shows.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_contracts_stores_probe.py")

MODELS = ["scope_ref", "provenance", "record", "write_result", "hit", "write_request", "verdict", "scope_ref_ws",
          "unit", "outcome", "ws_hit", "index_doc", "search_hit", "skill_entry", "skill_bundle", "skill_upsert",
          "skill_file"]

#: The tz of a parsed stamp is Pydantic's ``TzInfo(0)`` in the pin and
#: ``datetime.timezone.utc`` in the wheel: equal, hashing alike, shown apart.
TZ = re.compile(r"tzinfo=(?:TzInfo\((?:0|UTC)\)|datetime\.timezone\.utc)")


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


def _wrong(pin: dict, wheel: dict, names: list[str]) -> dict:
    return {n: {"pin": pin[n], "wheel": wheel.get(n)} for n in names if pin[n] != wheel.get(n)}


def _same(names: list[str], pin: dict, wheel: dict) -> None:
    assert names
    wrong = _wrong(pin, wheel, names)
    assert not wrong, json.dumps(wrong, indent=1)[:6000]


def test_the_probe_asks_the_same_questions_of_both(answers) -> None:
    pin, wheel = answers
    assert sorted(pin) == sorted(wheel)
    assert len(pin) > 2000


@pytest.mark.parametrize("model", MODELS)
def test_dumps_and_selections_answer_as_the_pin(answers, model: str) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith(f"{model}.") and (".dump." in n or ".json." in n)]
    assert len(names) >= 40
    if model in {"unit", "outcome", "ws_hit"}:
        # A field a ``field_serializer`` writes is never dropped by
        # ``exclude_defaults`` in the pin: the base does not know the model's
        # own serialisers (see docs/native/contracts-stores.md).
        names = [n for n in names if not n.endswith(".exclude_defaults")]
    _same(names, pin, wheel)


@pytest.mark.xfail(strict=True, reason="the base does not yet keep a field of the model's own field_serializer "
                   "under exclude_defaults; WorkspaceUnit.content gets `serialized = [...]` when it can")
@pytest.mark.parametrize("model", ["unit", "outcome", "ws_hit"])
def test_exclude_defaults_keeps_the_serialised_body_as_the_pin(answers, model: str) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith(f"{model}.") and n.endswith(".exclude_defaults")]
    assert len(names) == 4
    _same(names, pin, wheel)


@pytest.mark.parametrize("model", MODELS)
def test_validation_and_its_errors_answer_as_the_pin(answers, model: str) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith((f"{model}.valid", f"{model}.invalid", f"{model}.schema",
                                             f"{model}.fields", f"{model}.class"))]
    assert len(names) >= 10
    _same(names, pin, wheel)


@pytest.mark.parametrize("model", MODELS)
def test_copies_equality_hash_and_pickle_answer_as_the_pin(answers, model: str) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith((f"{model}.copy", f"{model}.eq", f"{model}.hash", f"{model}.set",
                                             f"{model}.pickle", f"{model}.assign", f"{model}.delete",
                                             f"{model}.read", f"{model}.iter", f"{model}.extra",
                                             f"{model}.fields_set"))]
    assert len(names) >= 20
    _same(names, pin, wheel)


@pytest.mark.parametrize("model", MODELS)
def test_repr_differs_only_by_the_zone_of_a_stamp(answers, model: str) -> None:
    pin, wheel = answers
    for name in (f"{model}.repr", f"{model}.str"):
        assert TZ.sub("tzinfo=UTC", pin[name]) == TZ.sub("tzinfo=UTC", wheel[name]), name


@pytest.mark.parametrize("model", MODELS)
def test_model_construct_answers_as_the_pin_or_is_refused_loudly(answers, model: str) -> None:
    """``model_construct`` stores what it is given unvalidated; the base
    refuses a value its field would convert (a stamp as text, a model as a
    mapping) with ``TypeError`` rather than store it unconverted."""
    pin, wheel = answers
    for name in (f"{model}.construct", f"{model}.construct_set"):
        assert wheel[name] == pin[name] or wheel[name] == ["raised", "TypeError"], name


def test_the_models_the_base_refuses_to_construct_are_these(answers) -> None:
    pin, wheel = answers
    loud = sorted(m for m in MODELS if wheel[f"{m}.construct"] == ["raised", "TypeError"])
    assert loud == ["hit", "outcome", "provenance", "record", "skill_bundle", "unit", "write_request",
                    "write_result", "ws_hit"]


@pytest.mark.parametrize("group", ["memory.", "workspace.", "search.", "skills."])
def test_functions_constants_and_methods_answer_as_the_pin(answers, group: str) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith(group)
             and not re.match(r"workspace\.unit\.copy\.(?:bytearray|prefixed|text|unvalidated)\.", n)]
    assert len(names) >= 2
    _same(names, pin, wheel)


def test_the_work_pool_dataclasses_and_functions_answer_as_the_pin(answers) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith("background.")]
    assert len(names) >= 150
    _same(names, pin, wheel)


def test_every_case_of_the_probe_matches_but_the_known_limits(answers) -> None:
    pin, wheel = answers
    known = re.compile(
        r"^(?:(?:unit|outcome|ws_hit)\.i\d\.(?:dump|json)\.exclude_defaults"
        r"|[a-z_]+\.(?:construct|construct_set|repr|str)"
        r"|workspace\.unit\.copy\.(?:bytearray|prefixed|text|unvalidated)\..*)$"
    )
    wrong = sorted(n for n in pin if pin[n] != wheel.get(n) and not known.match(n))
    assert not wrong, wrong


# ------------------------------------------------ what the base cannot do


def test_a_body_given_as_bytes_is_the_body_not_its_base64_text() -> None:
    from protocore.contracts.workspace import WorkspaceHit, WorkspaceUnit

    base = {"id": "u", "tenant_id": "t", "scope": "session", "scope_key": "k", "path": "p", "size_bytes": 3,
            "sha256": "x", "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"}
    for body in (b"abc", bytearray(b"abc")):
        assert WorkspaceUnit(**base, content=body).content == b"abc"
        assert WorkspaceUnit.model_validate({**base, "content": body}).content == b"abc"
        assert WorkspaceHit(unit={**base, "content": body}, score=1.0).unit.content == b"abc"
    assert WorkspaceUnit(**base, content="abc").content == b"abc"
    assert WorkspaceUnit(**base, content=b"\xff").model_dump_json().count("base64:/w==") == 1


def test_a_copy_with_a_body_given_as_bytes_keeps_the_bytes() -> None:
    from protocore.contracts.workspace import WorkspaceUnit

    unit = WorkspaceUnit(id="u", tenant_id="t", scope="session", scope_key="k", path="p", size_bytes=0, sha256="x",
                         created_at="2026-01-01T00:00:00Z", updated_at="2026-01-01T00:00:00Z")
    copied = unit.model_copy(update={"content": b"\xff", "path": "q"})
    assert copied.content == b"\xff" and copied.path == "q" and unit.content is None
    assert "content" in copied.model_fields_set


def test_an_update_the_unit_cannot_hold_is_the_limit_documented(answers) -> None:
    """``model_copy(update=)`` stores what it is given. The pin keeps a
    ``bytearray`` or text as the body unconverted, which a Rust value cannot
    (bytearray: ``ValueError``; text: read as the body it spells), and a value
    the crate's bounds refuse (``size_bytes=-5``) reads back and dumps in
    Python mode as given, while the JSON dump writes the previous value."""
    pin, wheel = answers
    assert wheel["workspace.unit.copy.bytearray.bare.dump"] == ["raised", "ValueError"]
    assert wheel["workspace.unit.copy.unvalidated.bare.dump"] == pin["workspace.unit.copy.unvalidated.bare.dump"]
    assert wheel["workspace.unit.copy.unvalidated.bare.json"] != pin["workspace.unit.copy.unvalidated.bare.json"]


def test_the_base_limits_are_loud_or_documented() -> None:
    """Known limits of the model base, not of these contracts: a class made
    with ``native_dataclass!`` takes no subclass, and a native model is not a
    ``pydantic.BaseModel`` and has no ``model_config``."""
    import pydantic
    from protocore.contracts.background import AgentRef
    from protocore.contracts.memory import ScopeRef

    with pytest.raises(TypeError):
        type("Sub", (AgentRef,), {})
    assert not issubclass(ScopeRef, pydantic.BaseModel)
    assert not hasattr(ScopeRef, "model_config")


def test_the_mutable_record_is_not_hashable_and_pickles_from_protocol_two() -> None:
    import pickle

    from protocore.contracts.background import TaskRecord

    record = TaskRecord("t", "s")
    with pytest.raises(TypeError):
        hash(record)
    for protocol in (0, 1):
        with pytest.raises(TypeError, match="__getstate__"):
            pickle.dumps(record, protocol)
    for protocol in range(2, pickle.HIGHEST_PROTOCOL + 1):
        assert pickle.loads(pickle.dumps(record, protocol)) == record
