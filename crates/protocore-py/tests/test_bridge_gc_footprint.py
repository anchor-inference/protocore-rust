# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the package leaves for the cyclic garbage collector to walk.

Every object the collector tracks is walked by each full collection of the
host process, and a full collection lands inside whatever call of the host
happens to allocate at that moment. So the number of tracked objects that
``import protocore`` leaves behind, and that an engine keeps for itself, is
held under a ceiling per interpreter version here; a change that raises it
has to raise the ceiling on purpose.
"""
from __future__ import annotations

import json
import subprocess
import sys
import textwrap

#: Tracked objects ``import protocore`` (with ``runtime.query_engine``) adds
#: beyond its own dependencies, as measured (the count does not vary from one
#: run to the next): 23 471 on CPython 3.12, 23 426 on 3.13, 25 821 on 3.14 and 24 834 on 3.15 (3.15.2).
#: Since PyO3 0.30 every ``#[pyclass]`` instance is an object of the collector
#: whether its class traverses anything or not, which added 1 078 on 3.12 (from
#: 22 455): the ``FieldInfo`` (631) and field descriptors (253) of the native
#: models, the native methods (40 + 29) and the dicts of some of them. Taking
#: them off the collector needs ``PyObject_GC_UnTrack``, which is not a safe
#: call, and the ``model_fields`` of a class is a class attribute, made with the
#: class: neither can be left for later without a change of the models' shape.
#:
#: The ceilings are the measured counts and about 2% (a few hundred objects):
#: room for a handful of new classes, not for a field list that doubles. A run
#: above one is a reason to measure what it adds and to say so here, not to
#: raise it by the difference.
IMPORT_CEILINGS = {(3, 12): 24_000, (3, 13): 24_000, (3, 14): 26_400, (3, 15): 25_400}
#: A version not measured yet (3.16 and later) gets the dearest measured one and 15%.
IMPORT_CEILING_UNMEASURED = int(max(IMPORT_CEILINGS.values()) * 1.15)

_PROBE = textwrap.dedent(
    """
    import gc, json, sys
    # The dependencies first: what they make is theirs, not the package's.
    import asyncio, dataclasses, enum, inspect, json as _json, logging, re, typing
    import jinja2, pydantic, pydantic_core
    gc.collect()
    before = len(gc.get_objects())
    import protocore
    import protocore.runtime.query_engine
    gc.collect()
    print(json.dumps({"added": len(gc.get_objects()) - before,
                      "version": list(sys.version_info[:2])}))
    """
)


def test_import_leaves_tracked_objects_under_the_ceiling() -> None:
    out = subprocess.run([sys.executable, "-P", "-c", _PROBE], capture_output=True, text=True, check=True)
    probe = json.loads(out.stdout.strip().splitlines()[-1])
    ceiling = IMPORT_CEILINGS.get(tuple(probe["version"]), IMPORT_CEILING_UNMEASURED)
    assert probe["added"] <= ceiling, (
        f"import protocore leaves {probe['added']} objects tracked by the collector, "
        f"the ceiling is {ceiling}"
    )


def test_every_interpreter_the_gate_runs_has_a_measured_ceiling() -> None:
    """A version of ``reference_env.toml`` held to the fallback is a version nobody measured."""
    import tomllib
    from pathlib import Path

    env = tomllib.loads((Path(__file__).resolve().parents[3] / "export" / "gate" / "reference_env.toml").read_text())
    versions = {tuple(int(part) for part in text.split(".")[:2]) for text in [env["python"], *env["matrix"]]}
    assert versions <= set(IMPORT_CEILINGS), sorted(versions - set(IMPORT_CEILINGS))
