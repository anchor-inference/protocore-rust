# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What every interpreter of the gate's wheel venv does for the gate.

The runner installs this file into the wheel venv as
``_protocore_gate_child.py`` with a ``_protocore_gate_child.pth`` that imports
it, so it runs at the start of every interpreter of that venv - the pytest
process and every Python a test starts - whatever environment the test
hands its child. While the runner's pointer file ``<venv>/protocore-gate.json``
exists (it is written before the upstream suite and removed after), it:

* **guards the import**: ``protocore`` imports from the venv's
  site-packages only; any other root (the pinned checkout in the working
  directory, a ``PYTHONPATH`` entry) is refused with an ``ImportError``;
* **traces stand-ins** (:class:`Reach`): ``sys.monitoring`` reports the
  code objects that start; for the observed code (the pinned ``tests/`` tree,
  the facade's verbatim modules, a child's ``__main__``) the names its
  bytecode loads are resolved, and a name that is a stand-in, or holds one,
  or was computed from one at module level, is a *reach*: the code saw a
  stand-in without using it in a way that counts (``x is None``, passing it
  on, storing it);
* **separates the import base**: hits made while a module of the facade is
  being imported (``<module>`` code of ``site-packages/protocore``) are the
  import's, not the test's (:attr:`Reach.import_hits`);
* **keeps its tracing**: a test that frees the gate's ``sys.monitoring`` tool,
  takes its id, replaces a callback or changes its events is seen at the
  next check (:meth:`Reach.check`, at the start and the end of every
  window); the tracing is armed again and the window says it was tampered
  with, so the node is not a pass;
* **swaps the stand-ins** when the pointer names ``swap``: as each
  ``protocore`` module is imported, every stand-in bound in a ``protocore``
  module is replaced by ``None`` (``swap = "none"``) or deleted (``swap =
  "absent"``), see :func:`swap_stand_ins`. A test whose
  outcome changes then depended on a stand-in by identity (``x is not
  None``, ``hasattr``, ``getattr(m, "x", None)``, a default argument, a class
  attribute, a value a module computed at import) without using it;
* in a child (any interpreter but the pytest process, which calls
  :func:`become_runner`): writes ``<report_dir>/<pid>.json`` at exit with its
  stand-in hits, the import base, its reaches, the node that started it (the
  ``PROTOCORE_GATE_NODE`` it inherited, else the runner's
  ``<report_dir>/current-node`` when it started) and its chain of parent
  pids, so the runner matches it with the node and the process it came from.
  A child that does not write one (killed, ``-S``, another interpreter)
  leaves its parent node without data, and the gate does not count it as
  passed.
"""
from __future__ import annotations

import atexit
import dis
import importlib.machinery
import json
import os
import sys
import types
from pathlib import Path

POINTER = Path(sys.prefix) / "protocore-gate.json"
TOOL = 4  # sys.monitoring tool id; 0-2 and 5 are named by the standard library
TOOL_NAME = "protocore-gate"
NODE_ENV = "PROTOCORE_GATE_NODE"
CURRENT_NODE = "current-node"  # file in the report directory: the window open now
_MISSING = object()
_LOADS_GLOBAL = frozenset({"LOAD_GLOBAL", "LOAD_NAME", "LOAD_FROM_DICT_OR_GLOBALS"})
_LOADS_LOCAL = frozenset({"LOAD_FAST", "LOAD_FAST_CHECK", "LOAD_DEREF", "LOAD_FAST_AND_CLEAR"})
_STORES = frozenset({"STORE_NAME", "STORE_GLOBAL"})


def _hits() -> int:
    rs = sys.modules.get("protocore._rs")
    return rs.unbuilt_hits() if rs is not None else 0


def _stand_in_type():
    rs = sys.modules.get("protocore._rs")
    return getattr(rs, "_Unbuilt", None) if rs is not None else None


class ImportGuard:
    """``sys.meta_path`` entry: ``protocore`` comes from site-packages or not at all.

    With ``swap``, every ``protocore`` module it finds gets a loader that
    swaps the stand-ins as soon as the module has run (:func:`swap_stand_ins`).
    """

    def __init__(self, site_packages: Path, swap: str | None = None) -> None:
        self.site = str(site_packages) + os.sep
        self.swap = swap

    def find_spec(self, name, path=None, target=None):
        if name != "protocore" and not (self.swap is not None and name.startswith("protocore.")):
            return None
        spec = importlib.machinery.PathFinder.find_spec(name, path)
        if name == "protocore":
            origin = (spec.origin or "") if spec is not None else ""
            locations = list(spec.submodule_search_locations or []) if spec is not None else []
            if spec is None or not origin.startswith(self.site) or any(not loc.startswith(self.site) for loc in locations):
                raise ImportError(
                    f"the gate's wheel venv imports protocore from {self.site} only, not from "
                    f"{origin or locations or 'nowhere'} (sys.path[0:3]={sys.path[:3]})"
                )
        if self.swap is not None and spec is not None and spec.loader is not None:
            spec.loader = _SwappingLoader(spec.loader, self.swap)
        return spec


class _SwappingLoader:
    """The loader of a ``protocore`` module that swaps the stand-ins once it has run."""

    def __init__(self, loader, mode: str) -> None:
        self._loader = loader
        self._mode = mode

    def __getattr__(self, name):
        return getattr(self._loader, name)

    def create_module(self, spec):
        return self._loader.create_module(spec)

    def exec_module(self, module) -> None:
        # The facade's own module code runs on the stand-ins (``X | None`` in
        # an annotation, ``from m import X``); the test's code sees them
        # swapped. So an import puts them back while any protocore module
        # runs, and swaps them again when the outermost import is done.
        if not _RUNNING:
            _restore_stand_ins()
        _RUNNING.append(module.__name__)
        try:
            self._loader.exec_module(module)
        finally:
            _RUNNING.remove(module.__name__)
            if not _RUNNING:
                swap_stand_ins(self._mode)


SWAPPED = {"mode": None, "replaced": 0, "names": []}
_RUNNING: list[str] = []  # protocore modules whose code is running now
_TAKEN: list[tuple[dict, str, object]] = []  # (module namespace, name, stand-in) swapped out


def _restore_stand_ins() -> None:
    for namespace, key, value in _TAKEN:
        namespace[key] = value
        hook = namespace.get("__getattr__")
        if isinstance(hook, _AbsentGetattr):
            hook.gone.discard(key)
    _TAKEN.clear()
_IMPORTING_OPS = frozenset({"IMPORT_FROM", "CALL_INTRINSIC_1"})  # ``from m import x`` / ``import *``


class _AbsentGetattr:
    """A module ``__getattr__`` for swap ``absent``: a deleted stand-in is not there.

    ``hasattr``, ``getattr`` and attribute reads find nothing; an import
    statement (``from m import x``, ``import *``) still binds the name, to
    ``None``, so a test file that imports a stand-in by name is still
    collected, and its tests see ``None`` where the stand-in was.
    """

    def __init__(self, module: str, previous) -> None:
        self.module = module
        self.gone: set[str] = set()
        self.previous = previous

    def __call__(self, name: str):
        if name in self.gone:
            frame = sys._getframe(1)
            try:
                op = dis.opname[frame.f_code.co_code[frame.f_lasti]]
            except (IndexError, AttributeError):
                op = ""
            if op in _IMPORTING_OPS:
                return None
            raise AttributeError(f"module {self.module!r} has no attribute {name!r} (stand-in swapped out)")
        if self.previous is not None:
            return self.previous(name)
        raise AttributeError(f"module {self.module!r} has no attribute {name!r}")


def swap_stand_ins(mode: str) -> int:
    """Replace every stand-in bound in a ``protocore`` module.

    ``mode`` ``none`` binds ``None`` in its place, ``absent`` deletes the
    name (:class:`_AbsentGetattr`). It runs each time an outermost import of
    a ``protocore`` module is done, so nothing is imported that the test
    would not have imported itself; the stand-ins are back while the next
    import runs (:class:`_SwappingLoader`). Returns how many names are
    swapped out now.
    """
    if mode not in ("none", "absent"):
        raise ValueError(f"unknown swap mode {mode!r}")
    stand_in = _stand_in_type()
    replaced = 0
    if stand_in is not None:
        for name, module in list(sys.modules.items()):
            if module is None or name in _RUNNING or not (name == "protocore" or name.startswith("protocore.")):
                continue
            namespace = getattr(module, "__dict__", None)
            if not isinstance(namespace, dict):
                continue
            for key, value in list(namespace.items()):
                if not isinstance(value, stand_in):
                    continue
                _TAKEN.append((namespace, key, value))
                if mode == "none":
                    namespace[key] = None
                else:
                    hook = namespace.get("__getattr__")
                    if not isinstance(hook, _AbsentGetattr):
                        hook = namespace["__getattr__"] = _AbsentGetattr(name, hook)
                    del namespace[key]
                    hook.gone.add(key)
                replaced += 1
    SWAPPED["mode"] = mode
    SWAPPED["replaced"] = len(_TAKEN)
    # By name, so the runs of several processes can be counted as one run.
    SWAPPED["names"] = sorted(f"{ns.get('__name__', '?')}.{key}" for ns, key, _ in _TAKEN)
    return len(_TAKEN)


class Reach:
    """Which observed code saw a stand-in, and the hits imports made."""

    def __init__(self, observed_dirs: list[str], observed_files: list[str], facade_dir: str) -> None:
        self.dirs = tuple(d.rstrip(os.sep) + os.sep for d in observed_dirs)
        self.files = frozenset(observed_files)
        self.facade = facade_dir.rstrip(os.sep) + os.sep
        self.main_names = {"<string>", "<stdin>"}
        self.reached: list[str] = []
        self.import_hits = 0
        # Hits made by the module code of observed files (a test module, a
        # conftest) less the facade imports inside it: what a test file does
        # with stand-ins when it is imported, apart from what pytest's own
        # collection does with the names it finds there.
        self.module_hits: dict[str, int] = {}  # file -> hits its module code made
        self._open_imports: list[tuple[types.CodeType, int]] = []
        self._open_modules: list[tuple[types.CodeType, int, int]] = []
        self._modules: list[tuple[types.CodeType, dict]] = []
        self._deferred: list[tuple[types.CodeType, dict, str]] = []
        self._tainted: dict[int, set[str]] = {}  # id(module globals) -> names computed from a stand-in
        self._analysis: dict[types.CodeType, list] = {}
        self.enabled = False
        mon = sys.monitoring
        # Bound once, so a check can tell its own callbacks from another's.
        self._callbacks = {mon.events.PY_START: self._start, mon.events.PY_RETURN: self._return,
                           mon.events.PY_UNWIND: self._unwind}
        self._events = mon.events.PY_START | mon.events.PY_UNWIND
        self.tampered: list[str] = []  # what a check found since the window opened

    # -- monitoring ----------------------------------------------------------
    def enable(self) -> None:
        mon = sys.monitoring
        mon.use_tool_id(TOOL, TOOL_NAME)
        for event, callback in self._callbacks.items():
            mon.register_callback(TOOL, event, callback)
        mon.set_events(TOOL, self._events)
        self.enabled = True

    def disable(self) -> None:
        if self.enabled:
            sys.monitoring.set_events(TOOL, 0)
            sys.monitoring.free_tool_id(TOOL)
            self.enabled = False

    def check(self) -> list[str]:
        """Whether the tracing is still the gate's; arm it again when it is not.

        Returns what was found changed (empty when nothing was): the tool id
        freed or taken under another name, a callback replaced, the events
        changed. Registering a callback returns the one it replaces, so the
        check itself puts the gate's callbacks back.
        """
        if not self.enabled:
            return []
        mon = sys.monitoring
        found: list[str] = []
        name = mon.get_tool(TOOL)
        if name != TOOL_NAME:
            found.append(f"sys.monitoring tool {TOOL} is {name!r}, not {TOOL_NAME!r}")
            if name is not None:
                mon.set_events(TOOL, 0)
                mon.free_tool_id(TOOL)
            mon.use_tool_id(TOOL, TOOL_NAME)
        for event, callback in self._callbacks.items():
            previous = mon.register_callback(TOOL, event, callback)
            if previous != callback and name == TOOL_NAME:
                found.append(f"the callback of event {event} was replaced by {previous!r}"[:160])
        events = mon.get_events(TOOL)
        if events != self._events:
            if name == TOOL_NAME:
                found.append(f"the events of tool {TOOL} were set to {events}, not {self._events}")
            mon.set_events(TOOL, self._events)
        if found:
            mon.restart_events()
            self.tampered.extend(found)
        return found

    def window(self) -> list[str]:
        """Start a new window: every code object reports its next start again.

        Module code that ran since the last window (outside any) is still
        read for what it computed from a stand-in. Returns what the check of
        the tracing found changed outside any window (the tracing is armed
        again either way).
        """
        if self._modules:
            self._taint_modules(self._modules)
        self.reached = []
        self._modules = []
        self._deferred = []
        outside = self.check()
        self.tampered = []
        if self.enabled:
            sys.monitoring.restart_events()
        return outside

    def observed(self, filename: str) -> bool:
        return filename in self.files or filename.startswith(self.dirs) or filename in self.main_names

    def _start(self, code: types.CodeType, offset: int):
        filename = code.co_filename
        if code.co_name == "<module>" and filename.startswith(self.facade):
            self._open_imports.append((code, _hits()))
            sys.monitoring.set_local_events(TOOL, code, sys.monitoring.events.PY_RETURN)
            if not self.observed(filename):
                return sys.monitoring.DISABLE
        if not self.observed(filename):
            return sys.monitoring.DISABLE
        frame = sys._getframe(1)
        if code.co_name == "<module>":
            # Module code: what it binds is only there once it has run.
            self._modules.append((code, frame.f_globals))
            if not filename.startswith(self.facade):
                self._open_modules.append((code, _hits(), self.import_hits))
                sys.monitoring.set_local_events(TOOL, code, sys.monitoring.events.PY_RETURN)
        else:
            self._check(code, frame.f_globals, f"{_short(filename)}:{code.co_name}", frame)
        return sys.monitoring.DISABLE

    def _close_import(self, code: types.CodeType) -> None:
        """A facade module finished importing: the outermost import takes the credit."""
        for i in range(len(self._open_imports) - 1, -1, -1):
            if self._open_imports[i][0] is code:
                before = self._open_imports[i][1]
                del self._open_imports[i:]
                if i == 0:
                    self.import_hits += _hits() - before
                return

    def _return(self, code, offset, value):
        if code.co_name == "<module>":
            if code.co_filename.startswith(self.facade):
                self._close_import(code)
            else:
                for i in range(len(self._open_modules) - 1, -1, -1):
                    if self._open_modules[i][0] is code:
                        _, hits, imports = self._open_modules[i]
                        del self._open_modules[i:]
                        own = (_hits() - hits) - (self.import_hits - imports)
                        if own > 0:
                            name = code.co_filename
                            self.module_hits[name] = self.module_hits.get(name, 0) + own
                        break
        return None

    def _unwind(self, code, offset, exc):
        if self._open_imports and code.co_name == "<module>" and code.co_filename.startswith(self.facade):
            # An import that fails gets no credit for the hits it made.
            for i in range(len(self._open_imports) - 1, -1, -1):
                if self._open_imports[i][0] is code:
                    del self._open_imports[i:]
                    break
        return None

    # -- analysis ------------------------------------------------------------
    def _instructions(self, code: types.CodeType) -> list:
        found = self._analysis.get(code)
        if found is None:
            found = [(ins.opname, ins.argval) for ins in dis.get_instructions(code)]
            self._analysis[code] = found
        return found

    def tainted(self, value, depth: int = 0) -> bool:
        """``value`` is a stand-in or holds one (containers, defaults, bases)."""
        stand_in = _stand_in_type()
        if stand_in is None or depth > 3:
            return False
        if isinstance(value, stand_in):
            return True
        kind = type(value)
        if kind in (list, tuple, set, frozenset):
            return len(value) <= 4096 and any(self.tainted(v, depth + 1) for v in value)
        if kind is dict:
            return len(value) <= 4096 and any(
                self.tainted(k, depth + 1) or self.tainted(v, depth + 1) for k, v in value.items()
            )
        if kind is types.FunctionType:
            return any(self.tainted(v, depth + 1) for v in (value.__defaults__ or ())) or any(
                self.tainted(v, depth + 1) for v in (value.__kwdefaults__ or {}).values()
            )
        if isinstance(value, type):
            bases = value.__dict__.get("__orig_bases__", ())
            return isinstance(bases, tuple) and any(isinstance(b, stand_in) for b in bases)
        args = getattr(value, "__args__", None) if kind.__module__ in ("typing", "types") else None
        if isinstance(args, tuple):
            return any(self.tainted(v, depth + 1) for v in args)
        return False

    def _value_taint(self, value, owner_globals: dict | None, name: str) -> bool:
        if self.tainted(value):
            return True
        return owner_globals is not None and name in self._tainted.get(id(owner_globals), ())

    @staticmethod
    def _attr(base, name: str):
        if isinstance(base, types.ModuleType):
            return base.__dict__.get(name, _MISSING), base.__dict__
        if isinstance(base, type):
            for klass in base.__mro__:
                if name in klass.__dict__:
                    return klass.__dict__[name], None
        return _MISSING, None

    def _walk(self, code: types.CodeType, globals_: dict, where: str, frame, module_level: bool) -> bool:
        """Resolve the loads of ``code``; at module level, note what it computed from a stand-in."""
        builtins = globals_.get("__builtins__", {})
        builtins = builtins.__dict__ if isinstance(builtins, types.ModuleType) else builtins
        imports: dict[str, object] = {}
        importing: str | None = None
        from_names: list[str] = []
        current = _MISSING
        current_owner = None
        pending = False
        hit = False
        tainted_here = self._tainted.setdefault(id(globals_), set()) if module_level else None
        for op, arg in self._instructions(code):
            if op == "IMPORT_NAME":
                importing, from_names = arg, []
                current = _MISSING
                continue
            if op == "IMPORT_FROM":
                from_names.append(arg)
                continue
            if importing is not None and op in ("STORE_FAST", "STORE_NAME", "STORE_GLOBAL", "STORE_DEREF"):
                imports[arg] = _imported(importing, from_names)
                if from_names and importing.split(".")[1:] != from_names:
                    from_names = []  # ``from m import x, y``: the next name is read off m again
                else:
                    importing = None
                pending = False
                continue
            if importing is not None:
                if op == "SWAP" or (op == "POP_TOP" and from_names):
                    continue  # ``import a.b.c as t`` drops the packages it walks through
                importing, from_names = None, []
            if op in _LOADS_GLOBAL:
                if arg in globals_:
                    current, current_owner = globals_[arg], globals_
                elif arg in imports:
                    current, current_owner = imports[arg], None
                else:
                    current, current_owner = builtins.get(arg, _MISSING), None
                if current is not _MISSING and self._value_taint(current, current_owner, arg):
                    self.reached.append(f"{where}: {arg}")
                    hit = pending = True
                continue
            if op in _LOADS_LOCAL:
                # A local is known only when the code bound it by an import.
                current, current_owner = imports.get(arg, _MISSING), None
                if current is not _MISSING and self.tainted(current):
                    self.reached.append(f"{where}: {arg}")
                    hit = pending = True
                continue
            if op in ("LOAD_ATTR", "LOAD_SUPER_ATTR", "LOAD_METHOD"):
                if current is _MISSING:
                    continue
                base = current
                current, current_owner = self._attr(base, arg)
                if current is not _MISSING and self._value_taint(current, current_owner, arg):
                    self.reached.append(f"{where}: {getattr(base, '__name__', '?')}.{arg}")
                    hit = pending = True
                continue
            if module_level and op in _STORES:
                if pending:
                    value = globals_.get(arg, _MISSING)
                    if not isinstance(value, (types.FunctionType, type, types.ModuleType)):
                        tainted_here.add(arg)
                pending = False
            current = _MISSING
        return hit

    def _check(self, code, globals_, where, frame) -> None:
        if self._walk(code, globals_, where, frame, module_level=False):
            return
        # Imports inside a function are resolved once the window closes.
        if any(op == "IMPORT_NAME" for op, _ in self._instructions(code)):
            self._deferred.append((code, globals_, where))

    def _taint_modules(self, modules: list) -> None:
        """Note what each module's code computed from a stand-in."""
        saved = self.reached
        for _ in range(3):  # what one module computes from a stand-in another may read
            before = sum(len(v) for v in self._tainted.values())
            self.reached = []
            for code, globals_ in modules:
                self._walk(code, globals_, f"{_short(code.co_filename)}:<module>", None, module_level=True)
            if sum(len(v) for v in self._tainted.values()) == before:
                break
        self.reached = saved

    def settle(self) -> list[str]:
        """Analyse the module code and deferred functions of the window; return its reaches.

        A module's own code that loads a stand-in at import (an annotation,
        ``x = Stand_in``, ``ACTIVE = Stand_in is not None``) is not a reach by
        itself: what it computed from the stand-in is noted as tainted, and the
        code that later reads it is the reach. The module code of a child's
        ``__main__`` is the exception: it is the test's own code.
        """
        self.check()
        reached = list(self.reached)
        modules = list(self._modules)
        self._taint_modules(modules)
        self.reached = []
        for code, globals_ in modules:
            if code.co_filename in self.main_names:
                self._walk(code, globals_, f"{_short(code.co_filename)}:<module>", None, module_level=True)
        for code, globals_, where in self._deferred:
            self._walk(code, globals_, where, None, module_level=False)
        reached.extend(self.reached)
        self.reached = []
        self._modules = []
        self._deferred = []
        return list(dict.fromkeys(reached))


def _imported(module: str, from_names: list[str]):
    """The value an import statement binds, after the IMPORT_FROMs seen so far.

    ``import a.b.c as t`` reads ``b`` and ``c`` off ``a``: the module ``a.b.c``.
    ``from a.b import x`` binds ``x`` of ``a.b``; ``import a.b`` binds ``a``.
    """
    if not from_names:
        return sys.modules.get(module.split(".")[0], _MISSING)
    if module.split(".")[1:] == from_names:
        return sys.modules.get(module, _MISSING)
    base = sys.modules.get(module, _MISSING)
    if isinstance(base, types.ModuleType):
        return base.__dict__.get(from_names[-1], sys.modules.get(f"{module}.{from_names[-1]}", _MISSING))
    return _MISSING


def _short(filename: str) -> str:
    marker = os.sep + "tests" + os.sep
    if marker in filename:
        return "tests" + os.sep + filename.split(marker, 1)[1]
    marker = os.sep + "site-packages" + os.sep
    if marker in filename:
        return filename.split(marker, 1)[1]
    return filename


# -- set-up at interpreter start -------------------------------------------------

REACH: Reach | None = None
_RUNNER = False
_CONFIG: dict = {}
_STARTED: dict = {}  # node and parent pids, read when the interpreter started


def ancestors(pid: int) -> list[int]:
    """The parent pids of ``pid``, nearest first, up to init (from ``/proc``)."""
    chain: list[int] = []
    while pid > 1 and len(chain) < 64:
        try:
            stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
            pid = int(stat.rsplit(")", 1)[1].split()[1])
        except (OSError, ValueError, IndexError):
            break
        chain.append(pid)
    return chain


def _starting_node(report_dir: Path) -> str | None:
    """The node that started this interpreter: the inherited variable, else the runner's file."""
    node = os.environ.get(NODE_ENV)
    if node:
        return node
    try:
        return json.loads((report_dir / CURRENT_NODE).read_text(encoding="utf-8")).get("node")
    except (OSError, ValueError, AttributeError):
        return None


def become_runner() -> Reach | None:
    """Called by the gate plugin in the pytest process: it reports, it is not a child."""
    global _RUNNER
    _RUNNER = True
    return REACH


def _report() -> None:
    if _RUNNER or REACH is None:
        return
    reached = REACH.settle()
    out = Path(_CONFIG["report_dir"]) / f"{os.getpid()}.json"
    data = {
        "pid": os.getpid(),
        "ppid": os.getppid(),
        "ancestors": _STARTED.get("ancestors", []),
        "node": _STARTED.get("node"),
        "argv": sys.argv[:6],
        "protocore": "protocore" in sys.modules,
        "hits": _hits(),
        "import_hits": REACH.import_hits,
        "reached": reached[:20],
        "tampered": REACH.tampered[:5],
    }
    tmp = out.with_suffix(".tmp")
    tmp.write_text(json.dumps(data), encoding="utf-8")
    tmp.replace(out)


def _install() -> None:
    global REACH, _CONFIG
    try:
        _CONFIG = json.loads(POINTER.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return
    _STARTED["ancestors"] = ancestors(os.getpid())
    _STARTED["node"] = _starting_node(Path(_CONFIG["report_dir"]))
    sys.meta_path.insert(0, ImportGuard(Path(_CONFIG["site_packages"]), _CONFIG.get("swap")))
    REACH = Reach(_CONFIG["observed_dirs"], _CONFIG["observed_files"], _CONFIG["facade_dir"])
    main = sys.argv[0] if sys.argv and sys.argv[0] not in ("", "-c", "-m") else None
    if main:
        REACH.main_names.update({main, os.path.abspath(main)})
    REACH.enable()
    atexit.register(_report)


_install()
