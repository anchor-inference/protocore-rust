# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the package leaves for the cyclic garbage collector to walk.

Every object the collector tracks is walked by each full collection of the
host process, and a full collection lands inside whatever call of the host
happens to allocate at that moment. So the number of tracked objects that
``import protocore`` leaves behind, and that an engine keeps for itself, is
held under a ceiling here; a change that raises it has to raise the ceiling
on purpose.
"""
from __future__ import annotations

import json
import subprocess
import sys
import textwrap

#: Tracked objects ``import protocore`` (with ``runtime.query_engine``) adds
#: beyond its own dependencies on CPython 3.12 at the time of writing:
#: 22 455 on PyO3 0.29 and 23 533 since PyO3 0.30, which makes every
#: ``#[pyclass]`` instance an object of the collector whether the class
#: traverses anything or not: the 1 078 more are the field descriptors and
#: ``FieldInfo`` of the native models (631 + 253), the native methods
#: (40 + 29) and the dicts of some of them. The ceiling leaves room for a few
#: dozen new names.
IMPORT_CEILING = 23_600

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
    ceiling = IMPORT_CEILING if probe["version"] == [3, 12] else int(IMPORT_CEILING * 1.15)
    assert probe["added"] <= ceiling, (
        f"import protocore leaves {probe['added']} objects tracked by the collector, "
        f"the ceiling is {ceiling}"
    )
