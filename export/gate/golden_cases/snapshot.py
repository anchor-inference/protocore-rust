#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the snapshot chain, recorded on the reference.

The pin's ``protocore/contracts/snapshot.py`` imports only the standard
library, so it is loaded straight from the pinned checkout
(``PROTOCORE_PINNED_TREE``, else ``export/scripts/_upstream.pinned_tree()``).
Inputs:

* every payload of ``export/gate/snapshots/corpus.jsonl`` (recorded by
  ``export/gate/capture_snapshots.py`` from the pin's own tests) as it is;
* every engine snapshot of the corpus (version 11) brought back to the
  real shape of each older version - version 10 without a result's
  ``images``, version 6 with ``context_manager_pinned_tools``, version 5
  with ``pending_approval_tool_call_id`` and an intent record, version 3
  with the two allowances at the top level, version 1 without the field -
  and, separately, stamped with each older version as it is;
* hand-written edge cases (refusals, odd values the chain must hand on).

A derived input is not stored: a case names its corpus row and the edits
(``ops``) that make its input - ``["set", path, value]`` (replace in place,
or append a missing key) and ``["remove", path]`` - and every reader applies
the same edits. Each line of ``export/gate/golden/snapshot.jsonl``:
``{"case", "row" | "input", "ops", "sha256", "output"?}`` for a
migrated payload - the SHA-256 of ``migrate_snapshot``'s result as compact JSON (``json.dumps(out, ensure_ascii=False,
separators=(",", ":"))``), which fixes every value and every key order;
``output`` itself is kept when that JSON is short - or ``{"case", ...,
"error": {"type", "message"}}`` for a refusal. A reader also checks that
the input it handed over was left alone.

    python3 export/gate/golden_cases/snapshot.py --write   # record
    python3 export/gate/golden_cases/snapshot.py --check   # compare with the file
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import importlib.util
import json
import os
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[3]
CORPUS = ROOT / "export" / "gate" / "snapshots" / "corpus.jsonl"
OUT = ROOT / "export" / "gate" / "golden" / "snapshot.jsonl"
# Outputs whose compact JSON is at most this long are written out in full.
INLINE_OUTPUT_CHARS = 600
V2_KEYS = (
    "compact_checkpoint", "active_rule_paths", "discovered_rules", "session_grants",
    "profile_audit", "spans", "context_manager_pinned_tools", "skill_catalog_block_sha256",
)


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    import _upstream  # noqa: PLC0415

    return _upstream.pinned_tree()


def _load_pin():
    source = _pinned_tree() / "protocore" / "contracts" / "snapshot.py"
    spec = importlib.util.spec_from_file_location("_pinned_snapshot", source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def compact(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


# ---- edits ----------------------------------------------------------------


def apply_ops(payload: Any, ops: list) -> Any:
    out = copy.deepcopy(payload)
    for op in ops:
        *parents, last = op[1]
        node = out
        for step in parents:
            node = node[step]
        if op[0] == "set":
            node[last] = copy.deepcopy(op[2])
        elif op[0] == "remove":
            del node[last]
        else:
            raise ValueError(f"unknown edit {op[0]!r}")
    return out


class _Editor:
    """Records edits while applying them, so the recipe is the downcast."""

    def __init__(self, payload: dict) -> None:
        self.payload = copy.deepcopy(payload)
        self.ops: list = []

    def set(self, path: list, value: Any) -> None:
        self.ops.append(["set", path, value])
        self.payload = apply_ops(self.payload, [self.ops[-1]])

    def remove(self, path: list) -> None:
        self.ops.append(["remove", path])
        self.payload = apply_ops(self.payload, [self.ops[-1]])

    def results(self):
        history = self.payload.get("history")
        for i, message in enumerate(history if isinstance(history, list) else []):
            blocks = message.get("content_blocks") if isinstance(message, dict) else None
            for j, block in enumerate(blocks if isinstance(blocks, list) else []):
                if isinstance(block, dict) and block.get("kind") == "tool_result":
                    yield ["history", i, "content_blocks", j], block


def downcast(payload: dict, version: int) -> list:
    """The edits that bring a version-11 payload back to ``version``'s shape."""
    ed = _Editor(payload)
    if version <= 10:
        for path, block in list(ed.results()):
            if "images" in block:
                ed.remove([*path, "images"])
    if version <= 9 and "last_step_settings" in ed.payload:
        ed.remove(["last_step_settings"])
    if version <= 8:
        state = ed.payload.get("run_scoped_state")
        if isinstance(state, dict) and "recovery_budget" in state:
            ed.remove(["run_scoped_state", "recovery_budget"])
    if version <= 7 and "run_cause" in ed.payload:
        ed.remove(["run_cause"])
    if version <= 6:
        rows = ed.payload.get("discovered_tools")
        names = [row["name"] for row in sorted(rows, key=lambda row: row["last_used"])] \
            if isinstance(rows, list) else []
        ed.set(["context_manager_pinned_tools"], names)
        for key in ("discovered_tools", "deferred_tool_groups", "tool_group_rules_given",
                    "tool_group_rules_mark"):
            if key in ed.payload:
                ed.remove([key])
    if version <= 5:
        waits = ed.payload.get("pending_interrupts")
        first = waits[0] if isinstance(waits, list) and waits else None
        ed.set(["pending_approval_tool_call_id"], first["tool_call_id"] if first else None)
        if first is not None:
            state = "PENDING_APPROVAL" if first.get("kind") == "approval" else "PAUSED_ASK_USER"
            ed.set(["open_intents"], [{"tool_call_id": first["tool_call_id"],
                                       "tool_name": first.get("tool_name"), "state": state}])
        if "pending_interrupts" in ed.payload:
            ed.remove(["pending_interrupts"])
    if version <= 4:
        for path, block in list(ed.results()):
            for key in ("canonical_ref", "path"):
                if key in block:
                    ed.remove([*path, key])
    if version <= 3:
        state = ed.payload.get("run_scoped_state")
        state = state if isinstance(state, dict) else {}
        ed.set(["run_work_ledger"], state.get("run_work_ledger"))
        ed.set(["subagent_tree_budget"], state.get("subagent_tree_budget"))
        if "run_scoped_state" in ed.payload:
            ed.remove(["run_scoped_state"])
    if version <= 2 and "last_request_manifest" in ed.payload:
        ed.remove(["last_request_manifest"])
    if version <= 1:
        for key in (*V2_KEYS, "schema_version"):
            if key in ed.payload:
                ed.remove([key])
    else:
        ed.set(["schema_version"], version)
    return ed.ops


# ---- hand-written cases ---------------------------------------------------

BIG = 10**30
EDGE_CASES: list[tuple[str, Any]] = [
    ("not_a_mapping", ["run_id", "run-1"]),
    ("version_true", {"schema_version": True}),
    ("version_text", {"schema_version": "3"}),
    ("version_float", {"schema_version": 3.0}),
    ("version_null", {"schema_version": None}),
    ("version_zero", {"schema_version": 0}),
    ("version_negative", {"schema_version": -4}),
    ("version_newer", {"schema_version": 12}),
    ("version_huge", {"schema_version": BIG}),
    ("version_huge_negative", {"schema_version": -BIG}),
    ("versionless_empty", {}),
    ("current_empty", {"schema_version": 11}),
    ("v3_with_a_state_already", {"schema_version": 3, "run_scoped_state": {"x": 1},
                                 "run_work_ledger": {"a": 1}, "tail": True}),
    ("v4_odd_history", {"schema_version": 4, "history": [
        1, None, "m", {"content_blocks": None}, {"content_blocks": "x"},
        {"role": "tool", "content_blocks": [
            {"kind": "tool_result", "canonical_ref": "blob://1", "content": "c"},
            {"kind": "tool_result"}, {"kind": "text"}, {"kind": 5}, ["kind"], None]},
    ]}),
    ("v4_history_not_a_list", {"schema_version": 4, "history": {"a": 1}}),
    ("v5_parked_unicode", {"schema_version": 5, "pending_approval_tool_call_id": "вызов-☃"}),
    ("v5_parked_empty_awaiting", {"schema_version": 5, "state": "awaiting",
                                  "pending_approval_tool_call_id": ""}),
    ("v5_parked_not_text_awaiting", {"schema_version": 5, "state": "awaiting",
                                     "pending_approval_tool_call_id": 7}),
    ("v5_parked_not_text", {"schema_version": 5, "pending_approval_tool_call_id": ["c"]}),
    ("v5_intent_tool_name_odd", {"schema_version": 5, "pending_approval_tool_call_id": "c1",
                                 "open_intents": [
                                     "x", {"tool_call_id": "c0"},
                                     {"tool_call_id": "c1", "tool_name": 12.5, "state": None}]}),
    ("v5_intent_tool_name_int", {"schema_version": 5, "pending_approval_tool_call_id": "c1",
                                 "open_intents": [{"tool_call_id": "c1", "tool_name": 0,
                                                   "state": "PENDING_APPROVAL"}]}),
    ("v5_intent_tool_name_list", {"schema_version": 5, "pending_approval_tool_call_id": "c1",
                                  "open_intents": [{"tool_call_id": "c1",
                                                    "tool_name": ["a", 1, None, True, {"k": 1e-07}],
                                                    "state": "X"}]}),
    ("v5_intent_tool_name_big_float", {"schema_version": 5, "pending_approval_tool_call_id": "c1",
                                       "open_intents": [{"tool_call_id": "c1",
                                                         "tool_name": 1e16}]}),
    ("v5_intents_not_a_list", {"schema_version": 5, "pending_approval_tool_call_id": "c1",
                               "open_intents": {"tool_call_id": "c1"}}),
    ("v5_existing_interrupts_key", {"pending_interrupts": "old", "schema_version": 5,
                                    "pending_approval_tool_call_id": None}),
    ("v6_odd_pins", {"schema_version": 6, "context_manager_pinned_tools": [None, "A", 2, "B"],
                     "discovered_tools": "kept", "tool_group_rules_mark": "m"}),
    ("v6_pins_not_a_list", {"schema_version": 6, "context_manager_pinned_tools": "A"}),
    ("v8_state_not_a_mapping", {"schema_version": 8, "run_scoped_state": [1]}),
    ("v8_state_has_budget", {"schema_version": 8,
                             "run_scoped_state": {"recovery_budget": {"a": 1}, "z": 2}}),
    ("v10_history_none", {"schema_version": 10, "history": None}),
    ("v10_images_present", {"schema_version": 10, "history": [
        {"content_blocks": [{"kind": "tool_result", "images": ["i"], "content": "c"}]}]}),
]


def cases(pin) -> list[dict]:
    rows = [json.loads(line) for line in CORPUS.read_text(encoding="utf-8").splitlines()]
    out: list[dict] = []
    for index, row in enumerate(rows):
        payload = row["payload"]
        out.append({"case": f"row{index}", "row": index, "ops": []})
        if row["kind"] != "engine":
            continue
        for version in range(10, 0, -1):
            out.append({"case": f"row{index}:shape_v{version}", "row": index,
                        "ops": downcast(payload, version)})
        out.append({"case": f"row{index}:stamped_versionless", "row": index,
                    "ops": [["remove", ["schema_version"]]]})
        for version in range(1, 11):
            out.append({"case": f"row{index}:stamped_v{version}", "row": index,
                        "ops": [["set", ["schema_version"], version]]})
    for name, payload in EDGE_CASES:
        out.append({"case": f"edge:{name}", "input": payload, "ops": []})
    for case in out:
        payload = case["input"] if "input" in case else rows[case["row"]]["payload"]
        given = apply_ops(payload, case["ops"])
        before = compact(given)
        try:
            migrated = pin.migrate_snapshot(given)
        except Exception as error:  # noqa: BLE001 - the refusal is the answer
            case["error"] = {"type": type(error).__name__, "message": str(error)}
        else:
            text = compact(migrated)
            case["sha256"] = hashlib.sha256(text.encode()).hexdigest()
            if len(text) <= INLINE_OUTPUT_CHARS:
                case["output"] = migrated
        if compact(given) != before:
            raise SystemExit(f"{case['case']}: the reference changed its input")
    return out


def render(pin) -> str:
    return "".join(compact(case) + "\n" for case in cases(pin))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    args = parser.parse_args()
    text = render(_load_pin())
    if args.write:
        OUT.write_text(text, encoding="utf-8")
        print(f"wrote {OUT.relative_to(ROOT)}: {text.count(chr(10))} cases")
        return 0
    current = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
    if current != text:
        print(f"{OUT.relative_to(ROOT)} differs from what the pin answers; "
              "record it again with --write")
        return 1
    print(f"{OUT.relative_to(ROOT)}: {text.count(chr(10))} cases, the pin's answers")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
