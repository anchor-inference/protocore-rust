# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``del`` of a declared field on a mutable native model, against the pin.

Pydantic takes the name out of the instance dictionary and leaves
``model_fields_set`` alone. A read then says the attribute is not there, a dump
and ``repr`` leave the field out, ``==`` compares what is left, a copy and a
pickle carry the deletion, and an assignment or ``model_copy(update=)`` puts the
field back. The wheel answers the same questions as the pinned checkout.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

SCRIPT = textwrap.dedent(
    """
    import copy, pickle, re, sys, json
    if sys.argv[1] != "-":
        sys.path.insert(0, sys.argv[1])
    from protocore.contracts.resilience import RetryBudgetState as B
    from protocore.contracts.attempt_ledger import AttemptLedger as L
    out = {}
    def short(text):
        # the interpreter words an error of a native method with the class's qualified name
        return re.sub(r"'protocore\\.[a-z_.]+\\.(\\w+)' object", r"'\\1' object", text)
    def t(label, f):
        try:
            r = f()
            # a dict is compared as a set of pairs: a field put back lands last in Pydantic's
            # dictionary and in its place in the wheel's (documented in docs/native/types.md)
            if isinstance(r, dict):
                r = sorted(r.items())
            shown = repr(r).replace("TzInfo(0)", "datetime.timezone.utc").replace("TzInfo(UTC)", "datetime.timezone.utc")
            out[label] = ["ok", re.sub(r" at 0x[0-9a-f]+", "", shown)[:300]]
        except BaseException as e:
            out[label] = ["raised", type(e).__name__, short(str(e).splitlines()[0][:140]) if str(e) else ""]
    def mk(): return B(tokens=1.0, max_tokens=10.0, token_ratio=0.1, suppress_below_ratio=0.5)
    b = mk()
    t("del", lambda: delattr(b, "tokens"))
    t("del again", lambda: delattr(b, "tokens"))
    t("get", lambda: b.tokens)
    t("getattr default", lambda: getattr(b, "tokens", "dflt"))
    t("hasattr", lambda: hasattr(b, "tokens"))
    t("other get", lambda: b.max_tokens)
    t("dict", lambda: b.__dict__)
    t("vars keys", lambda: sorted(vars(b)))
    t("dump", lambda: b.model_dump())
    t("dump_json", lambda: b.model_dump_json())
    t("dump include", lambda: b.model_dump(include={"tokens"}))
    t("dump exclude_unset", lambda: b.model_dump(exclude_unset=True))
    t("dump exclude_defaults", lambda: b.model_dump(exclude_defaults=True))
    t("dump mode json", lambda: b.model_dump(mode="json"))
    t("fields_set", lambda: sorted(b.model_fields_set))
    t("repr", lambda: repr(b))
    t("str", lambda: str(b))
    t("eq same", lambda: b == b)
    t("eq fresh", lambda: b == mk())
    t("eq fresh rev", lambda: mk() == b)
    t("eq deleted twin", lambda: (lambda c: (delattr(c, "tokens"), c == b)[1])(mk()))
    t("ne", lambda: b != mk())
    t("copy", lambda: copy.copy(b).__dict__.keys())
    t("copy get", lambda: copy.copy(b).tokens)
    t("deepcopy", lambda: sorted(copy.deepcopy(b).__dict__))
    t("model_copy", lambda: sorted(b.model_copy().__dict__))
    t("model_copy update", lambda: sorted(b.model_copy(update={"tokens": 3.0}).__dict__))
    t("model_copy update other", lambda: sorted(b.model_copy(update={"max_tokens": 3.0}).__dict__))
    t("pickle", lambda: sorted(pickle.loads(pickle.dumps(b)).__dict__))
    t("pickle eq", lambda: pickle.loads(pickle.dumps(b)) == b)
    t("iter", lambda: list(iter(b)))
    t("dict()", lambda: dict(b))
    t("method deposit", lambda: b.deposit_success())
    t("method consume", lambda: b.consume_retry())
    t("method should", lambda: b.should_suppress_retry())
    t("threshold prop", lambda: b.suppress_threshold)
    t("validate_assignment set", lambda: setattr(b, "tokens", 2.0))
    t("get after set", lambda: b.tokens)
    t("fields_set after", lambda: sorted(b.model_fields_set))
    t("dump after set", lambda: b.model_dump())
    c = mk()
    t("del2", lambda: delattr(c, "max_tokens"))
    t("dump c", lambda: c.model_dump())
    t("suppress_threshold c", lambda: c.suppress_threshold)
    t("del unknown", lambda: delattr(mk(), "zz"))
    t("del property", lambda: delattr(mk(), "suppress_threshold"))
    t("del model_fields_set", lambda: delattr(mk(), "model_fields_set"))
    t("del private", lambda: delattr(L(run_id="r"), "_declared_order"))
    a = L(run_id="r")
    t("del run_id", lambda: delattr(a, "run_id"))
    t("a dump", lambda: a.model_dump())
    t("validate of dump", lambda: B.model_validate(b.__dict__))
    t("hash b", lambda: hash(b))
    t("model_post_init", lambda: B.model_validate(mk().model_dump()))
    t("del fields_set effect", lambda: (lambda x: (delattr(x, "tokens"), sorted(x.model_fields_set))[1])(B.full(max_tokens=3.0, token_ratio=1.0, suppress_below_ratio=0.5)))
    t("__eq__ different type", lambda: b == 1)
    t("model_dump_json after del max", lambda: c.model_dump_json())
    t("model_dump warnings", lambda: c.model_dump(warnings="error"))
    t("model_dump round_trip", lambda: c.model_dump(round_trip=True))
    from protocore.contracts.types import RunState as R
    def rs(): return R(run_id="r", tenant_id="t", status="running", current_turn=3, started_at="2026-01-02T03:04:05Z")
    r = rs()
    t("rs del", lambda: delattr(r, "current_turn"))
    t("rs get", lambda: r.current_turn)
    t("rs dump", lambda: r.model_dump())
    t("rs dump_json", lambda: r.model_dump_json())
    t("rs dump exclude", lambda: r.model_dump(exclude={"status"}))
    t("rs dump include", lambda: r.model_dump(include={"current_turn", "run_id"}))
    t("rs dump exclude dict", lambda: r.model_dump(exclude={"status": True}))
    t("rs repr", lambda: repr(r))
    t("rs eq twin", lambda: (lambda c: (delattr(c, "current_turn"), c == r)[1])(rs()))
    t("rs eq fresh", lambda: r == rs())
    t("rs copy dump", lambda: copy.copy(r).model_dump())
    t("rs model_copy dump", lambda: r.model_copy().model_dump())
    t("rs model_copy update", lambda: r.model_copy(update={"current_turn": 9}).model_dump())
    t("rs pickle dump", lambda: pickle.loads(pickle.dumps(r)).model_dump())
    t("rs pickle get", lambda: pickle.loads(pickle.dumps(r)).current_turn)
    t("rs deepcopy get", lambda: copy.deepcopy(r).current_turn)
    t("rs fields_set", lambda: sorted(r.model_fields_set))
    t("rs set back", lambda: (setattr(r, "current_turn", 5), r.current_turn, r.model_dump()["current_turn"]))
    t("rs del all optional", lambda: [delattr(r, n) for n in ("total_tokens_in", "current_turn")])
    t("rs dump after", lambda: sorted(r.model_dump()))
    t("rs validate of dump", lambda: type(R.model_validate(rs().model_dump())).__name__)
    q = L(run_id="r")
    t("a del attempts", lambda: delattr(q, "attempts"))
    t("a get attempts", lambda: q.attempts)
    t("a dump", lambda: q.model_dump())
    t("a repr", lambda: repr(q))
    t("a pickle dump", lambda: pickle.loads(pickle.dumps(q)).model_dump())
    t("a declare after del", lambda: (q.declare, True)[1])
    print(json.dumps(out))
    """
)


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _ask(tree: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    done = subprocess.run([sys.executable, "-P", "-c", SCRIPT, tree], capture_output=True, text=True, env=env)
    assert done.returncode == 0, done.stderr[-3000:]
    return json.loads(done.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    return _ask(str(_pinned_tree())), _ask("-")


def test_the_probe_asks_enough(answers) -> None:
    pin, wheel = answers
    assert len(pin) >= 80
    assert sorted(pin) == sorted(wheel)
    assert pin["del"] == ["ok", "None"]
    assert pin["get"][:2] == ["raised", "AttributeError"]


def test_a_deleted_field_answers_as_the_pin(answers) -> None:
    pin, wheel = answers
    wrong = {k: {"pin": pin[k], "wheel": wheel[k]} for k in pin if pin[k] != wheel[k]}
    assert not wrong, json.dumps(wrong, indent=1)[:5000]
