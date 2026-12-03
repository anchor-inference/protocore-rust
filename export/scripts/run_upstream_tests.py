#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Run the upstream test suite at the pin on the reference package and on the wheel.

Both runs read the tests from one git checkout of the pinned commit
(``export/pinned/<sha>/``, see ``_upstream.py``) and run in two virtual
environments built from one lock (``export/gate/requirements.lock``) on the
interpreter ``export/gate/reference_env.toml`` names: the reference with the
pinned package installed from the checkout, the wheel's with the wheel built
from this tree and nothing else of protocore.

1. **Reference.** The pinned package must reproduce the upstream result: on
   the whole suite 5 422 passed, 139 skipped, 0 failed, 0 errors (5 561
   nodes); on part of it, no failure and no error. Otherwise the run stops:
   a wheel is not compared with a reference that does not hold.
2. **Wheel.** ``maturin build``, a fresh venv, then checks on what was
   installed: ``protocore`` is the wheel's, ``protocore._rs`` is the shared
   object the wheel's RECORD names (sha256 compared), no ``_native*.so`` sits
   in the package, ``protocore._native`` is the facade's ``.py``, and every
   facade module imports. The binding's own tests (``crates/protocore-py/tests``)
   run there too. That wheel carries the bridge's test aids (feature
   ``gate``); the wheel a release ships is built too, without any feature,
   and checked the same way, for the absence of the test aids, with the
   binding's tests and with the must-run nodes.
3. **Wheel run.** The same suite, with ``_gate_plugin.py`` recording one
   outcome per node: passed, failed, error, skipped, or ``stub`` when the
   exception's chain holds ``protocore._rs.UnbuiltError`` or when the node
   passed but used a stand-in on the way (the extension's ``unbuilt_hits``
   moved: a swallowed ``UnbuiltError``, a hash lookup). A file or directory
   that fails to collect stands for every reference node under it, as ``stub``
   when its error is an ``UnbuiltError`` and as an error otherwise. A pass
   during which the test read the pin's sources, the facade's ``.py`` files or
   ran ``git`` is ``source_shape``, not ``passed``: it says nothing about the
   wheel's code (``_gate_plugin.py`` says how reads are seen). A pass that
   reached a stand-in without using it (``x is not None``), that read a value
   its module computed from one at import, whose fixture of a wider scope or
   whose test module used one, or whose child Python did, is ``stub``; a pass
   that started a Python that sent no report back is ``spawned_python``. For
   that the venv gets ``_gate_child.py`` with a ``.pth``, so every Python a
   test starts reports and imports ``protocore`` from the wheel only. The
   block counts these per area; they are not passes of the differential.
   Then every pass is run again twice, with every stand-in of the facade
   bound to ``None`` and with every stand-in deleted (``_identity_rerun``):
   a pass that does not pass then, and passes on a control rerun without
   the swap, depended on a stand-in by identity (``hasattr``,
   ``getattr(m, "x", None)``, ``sys.modules[...]``, a default argument, a
   class attribute, a value computed at import) and is ``stub``. The block
   says how many and how long the reruns took.
   The wheel's ``QueryEngine``, once built, must have
   ``protocore._rs.QueryEngineCore`` in its MRO.
4. **Native path.** The reference run notes, per node, which turn functions
   ran (``sys.monitoring``; ``_gate_plugin._TURN_FUNCTIONS``); the wheel run
   notes how ``protocore._rs.runtime_info()`` moved, when the extension has
   it. A node that drove a turn on the reference and passes on the wheel
   must have moved ``drives_native``; a node that moved ``drives_total``
   more than ``drives_native`` drove a turn that was not native. Either is a
   failure. ``target/upstream-gate/gate-trace.jsonl`` has both per node.
5. **Comparison.** The wheel's node ids against the reference's, as sets:
   a reference node the wheel neither ran nor accounted for is ``missing``, a
   wheel node the reference does not have is ``extra``. Results are grouped by
   area (``export/gate/subsets.d``).

The block at the end says ``PASS`` when every node the reference passes passes
on the wheel, the 139 nodes the reference skips for want of the native
extension pass too, and no stand-in is left; ``RED`` when the run is honest -
reference reproduced, every module imports, nothing missing or extra, every
collection error an ``UnbuiltError``, the checkout untouched, the wheel built
from a committed tree with nothing untracked - and the only nodes short of a
pass are of the kinds ``ACCEPTED_RED`` lists: ``source_shape`` passes and
failures a native exception's ``expect`` names; ``FAIL`` otherwise, which
includes every open failure, a node the reference passes that does not pass
(a ``stub`` node too), a must-run node that does not pass, a node skipped
where the reference ran it (``upstream_verdict``). A stand-in the facade
still holds that no node ran into is accepted too (``facade_stand_ins``).
Exit codes: 0 PASS, 3 RED, 1 FAIL.

``PROTOCORE_UPSTREAM_REV`` runs the same suite against another commit; such
a run is not a gate, says so, and exits 2.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
import tomllib
import zipfile
from collections import Counter
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import _gate_build  # noqa: E402
import gate_dist_stub  # noqa: E402
import _gate_shards  # noqa: E402
from _subsets import load as load_subsets  # noqa: E402
from _upstream import UPSTREAM_FILE, pin, pinned_tree, require_held, tree_commit, tree_differences  # noqa: E402

GATE_DIR = REPO_ROOT / "target" / "upstream-gate"


def _keep_binding_output(binding, name: str) -> list[str]:
    """Write the binding tests' whole output beside the gate's logs and give
    back the lines that name a failing node, so a red run says which one."""
    GATE_DIR.mkdir(parents=True, exist_ok=True)
    (GATE_DIR / f"binding-{name}.log").write_text(binding.stdout + binding.stderr, encoding="utf-8")
    return [line for line in binding.stdout.splitlines() if line.startswith(("FAILED ", "ERROR "))]


#: How many failing binding tests a verdict block names; the rest are in the log.
BINDING_NAMED = 30


def _log_binding_failures(wheel: list[str], release: list[str]) -> None:
    """Name the failing binding tests inside a verdict block, so the block a
    gate prints says which test failed and where its output is."""
    for name, lines in (("wheel", wheel), ("release", release)):
        for line in lines[:BINDING_NAMED]:
            log(f"binding     {name}: {line}")
        if len(lines) > BINDING_NAMED:
            log(f"binding     {name}: ... {len(lines) - BINDING_NAMED} more")
        if lines:
            log(f"binding     {name}: output in {(GATE_DIR / f'binding-{name}.log').relative_to(REPO_ROOT)}")
#: Cargo features of protocore-py the gate's wheel is built with.
GATE_WHEEL_FEATURES = "gate"
ENV_FILE = REPO_ROOT / "export" / "gate" / "reference_env.toml"
LOCK = REPO_ROOT / "export" / "gate" / "requirements.lock"
SOURCE_MAP = REPO_ROOT / "export" / "SOURCE_MAP.toml"
BINDING_TESTS = REPO_ROOT / "crates" / "protocore-py" / "tests"
# What the whole suite gives at the pin in the reference environment.
EXPECTED_REFERENCE = {"nodes": 5561, "passed": 5422, "skipped": 139, "failed": 0, "error": 0}
# The nodes the reference skips because the native extension is not installed.
MUST_RUN_FILE = "tests/unit/runtime/test_token_counting_parity.py"

#: Seconds one node (setup, call and teardown) may run before the plugin
#: interrupts it and fails it; the slowest node of the pinned suite takes a
#: few seconds, so a node past this is a turn that does not end.
NODE_TIMEOUT_SECONDS = 300.0
#: While a timed-out node still runs, the interruption is raised again this
#: often (something on the way may have swallowed the first one).
NODE_TIMEOUT_REPEAT_SECONDS = 1.0
#: A node still running this long after its timeout is stuck outside
#: Python: the run ends with every thread's stack in ``<summary>.stacks``.
NODE_TIMEOUT_GRACE_SECONDS = 60.0

UNIT_OUTCOMES = ("passed", "source_shape", "spawned_python", "failed", "error", "stub", "skipped", "missing")
CHILD_HOOK = SCRIPTS / "_gate_child.py"


def log(text: str) -> None:
    print(text, flush=True)


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _environment() -> dict:
    env = tomllib.loads(ENV_FILE.read_text(encoding="utf-8"))
    env["lock_sha256"] = _sha256(LOCK)
    return env


def _clean_env(venv: Path) -> dict[str, str]:
    env = os.environ.copy()
    env["VIRTUAL_ENV"] = str(venv)
    env["PATH"] = os.pathsep.join([str(venv / "bin"), env.get("PATH", "")])
    for key in ("PYTHONHOME", "CONDA_PREFIX", "PYTHONPATH", "PYTHONPYCACHEPREFIX", "PYTHONSTARTUP"):
        env.pop(key, None)
    # Neither run may leave bytecode in the pinned checkout.
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return env


def _make_venv(venv: Path, python: str, extra: list[str]) -> Path:
    """A fresh venv on ``python`` with the lock installed, then ``extra``."""
    uv = shutil.which("uv")
    if not uv:
        raise SystemExit("uv is not on PATH; the gate builds its environments with it")
    shutil.rmtree(venv, ignore_errors=True)
    subprocess.check_call([uv, "venv", "-q", "--python", python, str(venv)])
    py = venv / "bin" / "python"
    subprocess.check_call([uv, "pip", "install", "-q", "--python", str(py), "--require-hashes", "-r", str(LOCK)])
    if extra:
        subprocess.check_call([uv, "pip", "install", "-q", "--python", str(py), "--no-deps", *extra])
    return py


def _site_packages(py: Path, env: dict[str, str]) -> Path:
    out = subprocess.check_output([str(py), "-c", "import sysconfig; print(sysconfig.get_paths()['purelib'])"],
                                  text=True, env=env)
    return Path(out.strip()).resolve()


def _versions(py: Path, env: dict[str, str]) -> str:
    probe = (
        "import sys, pytest, pytest_asyncio, httpx, pydantic, jinja2\n"
        "print('python', sys.version.split()[0], 'pytest', pytest.__version__, 'pytest-asyncio',"
        " pytest_asyncio.__version__, 'httpx', httpx.__version__, 'pydantic', pydantic.VERSION,"
        " 'jinja2', jinja2.__version__)"
    )
    return subprocess.check_output([str(py), "-P", "-c", probe], text=True, env=env).strip()


def _pytest(py: Path, env: dict[str, str], root: Path, mode: str, tests: list[str], extra: dict,
            name: str | None = None, output: list[str] | None = None) -> dict:
    """Run the suite from ``root`` with the gate plugin; return its summary.

    ``output`` is a list when several runs go at once: pytest's output is
    appended to it, and its owner prints the lists in order afterwards.
    """
    GATE_DIR.mkdir(parents=True, exist_ok=True)
    summary = GATE_DIR / f"{name or mode}-summary.json"
    spec = GATE_DIR / f"{name or mode}-spec.json"
    summary.unlink(missing_ok=True)
    stacks = Path(str(summary) + ".stacks")
    stacks.unlink(missing_ok=True)
    timeouts = {"node_timeout": NODE_TIMEOUT_SECONDS, "node_timeout_repeat": NODE_TIMEOUT_REPEAT_SECONDS,
                "node_timeout_grace": NODE_TIMEOUT_GRACE_SECONDS}
    spec.write_text(json.dumps({"mode": mode, "summary": str(summary), **timeouts, **extra}, indent=1),
                    encoding="utf-8")
    run_env = dict(env)
    run_env["PROTOCORE_GATE_SPEC"] = str(spec)
    # Only the plugin's directory goes on the path, never this tree's python/.
    run_env["PYTHONPATH"] = str(SCRIPTS)
    # -P keeps the working directory (the pinned root, which holds the pinned
    # package) off sys.path for the wheel; pytest adds the root itself for the
    # test packages, after the plugin has imported protocore from the wheel.
    cmd = [str(py), *(["-P"] if mode == "wheel" else []), "-m", "pytest", "-q", "-p", "_gate_plugin",
           "-p", "no:cacheprovider", "--no-cov", "--continue-on-collection-errors", *tests]
    log("+ (cd " + str(root) + " && " + " ".join(cmd) + ")")
    proc = subprocess.run(cmd, cwd=str(root), env=run_env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True)
    if output is None:
        sys.stdout.write(proc.stdout)
        sys.stdout.flush()
    else:
        output.append(proc.stdout)
    status = proc.returncode
    if not summary.exists():
        # A conftest of a directory named on the command line is loaded before
        # the session starts, and pytest stops when it does not import. That
        # directory is then one collection error, like any other.
        marker = "ImportError while loading conftest '"
        if mode == "wheel" and marker in proc.stdout:
            conftest = Path(proc.stdout.split(marker, 1)[1].split("'", 1)[0])
            where = conftest.parent.relative_to(root).as_posix()
            unbuilt = "protocore._rs.UnbuiltError" in proc.stdout
            return {"mode": mode, "status": status, "collected": [], "outcomes": {}, "touched_stub": [],
                    "passed_touching_stub": [], "source_reads": {}, "parametrized_by_stand_in": [],
                    "params": {}, "stub_reasons": {}, "stub_names": {}, "failure_text": {}, "spawned_python": {},
                    "collect_taint": {}, "problems": [], "unbuilt_hits": 0,
                    "collection_errors": {where: {"unbuilt": unbuilt, "error": f"conftest {conftest.name} does not import"}}}
        if stacks.exists() and stacks.stat().st_size:
            raise SystemExit(f"pytest exited {status} on the {mode} without a summary: a node was stuck "
                             f"{NODE_TIMEOUT_GRACE_SECONDS:g} s past its {NODE_TIMEOUT_SECONDS:g} s timeout; "
                             f"the stacks of its threads are in {stacks}")
        raise SystemExit(f"pytest exited {status} on the {mode} without a summary")
    data = json.loads(summary.read_text(encoding="utf-8"))
    data["status"] = status
    for nodeid in data.get("timed_out", {}):
        log(f"timed out   {mode}: {nodeid} ran past {NODE_TIMEOUT_SECONDS:g} s and failed")
    return data


def _pytest_all(py: Path, env: dict[str, str], root: Path, mode: str, tests: list[str], extra: dict,
                name: str | None = None, output: list[str] | None = None) -> dict:
    """``_pytest``, run again without the paths under a conftest that stopped pytest."""
    merged: dict | None = None
    remaining = list(tests)
    while remaining:
        data = _pytest(py, env, root, mode, remaining, extra, name, output)
        if merged is None:
            merged = data
        else:
            merged = _gate_shards.merge([merged, data])
        if data["collected"] or len(data["collection_errors"]) != 1 or data.get("outcomes"):
            break
        (stopped,) = data["collection_errors"]
        left = [t for t in remaining if not (t == stopped or t.startswith(stopped.rstrip("/") + "/"))]
        if left == remaining:
            break
        remaining = left
    assert merged is not None
    return merged


def _check_wheel(py: Path, env: dict[str, str], wheel: Path, site: Path) -> dict:
    """What the wheel venv imports, checked against the wheel that was installed."""
    with zipfile.ZipFile(wheel) as archive:
        record_name = next(n for n in archive.namelist() if n.endswith(".dist-info/RECORD"))
        record = archive.read(record_name).decode()
        so_entries = [line.split(",") for line in record.splitlines() if line.startswith("protocore/_rs.")]
        so_bytes = {name: archive.read(name) for name, _, _ in so_entries}
    probe = r'''
import importlib, importlib.metadata as metadata, json, sys
import protocore, protocore._rs as rs, protocore._native as native
modules, failures = sys.argv[1:], {}
for name in modules:
    try:
        importlib.import_module(name)
    except BaseException as exc:
        failures[name] = f"{type(exc).__name__}: {exc}"
qe = sys.modules.get("protocore.runtime.query_engine")
engine = getattr(qe, "QueryEngine", None)
core = getattr(rs, "QueryEngineCore", None)
print(json.dumps({"package": protocore.__file__, "extension": rs.__file__, "native": native.__file__,
                  "modules": modules, "failures": failures, "stubs": rs.unbuilt_names(),
                  "version": protocore.__version__, "dist_version": metadata.version("protocore"),
                  "dist_extras": sorted(metadata.metadata("protocore").get_all("Provides-Extra") or []),
                  "runtime_info": hasattr(rs, "runtime_info"),
                  "engine": {"built": engine is not None and not isinstance(engine, rs._Unbuilt),
                             "core": core is not None,
                             "core_in_mro": core is not None and core in getattr(engine, "__mro__", ())}}))
'''
    wanted = sorted(_source_map()[0])
    out = subprocess.run([str(py), "-P", "-c", probe, *wanted], capture_output=True, text=True, env=env, cwd=str(GATE_DIR))
    if out.returncode != 0:
        raise SystemExit(f"the wheel venv cannot import protocore:\n{out.stderr}")
    facts = json.loads(out.stdout.strip().splitlines()[-1])
    problems: list[str] = []
    package = Path(facts["package"]).resolve()
    extension = Path(facts["extension"]).resolve()
    if not package.is_relative_to(site):
        problems.append(f"protocore is {package}, not the wheel's in {site}")
    if extension.parent != package.parent or not extension.name.startswith("_rs.") or extension.suffix != ".so":
        problems.append(f"protocore._rs is {extension}, not the extension of {package.parent}")
    if len(so_entries) != 1:
        problems.append(f"the wheel's RECORD names {len(so_entries)} protocore/_rs.* files")
    else:
        name, digest, _ = so_entries[0]
        if (site / name).resolve() != extension:
            problems.append(f"protocore._rs is {extension}, the wheel installed {site / name}")
        elif hashlib.sha256(extension.read_bytes()).digest() != hashlib.sha256(so_bytes[name]).digest():
            problems.append("protocore._rs is not the file the wheel carries")
        expected = digest.removeprefix("sha256=")
        import base64

        if base64.urlsafe_b64encode(hashlib.sha256(so_bytes[name]).digest()).rstrip(b"=").decode() != expected:
            problems.append("the wheel's own RECORD digest of protocore/_rs does not match its file")
    if not facts["native"].endswith("_native.py"):
        problems.append(f"protocore._native is {facts['native']}, not the facade module")
    strays = sorted(str(p) for p in package.parent.rglob("_native*.so"))
    if strays:
        problems.append(f"old extension files in the package: {strays}")
    for name, error in sorted(facts["failures"].items()):
        problems.append(f"facade module {name} does not import: {error[:200]}")
    if facts["engine"]["built"] and not facts["engine"]["core_in_mro"]:
        problems.append("protocore.runtime.query_engine.QueryEngine is built but protocore._rs.QueryEngineCore "
                        "is not in its MRO")
    # The wheel is also the distribution `protocore` for the resolver and importlib.metadata (gate_dist_stub.py).
    problems += [f"distribution: {line}" for line in gate_dist_stub.verify(wheel)]
    if facts["dist_version"] != facts["version"]:
        problems.append(f"importlib.metadata.version('protocore') is {facts['dist_version']}, "
                        f"protocore.__version__ is {facts['version']}")
    if "testing" not in facts["dist_extras"]:
        problems.append(f"the distribution protocore has the extras {facts['dist_extras']}, no `testing`")
    facts["problems"] = problems
    facts["extension_sha256"] = _sha256(extension)
    return facts


def _install_child_hook(site: Path, root: Path, venv: Path, swap: str | None = None,
                        reports: Path | None = None) -> Path:
    """Put the child hook into the wheel venv and return its pointer file.

    The pointer names where children report and which code is observed: the
    pinned ``tests/`` and the facade's verbatim modules (kind ``shim``);
    with ``swap``, how every interpreter replaces the stand-ins as the
    ``protocore`` modules are imported.
    """
    shutil.copyfile(CHILD_HOOK, site / "_protocore_gate_child.py")
    (site / "_protocore_gate_child.pth").write_text("import _protocore_gate_child\n", encoding="utf-8")
    reports = reports or GATE_DIR / "children"
    shutil.rmtree(reports, ignore_errors=True)
    reports.mkdir(parents=True)
    data = tomllib.loads(SOURCE_MAP.read_text(encoding="utf-8"))
    shims = sorted(str(site / entry["src"]) for entry in data["files"]
                   if entry["kind"] == "shim" and entry["src"].endswith(".py"))
    pointer = venv / "protocore-gate.json"
    pointer.write_text(json.dumps({
        "site_packages": str(site),
        "report_dir": str(reports),
        "observed_dirs": [str(root / "tests")],
        "observed_files": shims,
        "facade_dir": str(site / "protocore"),
        "swap": swap,
    }, indent=1), encoding="utf-8")
    return pointer


class Shards:
    """The venvs the wheel run is cut across, and what a run needs to cut it.

    Each shard is a venv of its own made of the lock and the gate's wheel (the
    child hook's pointer file and report directory belong to a venv, so two
    processes in one venv would report into each other); one shard is the main
    wheel venv itself, which is the old single-process run.
    """

    def __init__(self, envs: list[dict], config: dict, costs: dict[str, float]) -> None:
        self.envs = envs
        self.config = config
        self.costs = costs


def _shard_envs(count: int, python: str, suffix: str, wheel_file: Path, main: dict) -> list[dict]:
    """``count`` venvs with the wheel installed (made together), or just the main one."""
    if count <= 1:
        return [main]

    def make(k: int) -> dict:
        venv = REPO_ROOT / "target" / "gate" / f"venv-wheel{suffix}-shard{k}"
        py = _make_venv(venv, python, [str(wheel_file)])
        env = _clean_env(venv)
        return {"venv": venv, "py": py, "env": env, "site": _site_packages(py, env), "reports": GATE_DIR / f"children-{k}"}

    with concurrent.futures.ThreadPoolExecutor(max_workers=count) as pool:
        return list(pool.map(make, range(count)))


def _in_paths(file: str, tests: list[str]) -> bool:
    return any(file == t or file.startswith(t.rstrip("/") + "/") for t in tests)


def _run_on_wheel(shards: Shards, root: Path, tests: list[str], files: list[str], spec: dict, name: str | None,
                  swap: str | None = None, only: list[str] | None = None) -> dict:
    """The suite on the wheel over the test files ``files`` (which ``tests`` stand for), cut across the shards.

    The shards run at once, each in its own venv over its share of the files;
    the files that assert a wall-clock budget (``shards.toml``) then run alone
    in one process, and the summaries become one (``_gate_shards.merge``).
    With one shard the run is one process over ``tests``, as it always was.
    """
    envs = shards.envs
    shares, quiet = _gate_shards.plan(files, shards.costs, shards.config, len(envs))
    if len(shares) == 1 and not quiet:
        parts = [(envs[0], tests, name if len(envs) == 1 else f"{name or 'wheel'}-shard0")]
    else:
        parts = [(envs[k], share, f"{name or 'wheel'}-shard{k}") for k, share in enumerate(shares)]
    outputs: list[list[str]] = [[] for _ in range(len(parts) + 1)]

    def run(index: int, shard: dict, paths: list[str], part_name: str | None, buffered: bool = True) -> dict:
        extra = {**spec, "site_packages": str(shard["site"]), "pinned_root": str(root)}
        if swap:
            extra["swap"] = swap
        if only is not None:
            extra["only"] = [n for n in only if _in_paths(_file_of(n), paths)]
        pointer = _install_child_hook(shard["site"], root, shard["venv"], swap=swap, reports=shard.get("reports"))
        try:
            return _pytest_all(shard["py"], {**shard["env"], "PYTHONSAFEPATH": "1"}, root, "wheel", paths, extra,
                               name=part_name, output=outputs[index] if buffered else None)
        finally:
            pointer.unlink(missing_ok=True)

    if len(parts) == 1:
        results = [run(0, *parts[0], buffered=False)]
    else:
        with concurrent.futures.ThreadPoolExecutor(max_workers=len(parts)) as pool:
            futures = [pool.submit(run, i, *part) for i, part in enumerate(parts)]
            results = [f.result() for f in futures]
        for chunks in outputs[:len(parts)]:
            sys.stdout.write("".join(chunks))
        sys.stdout.flush()
    if quiet:
        # Alone: nothing of this gate runs beside them.
        results.append(run(len(parts), envs[0], quiet, f"{name or 'wheel'}-quiet"))
        sys.stdout.write("".join(outputs[len(parts)]))
        sys.stdout.flush()
    merged = results[0] if len(results) == 1 else _gate_shards.merge(results)
    merged["shard_report"] = {"shards": len(parts), "alone": bool(quiet), "files": len(files),
                              "partition": _gate_shards.partition_problems(files, shares, quiet),
                              "duplicates": _gate_shards.duplicated(merged.get("collected", []))}
    return merged


SWAPS = ("none", "absent")


def _identity_rerun(shards: Shards, root: Path, passes: list[str]) -> dict:
    """Run the wheel's passes again with every stand-in swapped; return what changed.

    A pass that reads a stand-in without using it (``x is not None``,
    ``hasattr(m, "x")``, ``getattr(m, "x", None)``, ``sys.modules[...]``, a
    default argument, a class attribute, a value computed at import,
    ``exec`` of compiled text) is not seen by the counter or the tracing, but
    it does not pass when the stand-ins are ``None`` (swap ``none``) or are
    not there (swap ``absent``). Each swap reruns the passes alone, from the
    files they are in; a node that does not pass under a swap is run once
    more without one, and only a node that passes then is ``stub`` - one
    that fails without the swap too depends on the nodes around it, not on a
    stand-in, and keeps its outcome (listed as ``unattributed``). A node a
    swap could not collect (its file binds a stand-in by name and does not
    import without it) says nothing under that swap.
    """
    found = {"passes": len(passes), "changed": {}, "flipped": {}, "unattributed": [], "not_collected": {},
             "replaced": {}, "problems": []}
    if not passes:
        return found
    files = sorted({_file_of(n) for n in passes})
    for swap in SWAPS:
        data = _run_on_wheel(shards, root, files, files, {}, f"identity-{swap}", swap=swap, only=passes)
        raw = data.get("raw", {})
        found["replaced"][swap] = (data.get("swapped") or {}).get("replaced", 0)
        found["problems"] += [f"swap {swap}: {line}" for line in data.get("problems", [])]
        found["not_collected"][swap] = sorted(n for n in passes if n not in raw)
        for nodeid in passes:
            outcome = raw.get(nodeid)
            if outcome is not None and outcome != "passed":
                found["changed"].setdefault(nodeid, []).append(f"{outcome} with the stand-ins swapped to {swap}")
    if found["changed"]:
        changed = sorted(found["changed"])
        changed_files = sorted({_file_of(n) for n in changed})
        control = _run_on_wheel(shards, root, changed_files, changed_files, {}, "identity-control", only=changed)
        raw = control.get("raw", {})
        for nodeid in changed:
            if raw.get(nodeid) == "passed":
                found["flipped"][nodeid] = ["depends on a stand-in by identity: " + "; ".join(found["changed"][nodeid])]
            else:
                found["unattributed"].append(f"{nodeid}: {raw.get(nodeid, 'not run')} without a swap too")
    return found


def _tree_state() -> tuple[str, list[str]]:
    """HEAD of this tree and the paths ``git status`` reports (untracked included)."""
    head = subprocess.run(["git", "-C", str(REPO_ROOT), "rev-parse", "HEAD"], capture_output=True, text=True)
    status = subprocess.run(["git", "-C", str(REPO_ROOT), "status", "--porcelain=v1", "--untracked-files=all"],
                            capture_output=True, text=True)
    if head.returncode != 0 or status.returncode != 0:
        return "?", ["git cannot read this tree"]
    return head.stdout.strip(), [line for line in status.stdout.splitlines() if line.strip()]


_PRINT = threading.Lock()


def _build_wheel(py: Path, env: dict[str, str], features: str | None = GATE_WHEEL_FEATURES,
                 out_dir: Path | None = None, target_dir: Path | None = None, jobs: int | None = None,
                 label: str = "wheel") -> Path:
    """``maturin build --release`` (without ``--release`` for ``GATE_WHEEL_PROFILE=debug``) in a cargo target
    directory of its own.

    The compiler's output is kept and printed in one piece when the build ends,
    so two builds that go together do not interleave their lines.
    """
    out_dir = out_dir or GATE_DIR / "wheel"
    shutil.rmtree(out_dir, ignore_errors=True)
    maturin = shutil.which("maturin", path=env.get("PATH"))
    if not maturin:
        raise SystemExit("maturin is not on PATH")
    build_env = dict(env)
    build_env.pop("PYTHONDONTWRITEBYTECODE", None)
    if target_dir is not None:
        build_env["CARGO_TARGET_DIR"] = str(target_dir)
    if jobs is not None:
        build_env["CARGO_BUILD_JOBS"] = str(jobs)
    # The binding's own tests need the bridge's test aids (the scripted turn,
    # the GIL counter, the forced fallback wake-up): feature `gate` of
    # protocore-py. A release wheel is built without them.
    profile = ["--release"] if _wheel_profile() == "release" else []
    cmd = [maturin, "build", *profile, *(["--features", features] if features else []),
           "-i", str(py), "-o", str(out_dir)]
    started = time.monotonic()
    proc = subprocess.run(cmd, cwd=REPO_ROOT, env=build_env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True)
    with _PRINT:
        log(f"+ ({label}: CARGO_TARGET_DIR={build_env.get('CARGO_TARGET_DIR', '')} "
            f"CARGO_BUILD_JOBS={build_env.get('CARGO_BUILD_JOBS', '')}) " + " ".join(cmd))
        sys.stdout.write(proc.stdout)
        log(f"({label}: maturin took {round(time.monotonic() - started, 1)} s, exit {proc.returncode})")
    if proc.returncode != 0:
        raise SystemExit(f"maturin build failed ({label}, exit {proc.returncode})")
    wheels = sorted(out_dir.glob("*.whl"))
    if len(wheels) != 1:
        raise SystemExit(f"maturin left {len(wheels)} wheels in {out_dir}")
    # maturin has no field for `Provides-Dist`; the line is added to the finished wheel (gate_dist_stub.py).
    gate_dist_stub.finish(wheels[0])
    return wheels[0]


#: ``debug`` builds both wheels without ``--release`` (debug assertions on; venvs, wheels and results get
#: ``-debug`` as a suffix); the default is ``release``. The CI's ``debug`` job runs a part of the suite so.
PROFILE_ENV = "GATE_WHEEL_PROFILE"


def _wheel_profile() -> str:
    profile = os.environ.get(PROFILE_ENV, "release")
    if profile not in ("release", "debug"):
        raise SystemExit(f"{PROFILE_ENV}={profile!r}: release or debug")
    return profile


def _jobs() -> int:
    """The cargo jobs one of two builds that go together gets: half of ``CARGO_BUILD_JOBS`` (else of the cores)."""
    total = int(os.environ.get("CARGO_BUILD_JOBS") or (os.cpu_count() or 4))
    return max(1, total // 2)


def _obtain_wheel(kind: str, python: str, suffix: str, features: str | None, jobs: int | None) -> tuple[Path, str]:
    """The gate's wheel (``gate``, feature ``gate``) or the release's (``release``, none), kept by its key."""
    venv = REPO_ROOT / "target" / "gate" / f"{'venv-wheel' if kind == 'gate' else 'venv-release'}{suffix}"

    def build(out_dir: Path) -> Path:
        build_py = _make_venv(venv, python, [])
        return _build_wheel(build_py, _clean_env(venv), features, out_dir,
                            target_dir=_gate_build.cargo_target_dir(f"{kind}{suffix}"), jobs=jobs, label=kind)

    def say(line: str) -> None:
        with _PRINT:
            log(line)

    return _gate_build.obtain(f"{kind}{suffix}", features, python, build, say)


#: Wheels built elsewhere for this commit (the CI's ``wheels`` job builds them once, in the manylinux container,
#: and every job that runs the suite or the benchmark takes them): ``<dir>/gate/*.whl``, ``<dir>/release/*.whl``
#: and the build's ``manifest.json`` and ``SHA256SUMS`` (``export/scripts/gate_manifest.py``).
WHEELS_FROM_ENV = "GATE_WHEELS_FROM"


def _given_wheels() -> dict[str, tuple[Path, str]] | None:
    """The wheels ``GATE_WHEELS_FROM`` names, checked against their manifest; else ``None``.

    Taken only when every file of the directory has the bytes ``manifest.json``
    and ``SHA256SUMS`` name, the manifest is this commit's, the tree is its
    commit, and each kind is one wheel of the features the gate needs; any
    other case is a refusal, never a fallback to a build.
    """
    given = os.environ.get(WHEELS_FROM_ENV)
    if not given:
        return None
    import gate_manifest

    folder = Path(given).expanduser().resolve()
    head, dirty = _tree_state()
    try:
        manifest = gate_manifest.verify(folder, head)
    except gate_manifest.Refused as error:
        raise SystemExit(f"{WHEELS_FROM_ENV}={given}: {error}") from None
    if dirty:
        raise SystemExit(f"{WHEELS_FROM_ENV}={given}: the tree is not its commit ({dirty[0]}); the wheels answer for "
                         "the commit only")
    expected = {"gate": GATE_WHEEL_FEATURES, "release": None}
    wheels = {}
    for kind, features in expected.items():
        found = sorted(r for r, e in manifest["files"].items() if e["kind"] == kind and r.endswith(".whl"))
        if len(found) != 1:
            raise SystemExit(f"{WHEELS_FROM_ENV}={given}: {len(found)} wheels in {kind}/, one expected")
        entry = manifest["files"][found[0]]
        if entry["features"] != features:
            raise SystemExit(f"{WHEELS_FROM_ENV}={given}: {found[0]} is built with features {entry['features']}, "
                             f"the gate needs {features}")
        wheels[kind] = (folder / found[0], f"given by {WHEELS_FROM_ENV}, built at {head[:12]}, "
                                           f"sha256 {entry['sha256'][:16]} as its manifest says")
    return wheels


def _obtain_wheels(python: str, suffix: str) -> dict[str, tuple[Path, str]]:
    """Both wheels, each in its own cargo target directory and both at once.

    A wheel that is kept for this tree is reused; one that is not is built, and
    the two builds share the machine (half the cargo jobs each). Wheels that
    ``GATE_WHEELS_FROM`` names for this commit are taken as they are.
    """
    given = _given_wheels()
    if given is not None:
        return given
    kinds = {"gate": GATE_WHEEL_FEATURES, "release": None}
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        futures = {k: pool.submit(_obtain_wheel, k, python, suffix, f, _jobs()) for k, f in kinds.items()}
        return {k: futures[k].result() for k in kinds}


def _publish_wheel(wheel: Path, folder: Path) -> Path:
    """The wheel in the directory the gate has always left it in (``target/upstream-gate/wheel``)."""
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    return Path(shutil.copy2(wheel, folder / wheel.name))


#: Worker processes of the binding's tests (pytest-xdist, in the gate's lock) unless ``GATE_BINDING_JOBS`` says
#: another number; 1 runs them in the one process.
BINDING_WORKERS = 4
_COUNT = re.compile(r"(\d+) (passed|failed|skipped|xfailed|xpassed|errors?|deselected|warnings?)")


def _binding_workers() -> list[str]:
    raw = os.environ.get("GATE_BINDING_JOBS", "")
    if raw and (not raw.isdigit() or int(raw) < 1):
        raise SystemExit(f"GATE_BINDING_JOBS={raw!r} is not a number of workers (1 or more)")
    count = int(raw) if raw else BINDING_WORKERS
    return ["-n", str(count)] if count > 1 else []


class QuietTurns:
    """Lets the runs that go together take turns for what must run alone.

    Each of ``parties`` runs calls ``run(fn)`` once its side-by-side part is
    done; ``fn`` then runs while no other party is running anything of its
    own (all of them have arrived, and one runs at a time). A party that fails
    before it arrives calls ``abort()`` and the others run theirs at once.
    """

    def __init__(self, parties: int) -> None:
        self._barrier = threading.Barrier(parties)
        self._lock = threading.Lock()

    def abort(self) -> None:
        self._barrier.abort()

    def run(self, fn):
        try:
            self._barrier.wait(timeout=3600)
        except threading.BrokenBarrierError:
            pass
        with self._lock:
            return fn()


def _binding_tests(py: Path, env: dict[str, str], root: Path, turns: "QuietTurns | None" = None,
                   release: bool = False):
    """The binding's tests on an installed wheel, as one ``CompletedProcess`` (stdout, stderr, exit status).

    The tests run on ``GATE_BINDING_JOBS`` workers; the files of ``binding_quiet``
    in ``export/gate/shards.toml`` measure how long a thread was on a CPU, so they
    run afterwards, alone, in one process. The last line is the one pytest prints
    for the whole run: the counts are added, the seconds are the two runs'. The
    release wheel's run has no such part (the conftest leaves the bridge's own
    ``test_rt_*`` out of a wheel without the test aids); it only arrives, so the
    gate wheel's part is alone.
    """
    quiet = [] if release else _gate_shards.load_config()["binding_quiet"]
    base = [str(py), "-P", "-m", "pytest", "-q", "-p", "no:cacheprovider", "--no-cov"]
    run_env = {**env, "PROTOCORE_PINNED_TREE": str(root)}
    workers = _binding_workers()
    if not workers or not quiet:
        done = subprocess.run([*base, *workers, str(BINDING_TESTS)], capture_output=True, text=True, env=run_env,
                              cwd=str(GATE_DIR))
        if turns is not None:
            turns.run(lambda: None)
        return done
    paths = [BINDING_TESTS / name for name in quiet]
    ignore = [f"--ignore={path}" for path in paths]
    first = subprocess.run([*base, *workers, *ignore, str(BINDING_TESTS)], capture_output=True, text=True,
                           env=run_env, cwd=str(GATE_DIR))
    alone = (lambda: subprocess.run([*base, *map(str, paths)], capture_output=True, text=True, env=run_env,
                                    cwd=str(GATE_DIR)))
    second = turns.run(alone) if turns is not None else alone()
    counts: Counter = Counter()
    seconds = 0.0
    for part in (first, second):
        last = (part.stdout.strip().splitlines() or [""])[-1]
        for number, word in _COUNT.findall(last):
            counts[word] += int(number)
        took = re.search(r" in ([\d.]+)s", last)
        seconds += float(took.group(1)) if took else 0.0
    order = ["failed", "passed", "skipped", "xfailed", "xpassed", "deselected", "error", "errors", "warning", "warnings"]
    cells = ", ".join(f"{counts[w]} {w}" for w in order if counts[w])
    line = f"{cells} in {seconds:.2f}s ({time.strftime('%-H:%M:%S', time.gmtime(seconds))})"
    return subprocess.CompletedProcess(first.args, first.returncode or second.returncode,
                                       first.stdout + second.stdout + line + "\n", first.stderr + second.stderr)


#: What only the gate's wheel may carry: the bridge's test aids and the names
#: of features a release is built without (``rt-testing``,
#: ``rt-wakeup-fallback``, ``count-gil``).
RELEASE_ABSENT = (b"_TestTurn", b"_TestState", b"PROTOCORE_RT_WAKEUP", b"py_enter_on_workers")
#: The counters ``runtime_info()`` of a release wheel has.
RELEASE_COUNTERS = ["drives_native", "drives_total", "inline_host_calls", "branch_host_tasks", "sync_direct_calls"]


def _release_wheel(python: str, root: Path, suffix: str, must_run: list[str], wheel_file: Path,
                   turns: QuietTurns | None = None) -> dict:
    """The wheel a release ships, built without any feature (``wheel_file``), in a venv of its own.

    The upstream suite and the binding's tests run on the gate's wheel, which
    carries the bridge's test aids; this is the other one. Checked: every
    facade module imports from it and its extension is the one it carries
    (``_check_wheel``), none of the test aids is in its extension, its
    ``runtime_info()`` has the release counters, the binding's tests pass on
    it (the bridge's own tests need the test aids and are left out by their
    conftest), and so do the must-run nodes.
    """
    venv = REPO_ROOT / "target" / "gate" / f"venv-release{suffix}"
    py = _make_venv(venv, python, [str(wheel_file)])
    env = _clean_env(venv)
    site = _site_packages(py, env)
    facts = _check_wheel(py, env, wheel_file, site)
    problems = list(facts["problems"])
    with zipfile.ZipFile(wheel_file) as archive:
        so = b"".join(archive.read(n) for n in archive.namelist() if n.startswith("protocore/_rs."))
    problems += [f"the extension carries {symbol.decode()}" for symbol in RELEASE_ABSENT if symbol in so]
    probe = ("import json, protocore._rs as rs, protocore.native as native\n"
             "print(json.dumps({'counters': list(rs.runtime_info()),"
             " 'aids': [n for n in ('_TestTurn', '_TestState') if hasattr(native, n) or hasattr(rs, n)]}))")
    out = subprocess.run([str(py), "-P", "-c", probe], capture_output=True, text=True, env=env, cwd=str(GATE_DIR))
    if out.returncode != 0:
        problems.append(f"runtime_info() / protocore.native: {out.stderr.strip()[-300:]}")
    else:
        seen = json.loads(out.stdout.strip().splitlines()[-1])
        if seen["counters"] != RELEASE_COUNTERS:
            problems.append(f"runtime_info() has {seen['counters']}, a release has {RELEASE_COUNTERS}")
        problems += [f"the test aid {name} is importable" for name in seen["aids"]]
    binding = _binding_tests(py, env, root, turns, release=True)
    binding_line = (binding.stdout.strip().splitlines() or ["(no output)"])[-1]
    if binding.returncode != 0:
        failing = _keep_binding_output(binding, "release")
        # One check: the nodes it names are its detail (``binding_failing``), not checks of their own.
        problems.append(f"the binding tests fail: {binding_line}")
    else:
        failing = []
    passed = 0
    if must_run:
        pointer = _install_child_hook(site, root, venv)
        try:
            run = _pytest(py, {**env, "PYTHONSAFEPATH": "1"}, root, "wheel", [MUST_RUN_FILE],
                          {"site_packages": str(site), "pinned_root": str(root)}, name="release")
        finally:
            pointer.unlink(missing_ok=True)
        passed = sum(1 for n in must_run if run["outcomes"].get(n) == "passed")
        if passed != len(must_run):
            problems.append(f"must-run nodes passed {passed}/{len(must_run)}")
    return {"problems": problems, "binding": binding_line, "binding_failing": failing, "must_run_passed": passed, "must_run": len(must_run),
            "wheel": wheel_file.name}


def _release_summary(release: dict) -> str:
    """The verdict's words on the release wheel: how many of its checks failed, each named, and the failing
    binding tests by node (``BINDING_NAMED`` of them; the rest are in the binding log)."""
    problems = release["problems"]
    nodes = [line.split(" - ", 1)[0] for line in release.get("binding_failing", [])]
    named = ", ".join(nodes[:BINDING_NAMED]) + (f", ... {len(nodes) - BINDING_NAMED} more" if len(nodes) > BINDING_NAMED else "")
    checks = [f"{p} ({named})" if nodes and p.startswith("the binding tests fail") else p for p in problems]
    return f"{len(problems)} check{'' if len(problems) == 1 else 's'} of the release wheel failed: " + "; ".join(checks)


def _counts(outcomes: dict[str, str]) -> Counter:
    return Counter(outcomes.values())


def _split_counts(result: dict[str, str], failure_class: dict[str, str]) -> Counter:
    """The outcome counts, plus ``failed_excepted`` / ``failed_open`` (and the same for ``error``)."""
    split = Counter(result.values())
    for nodeid, kind in failure_class.items():
        if result.get(nodeid) in ("failed", "error"):
            split[f"{result[nodeid]}_{kind}"] += 1
    return split


def _cells(c: Counter) -> str:
    """``passed=3 failed=23(excepted=17 open=6) ...``: the outcome counts, with a ``failed`` or
    ``error`` count split into the nodes an exception excuses and the open ones."""
    cells = []
    for k in UNIT_OUTCOMES:
        cell = f"{k}={c[k]}"
        if k in ("failed", "error") and c[k]:
            cell += f"(excepted={c[f'{k}_excepted']} open={c[f'{k}_open']})"
        cells.append(cell)
    return " ".join(cells)


def _file_of(nodeid: str) -> str:
    return nodeid.split("::", 1)[0]


def _classify(reference: dict, wheel: dict) -> tuple[dict[str, str], list[str]]:
    """Wheel outcome of every reference node, and the wheel nodes the reference lacks."""
    errors = wheel["collection_errors"]
    collected = set(wheel["collected"])
    result: dict[str, str] = {}
    for nodeid in reference["collected"]:
        if nodeid in wheel["outcomes"]:
            result[nodeid] = wheel["outcomes"][nodeid]
            continue
        path = _file_of(nodeid)
        owner = next((e for e in errors if e == "." or path == e or path.startswith(e.rstrip("/") + "/")), None)
        if owner is not None and nodeid not in collected:
            result[nodeid] = "stub" if errors[owner]["unbuilt"] else "error"
        else:
            result[nodeid] = "missing"
    extra = sorted(collected - set(reference["collected"]))
    # A parameter that is a stand-in gives its node another id than the
    # reference's (pytest names it by the stand-in's __name__). Such a wheel
    # node is matched with the reference node of the same test function and
    # the same index of every parameter value, and that reference node takes
    # its outcome; anything not matched stays missing or extra.
    by_stand_in = set(wheel.get("parametrized_by_stand_in", ()))
    ref_params = reference.get("params", {})
    wheel_params = wheel.get("params", {})
    by_key: dict[tuple, str] = {}
    for nodeid, outcome in result.items():
        if outcome == "missing" and nodeid in ref_params:
            spec = ref_params[nodeid]
            by_key[(spec["function"], tuple(map(tuple, spec["indices"])))] = nodeid
    accounted: set[str] = set()
    for nodeid in extra:
        if nodeid not in by_stand_in or nodeid not in wheel_params:
            continue
        spec = wheel_params[nodeid]
        match = by_key.pop((spec["function"], tuple(map(tuple, spec["indices"]))), None)
        if match is not None:
            result[match] = wheel["outcomes"].get(nodeid, "missing")
            accounted.add(nodeid)
    extra = [nodeid for nodeid in extra if nodeid not in accounted]
    return result, extra


# The reference's functions that drive a turn. The public entries the gate
# also traces (`resume`, `resume_interrupts`, `resume_approved_tool`,
# `answer_pending`, `QueryEngine.resume_from_snapshot`) only reach a turn
# through one of these: `resume` calls `engine.run`, `answer_pending` persists
# the snapshot and leaves the turn to the next `run(None)`, and an entry that
# refuses before `run` (a snapshot of another run, two drives to choose
# between) drives nothing. A node is a turn node when one of these ran.
DRIVES = {"QueryEngine.run", "_query", "_query_raw", "_drive_turn"}


MONKEYPATCH_SCAN = REPO_ROOT / "export" / "gate" / "monkeypatch.toml"


def _scan_requires() -> set[str]:
    """The nodes ``scan_monkeypatch.py`` says need a native exception whether they pass or not.

    A node that patches what the native turn calls directly (class ``native``)
    or what the binding does not see (``host``) is excepted by contract: the
    scan classifies the patch by the module's kind, and the node may pass on
    the wheel all the same. Its exception is part of that check's ledger.
    """
    scan = tomllib.loads(MONKEYPATCH_SCAN.read_text(encoding="utf-8"))
    return {n for site in scan.get("site", []) if site["class"] in ("native", "host") for n in site["nodes"]}


def _exception_classes(result: dict[str, str], exceptions: dict,
                       required: set[str] | frozenset = frozenset(),
                       either: dict[str, int] | frozenset = frozenset()) -> tuple[list[str], list[str], list[str]]:
    """The native exceptions that need no keeping, the ones on a stand-in, and the ones the scan keeps.

    An exception excuses a failure (``_judge_failures``); one on a node that
    *passes* excuses nothing and hides a regression the day the node fails
    for another reason: it is ``stale`` and the gate fails on it - unless
    ``scan_monkeypatch.py`` requires an exception on the node (``required``),
    which is that check's ledger and is listed as ``kept by the scan``. One on
    a node that is a ``stub`` waits for the port that makes the node run; it
    is listed (``on_stub``) and kept. A node the run did not run (another
    area's) is not judged. One that carries ``outcome = "either"`` (``either``)
    is not stale when it passes either: its result depends on the loop's
    timing, a pass and a failure are both its outcomes (``_either_kept``).
    """
    passed = [n for n in exceptions if result.get(n) == "passed"]
    stale = sorted(n for n in passed if n not in required and n not in either)
    kept = sorted(n for n in passed if n in required)
    on_stub = sorted(n for n in exceptions if result.get(n) == "stub")
    return stale, on_stub, kept


def _either_kept(result: dict[str, str], either: dict[str, int] | frozenset = frozenset()) -> list[str]:
    """The nodes of ``outcome = "either"`` exceptions that passed in this run: kept, never stale.

    A failure of such a node is judged as any other (``_judge_failures``): its
    ``expect`` must be in it, or it is open. A node another area's run
    did not run is not listed.
    """
    return sorted(n for n in either if result.get(n) == "passed")


def _native_path(reference: dict, wheel: dict, result: dict[str, str]) -> dict:
    """Did the wheel drive natively where the reference drove a turn?

    ``turn_nodes``: nodes during which the reference ran a turn function
    (one of ``DRIVES`` among ``_gate_plugin._TURN_FUNCTIONS``). A turn node that
    passes on the wheel must have moved ``drives_native`` of
    ``protocore._rs.runtime_info()``; a node during which ``drives_total``
    moved more than ``drives_native`` drove a turn that was not native. Both
    are failures. Also writes ``gate-trace.jsonl``: per node, the reference's
    turn functions and the wheel's counters.
    """
    turns = reference.get("turns", {})
    trace = wheel.get("trace", {})
    turn_nodes = sorted(n for n, fns in turns.items() if set(fns) & DRIVES)
    passed = [n for n in turn_nodes if result.get(n) == "passed"]
    without = [n for n in passed if trace.get(n, {}).get("drives_native", 0) <= 0]
    not_native = sorted(n for n, moved in trace.items()
                        if moved.get("drives_total", 0) > moved.get("drives_native", 0))
    with (GATE_DIR / "gate-trace.jsonl").open("w", encoding="utf-8") as out:
        for nodeid in sorted(set(turns) | set(trace)):
            out.write(json.dumps({"node": nodeid, "reference_turn": turns.get(nodeid, []),
                                  "wheel": trace.get(nodeid, {}), "outcome": result.get(nodeid)}) + "\n")
    return {"turn_nodes": turn_nodes, "passed": passed, "without_native_drive": without,
            "not_native": not_native}


def _module_of(qualname: str, areas: dict[str, str]) -> str:
    parts = qualname.split(".")
    while parts:
        dotted = ".".join(parts)
        if dotted in areas:
            return dotted
        parts.pop()
    return "protocore"


def _source_map() -> tuple[dict[str, str], Counter]:
    data = tomllib.loads(SOURCE_MAP.read_text(encoding="utf-8"))
    areas: dict[str, str] = {}
    kinds: Counter = Counter()
    for entry in data["files"]:
        src = entry["src"]
        if not src.endswith(".py"):
            continue
        kinds[entry["kind"]] += 1
        dotted = src[:-3].replace("/", ".").removesuffix(".__init__")
        areas[dotted] = entry.get("area", "?")
    areas.setdefault("protocore._native", "rc")
    return areas, kinds


SOURCE_SHAPE_EXCEPTIONS = REPO_ROOT / "export" / "source_shape_exceptions.toml"


def _source_shape_excepted(nodeids: list[str]) -> dict[str, str]:
    """The nodes ``export/source_shape_exceptions.toml`` names and answers, with the substitute.

    A function stands for every parametrization of it; an entry answers only
    when its substitute runs clean now (``check_source_shape.answered``): an
    empty one, a failing one or one whose property waits for a port answers
    nothing.
    """
    from check_source_shape import answered, load as load_shape, named_nodes

    entries = load_shape()
    clean = answered(entries)
    return {n: e["native_substitute"] for n, e in named_nodes(entries, nodeids).items()
            if e["upstream_test"] in clean}


def _source_shape_drift(reference: dict) -> tuple[list[str], list[str]]:
    """Reference nodes that read sources but the exceptions file does not name,
    and functions the file names that no longer read any (whole runs only)."""
    from check_source_shape import load as load_shape, named_nodes, node_function

    reads = reference.get("reference_source_reads", {})
    entries = load_shape()
    named = named_nodes(entries, reference["collected"])
    unnamed = sorted(n for n in reads if n not in named)
    reading = {node_function(n) for n in reads}
    stale = sorted(f"{e['upstream_test']}::{t}" for e in entries for t in e.get("tests", [])
                   if (e["upstream_test"], t) not in reading)
    return unnamed, stale


def _blocking(nodeid: str, wheel: dict, collection_errors: dict, stubs: list[str],
              area_of_name) -> list[str]:
    """The stand-ins a ``stub`` node ran into, as far as the run names them.

    An ``UnbuiltError`` names its stand-in in full (the node's own, or the one
    that stopped its file from collecting); a reach names it by the name the
    test code loaded, matched with every stand-in of that last name. A node
    that only moved the counter of stand-in uses names none.
    """
    names = list(wheel.get("stub_names", {}).get(nodeid, []))
    path = _file_of(nodeid)
    for where, error in collection_errors.items():
        if where == "." or path == where or path.startswith(where.rstrip("/") + "/"):
            names += error.get("names", [])
    by_last: dict[str, list[str]] = {}
    for qualname in stubs:
        by_last.setdefault(qualname.rsplit(".", 1)[-1], []).append(qualname)
    for line in wheel.get("stub_reasons", {}).get(nodeid, []):
        if " reached " in f" {line}" and ": " in line:
            short = line.rsplit(": ", 1)[-1].strip().rsplit(".", 1)[-1]
            names += by_last.get(short, [])
    return sorted(set(names), key=lambda q: (area_of_name(q), q))


#: What a failure that comes from a stand-in says: ``UnbuiltError``'s own name
#: or the start of its message (``protocore.m.X is not built yet``).
STAND_IN_MARKERS = ("UnbuiltError", " is not built yet")


def _judge_failures(wheel: dict, exceptions: dict) -> dict[str, list[str]]:
    """Say why every ``failed`` or ``error`` node failed: ``stub``, ``excepted`` or ``open``.

    A failure is excused for one of two reasons, and the reason is looked for
    in what the node said (``failure_text``: the messages of the exception
    chain and the traceback's ``E`` lines), not assumed from the node having
    touched a stand-in:

    * ``excepted``: the node has a native exception (``native_exceptions.d``)
      and its ``expect`` text is in the failure. The node stays ``failed``;
      the exception names the assertion it fails with and the crate or
      binding test that holds the property instead.
    * ``stub``: the node touched a stand-in and the failure names one
      (``UnbuiltError`` in the chain's text, or a message that holds the
      stand-in's ``... is not built yet``): the stand-in raised and the test
      stopped on it, in a ``wait_for`` or a task that died, say. The node
      becomes ``stub``, its first reason says what it was.

    Any other failure is ``open``, with the reason it was not excused: a node
    that touched a stand-in and failed on something else is a failure of the
    wheel or of the test, not of a missing port, and a node with an exception
    that fails with other text than the exception's ``expect`` has lost the
    property the exception was written for. Returns the nodes of each class,
    sorted; ``open`` reasons go to ``wheel["failure_reasons"]``.
    """
    touched = set(wheel["touched_stub"])
    texts = wheel.get("failure_text", {})
    reasons = wheel.setdefault("stub_reasons", {})
    why_open = wheel.setdefault("failure_reasons", {})
    classes: dict[str, list[str]] = {"stub": [], "excepted": [], "open": []}
    for nodeid, outcome in sorted(wheel["outcomes"].items()):
        if outcome not in ("failed", "error"):
            continue
        text = texts.get(nodeid, "")
        entry = exceptions.get(nodeid)
        if entry and entry[3] in text:
            classes["excepted"].append(nodeid)
        elif nodeid in touched and any(marker in text for marker in STAND_IN_MARKERS):
            reasons[nodeid] = [f"{outcome} after touching a stand-in", *reasons.get(nodeid, [])][:8]
            wheel["outcomes"][nodeid] = "stub"
            classes["stub"].append(nodeid)
        else:
            classes["open"].append(nodeid)
            last = (text.strip().splitlines() or ["no failure text"])[0][:160]
            if entry:
                why_open[nodeid] = f"fails, but not with the exception's expect {entry[3]!r}: {last}"
            elif nodeid in touched:
                why_open[nodeid] = f"touched a stand-in, but its failure does not name one: {last}"
            else:
                why_open[nodeid] = f"no exception, no stand-in in the failure: {last}"
    return classes


#: What may keep a whole run short of a pass and still be RED (exit 3) rather
#: than a FAIL. Each is a state the gate has accepted in a ledger of its own,
#: node by node; anything else that is not a pass fails the run (exit 1).
ACCEPTED_RED = {
    "source_shape": "a pass that read the pin's or the facade's sources (export/source_shape_exceptions.toml "
                    "names every such test; one whose native substitute is not written or not clean yet stays here)",
    "failed_excepted": "a failure that a native exception expects (export/gate/native_exceptions.d: its `expect` "
                       "text is in the failure, and the crate or binding test it names holds the property)",
    "facade_stand_ins": "a stand-in the facade still holds for a name not ported yet (the source map's modules; "
                        "listed by area), that no node of the run ran into - a node that does is a stub node, "
                        "and fails the run",
}


#: The stand-ins the facade may hold (``facade_stand_ins``): more fails the run, so a new stand-in is never let
#: through quietly. Lower it when a port removes some; the run says when the count is under it.
FACADE_STAND_IN_CEILING = 0


def upstream_verdict(*, honest_problems: list[str], result: dict[str, str], reference_outcomes: dict[str, str],
                     must_run: list[str], failure_class: dict[str, str], facade_stubs: list[str]
                     ) -> tuple[int, list[str], list[str]]:
    """The verdict of a whole run (not an area's): ``(exit status, what fails, what is accepted)``.

    0 PASS: every node passed as on the reference. 3 RED: nothing fails, and
    what is short of a pass is only of the kinds ``ACCEPTED_RED`` lists. 1 FAIL:
    a problem of the run (``honest_problems``), or any node outside those
    kinds - a failure or an error no native exception expects (``open``), a
    node the reference passed that does not pass and is not accepted (a
    regression: ``stub``, ``spawned_python``, ...), a must-run node that did not
    pass, a node skipped where the reference ran it, or more stand-ins in the
    facade than ``FACADE_STAND_IN_CEILING``.
    """
    failing = list(honest_problems)
    accepted: Counter = Counter()
    open_nodes, regressions, stub_nodes, skipped = [], [], [], []
    for nodeid, outcome in sorted(result.items()):
        expected = reference_outcomes.get(nodeid)
        if outcome in ("failed", "error"):
            if failure_class.get(nodeid) == "excepted":
                accepted["failed_excepted"] += 1
            else:
                open_nodes.append(nodeid)
        elif outcome == "source_shape":
            accepted["source_shape"] += 1
        elif outcome == "stub":
            stub_nodes.append(nodeid)
        elif outcome == "skipped":
            if expected != "skipped":
                skipped.append(nodeid)
        elif outcome != "passed" and outcome != "missing" and expected == "passed":
            # missing is a problem of the run already (honest_problems).
            regressions.append(f"{nodeid} ({outcome})")
    unmet = [n for n in must_run if result.get(n) != "passed"]
    for count, what, nodes in ((len(open_nodes), "failed or errors no native exception expects (open)", open_nodes),
                               (len(regressions), "nodes the reference passes do not pass", regressions),
                               (len(stub_nodes), "stub nodes (they ran into a stand-in)", stub_nodes),
                               (len(skipped), "nodes skipped where the reference ran them", skipped),
                               (len(unmet), f"must-run nodes did not pass ({MUST_RUN_FILE})", unmet)):
        if count:
            failing.append(f"{count} {what}: " + " ".join(nodes[:5]) + (" ..." if count > 5 else ""))
    if len(facade_stubs) > FACADE_STAND_IN_CEILING:
        failing.append(f"{len(facade_stubs)} stand-ins in the facade, more than FACADE_STAND_IN_CEILING "
                       f"{FACADE_STAND_IN_CEILING}: a new stand-in is not accepted")
    elif facade_stubs:
        accepted["facade_stand_ins"] = len(facade_stubs)
    shown = [f"{n} {kind}" + (f" (ceiling {FACADE_STAND_IN_CEILING})" if kind == "facade_stand_ins" else "")
             for kind, n in sorted(accepted.items())]
    if failing:
        return 1, failing, shown
    return (3 if accepted else 0), [], shown


def _unit_verdict(area: str, *, result: dict[str, str], extra: list[str], reference: dict, wheel: dict,
                  facts: dict, honest_problems: list[str], must_run: list[str],
                  failure_class: dict[str, str], exceptions: dict, areas_of_module: dict[str, str], tests: list[str],
                  native_path: dict | None = None, waits_on: list[str] | None = None,
                  binding_failing: tuple[list[str], list[str]] = ([], [])) -> int:
    """The verdict on one area's subset (``scripts/unit_gate.sh``).

    FAIL: the run is not honest (any of the whole gate's reasons), or a node
    of the subset is missing, extra, failed or an error that no native
    exception excuses (``open``: its failure does not hold the exception's
    ``expect``, and does not name a stand-in either), skipped where the reference ran it, or a must-run node did
    not pass (a stand-in holding it does not excuse it). DONE: no FAIL, the
    area's own modules hold no stand-in, no ``stub`` node ran into a stand-in of the area,
    every ``source_shape`` / ``spawned_python`` node is accounted for (a
    source-shape exception names it; ``spawned_python`` never is), every
    ``stub`` node of an area that declares ``waits_on`` waits for one of
    those areas (a stand-in of another area, or one the run cannot name, is
    not accounted for), and a subset with nodes has at least one that passed - a
    subset none of whose nodes passes has verified nothing of the area on the
    wheel, whoever's stand-ins hold it. NOT DONE otherwise: what is left is
    listed, ``stub`` nodes with the areas whose stand-ins hold them. Exit 0
    DONE, 3 NOT DONE, 1 FAIL.
    """
    def area_of_name(qualname: str) -> str:
        return areas_of_module.get(_module_of(qualname, areas_of_module), "?")

    nodes = sorted(result)
    collection_errors = wheel.get("collection_errors", {})
    own_stubs = sorted(q for q in facts.get("stubs", []) if area_of_name(q) == area)
    shape_excepted = _source_shape_excepted(nodes)
    groups: dict[str, list[str]] = {k: [] for k in UNIT_OUTCOMES}
    for nodeid in nodes:
        groups.setdefault(result[nodeid], []).append(nodeid)
    native_excepted = sorted(n for n in nodes if n in exceptions)
    failing: list[str] = []
    blocked_by: Counter = Counter()
    stub_lines: list[str] = []
    own_blocked: list[str] = []
    for nodeid in groups["stub"]:
        names = _blocking(nodeid, wheel, collection_errors, facts.get("stubs", []), area_of_name)
        by_area = sorted({area_of_name(q) for q in names})
        for a in by_area:
            blocked_by[a] += 1
        if not by_area:
            blocked_by["(not named)"] += 1
        if area in by_area:
            own_blocked.append(nodeid)
        shown = ", ".join(f"{area_of_name(q)}:{q}" for q in names[:3]) + (f" (+{len(names) - 3})" if len(names) > 3 else "")
        why = (wheel.get("stub_reasons", {}).get(nodeid) or [result[nodeid]])[0]
        stub_lines.append(f"{nodeid}  [{result[nodeid]}]  blocked by: {shown or 'not named (' + why + ')'}")
    for nodeid in groups["missing"]:
        failing.append(f"missing: {nodeid}")
    for nodeid in extra:
        failing.append(f"extra: {nodeid}")
    for nodeid in groups["failed"] + groups["error"]:
        if failure_class.get(nodeid) != "excepted":
            failing.append(f"{result[nodeid]} with no stand-in in its failure and no exception that matches it: "
                           f"{nodeid}: {wheel.get('failure_reasons', {}).get(nodeid, '')}")
    for nodeid in groups["skipped"]:
        if reference["outcomes"].get(nodeid) != "skipped" or nodeid in must_run:
            failing.append(f"skipped on the wheel, the reference ran it or it must run: {nodeid}")
    for nodeid in must_run:
        if result.get(nodeid) != "passed":
            failing.append(f"must run, {result.get(nodeid)}: {nodeid}")
    native_path = native_path or {}
    mine = set(nodes)
    turn_nodes = [n for n in native_path.get("turn_nodes", []) if n in mine]
    for nodeid in native_path.get("without_native_drive", []):
        if nodeid in mine:
            failing.append(f"a turn node passed without a native drive: {nodeid}")
    for nodeid in native_path.get("not_native", []):
        if nodeid in mine:
            failing.append(f"drove a turn that was not native: {nodeid}")
    from check_source_shape import load as load_shape, named_nodes, status as shape_status

    shape_entries = load_shape()
    shape_state = shape_status(shape_entries)
    shape_named = named_nodes(shape_entries, nodes)
    # A substitute that waits only for other areas' ports holds its nodes
    # like a stand-in of those areas does: listed, not the area's to do.
    shape_waiting = [n for n in groups["source_shape"] if n not in shape_excepted and n in shape_named
                     and shape_state.get(shape_named[n]["upstream_test"]) == "waits-on-others"]
    if shape_waiting:
        blocked_by["(source-shape substitute waits)"] += len(shape_waiting)
    for nodeid in shape_waiting:
        stub_lines.append(f"{nodeid}  [source_shape]  blocked by: its substitute "
                          f"{shape_named[nodeid]['native_substitute']}, waiting for other areas' ports")
    shape_open = [n for n in groups["source_shape"] if n not in shape_excepted and n not in shape_waiting]
    left: list[str] = []
    if own_stubs:
        left.append(f"{len(own_stubs)} stand-ins left in the area's own modules")
    if own_blocked:
        left.append(f"{len(own_blocked)} stub nodes run into the area's own stand-ins")
    if shape_open:
        left.append(f"{len(shape_open)} source_shape passes without a source-shape exception")
    if groups["spawned_python"]:
        left.append(f"{len(groups['spawned_python'])} spawned_python passes")
    # An area that declares what it waits for (``waits_on`` in its subsets
    # fragment) is held to it; without the key nothing is checked here.
    declared = set(waits_on or ())
    undeclared = {a: n for a, n in blocked_by.items()
                  if a != area and a != "(source-shape substitute waits)" and a not in declared} \
        if waits_on is not None else {}
    if undeclared:
        left.append("stub nodes wait for areas the subset does not declare in waits_on: "
                    + " ".join(f"{a}={n}" for a, n in sorted(undeclared.items())))
    if nodes and not groups["passed"]:
        left.append(f"none of the {len(nodes)} nodes of the subset passed, so nothing of the area is "
                    f"verified on the wheel")

    mine_set = set(nodes)
    detail = {"area": area, "tests": tests, "outcomes": {k: v for k, v in groups.items() if v},
              "own_stubs": own_stubs, "own_blocked": own_blocked, "stub_lines": stub_lines,
              "blocked_by": dict(blocked_by), "failing": failing, "problems": honest_problems,
              "source_shape_excepted": shape_excepted, "native_excepted": native_excepted,
              "failed_excepted": sorted(n for n, k in failure_class.items() if k == "excepted" and n in mine_set),
              "failed_open": sorted(n for n, k in failure_class.items() if k == "open" and n in mine_set)}
    out = GATE_DIR / f"unit-{area}.json"
    out.write_text(json.dumps(detail, indent=1), encoding="utf-8")

    counts = Counter(result.values())
    log("")
    log(f"== unit gate {area} ==")
    log(f"subset      {len(tests)} test files, {len(nodes)} reference nodes "
        f"(reference: passed={sum(1 for n in nodes if reference['outcomes'].get(n) == 'passed')} "
        f"skipped={sum(1 for n in nodes if reference['outcomes'].get(n) == 'skipped')})")
    log("outcomes    " + _cells(_split_counts(result, failure_class)) + f" extra={len(extra)}")
    log(f"own stubs   {len(own_stubs)} stand-ins in modules of {area} (SOURCE_MAP area)"
        + (": " + " ".join(own_stubs[:12]) + (" ..." if len(own_stubs) > 12 else "") if own_stubs else ""))
    log("blocked by  " + (" ".join(f"{a}={n}" for a, n in sorted(blocked_by.items())) or "-")
        + "  (stub nodes per area whose stand-in they ran into; a node may name several)")
    if must_run:
        log(f"must_run    {sum(1 for n in must_run if result.get(n) == 'passed')}/{len(must_run)} passed")
    log(f"exceptions  native={len(native_excepted)} source_shape={len(shape_excepted)}")
    log(f"native_path turn_nodes={len(turn_nodes)} passed={sum(1 for n in turn_nodes if result.get(n) == 'passed')}")
    for line in stub_lines[:40]:
        log(f"stub        {line}")
    if len(stub_lines) > 40:
        log(f"stub        ... {len(stub_lines) - 40} more in {out.relative_to(REPO_ROOT)}")
    for nodeid in shape_open[:20]:
        log(f"source_shape {nodeid}: {'; '.join(wheel.get('source_reads', {}).get(nodeid, []))[:160]}")
    for nodeid in groups["spawned_python"][:20]:
        log(f"spawned     {nodeid}")
    _log_binding_failures(*binding_failing)
    for line in honest_problems + failing[:60]:
        log(f"FAIL        {line}")
    log(f"details     {out.relative_to(REPO_ROOT)}")
    if honest_problems or failing:
        log(f"unit        FAIL ({len(honest_problems)} run problems, {len(failing)} nodes)")
        return 1
    if left:
        log("unit        NOT DONE (honest: " + "; ".join(left) + ")")
        return 3
    log(f"unit        DONE ({counts['passed']} passed; {counts['stub']} stub nodes wait for other areas)")
    return 0


#: Format of the reference cache; a change of what a cached result means bumps it.
REFERENCE_CACHE_FORMAT = 3


def _reference_key(sha: str, tests: list[str], env_spec: dict) -> dict:
    """What the reference result is a function of.

    The pinned commit and ``export/UPSTREAM`` (which says where it is and what
    version it is); the test paths; the interpreter and the lock (the
    venv is made of them, and of the checkout); the reference environment's
    own file (the tool versions); the plugin that records the result; this
    runner, which sets the command line, the environment the run gets and the
    count the result must reproduce; the module that makes the pinned tree the
    run reads; the ceilings the plugin is given; the container image the CI
    runs it in; and the format of this cache.
    """
    return {"format": REFERENCE_CACHE_FORMAT, "pin": sha, "upstream": _sha256(UPSTREAM_FILE),
            "lock": env_spec["lock_sha256"],
            "python": env_spec["python"], "env": _sha256(ENV_FILE), "tests": tests,
            "plugin": _sha256(SCRIPTS / "_gate_plugin.py"),
            "runner": _sha256(Path(__file__)), "tree": _sha256(SCRIPTS / "_upstream.py"),
            "timeouts": [NODE_TIMEOUT_SECONDS, NODE_TIMEOUT_REPEAT_SECONDS, NODE_TIMEOUT_GRACE_SECONDS],
            # The image the CI's container runs from (by digest); empty off the CI.
            "image": os.environ.get("GATE_CONTAINER_IMAGE", "")}


def _reproduced(reference: dict, whole: bool) -> bool:
    """Whether the reference holds what the pin's own suite gives (a part of it: no failure)."""
    counts = _counts(reference["outcomes"])
    if whole:
        return (len(reference["collected"]) == EXPECTED_REFERENCE["nodes"]
                and all(counts[k] == v for k, v in EXPECTED_REFERENCE.items() if k != "nodes")
                and not reference["collection_errors"])
    return not (counts["failed"] or counts["error"] or reference["collection_errors"])


def _ensure_reference_venv(ref_venv: Path, root: Path, sha: str, env_spec: dict) -> Path:
    """The reference's venv, made again only when it is not the one this pin, lock and interpreter need.

    The benchmark runs the reference's parts on this interpreter, so a run
    that reused the reference's *result* still needs the venv.
    """
    py = ref_venv / "bin" / "python"
    stamp = ref_venv / "gate-venv.json"
    wanted = {"pin": sha, "root": str(root), "lock": env_spec["lock_sha256"], "python": env_spec["python"]}
    try:
        if py.exists() and json.loads(stamp.read_text(encoding="utf-8")) == wanted:
            return py
    except (OSError, ValueError):
        pass
    py = _make_venv(ref_venv, env_spec["python"], ["-e", str(root)])
    stamp.write_text(json.dumps(wanted), encoding="utf-8")
    return py


#: Where the CI keeps the reference results between runs: a directory of the trust class's cache, which the
#: runner's cleaning of ``target/`` directories leaves alone (``scripts/gate_container.sh`` sets it). Unset off
#: the CI: the result is kept in ``target/`` only.
REFERENCE_CACHE_ENV = "GATE_REFERENCE_CACHE"


def _kept_copy(ref_cache: Path) -> Path | None:
    """The copy of ``ref_cache`` that lives outside ``target/``, named by the run's directory and the file."""
    folder = os.environ.get(REFERENCE_CACHE_ENV)
    if not folder:
        return None
    return Path(folder) / f"{GATE_DIR.name}--{ref_cache.name}"


def _restore_kept_copy(ref_cache: Path) -> None:
    """Bring the kept copy back when ``target/`` has lost the result (the key is checked by the caller)."""
    kept = _kept_copy(ref_cache)
    if kept is not None and kept.is_file() and not ref_cache.exists():
        ref_cache.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(kept, ref_cache)


def _keep_copy(ref_cache: Path) -> None:
    kept = _kept_copy(ref_cache)
    if kept is None:
        return
    kept.parent.mkdir(parents=True, exist_ok=True)
    # Written beside and moved: a run that reads it never sees half of it.
    part = kept.with_name(f".{kept.name}.{os.getpid()}")
    shutil.copyfile(ref_cache, part)
    os.replace(part, kept)


def _forget_copy(ref_cache: Path) -> None:
    kept = _kept_copy(ref_cache)
    if kept is not None:
        kept.unlink(missing_ok=True)


def _obtain_reference(root: Path, sha: str, tests: list[str], whole: bool, env_spec: dict, ref_venv: Path,
                      ref_cache: Path, fresh: bool = False) -> dict:
    """The reference result: the cached one for this key, else a run of the pinned package.

    The pin does not move, so the same key gives the same result. A result is
    kept only when it reproduces what the pin's suite gives (a flaky failure
    under load is not kept) and the cache is read under a lock, so a process
    that is making it (``gate_prepare.py``) is waited for, not repeated.
    """
    if not tests:
        # An area without upstream test files: its answer is the wheel, its
        # checks and the binding's tests.
        return {"collected": [], "outcomes": {}, "collection_errors": {}, "params": {}, "seconds": 0}
    key = _reference_key(sha, tests, env_spec)
    GATE_DIR.mkdir(parents=True, exist_ok=True)
    with _gate_build.locked(f"reference-{ref_cache.stem}{GATE_DIR.name.removeprefix('upstream-gate')}"):
        if not fresh:
            _restore_kept_copy(ref_cache)
        if not fresh and ref_cache.exists():
            try:
                cached = json.loads(ref_cache.read_text(encoding="utf-8"))
            except ValueError:
                cached = {}
            if cached.get("key") == key:
                _ensure_reference_venv(ref_venv, root, sha, env_spec)
                log(f"reference: reused (same pin, lock, interpreter, environment file, plugin, runner and test paths; "
                    f"made in {cached['summary'].get('seconds', '?')} s)")
                return cached["summary"]
        t0 = time.monotonic()
        ref_py = _make_venv(ref_venv, env_spec["python"], ["-e", str(root)])
        (ref_venv / "gate-venv.json").write_text(json.dumps(
            {"pin": sha, "root": str(root), "lock": env_spec["lock_sha256"], "python": env_spec["python"]}),
            encoding="utf-8")
        ref_env = _clean_env(ref_venv)
        log("reference env: " + _versions(ref_py, ref_env))
        reference = _pytest(ref_py, ref_env, root, "reference", tests, {})
        reference["seconds"] = round(time.monotonic() - t0, 1)
        if _reproduced(reference, whole):
            ref_cache.write_text(json.dumps({"key": key, "summary": reference}), encoding="utf-8")
            _keep_copy(ref_cache)
        else:
            ref_cache.unlink(missing_ok=True)
            _forget_copy(ref_cache)
        return reference


def _prepare(root: Path, sha: str, tests: list[str], whole: bool, env_spec: dict, ref_venv: Path, ref_cache: Path,
             suffix: str, fresh: bool) -> int:
    """Make the reference result and both wheels, at once, and keep them for the run that follows.

    The reference is Python on one core and the two wheels are two single-threaded
    link steps, so they cost the wall time of the longest. A failure here is the run's
    to report: it makes what is missing again and says what went wrong.
    """
    started = time.monotonic()
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        ref_future = pool.submit(_obtain_reference, root, sha, tests, whole, env_spec, ref_venv, ref_cache, fresh)
        wheels_future = pool.submit(_obtain_wheels, env_spec["python"], suffix)
        problems = []
        for what, future in (("reference", ref_future), ("wheels", wheels_future)):
            try:
                result = future.result()
            except BaseException as exc:  # noqa: BLE001 - the run that follows reports it
                problems.append(f"{what}: {type(exc).__name__}: {exc}")
                continue
            if what == "reference" and not _reproduced(result, whole):
                problems.append("reference: does not reproduce what the pin's suite gives (not kept)")
            if what == "wheels":
                for kind, (path, how) in result.items():
                    log(f"wheel {kind}: {path.name} ({how})")
    for line in problems:
        log(f"prepare problem: {line}")
    log(f"prepare     {'OK' if not problems else 'INCOMPLETE'} ({round(time.monotonic() - started, 1)} s)")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("tests", nargs="*", default=["tests"],
                        help="upstream test files or directories, relative to the upstream root (default: tests)")
    parser.add_argument("--reuse-reference", action="store_true",
                        help="the default, kept so that old command lines work: the reference result of an earlier "
                             "run with the same key (pin, lock, interpreter, environment file, plugin, test paths) "
                             "is reused")
    parser.add_argument("--prepare", action="store_true",
                        help="only make what a run waits for - the reference result and both wheels, together - "
                             "and keep it (scripts/gate.sh starts this beside its own steps and the run that "
                             "follows finds everything made)")
    parser.add_argument("--fresh-reference", action="store_true",
                        help="run the reference again whatever the cache holds (GATE_FRESH=1 does too)")
    parser.add_argument("--python", help="run on this interpreter of the matrix of export/gate/reference_env.toml "
                                         "instead of its `python`; venvs and results get the version as a suffix "
                                         "(target/gate/venv-*-<version>, target/upstream-gate-<version>)")
    parser.add_argument("--area", help="run the test files of one area (export/gate/subsets.d/<area>.toml) "
                                       "and judge that area (scripts/unit_gate.sh)")
    args = parser.parse_args()
    started = time.monotonic()
    os.environ["PYTHONDONTWRITEBYTECODE"] = "1"
    os.environ.pop("PYTHONPYCACHEPREFIX", None)

    root = pinned_tree()
    # Another run that shares the checkout cannot check it out again under
    # this one: the shared lock is held until this process ends.
    require_held(root)
    sha = tree_commit(root) if not os.environ.get("PROTOCORE_UPSTREAM_REV") else root.name
    at_pin = sha == pin()
    subsets = load_subsets(root)
    if args.area:
        if args.tests != ["tests"]:
            raise SystemExit("--area names the test files itself; give either --area or test paths")
        if args.area not in subsets.areas:
            raise SystemExit(f"{args.area} is not an area of export/gate/subsets.d ({', '.join(subsets.areas)})")
        tests = sorted(rel for rel, owner in subsets.owner.items() if owner == args.area)
    else:
        tests = [t for t in args.tests]
    for item in tests:
        if not (root / item).exists() or Path(item).parts[0] != "tests":
            raise SystemExit(f"{item} is not a test path of the pinned checkout")
    whole = tests == ["tests"]
    env_spec = _environment()
    suffix = ""
    if args.python:
        allowed = [env_spec["python"], *env_spec.get("matrix", [])]
        if args.python not in allowed:
            raise SystemExit(f"--python {args.python}: not in export/gate/reference_env.toml ({', '.join(allowed)})")
        if args.python != env_spec["python"]:
            suffix = f"-{args.python}"
            env_spec["python"] = args.python
    if _wheel_profile() == "debug":
        if os.environ.get(WHEELS_FROM_ENV):
            raise SystemExit(f"{PROFILE_ENV}=debug builds its wheels; {WHEELS_FROM_ENV} names release builds")
        suffix += "-debug"
    global GATE_DIR
    GATE_DIR = REPO_ROOT / "target" / f"upstream-gate{suffix}"
    shown = f"area {args.area}: {len(tests)} files" if args.area else " ".join(tests)
    log(f"config: pin {sha}  python {env_spec['python']}  lock {env_spec['lock_sha256'][:16]}  "
        f"wheels {_wheel_profile()}  tests {shown}")

    # 1. reference -----------------------------------------------------------
    ref_venv = REPO_ROOT / "target" / "gate" / f"venv-reference{suffix}"
    # One cache per set of test paths: a unit gate's subset does not evict the
    # whole suite's result.
    ref_cache = GATE_DIR / ("reference-cache.json" if whole else
                            f"reference-cache-{hashlib.sha256(' '.join(tests).encode()).hexdigest()[:12]}.json")
    fresh = args.fresh_reference or bool(os.environ.get("GATE_FRESH"))
    if args.prepare:
        return _prepare(root, sha, tests, whole, env_spec, ref_venv, ref_cache, suffix, fresh)
    reference = _obtain_reference(root, sha, tests, whole, env_spec, ref_venv, ref_cache, fresh=fresh)
    ref_counts = _counts(reference["outcomes"])
    ref_line = (f"nodes={len(reference['collected'])} passed={ref_counts['passed']} skipped={ref_counts['skipped']} "
                f"failed={ref_counts['failed']} errors={ref_counts['error'] + len(reference['collection_errors'])}")
    reproduced = _reproduced(reference, whole)
    changed = tree_differences(root, sha)
    if not reproduced or changed:
        log("")
        log("== upstream gate ==")
        log(f"reference   py={env_spec['python']} lock={env_spec['lock_sha256'][:16]}  {ref_line}")
        for line in changed[:10]:
            log(f"checkout    changed: {line}")
        log("result      FAIL (the reference does not reproduce; the wheel is not compared)")
        return 1

    # 2. wheel ---------------------------------------------------------------
    t0 = time.monotonic()
    wheel_venv = REPO_ROOT / "target" / "gate" / f"venv-wheel{suffix}"
    # The wheel answers for a commit only when it is built from that commit's
    # tree: a change not committed, or a file git does not track, makes the
    # run a FAIL (it still runs, for the numbers).
    head_sha, dirty = _tree_state()
    for line in dirty[:20]:
        log(f"tree: not committed: {line}")
    # Both wheels (the gate's and the release's) are built once for this tree
    # and profile, together, or taken from where an earlier run kept them.
    wheels = _obtain_wheels(env_spec["python"], suffix)
    for kind, (path, how) in wheels.items():
        log(f"wheel {kind}: {path.name} ({how})")
    wheel_file = _publish_wheel(wheels["gate"][0], GATE_DIR / "wheel")
    release_file = _publish_wheel(wheels["release"][0], GATE_DIR / "wheel-release")
    wheel_py = _make_venv(wheel_venv, env_spec["python"], [str(wheel_file)])
    wheel_env = _clean_env(wheel_venv)
    site = _site_packages(wheel_py, wheel_env)
    log("wheel env: " + _versions(wheel_py, wheel_env))
    # The wheel a release ships (no features): the same checks, its own tests.
    release_must_run = [n for n in reference["collected"] if _file_of(n) == MUST_RUN_FILE
                        and reference["outcomes"].get(n) == "skipped"]

    def check_gate_wheel() -> tuple[dict, subprocess.CompletedProcess]:
        facts = _check_wheel(wheel_py, wheel_env, wheel_file, site)
        # The binding's tests compare some native objects with the pin's own
        # modules, loaded from the pinned checkout.
        binding = _binding_tests(wheel_py, wheel_env, root, turns)
        return facts, binding

    def guarded(fn, *args):
        try:
            return fn(*args)
        except BaseException:
            turns.abort()
            raise

    # The two checks use venvs of their own and the machine has the cores.
    turns = QuietTurns(2)
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        gate_future = pool.submit(guarded, check_gate_wheel)
        release_future = pool.submit(guarded, _release_wheel, env_spec["python"], root, suffix, release_must_run,
                                     release_file, turns)
        facts, binding = gate_future.result()
        release = release_future.result()
    for problem in facts["problems"]:
        log(f"wheel check: {problem}")
    binding_line = (binding.stdout.strip().splitlines() or ["(no output)"])[-1]
    log(f"binding tests: exit {binding.returncode}: {binding_line}")
    binding_failing = _keep_binding_output(binding, "wheel") if binding.returncode != 0 else []
    for line in binding_failing:
        log(f"binding tests: {line}")
    for problem in release["problems"]:
        log(f"release wheel: {problem}")
    for line in release.get("binding_failing", []):
        log(f"release wheel: binding: {line}")
    log(f"release wheel: {release['wheel']}: {len(release['problems'])} problems; binding tests: "
        f"{release['binding']}; must_run {release['must_run_passed']}/{release['must_run']}")
    build_seconds = round(time.monotonic() - t0, 1)

    # 3. wheel run -----------------------------------------------------------
    t0 = time.monotonic()
    # The suite runs from the pinned checkout, so a test that starts a child
    # interpreter (`python -c "import protocore..."`) would import the pin's
    # package from the working directory instead of the wheel's. Children of
    # the wheel run do not put the working directory on sys.path.
    files = sorted({_file_of(n) for n in reference["collected"] if _in_paths(_file_of(n), tests)})
    shard_config = _gate_shards.load_config()
    count = _gate_shards.shard_count(shard_config)
    if len(files) < _gate_shards.MIN_FILES_PER_SHARD * count:
        count = 1
    durations_file = GATE_DIR / "durations-wheel.json"
    try:
        known = json.loads(durations_file.read_text(encoding="utf-8")) if durations_file.exists() else {}
    except ValueError:
        known = {}
    costs = _gate_shards.file_costs(files, reference["collected"], {**reference.get("durations", {}), **known})
    main_shard = {"venv": wheel_venv, "py": wheel_py, "env": wheel_env, "site": site}
    shards = Shards(_shard_envs(count, env_spec["python"], suffix, wheel_file, main_shard), shard_config, costs)
    log(f"wheel run: {count} shard{'s' if count != 1 else ''}"
        + (f" over {len(files)} files, {len(shard_config['quiet'])} of them alone afterwards" if count > 1 else ""))
    if tests:
        wheel = _run_on_wheel(shards, root, tests, files, {}, None)
        if wheel.get("durations"):
            durations_file.write_text(json.dumps(wheel["durations"]), encoding="utf-8")
    else:
        wheel = {"collected": [], "outcomes": {}, "collection_errors": {}, "touched_stub": [],
                 "passed_touching_stub": [], "source_reads": {}, "parametrized_by_stand_in": [], "params": {},
                 "stub_reasons": {}, "stub_names": {}, "failure_text": {}, "spawned_python": {}, "collect_taint": {},
                 "problems": [], "turns": {}, "trace": {}}
    wheel_seconds = round(time.monotonic() - t0, 1)

    # 3b. identity rerun -----------------------------------------------------
    t0 = time.monotonic()
    passes = sorted(n for n, o in wheel["outcomes"].items() if o == "passed")
    identity = _identity_rerun(shards, root, passes)
    for nodeid, why in identity["flipped"].items():
        wheel["outcomes"][nodeid] = "stub"
        wheel["stub_reasons"][nodeid] = why
        wheel["passed_touching_stub"].append(nodeid)
    identity_seconds = round(time.monotonic() - t0, 1)
    failure_classes = _judge_failures(wheel, subsets.exceptions)
    failed_touching = set(failure_classes["stub"])
    failed_excepted = set(failure_classes["excepted"])
    failed_open = set(failure_classes["open"])
    failure_class = {**{n: "excepted" for n in failed_excepted}, **{n: "open" for n in failed_open}}
    changed = tree_differences(root, sha)

    # 4. comparison ----------------------------------------------------------
    result, extra = _classify(reference, wheel)
    native_path = _native_path(reference, wheel, result)
    stale_exceptions, exceptions_on_stub, exceptions_kept = _exception_classes(result, subsets.exceptions,
                                                                               _scan_requires(), subsets.either)
    exceptions_either = _either_kept(result, subsets.either)
    shard_report = wheel.get("shard_report") or {"shards": 1, "alone": False, "files": 0, "partition": [],
                                                 "duplicates": []}
    counts = _counts(result)
    split_counts = _split_counts(result, failure_class)
    collection_errors = wheel["collection_errors"]
    not_unbuilt = {k: v for k, v in collection_errors.items() if not v["unbuilt"]}
    must_run = [n for n in reference["collected"] if _file_of(n) == MUST_RUN_FILE
                and reference["outcomes"].get(n) == "skipped"]
    must_run_passed = sum(1 for n in must_run if result.get(n) == "passed")
    regressions = [n for n, o in reference["outcomes"].items() if o == "passed" and result.get(n) != "passed"]
    skipped_not_ref = [n for n, o in result.items() if o == "skipped" and reference["outcomes"].get(n) != "skipped"]
    touched = set(wheel["touched_stub"])
    passed_touching = set(wheel["passed_touching_stub"])

    areas_of_module, kinds = _source_map()
    stubs_by_area: Counter = Counter(areas_of_module.get(_module_of(q, areas_of_module), "?") for q in facts["stubs"])

    per_area: dict[str, Counter] = {area: Counter() for area in subsets.areas}
    for nodeid, outcome in result.items():
        area = subsets.owner.get(_file_of(nodeid), "?")
        per_area.setdefault(area, Counter())
        per_area[area]["nodes"] += 1
        per_area[area][outcome] += 1
        if nodeid in failed_touching:
            per_area[area]["touched"] += 1
        if nodeid in failed_excepted:
            per_area[area][f"{outcome}_excepted"] += 1
        if nodeid in failed_open:
            per_area[area][f"{outcome}_open"] += 1
        if outcome == "stub" and nodeid in passed_touching:
            per_area[area]["passed_touching"] += 1

    honest_problems = []
    if facts["problems"]:
        honest_problems.append(f"{len(facts['problems'])} wheel checks failed")
    if wheel["problems"]:
        honest_problems.append(f"{len(wheel['problems'])} loaded-package checks failed")
    if counts["missing"]:
        honest_problems.append(f"{counts['missing']} reference nodes missing on the wheel")
    if extra:
        honest_problems.append(f"{len(extra)} wheel nodes the reference does not have")
    if not_unbuilt:
        honest_problems.append(f"{len(not_unbuilt)} collection errors without UnbuiltError")
    if changed:
        honest_problems.append("the pinned checkout changed during the run")
    if binding.returncode != 0:
        honest_problems.append("the binding tests fail")
    if release["problems"]:
        honest_problems.append(_release_summary(release))
    if identity["problems"]:
        honest_problems.append(f"{len(identity['problems'])} problems in the identity rerun")
    for line in identity["problems"]:
        log(f"identity: {line}")
    if stale_exceptions:
        honest_problems.append(f"{len(stale_exceptions)} native exceptions sit on nodes that pass (stale): "
                               "remove them from export/gate/native_exceptions.d")
    shard_problems = _gate_shards.report_problems(shard_report, counts["missing"])
    if shard_problems:
        honest_problems.append("the nodes were not shared out once each: " + "; ".join(shard_problems))
    if dirty:
        honest_problems.append(f"the wheel was built from a tree with {len(dirty)} uncommitted paths")
    if native_path["without_native_drive"]:
        honest_problems.append(f"{len(native_path['without_native_drive'])} turn nodes passed without a native drive")
    if native_path["not_native"]:
        honest_problems.append(f"{len(native_path['not_native'])} nodes drove a turn that was not native")
    shape_unnamed, shape_stale = _source_shape_drift(reference) if whole else ([], [])
    if shape_unnamed or shape_stale:
        honest_problems.append(f"export/source_shape_exceptions.toml is not the reference's reads ({len(shape_unnamed)} "
                               f"nodes read sources unnamed, {len(shape_stale)} named functions read none): "
                               "check_source_shape.py --write")

    for line in wheel["problems"]:
        log(f"loaded package: {line}")
    for nodeid, error in sorted(collection_errors.items()):
        log(f"collection error ({'stub' if error['unbuilt'] else 'NOT UnbuiltError'}): {nodeid}: {error['error'][:160]}")
    for nodeid in [n for n, o in result.items() if o == "missing"][:50]:
        log(f"missing: {nodeid}")
    for nodeid in extra[:50]:
        log(f"extra: {nodeid}")
    report = {"reference": reference["outcomes"], "wheel": result, "extra": extra, "touched_stub": sorted(touched),
              "passed_touching_stub": sorted(passed_touching),
              "failed_touching_stub": sorted(failed_touching), "failed_excepted": sorted(failed_excepted),
              "failed_open": sorted(failed_open), "failure_reasons": wheel.get("failure_reasons", {}),
              "failure_text": {n: wheel.get("failure_text", {}).get(n, "") for n in failure_class},
              "source_reads": wheel["source_reads"],
              "stub_reasons": wheel.get("stub_reasons", {}), "stub_names": wheel.get("stub_names", {}),
              "spawned_python": wheel.get("spawned_python", {}),
              "collect_taint": wheel.get("collect_taint", {}), "fixture_taint": wheel.get("fixture_taint", []),
              "collection_errors": collection_errors, "stubs": facts["stubs"],
              "identity": identity, "native_path": native_path, "stale_exceptions": stale_exceptions,
              "exceptions_on_stub": exceptions_on_stub, "exceptions_kept_by_scan": exceptions_kept,
              "exceptions_kept_either": exceptions_either,
              "shard_report": shard_report}
    (GATE_DIR / "comparison.json").write_text(json.dumps(report, indent=0), encoding="utf-8")

    def row(name: str, c: Counter) -> str:
        cells = _cells(c)
        notes = []
        if c["passed_touching"]:
            notes.append(f"passes that used a stand-in, counted as stub: {c['passed_touching']}")
        if c["touched"]:
            notes.append(f"failed/errors whose failure names a stand-in, counted as stub: {c['touched']}")
        return f"  {name:<17} nodes={c['nodes']:<5} {cells}" + (f" ({'; '.join(notes)})" if notes else "")

    log("")
    log("== upstream gate ==")
    label = "" if at_pin else f"  (not the pin {pin()[:12]}: PROTOCORE_UPSTREAM_REV)"
    log(f"upstream    {sha}{label}")
    log(f"reference   py={env_spec['python']} lock={env_spec['lock_sha256'][:16]}  {ref_line}  "
        f"({reference.get('seconds', '?')} s)")
    log(f"tree        {head_sha[:12]} " + ("clean" if not dirty else f"NOT CLEAN ({len(dirty)} uncommitted paths)"))
    log(f"wheel       {wheel_file.name} _rs sha256={facts['extension_sha256'][:16]} "
        f"modules imported={len(facts['modules']) - len(facts['failures'])}/{len(facts['modules'])} (pin's 169 and protocore._native) "
        f"checks={'OK' if not facts['problems'] else 'FAIL'} binding_tests={'OK' if binding.returncode == 0 else 'FAIL'} "
        f"({build_seconds} s)")
    log(f"release     {release['wheel']} (no features) checks={'OK' if not release['problems'] else 'FAIL'} "
        f"binding_tests: {release['binding']} must_run={release['must_run_passed']}/{release['must_run']}")
    _log_binding_failures(binding_failing, release.get("binding_failing", []))
    log(f"wheel run   collected={len(wheel['collected'])} collection_errors={len(collection_errors)} "
        f"(UnbuiltError: {len(collection_errors) - len(not_unbuilt)}) "
        + _cells(split_counts) + f"  ({wheel_seconds} s)")
    accounted = len(result) - counts["missing"]
    log(f"shards      {shard_report['shards']}{' + 1 alone' if shard_report['alone'] else ''} "
        f"({shard_report['files']} test files): {accounted} of {len(reference['collected'])} reference nodes ran, "
        f"{len(shard_report['duplicates'])} ran in more than one shard, {counts['missing']} in none : "
        f"{'OK' if not shard_problems else 'FAIL'}")
    n_failed = counts["failed"] + counts["error"]
    log(f"failed      {n_failed} = excepted {len(failed_excepted)} + open {len(failed_open)}"
        f"  (excepted: a native exception's expect is in the failure; open: it is not; "
        f"{len(failed_touching)} more failed on a stand-in and are counted as stub)")
    for nodeid in sorted(failed_open)[:40]:
        log(f"open        {nodeid}: {wheel.get('failure_reasons', {}).get(nodeid, '')}")
    if len(failed_open) > 40:
        log(f"open        ... {len(failed_open) - 40} more in comparison.json (failure_reasons)")
    in_run = sum(1 for n in subsets.exceptions if n in result)
    log(f"exceptions  native={in_run} on nodes of this run: excepted={len(failed_excepted)} "
        f"stale={len(stale_exceptions)} passing but kept by the monkeypatch scan={len(exceptions_kept)} "
        f"kept (outcome either)={len(exceptions_either)} on stub nodes={len(exceptions_on_stub)}"
        f" : {'OK' if not stale_exceptions else 'FAIL'}")
    for nodeid in stale_exceptions:
        log(f"stale       {nodeid}: its native exception sits on a node that passes")
    for nodeid in exceptions_kept:
        log(f"required by monkeypatch scan (the node passes, its exception stays): {nodeid}")
    for nodeid in exceptions_either:
        log(f"kept (outcome either: the node passes or fails with its expect, silent difference "
            f"{subsets.either[nodeid]} of docs/native.md): {nodeid}")
    for nodeid in exceptions_on_stub[:20]:
        log(f"exception on a stub node (kept): {nodeid}")
    log(f"sets        reference_ids={len(reference['collected'])} accounted={len(result) - counts['missing']} "
        f"missing={counts['missing']} extra={len(extra)} : {'OK' if not counts['missing'] and not extra else 'FAIL'}")
    log(f"differential reference passed={ref_counts['passed']} of which wheel passed="
        f"{ref_counts['passed'] - len(regressions)}; skipped on the wheel only={len(skipped_not_ref)}")
    log(f"must_run    {must_run_passed}/{len(must_run)} passed ({MUST_RUN_FILE})")
    log(f"native_path turn_nodes={len(native_path['turn_nodes'])} (the reference ran a turn) "
        f"passed_on_wheel={len(native_path['passed'])} without_native_drive={len(native_path['without_native_drive'])} "
        f"not_native_drives={len(native_path['not_native'])} "
        f"runtime_info={'yes' if facts.get('runtime_info') else 'absent'} "
        f"engine={'built' if facts['engine']['built'] else 'stand-in'}"
        f"{' core_in_mro=' + str(facts['engine']['core_in_mro']) if facts['engine']['built'] else ''}"
        + (": " + " ".join(native_path["without_native_drive"] + native_path["not_native"])[:300]
           if native_path["without_native_drive"] or native_path["not_native"] else ""))
    shape_by_area = {a: c["source_shape"] for a, c in sorted(per_area.items()) if c["source_shape"]}
    log(f"source_shape {counts['source_shape']} passes read the pin's or the facade's sources, not the wheel's code"
        + (": " + " ".join(f"{a}={n}" for a, n in shape_by_area.items()) if shape_by_area else "")
        + (f"; reference: {len(reference.get('reference_source_reads', {}))} nodes read sources, "
           f"exceptions file {'matches' if not (shape_unnamed or shape_stale) else 'DIFFERS'}" if whole else ""))
    for nodeid in (shape_unnamed + shape_stale)[:20]:
        log(f"source_shape not in step with the reference: {nodeid}")
    not_collected = " ".join(f"{s}={len(identity['not_collected'].get(s, []))}" for s in SWAPS)
    replaced = " ".join(f"{s}={identity['replaced'].get(s, 0)}" for s in SWAPS)
    log(f"identity    {identity['passes']} passes rerun with the stand-ins swapped (names replaced: {replaced}): "
        f"{len(identity['flipped'])} depend on a stand-in by identity, counted as stub; "
        f"{len(identity['unattributed'])} changed without a swap too (left as they were); "
        f"not collected under a swap: {not_collected}  ({identity_seconds} s)"
        + (": " + " ".join(sorted(identity["flipped"]))[:300] if identity["flipped"] else ""))
    for line in identity["unattributed"][:10]:
        log(f"identity    unattributed: {line}")
    spawned = wheel.get("spawned_python", {})
    log(f"spawned     {len(spawned)} passes started a Python that sent no report back"
        + (": " + " ".join(sorted(spawned))[:300] if spawned else ""))
    reasons = wheel.get("stub_reasons", {})
    kinds_of_reason: Counter = Counter()
    for nodeid in passed_touching:
        for line in reasons.get(nodeid, []):
            kinds_of_reason[line.split(" ", 1)[0]] += 1
    log(f"stub passes {len(passed_touching)} passes did not run on built code, by first word of the reason: "
        + " ".join(f"{k}={n}" for k, n in sorted(kinds_of_reason.items())))
    log(f"collection  {len(wheel.get('collect_taint', {}))} test files or directories used a stand-in while imported; "
        f"{len(wheel.get('fixture_taint', []))} fixtures of a wider scope did")
    log(f"facade      modules={len(facts['modules'])} by_kind={dict(sorted(kinds.items()))} stubs_total={len(facts['stubs'])}")
    log("stubs_by_area " + " ".join(f"{a}={n}" for a, n in sorted(stubs_by_area.items())))
    log("areas")
    for area in sorted(per_area):
        log(row(area, per_area[area]))
    log(row("total", sum(per_area.values(), Counter())))
    log(f"elapsed     {round(time.monotonic() - started, 1)} s")
    if args.area and at_pin:
        return _unit_verdict(args.area, result=result, extra=extra, reference=reference, wheel=wheel, facts=facts,
                             honest_problems=honest_problems, must_run=must_run,
                             failure_class=failure_class, exceptions=subsets.exceptions, areas_of_module=areas_of_module, tests=tests,
                             native_path=native_path, waits_on=subsets.waits_on.get(args.area),
                             binding_failing=(binding_failing, release.get("binding_failing", [])))
    status, failing, accepted = upstream_verdict(
        honest_problems=honest_problems, result=result, reference_outcomes=reference["outcomes"], must_run=must_run,
        failure_class=failure_class, facade_stubs=facts["stubs"])
    for line in failing:
        log(f"FAIL        {line}")
    log(f"stand-ins   {len(facts['stubs'])} in the facade, ceiling {FACADE_STAND_IN_CEILING}"
        + (": lower FACADE_STAND_IN_CEILING" if len(facts["stubs"]) < FACADE_STAND_IN_CEILING else ""))
    verdict = {0: "PASS", 3: "RED (accepted only: " + ", ".join(accepted) + ")"}.get(
        status, "FAIL (" + "; ".join(failing) + ")")
    if not at_pin:
        log(f"result      NOT A GATE ({verdict} at {sha[:12]}, not the pin)")
        return 2
    log(f"result      {verdict}")
    return status


if __name__ == "__main__":
    raise SystemExit(main())
