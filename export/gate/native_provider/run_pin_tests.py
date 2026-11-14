#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Run the pin's provider tests on the native provider.

The tests of ``tests/unit/providers`` and ``tests/scenarios`` that exercise
``OpenAICompatibleProvider`` are run from the pinned checkout, unchanged, on
the wheel built from this tree, with ``pin_plugin.py`` in front: every
provider the tests build is a ``NativeOpenAICompatibleProvider`` talking to a
``SocketFakeServer`` that serves the test's own ``FakeServer`` handler (see
the plugin for what a handler's answer or exception becomes on the socket).
Its connections are kept alive; the socket run fails when no request came on
a connection that had served one before (the provider's pool unexercised).

A node that passes is evidence the native provider does what the reference
does under that test. A node that does not is one of

* an *exception* (``pin_exceptions.toml``): the test reads something the
  native provider does not have (``provider._client``) or cannot be put on a
  socket (an ``httpx.DecodingError``); it names the node and says why, and
  at most a tenth of the nodes may be excepted;
* *blocked*: the node fails with ``UnbuiltError`` of a module another area
  has not built yet (context, tools, policies, the engine); it counts as red, not as
  an exception, and passes by itself when that port lands. A blocked node that
  passes, or fails for another reason, fails this check.

Exit 0: every node passes or is excepted. Exit 3: the same, and some are
blocked. Exit 1: anything else.

    python3 export/gate/native_provider/run_pin_tests.py [--venv DIR] [--rebuild]
"""
from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tomllib
import json
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(REPO / "export" / "scripts"))
from _upstream import pinned_tree  # noqa: E402

#: The pin's tests that build a provider over ``httpx.MockTransport``.
FILES = [
    "tests/unit/providers/test_openai_provider.py",
    "tests/unit/providers/test_openai_stream.py",
    "tests/unit/providers/test_openai_tool_images.py",
    "tests/unit/providers/test_openai_tokenize.py",
    "tests/unit/providers/test_spend.py",
    "tests/unit/providers/test_text_tool_calls.py",
    "tests/unit/providers/test_context_window.py",
    "tests/scenarios/test_openai_compat_run.py",
]
EXCEPTIONS = HERE / "pin_exceptions.toml"
CEILING = 0.10
#: How the provider reaches the test's fake server: over a socket, or through the test's own httpx client.
MODES = ["socket", "client"]
DEFAULT_VENV = REPO / "target" / "native-provider" / "venv"


def build_environment(venv: Path, rebuild: bool) -> Path:
    """A virtualenv on the lock with the wheel of this tree installed in it."""
    import run_upstream_tests as gate  # noqa: PLC0415

    environment = gate._environment()
    wheels = REPO / "target" / "native-provider" / "wheels"
    wheels.mkdir(parents=True, exist_ok=True)
    for old in wheels.glob("*.whl"):
        old.unlink()
    maturin = shutil.which("maturin")
    if not maturin:
        raise SystemExit("maturin is not on PATH")
    subprocess.check_call([maturin, "build", "--features", "gate", "-o", str(wheels)], cwd=REPO,
                          env={**os.environ, "CARGO_TARGET_DIR": str(REPO / "target")})
    wheel = next(wheels.glob("*.whl"))
    py = venv / "bin" / "python"
    if rebuild or not py.exists():
        gate._make_venv(venv, environment["python"], [str(wheel)])
    else:
        subprocess.check_call([shutil.which("uv") or "uv", "pip", "install", "-q", "--python", str(py),
                               "--no-deps", "--reinstall", str(wheel)])
    return py


def run_pytest(py: Path, tree: Path, mode: str) -> dict[str, tuple[str, str]]:
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PYTHON", "VIRTUAL_ENV"))}
    env.update({"PYTHONDONTWRITEBYTECODE": "1", "PYTHONPATH": str(HERE), "VIRTUAL_ENV": str(py.parent.parent),
                "PIN_MODE": mode})
    report = REPO / "target" / "native-provider" / f"pin-tests-{mode}.json"
    report.unlink(missing_ok=True)
    env["PIN_REPORT"] = str(report)
    cmd = [str(py), "-P", "-m", "pytest", "-q", "--tb=line", "-p", "pin_plugin", "-p", "no:cacheprovider",
           "--no-cov", "-o", "addopts=", *FILES]
    print("+ (cd", tree, "&&", " ".join(cmd), ")", flush=True)
    run = subprocess.run(cmd, cwd=tree, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    nodes: dict[str, tuple[str, str]] = {}
    if report.exists():
        nodes = {node: (status, message) for node, (status, message) in json.loads(report.read_text()).items()}
    (REPO / "target" / "native-provider" / f"pin-tests-{mode}.log").write_text(run.stdout, encoding="utf-8")
    print(run.stdout.splitlines()[-1] if run.stdout.strip() else "(no output)")
    counts = Path(str(report) + ".connections.json")
    if mode == "socket" and counts.exists():
        seen = json.loads(counts.read_text(encoding="utf-8"))
        print(f"socket: {seen['requests']} requests over {seen['connections']} connections, "
              f"{seen['reused']} on a reused one (keep-alive {'on' if seen['keep_alive'] else 'off'})")
        if seen["keep_alive"] and not seen["reused"]:
            nodes["<keep-alive>"] = ("FAILED", "no request reused a kept-alive connection: the pool is not exercised")
    if not nodes:
        sys.stdout.write(run.stdout[-3000:])
    return nodes


def judge(nodes: dict[str, tuple[str, str]], mode: str) -> int:
    data = tomllib.loads(EXCEPTIONS.read_text(encoding="utf-8"))
    excepted = {t: e["reason"] for e in data.get("exceptions", []) if mode in e.get("modes", MODES) for t in e["tests"]}
    blocked = {t: e["waits_on"] for e in data.get("blocked", []) for t in e["tests"]}
    problems: list[str] = []
    passed = sum(1 for status, _ in nodes.values() if status == "PASSED")
    for node, (status, message) in sorted(nodes.items()):
        if status == "PASSED":
            if node in excepted:
                problems.append(f"STALE   {node}: excepted but passes now")
            if node in blocked:
                problems.append(f"STALE   {node}: blocked on {blocked[node]} but passes now")
        elif node in excepted:
            continue
        elif node in blocked:
            if "not built yet" not in message:
                problems.append(f"WRONG   {node}: blocked on {blocked[node]} but fails for another reason: {message[:160]}")
        else:
            problems.append(f"FAILED  {node}: {message[:200]}")
    for node in sorted((set(excepted) | set(blocked)) - set(nodes)):
        problems.append(f"STALE   {node}: no such node")
    ratio = len(excepted) / max(1, len(nodes))
    if ratio > CEILING:
        problems.append(f"CEILING {len(excepted)} of {len(nodes)} nodes are excepted ({ratio:.0%} > {CEILING:.0%})")
    for line in problems:
        print(line)
    print(f"native-provider pin tests ({mode}): {len(nodes)} nodes, {passed} passed, {len(excepted)} excepted ({ratio:.1%}), "
          f"{len(blocked)} blocked, {len(problems)} problem(s)")
    if problems:
        return 1
    return 3 if blocked else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--venv", type=Path, default=DEFAULT_VENV)
    parser.add_argument("--rebuild", action="store_true", help="make the virtualenv again")
    args = parser.parse_args()
    tree = pinned_tree()
    py = build_environment(args.venv, args.rebuild)
    verdicts = [judge(run_pytest(py, tree, mode), mode) for mode in MODES]
    return 1 if 1 in verdicts else max(verdicts)


if __name__ == "__main__":
    raise SystemExit(main())
