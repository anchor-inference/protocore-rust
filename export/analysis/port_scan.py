#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Static portability / GIL-risk scan of a Python tree.

No tool names "GIL duration" from source. This walker flags patterns that
in CPython (a) hold the GIL on the asyncio loop without yielding,
(b) are CPU-heavy on the hot path, or (c) are awkward to translate into
Rust (dynamic dispatch, inspect, Pydantic validators, untyped bags).
"""
from __future__ import annotations

import argparse
import ast
import json
import sys
from collections import Counter, defaultdict
from pathlib import Path

CPU_CALLS = {
    "json.dumps",
    "json.loads",
    "json.load",
    "json.dump",
    "hashlib.md5",
    "hashlib.sha1",
    "hashlib.sha256",
    "hashlib.sha512",
    "copy.deepcopy",
    "pickle.dumps",
    "pickle.loads",
    "orjson.dumps",
    "orjson.loads",
}
CPU_ATTRS = {
    "dumps",
    "loads",
    "deepcopy",
    "model_dump",
    "model_dump_json",
    "model_validate",
    "model_validate_json",
    "model_copy",
    "hexdigest",
    "digest",
    "read_text",
    "write_text",
    "read_bytes",
    "write_bytes",
}
BLOCKING_IO_ATTRS = {
    "sleep",  # time.sleep, not asyncio.sleep — disambiguated in visit
    "read",
    "write",
    "readline",
    "readlines",
    "urlopen",
    "get",
    "post",
    "put",
    "delete",
    "request",
    "Popen",
    "run",
    "call",
    "check_output",
    "check_call",
}
DYNAMIC = {
    "getattr",
    "setattr",
    "delattr",
    "hasattr",
    "globals",
    "locals",
    "vars",
    "eval",
    "exec",
    "compile",
    "__import__",
    "getattr_static",
}


def qualname(node: ast.AST) -> str | None:
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        parent = qualname(node.value)
        if parent:
            return f"{parent}.{node.attr}"
        return node.attr
    return None


class FileScanner(ast.NodeVisitor):
    def __init__(self, rel: str) -> None:
        self.rel = rel
        self.hits: list[dict] = []
        self.stats: Counter[str] = Counter()
        self._fn_stack: list[tuple[str, bool, int]] = []  # name, is_async, lineno
        self._loop_depth = 0
        self._class_stack: list[str] = []

    def _fn(self) -> str:
        if self._fn_stack:
            return ".".join(c for c in self._class_stack + [self._fn_stack[-1][0]])
        return ".".join(self._class_stack) or "<module>"

    def _is_async(self) -> bool:
        return bool(self._fn_stack) and self._fn_stack[-1][1]

    def emit(self, kind: str, lineno: int, detail: str, weight: str = "med") -> None:
        self.hits.append(
            {
                "file": self.rel,
                "line": lineno,
                "func": self._fn(),
                "kind": kind,
                "weight": weight,
                "detail": detail,
            }
        )
        self.stats[kind] += 1

    def visit_ClassDef(self, node: ast.ClassDef) -> None:
        self._class_stack.append(node.name)
        bases = [qualname(b) or ast.dump(b) for b in node.bases]
        joined = " ".join(bases)
        if any(x in joined for x in ("Protocol",)):
            self.stats["protocol_class"] += 1
        if any(x in joined for x in ("BaseModel",)):
            self.stats["pydantic_model"] += 1
        if any("metaclass" == kw.arg for kw in node.keywords):
            self.emit("metaclass", node.lineno, node.name, "high")
        if len(node.bases) >= 2:
            self.emit(
                "multiple_inheritance",
                node.lineno,
                f"{node.name}({', '.join(bases)})",
                "med",
            )
        self.generic_visit(node)
        self._class_stack.pop()

    def _enter_fn(self, node: ast.FunctionDef | ast.AsyncFunctionDef, is_async: bool) -> None:
        self.stats["async_fn" if is_async else "sync_fn"] += 1
        args = node.args
        if args.kwarg is not None:
            self.emit("varkw", node.lineno, f"{node.name} **{args.kwarg.arg}", "med")
        n_args = len(args.args) + len(args.kwonlyargs) + len(args.posonlyargs)
        if n_args >= 8:
            self.emit("many_args", node.lineno, f"{node.name} ({n_args} args)", "low")
        self._fn_stack.append((node.name, is_async, node.lineno))
        self.generic_visit(node)
        self._fn_stack.pop()

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        self._enter_fn(node, False)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        self._enter_fn(node, True)

    def visit_For(self, node: ast.For) -> None:
        self._loop(node)

    def visit_AsyncFor(self, node: ast.AsyncFor) -> None:
        self._loop(node)

    def visit_While(self, node: ast.While) -> None:
        self._loop(node)

    def _loop(self, node: ast.AST) -> None:
        self._loop_depth += 1
        if self._is_async() and self._loop_depth >= 2:
            self.emit(
                "nested_loop_in_async",
                getattr(node, "lineno", 0),
                f"depth={self._loop_depth}",
                "high",
            )
        elif self._loop_depth >= 3:
            self.emit(
                "deep_nested_loop",
                getattr(node, "lineno", 0),
                f"depth={self._loop_depth}",
                "med",
            )
        self.generic_visit(node)
        self._loop_depth -= 1

    def visit_Yield(self, node: ast.Yield) -> None:
        if not self._is_async():
            self.stats["sync_generator"] += 1
        self.generic_visit(node)

    def visit_YieldFrom(self, node: ast.YieldFrom) -> None:
        self.emit("yield_from", node.lineno, self._fn(), "med")
        self.generic_visit(node)

    def visit_Call(self, node: ast.Call) -> None:
        name = qualname(node.func) or ""
        attr = name.rsplit(".", 1)[-1] if name else ""
        in_async = self._is_async()

        if name in {"eval", "exec", "compile"} or attr in {"eval", "exec"}:
            self.emit("eval_exec", node.lineno, name, "high")
        if name in {"getattr", "setattr", "delattr"}:
            if len(node.args) >= 2 and not isinstance(node.args[1], ast.Constant):
                self.emit("dynamic_getattr", node.lineno, name, "high")
        if name.startswith("inspect.") or name in {
            "getsource",
            "signature",
            "stack",
            "currentframe",
        }:
            self.emit("inspect", node.lineno, name, "high")
        if name in CPU_CALLS or attr in CPU_ATTRS:
            kind = "cpu_in_async" if in_async else "cpu_call"
            self.emit(kind, node.lineno, name or attr, "high" if in_async else "med")
        if name in {"asyncio.to_thread", "loop.run_in_executor"} or attr in {
            "to_thread",
            "run_in_executor",
        }:
            self.emit("explicit_cpu_offload", node.lineno, name or attr, "high")
        if name == "time.sleep" or (attr == "sleep" and name.startswith("time")):
            self.emit(
                "blocking_sleep_in_async" if in_async else "blocking_sleep",
                node.lineno,
                name,
                "high",
            )
        if name.startswith("threading.") or name in {"Thread", "Lock", "RLock"}:
            self.emit("threading", node.lineno, name, "high")
        if name.startswith("multiprocessing") or attr in {"Process", "Pool"}:
            self.emit("multiprocessing", node.lineno, name, "high")
        if name.startswith("ctypes.") or name == "cdll":
            self.emit("ctypes", node.lineno, name, "high")
        if attr in {"read_text", "write_text", "read_bytes", "write_bytes"} and in_async:
            self.emit("sync_fs_in_async", node.lineno, name or attr, "high")
        if name.startswith("subprocess.") and in_async:
            self.emit("subprocess_in_async", node.lineno, name, "high")
        self.generic_visit(node)

    def visit_Name(self, node: ast.Name) -> None:
        if node.id == "Any" and isinstance(node.ctx, ast.Load):
            self.stats["any_use"] += 1
        self.generic_visit(node)

    def visit_AnnAssign(self, node: ast.AnnAssign) -> None:
        text = ast.unparse(node.annotation) if hasattr(ast, "unparse") else ""
        if "Any" in text:
            self.stats["any_ann"] += 1
        self.generic_visit(node)

    def visit_ExceptHandler(self, node: ast.ExceptHandler) -> None:
        if node.type is None:
            self.emit("bare_except", node.lineno, self._fn(), "low")
        self.generic_visit(node)


def iter_py(root: Path) -> list[Path]:
    out: list[Path] = []
    for p in sorted(root.rglob("*.py")):
        if "__pycache__" in p.parts:
            continue
        out.append(p)
    return out


def scan_tree(root: Path) -> tuple[list[dict], Counter[str], list[dict]]:
    hits: list[dict] = []
    stats: Counter[str] = Counter()
    files: list[dict] = []
    for path in iter_py(root):
        rel = path.relative_to(root.parent if root.name == "protocore" else root)
        try:
            rel_s = path.relative_to(root).as_posix()
        except ValueError:
            rel_s = path.as_posix()
        src = path.read_text(encoding="utf-8")
        try:
            tree = ast.parse(src, filename=str(path))
        except SyntaxError as exc:
            hits.append(
                {
                    "file": rel_s,
                    "line": exc.lineno or 0,
                    "func": "<parse>",
                    "kind": "syntax_error",
                    "weight": "high",
                    "detail": str(exc.msg),
                }
            )
            continue
        sc = FileScanner(rel_s)
        sc.visit(tree)
        hits.extend(sc.hits)
        stats.update(sc.stats)
        nloc = sum(1 for line in src.splitlines() if line.strip() and not line.lstrip().startswith("#"))
        files.append(
            {
                "file": rel_s,
                "bytes": path.stat().st_size,
                "nloc": nloc,
                "hits": len(sc.hits),
                "async_fn": sc.stats["async_fn"],
                "sync_fn": sc.stats["sync_fn"],
            }
        )
    return hits, stats, files


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser()
    p.add_argument("root", type=Path)
    p.add_argument("--json", type=Path)
    args = p.parse_args(argv)
    root = args.root.resolve()
    hits, stats, files = scan_tree(root)
    by_kind: dict[str, int] = dict(stats)
    kind_hits = Counter(h["kind"] for h in hits)
    payload = {
        "root": str(root),
        "file_count": len(files),
        "hit_count": len(hits),
        "stats": by_kind,
        "hits_by_kind": dict(kind_hits),
        "largest_files": sorted(files, key=lambda f: f["nloc"], reverse=True)[:25],
        "high_hits": [h for h in hits if h["weight"] == "high"],
        "hits": hits,
        "files": files,
    }
    if args.json:
        args.json.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"wrote {args.json} ({len(hits)} hits, {len(files)} files)", file=sys.stderr)
    else:
        json.dump(payload, sys.stdout, indent=2)
        sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
