# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The installed ``protocore/contracts/snapshot.py`` is a decoder a host can load on its own.

Before a host replaces its core, it reads every saved run with the candidate
core's snapshot decoder: it loads that one file, without the package, through
``importlib.util.spec_from_file_location`` in a bare interpreter
(``python -I -S -B``) and calls ``migrate_snapshot`` on each saved payload.
Daedalus does this in its update drain, and first refuses a file whose import
could run anything beyond the upcaster registry. ``import_is_pure`` below is
that check, copied verbatim from Daedalus's ``launcher/checkpoint_probe.py``
(the function of the same name); ``verify`` repeats the checks that probe
makes of each restored payload.

The tests run both on the file of the installed wheel: the purity check, and
a child interpreter that has no ``protocore`` on its path loading the file and
answering, payload by payload, what the pin's own module answers.
"""
from __future__ import annotations

import ast
import importlib.util
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

import protocore.contracts.snapshot as wheel

ROOT = Path(__file__).resolve().parents[3]
INSTALLED = Path(wheel.__file__)


# ---- copied from Daedalus: launcher/checkpoint_probe.py ---------------------


def import_is_pure(core_source: Path) -> None:
    """Reject a candidate decoder with executable module setup beyond its upcaster registry."""
    tree = ast.parse(core_source.read_text(encoding='utf-8'))
    if not any(isinstance(node, ast.ImportFrom) and node.module == '__future__'
               and any(alias.name == 'annotations' for alias in node.names) for node in tree.body):
        raise ValueError('the candidate decoder evaluates annotations while importing')
    allowed_imports = {'__future__', 'collections.abc', 'hashlib', 'typing'}
    for node in tree.body:
        if isinstance(node, ast.ImportFrom):
            if node.module not in allowed_imports:
                raise ValueError('the candidate decoder imports executable application code')
        elif isinstance(node, ast.Import):
            if any(alias.name not in allowed_imports for alias in node.names):
                raise ValueError('the candidate decoder imports executable application code')
        elif isinstance(node, (ast.FunctionDef, ast.ClassDef)):
            if node.decorator_list or any(isinstance(part, ast.Call) for part in (
                    node.bases if isinstance(node, ast.ClassDef) else node.args.defaults)):
                raise ValueError('the candidate decoder has executable module decorators')
            if isinstance(node, ast.ClassDef):
                for member in node.body:
                    if isinstance(member, (ast.FunctionDef, ast.AsyncFunctionDef)):
                        if any(not isinstance(decorator, ast.Name) or decorator.id != 'property'
                               for decorator in member.decorator_list) or any(
                                   isinstance(default, ast.Call) for default in member.args.defaults):
                            raise ValueError('the candidate decoder has executable class decorators')
                    elif not (isinstance(member, ast.Expr) and isinstance(member.value, ast.Constant)
                              and isinstance(member.value.value, str)):
                        raise ValueError('the candidate decoder has executable class setup')
        elif isinstance(node, (ast.Assign, ast.AnnAssign)):
            value = node.value
            calls = [part for part in ast.walk(value) if isinstance(part, ast.Call)] if value else []
            if calls and not (len(calls) == 1 and isinstance(value, ast.Call)
                              and isinstance(value.func, ast.Name) and value.func.id == 'UpcasterRegistry'):
                raise ValueError('the candidate decoder has executable module assignments')
        elif isinstance(node, ast.Expr):
            value = node.value
            if isinstance(value, ast.Constant) and isinstance(value.value, str):
                continue
            if (isinstance(value, ast.Call) and isinstance(value.func, ast.Attribute)
                    and isinstance(value.func.value, ast.Name) and value.func.value.id == 'UPCASTERS'
                    and value.func.attr == 'register' and len(value.args) == 2
                    and isinstance(value.args[0], ast.Constant) and isinstance(value.args[1], ast.Name)):
                continue
            raise ValueError('the candidate decoder has executable module statements')
        else:
            raise ValueError('the candidate decoder has unsupported module setup')


def verify(module: Any, entries: list[dict]) -> None:
    """The probe's checks of each restored payload (``verify`` there, after the load)."""
    for entry in entries:
        saved = module.migrate_snapshot(json.loads(entry['snapshot']))
        if (saved.get('run_id') != entry['run_id'] or saved.get('session_id') != entry['session_id']
                or saved.get('tenant_id') != entry['tenant_id'] or not saved.get('model_name')
                or saved.get('background_task_ids')):
            raise ValueError('the candidate cannot restore the checkpoint identity or side effects')
        intents = saved.get('open_intents') or []
        if (not isinstance(intents, list) or any(not isinstance(intent, dict)
                or intent.get('state') == 'DISPATCHED' or intent.get('outcome') == 'unknown'
                for intent in intents)):
            raise ValueError('the candidate cannot confirm the checkpoint tool outcomes')


# ---- the pin, for the answers -----------------------------------------------


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


PIN_FILE = _pinned_tree() / "protocore" / "contracts" / "snapshot.py"


def _load(name: str, source: Path) -> Any:
    spec = importlib.util.spec_from_file_location(name, source)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# A run the host parked, at every version the chain reads, and payloads it
# must refuse: what a host's store can hold.
_PARKED = {"run_id": "parked", "tenant_id": "tenant", "session_id": "session", "model_name": "model",
           "history": [{"role": "tool", "content_blocks": [{"kind": "tool_result", "content": "ok"}]}]}
PAYLOADS: list[Any] = [
    {k: v for k, v in _PARKED.items()},
    *({**_PARKED, "schema_version": version} for version in range(1, 12)),
    {**_PARKED, "schema_version": 5, "pending_approval_tool_call_id": "call-1",
     "open_intents": [{"tool_call_id": "call-1", "tool_name": "shell", "state": "PENDING_APPROVAL"}]},
    {**_PARKED, "schema_version": 5, "pending_approval_tool_call_id": "call-1",
     "open_intents": [{"tool_call_id": "call-1", "tool_name": "ask", "state": "PAUSED_ASK_USER"}]},
    {**_PARKED, "schema_version": 3, "run_work_ledger": {"spent": 3}, "subagent_tree_budget": {"n": 1}},
    {**_PARKED, "schema_version": 6, "context_manager_pinned_tools": ["a", "b"]},
    {**_PARKED, "schema_version": 5, "state": "awaiting"},
    {**_PARKED, "schema_version": 12},
    {**_PARKED, "schema_version": 0},
    {**_PARKED, "schema_version": True},
    {**_PARKED, "schema_version": "11"},
    ["not", "a", "mapping"],
]

# Run in a bare interpreter, as the host's probe runs: no site, no
# environment, and protocore nowhere on the path.
_CHILD = r"""
import importlib.util, json, sys
assert "protocore" not in sys.modules
try:
    import protocore  # noqa: F401
except ImportError:
    pass
else:
    raise SystemExit("protocore is importable in the child: " + protocore.__file__)
spec = importlib.util.spec_from_file_location("candidate_snapshot_contract", sys.argv[1])
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
out = []
for payload in json.load(sys.stdin):
    try:
        out.append(["ok", module.migrate_snapshot(payload)])
    except Exception as error:
        out.append(["raised", type(error).__name__, str(error)])
print(json.dumps({"modules": sorted(m for m in sys.modules if m.startswith("protocore")), "out": out}))
"""


def _answer(module: Any, payload: Any) -> list:
    try:
        return ["ok", module.migrate_snapshot(payload)]
    except Exception as error:  # noqa: BLE001 - the refusal is the answer
        return ["raised", type(error).__name__, str(error)]


def test_the_installed_decoder_passes_the_hosts_purity_check() -> None:
    import_is_pure(INSTALLED)


def test_the_check_refuses_a_decoder_that_imports_the_extension(tmp_path: Path) -> None:
    """The check is the host's, not a weaker one: the wheel's earlier file is refused."""
    native = tmp_path / "snapshot.py"
    native.write_text("from __future__ import annotations\n"
                      "from protocore._rs.contracts.snapshot import migrate_snapshot as migrate_snapshot\n",
                      encoding="utf-8")
    with pytest.raises(ValueError, match="imports executable application code"):
        import_is_pure(native)


def test_the_installed_decoder_is_the_pins_file() -> None:
    assert INSTALLED.read_bytes() == PIN_FILE.read_bytes()


def test_the_installed_decoder_loads_without_the_package_and_answers_as_the_pin() -> None:
    child = subprocess.run(
        [sys.executable, "-I", "-S", "-B", "-c", _CHILD, str(INSTALLED)],
        input=json.dumps(PAYLOADS), capture_output=True, text=True, cwd="/", env={"PYTHONUTF8": "1"},
        timeout=60,
    )
    assert child.returncode == 0, child.stderr[-2000:]
    found = json.loads(child.stdout)
    assert found["modules"] == []
    pin = _load("_pinned_snapshot_for_purity", PIN_FILE)
    expected = json.loads(json.dumps([_answer(pin, payload) for payload in PAYLOADS]))
    assert found["out"] == expected
    assert sum(1 for answer in expected if answer[0] == "raised") == 6


def test_the_hosts_probe_reads_a_parked_run_with_the_installed_decoder() -> None:
    """The probe's own sequence: the check, the standalone load, the checks of each payload."""
    import_is_pure(INSTALLED)
    module = _load("candidate_snapshot_contract", INSTALLED)
    entries = [{"run_id": "parked", "tenant_id": "tenant", "session_id": "session",
                "snapshot": json.dumps({**_PARKED, "schema_version": version})} for version in (1, 7, 11)]
    verify(module, entries)
    with pytest.raises(module.SnapshotSchemaError, match="newer build"):
        verify(module, [{**entries[0], "snapshot": json.dumps({**_PARKED, "schema_version": 12})}])
