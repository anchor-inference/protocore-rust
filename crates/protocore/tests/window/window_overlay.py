"""pytest plugin: the pin's package with the window's names served by the native extension.

Loaded with ``-p window_overlay`` before the pin's conftest. The extension is
``protocore/_rs.abi3.so`` beside a copy of the pinned package; every name the
window's fragment builds replaces the pin's own in its module before any other
module imports it, so the pin's own Pydantic models flow through the native
functions.
"""
from __future__ import annotations

import importlib
import os
import tomllib

FRAGMENT = os.environ["WINDOW_FRAGMENT"]
data = tomllib.loads(open(FRAGMENT, encoding="utf-8").read())
import protocore._rs as rs  # noqa: E402

patched = []
for qualname in data["names"]:
    module, _, name = qualname.rpartition(".")
    target = importlib.import_module(module)
    ns = rs
    for part in module.split(".")[1:]:
        ns = getattr(ns, part)
    setattr(target, name, getattr(ns, name))
    patched.append(qualname)
os.environ["WINDOW_OVERLAY_PATCHED"] = str(len(patched))

# Modules that imported a name before it was swapped hold the pin's object:
# import the whole package now and rebind every such reference.
import pkgutil  # noqa: E402
import sys  # noqa: E402

import protocore  # noqa: E402

for info in pkgutil.walk_packages(protocore.__path__, "protocore."):
    try:
        importlib.import_module(info.name)
    except Exception:  # noqa: BLE001
        pass
rebound = 0
for qualname in patched:
    module, _, name = qualname.rpartition(".")
    native = getattr(sys.modules[module], name)
    for mname, mod in list(sys.modules.items()):
        if not mname.startswith("protocore") or mod is None or mname.startswith("protocore._rs"):
            continue
        value = mod.__dict__.get(name)
        if value is not None and value is not native and getattr(value, "__module__", None) == module:
            setattr(mod, name, native)
            rebound += 1
os.environ["WINDOW_OVERLAY_REBOUND"] = str(rebound)
