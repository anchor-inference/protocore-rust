#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Rebuild export/SOURCE_MAP.toml from the pinned upstream tree.

The map is the portability contract. Every file of the pinned package has
one entry: its kind, where its Rust translation lives, its facade module,
the binding file that gives the translation its Python names, and the area
of the port it belongs to (the gate groups its results by area).

The kind of a module is what the facade generator makes of it
(``gen_facade.py``), and the map freezes it: ``--check`` fails when the
generator would now give a module another kind, so a module cannot quietly
become more Python than it was. Changing a kind means rewriting the map,
which shows in its diff and in the gate's block.

Kinds:

* ``native``     every name comes from the extension (aliases and re-exports aside);
* ``hybrid``     also declares Protocol, ABC, exception or Enum classes verbatim;
* ``shim``       the module is the pin's file, byte for byte; the crate does not translate it,
                 except a module of :data:`TRANSLATED_SHIMS`, whose translation other
                 native modules call while the facade keeps the pin's own, and a module
                 an area's fragment lists under ``pin_modules`` (``gen_facade.py``): a
                 host reads that file on its own, and the area's translation is checked
                 against it; a module listed under ``pin_python_modules`` has a
                 translation only when :data:`UNTRANSLATED` does not name it;
* ``barrel``     imports and ``__all__`` only;
* ``alias-only`` typing aliases and imports only;
* ``generated``  the crate's translation is generated from a catalog of the pin;
* ``asset``      package data copied byte for byte.
"""
from __future__ import annotations

import argparse
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from _upstream import pinned_tree, read_upstream, tree_commit  # noqa: E402
from gen_facade import is_shim, module_kind  # noqa: E402

DEST = REPO_ROOT / "export" / "SOURCE_MAP.toml"

# Modules whose Rust translation is generated from a catalog of the pin.
GENERATED = {"contracts/runtime_constants"}

# Shims the crate translates all the same: the native modules call the
# translation, and the facade keeps the pin's file, whose Python estimator is
# the specification the native estimator (protocore._native) is checked against.
TRANSLATED_SHIMS = {"runtime/token_counting"}

# Modules an area keeps as the pin's Python (pin_python_modules in
# export/facade/native.d/) that the crate does not translate: library code a
# host calls, which the turn never reaches. The map names no Rust file for them.
UNTRANSLATED = {"runtime/context/session_memory", "runtime/context/session_seed"}

# Modules a26 splits into a directory of the crate.
SPLIT = {"runtime/query": "runtime/query/", "runtime/query_engine": "runtime/query_engine/"}

# The binding file of each area that has one.
BIND = {
    area: f"crates/protocore-py/src/bind/{area}.rs"
    for area in ("leaves", "rc", "prompts", "snapshot", "tools", "context", "window", "hooks", "providers")
}
BIND["contracts-core"] = BIND["contracts-stores"] = "crates/protocore-py/src/types/mod.rs"
BIND["integration"] = BIND["engine-surface"] = "crates/protocore-py/src/engine/mod.rs"

_C, _R = "contracts/", "runtime/"


def _many(prefix: str, names: str) -> list[str]:
    return [prefix + name for name in names.split()]


AREAS: dict[str, list[str]] = {
    "contracts-core": _many(_C, "types evidence llm tools tool_registry tool_roles tool_outcome tool_chunking "
                                "tool_retrieval hooks middleware events run outcome prompts turn_context turn_policy "
                                "step_settings reasoning_effort resilience recovery observability interrupt run_state "
                                "attempt_ledger"),
    "leaves": ["constants", "events", *_many(_R + "events/", "__init__ types envelope memory"),
               *_many(_R, "tool_arguments error_kinds loop_state run_work_budget subagent_budget chain_parser")],
    "contracts-stores": _many(_C, "memory workspace background blob search session skills todo agent_dispatch"),
    "rc": [_C + "runtime_constants", _C + "config", _R + "runtime_constants", _R + "token_counting",
           _R + "context/budgets", "json_utils"],
    "prompts": ["prompts/__init__", "prompts/jinja_provider"],
    "snapshot": [_C + "snapshot"],
    "tools": [*_many(_R, "tool_registry tool_retrieval tool_surface tool_deferral stemmers text_analysis"),
              *_many("tools/", "__init__ tool_search memory ask_user")],
    "context": [*_many(_R + "context/", "compaction carrier ledger"),
                *_many(_R, "request_budget result_eviction tool_image_retention wire_format")],
    "window": _many(_R, "prompt_caching stale_result_trim tool_result_split tool_result_entry_cap untrusted_output "
                        "manifest_diff history_persist compact_checkpoint"),
    "hooks": ["hooks/__init__", "hooks/manager", "safety/__init__", "safety/shell", "ingress"],
    "providers": [*_many("providers/", "__init__ chain context_window spend text_tool_calls"),
                  *_many("tests_support/", "__init__ adapters runtime")],
    "context-manager": _many(_R + "context/", "__init__ manager session_compaction session_memory session_seed"),
    "integration": ["__init__", _C + "__init__", _R + "__init__"],
    # The turn's Python surface: the area that builds QueryEngine as a Python
    # object answers for the stand-ins of both modules (their Rust is split
    # between the integrator's skeleton and the areas of the turn).
    "engine-surface": [_R + "query", _R + "query_engine"],
    "policies": _many(_R, "loop_strategies loop_guard deadline_clock usage usage_ledger telemetry lanes "
                          "execution_profile correctness_bind"),
    "stream": [_R + "llm/__init__", _R + "llm/delta_bridge", _R + "resilience", _R + "tool_call_ids"],
    "dispatch": [_R + "tool_dispatch",
                 *_many(_R, "tool_permission tool_preconditions run_tool_preconditions tool_outcomes intent "
                            "child_capabilities permission_widen")],
    "terminal": _many(_R, "soft_stop longfile_convergence forced_terminal answer_narration candidate_delivery "
                          "pending_reads"),
    "resume": _many(_R, "live_control rules_activation skill_index"),
}
AREA_OF = {module: area for area, modules in AREAS.items() for module in modules}


def area_of(module: str) -> str:
    if module in AREA_OF:
        return AREA_OF[module]
    if module.startswith(_R + "turn_policies/"):
        return "policies"
    if is_shim(module):
        return "facade"
    raise SystemExit(f"no area for protocore/{module}.py; add it to AREAS in {Path(__file__).name}")


def rust_dest(module: str) -> str | None:
    if is_shim(module) and module not in TRANSLATED_SHIMS or module in UNTRANSLATED:
        return None
    if module in SPLIT:
        return "crates/protocore/src/" + SPLIT[module]
    if module == "__init__":
        return "crates/protocore/src/lib.rs"
    if module.endswith("/__init__"):
        return "crates/protocore/src/" + module[: -len("/__init__")] + "/mod.rs"
    return f"crates/protocore/src/{module}.rs"


def list_sources(upstream: Path) -> list[str]:
    root = upstream / "protocore"
    return sorted(
        path.relative_to(upstream).as_posix()
        for path in root.rglob("*")
        if path.is_file() and "__pycache__" not in path.parts
    )


def render(upstream: Path) -> str:
    head = tree_commit(upstream)
    kinds = module_kind(upstream)
    files = list_sources(upstream)
    lines = [
        "# Generated by export/scripts/gen_source_map.py; do not edit by hand.",
        "# The kind of every module is frozen here: gen_source_map.py --check fails",
        "# when the facade generator would give a module another kind.",
        "#",
        "# kind: native | hybrid | shim | barrel | alias-only | generated | asset",
        "# (see the docstring of gen_source_map.py); area: the part of the port a",
        "# module belongs to, by which the gate groups its results.",
        "#",
        f'upstream_commit = "{head}"',
        f'upstream_path = "{read_upstream()["path"]}"',
        f"file_count = {len(files)}",
        "",
    ]
    by_kind: dict[str, int] = {}
    for rel in files:
        inner = rel[len("protocore/"):]
        entry: list[str] = ["[[files]]", f'src = "{rel}"']
        if rel.endswith(".py"):
            module = inner[:-3]
            kind = "generated" if module in GENERATED else kinds[module]
            area = area_of(module)
            entry.append(f'kind = "{kind}"')
            rust = rust_dest(module)
            if rust:
                entry.append(f'rust = "{rust}"')
            entry.append(f'py = "python/{rel}"')
            if area in BIND:
                entry.append(f'bind = "{BIND[area]}"')
            entry.append(f'area = "{area}"')
        else:
            kind = "asset"
            entry.append('kind = "asset"')
            if inner.startswith("prompts/templates/") or inner == "runtime/tool_retrieval_lexicon.json":
                entry.append(f'rust = "crates/protocore/src/{inner}"')
            entry.append(f'py = "python/{rel}"')
        by_kind[kind] = by_kind.get(kind, 0) + 1
        lines.extend(entry)
        lines.append("")
    summary = ", ".join(f"{k}={v}" for k, v in sorted(by_kind.items()))
    lines.insert(11, f"# kinds: {summary}")
    return "\n".join(lines)


def frozen_kinds(path: Path = DEST) -> dict[str, str]:
    """``src -> kind`` as the committed map has them."""
    import tomllib

    if not path.exists():
        return {}
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    return {entry["src"]: entry["kind"] for entry in data.get("files", [])}


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--upstream", type=Path, default=None,
                        help="upstream tree to read (default: the pinned checkout); it must be at the pin")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--write", action="store_true", help="write export/SOURCE_MAP.toml (default: print)")
    mode.add_argument("--check", action="store_true",
                      help="fail when export/SOURCE_MAP.toml is not what the pin renders")
    args = parser.parse_args(argv)
    upstream = (args.upstream or pinned_tree()).resolve()
    text = render(upstream)
    if args.check:
        import tomllib

        now = {e["src"]: e["kind"] for e in tomllib.loads(text)["files"]}
        frozen = frozen_kinds()
        changed = sorted(src for src in now if src in frozen and frozen[src] != now[src])
        for src in changed:
            print(f"FAIL  {src}: kind {frozen[src]} is frozen, the generator now gives {now[src]}")
        absent = sorted(
            f"{e['src']} -> {e[key]}"
            for e in tomllib.loads(text)["files"]
            for key in ("rust", "bind")
            if key in e and not (REPO_ROOT / e[key]).exists()
        )
        for line in absent:
            print(f"FAIL  {line}: the file the map names does not exist")
        changed += absent
        from _generated import check_generated

        rc = check_generated(DEST, text, "python3 export/scripts/gen_source_map.py --write")
        if rc == 0 and not changed:
            print(f"kinds_changed=0 ({text.splitlines()[11][2:]})")
        return rc or (1 if changed else 0)
    if args.write:
        DEST.write_text(text, encoding="utf-8")
        print(f"wrote {DEST.relative_to(REPO_ROOT)} ({text.count('[[files]]')} files)", file=sys.stderr)
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
