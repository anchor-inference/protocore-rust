#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the two delegation budgets, recorded on the reference.

The two modules of the pin import only the standard library, so they are
loaded straight from the pinned checkout (``PROTOCORE_PINNED_TREE``, else
``export/scripts/_upstream.pinned_tree()``, which honours
``PROTOCORE_PINNED_DIR``). It writes ``export/gate/golden/budgets.jsonl``: one
JSON object per line, ``{"case", "kind", "args", "ops", "observed"}``. Each case is a
script of operations on one object of the pin and what the pin answered
after every operation; ``crates/protocore/tests/golden_budgets.rs`` replays
the same scripts on the crate and compares every answer.

``kind = "ledger"``: a ``RunWorkLedger``; operations ``reserve``,
``charge``, ``refusal``, ``snapshot`` (``to_snapshot``), ``restore``
(``from_snapshot`` of a given mapping), ``summary``, ``has_charged``,
``as_count``.

``kind = "tree"``: a ``SubagentTreeBudget`` on an event loop; operations
``acquire <tag>`` (a task awaiting ``_acquire_slot``), ``release`` (one
``_release_slot``), ``cancel <tag>`` (cancel that task), ``release_cancel
<tag>`` (a release and, before the loop runs, the cancellation of that
task). After each operation the loop runs until nothing is ready, and the
observation is the tags holding a slot, ``in_use``, and the semaphore's
counter and ``locked()``.

    python export/gate/golden_cases/budgets.py --write   # record
    python export/gate/golden_cases/budgets.py --check   # compare with the file
"""
from __future__ import annotations

import argparse
import asyncio
import importlib.util
import json
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
OUT = ROOT / "export" / "gate" / "golden" / "budgets.jsonl"


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    # The gate's own lookup: honours PROTOCORE_PINNED_DIR and checks the tree
    # out when it is missing or differs from the commit.
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    import _upstream  # noqa: PLC0415

    return _upstream.pinned_tree()


def _load(relative: str):
    source = _pinned_tree() / "protocore" / relative
    if not source.is_file():
        raise SystemExit(f"the pin's {relative} is not at {source}; set PROTOCORE_PINNED_TREE")
    spec = importlib.util.spec_from_file_location("_pinned_" + source.stem, source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


_work = _load("runtime/run_work_budget.py")
_tree = _load("runtime/subagent_budget.py")
RunWorkLedger = _work.RunWorkLedger
_as_count = _work._as_count
SubagentTreeBudget = _tree.SubagentTreeBudget

LEDGER_CASES = [
    ("runs_cap_all_or_nothing", {"max_child_runs": 3, "max_tokens": 0}, [
        ["reserve", 2, None], ["reserve", 2, None], ["reserve", 1, None], ["reserve", 1, None],
        ["reserve", 0, None], ["reserve", -3, None], ["refusal", 1], ["refusal", 0], ["summary"],
    ]),
    ("call_ids_charge_once", {"max_child_runs": 2, "max_tokens": 0}, [
        ["reserve", 1, "c1"], ["reserve", 1, "c1"], ["has_charged", "c1"], ["has_charged", "c9"],
        ["reserve", 2, "c2"], ["reserve", 1, "c3"], ["reserve", 1, "c3"], ["reserve", 1, "c4"],
        ["snapshot"],
    ]),
    ("tokens_refuse_delegation", {"max_child_runs": 0, "max_tokens": 100}, [
        ["charge", 60, -5], ["refusal", 1], ["reserve", 5, None], ["charge", 20, 20],
        ["refusal", 1], ["reserve", 1, "x"], ["summary"], ["snapshot"],
    ]),
    ("both_caps", {"max_child_runs": 4, "max_tokens": 50}, [
        ["reserve", 3, "a"], ["refusal", 2], ["charge", 49, 0], ["reserve", 1, "b"],
        ["charge", 0, 1], ["reserve", 1, "c"], ["reserve", 1, "a"], ["summary"], ["snapshot"],
    ]),
    ("negative_caps_are_unlimited", {"max_child_runs": -4, "max_tokens": -1}, [
        ["reserve", 1000, None], ["charge", 10 ** 9, 10 ** 9], ["refusal", 7], ["summary"],
        ["snapshot"],
    ]),
    ("snapshot_coercion", {"max_child_runs": 1, "max_tokens": 1}, [
        ["restore", {"max_child_runs": 5, "max_tokens": 0, "child_runs_started": 2,
                     "tokens_charged": 9, "charged_call_ids": ["b", "a"]}],
        ["restore", {"max_child_runs": True, "max_tokens": -7, "child_runs_started": 2.5,
                     "tokens_charged": "3", "charged_call_ids": ["x", 3, None]}],
        ["restore", {"charged_call_ids": "abc"}],
        ["restore", {}],
        ["as_count", True], ["as_count", -3], ["as_count", 7], ["as_count", 1.0], ["as_count", None],
    ]),
]

TREE_CASES = [
    ("fifo_hand_off", {"cap": 1, "in_use": 0}, [
        ["acquire", "a"], ["acquire", "b"], ["acquire", "c"], ["release"], ["release"],
        ["release"], ["release"],
    ]),
    ("cancel_pending_waiter", {"cap": 2, "in_use": 0}, [
        ["acquire", "a"], ["acquire", "b"], ["acquire", "c"], ["acquire", "d"],
        ["cancel", "c"], ["release"], ["release"], ["release"],
    ]),
    ("granted_then_cancelled_passes_on", {"cap": 1, "in_use": 0}, [
        ["acquire", "a"], ["acquire", "b"], ["acquire", "c"], ["release_cancel", "b"],
        ["release"], ["release"],
    ]),
    ("rebuilt_with_slots_taken", {"cap": 3, "in_use": 2}, [
        ["acquire", "a"], ["acquire", "b"], ["release"], ["release"], ["release"],
    ]),
    ("over_taken", {"cap": 2, "in_use": 5}, [
        ["acquire", "a"], ["release"], ["release"], ["release"],
    ]),
    ("unlimited", {"cap": 0, "in_use": 0}, [
        ["acquire", "a"], ["acquire", "b"], ["release"], ["release"], ["release"],
    ]),
]


def _grant(grant) -> dict:
    return {"requested": grant.requested, "granted": grant.granted, "reason": grant.reason,
            "remaining": grant.remaining, "refused": grant.refused,
            "fully_granted": grant.fully_granted}


def _ledger_case(args: dict, ops: list) -> list:
    ledger = RunWorkLedger(**args)
    observed = []
    for op in ops:
        name = op[0]
        if name == "reserve":
            observed.append(_grant(ledger.reserve_child_runs(op[1], call_id=op[2])))
        elif name == "charge":
            ledger.charge_tokens(input_tokens=op[1], output_tokens=op[2])
            observed.append(ledger.tokens_charged)
        elif name == "refusal":
            observed.append(ledger.delegation_refusal_reason(op[1]))
        elif name == "snapshot":
            observed.append(ledger.to_snapshot())
        elif name == "restore":
            ledger = RunWorkLedger.from_snapshot(op[1])
            observed.append(ledger.to_snapshot())
        elif name == "summary":
            observed.append(ledger.spent_summary())
        elif name == "has_charged":
            observed.append(ledger.has_charged(op[1]))
        elif name == "as_count":
            observed.append(_as_count(op[1]))
        else:
            raise SystemExit(f"unknown ledger operation {name}")
    return observed


async def _settle() -> None:
    for _ in range(10):
        await asyncio.sleep(0)


async def _tree_case(args: dict, ops: list) -> list:
    budget = SubagentTreeBudget(args["cap"], in_use=args["in_use"])
    tasks: dict[str, asyncio.Task] = {}
    holders: list[str] = []

    def make(tag: str) -> asyncio.Task:
        async def take() -> None:
            await budget._acquire_slot()
            holders.append(tag)
        return asyncio.get_running_loop().create_task(take())

    observed = []
    for op in ops:
        name = op[0]
        if name == "acquire":
            tasks[op[1]] = make(op[1])
        elif name == "release":
            budget._release_slot()
        elif name == "cancel":
            tasks[op[1]].cancel()
        elif name == "release_cancel":
            budget._release_slot()
            tasks[op[1]].cancel()
        else:
            raise SystemExit(f"unknown tree operation {name}")
        await _settle()
        semaphore = budget._semaphore
        observed.append({
            "holders": list(holders),
            "in_use": budget.in_use,
            "value": None if semaphore is None else semaphore._value,
            "locked": None if semaphore is None else semaphore.locked(),
        })
    for task in tasks.values():
        task.cancel()
    await _settle()
    return observed


def cases() -> list[dict]:
    out = []
    for case, args, ops in LEDGER_CASES:
        out.append({"case": case, "kind": "ledger", "args": args, "ops": ops,
                    "observed": _ledger_case(args, ops)})
    for case, args, ops in TREE_CASES:
        out.append({"case": case, "kind": "tree", "args": args, "ops": ops,
                    "observed": asyncio.run(_tree_case(args, ops))})
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    args = parser.parse_args()
    text = "".join(json.dumps(case, sort_keys=False) + "\n" for case in cases())
    if args.write:
        OUT.parent.mkdir(parents=True, exist_ok=True)
        OUT.write_text(text, encoding="utf-8")
        print(f"wrote {OUT} ({text.count(chr(10))} cases)")
        return 0
    if OUT.read_text(encoding="utf-8") != text:
        print(f"{OUT} is not what the reference answers now", file=sys.stderr)
        return 1
    print(f"{OUT}: matches the reference")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
