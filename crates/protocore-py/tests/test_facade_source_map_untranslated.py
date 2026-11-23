# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A module kept as the pin's Python that the crate does not translate has no Rust file in the map."""
from __future__ import annotations

import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO_ROOT / "export" / "scripts"))

import gen_source_map  # noqa: E402


def _pin_python_modules() -> set[str]:
    listed: set[str] = set()
    for fragment in (REPO_ROOT / "export" / "facade" / "native.d").glob("*.toml"):
        for qualname in tomllib.loads(fragment.read_text(encoding="utf-8")).get("pin_python_modules", []):
            listed.add(qualname.removeprefix("protocore.").replace(".", "/"))
    return listed


def test_an_untranslated_module_names_no_rust_file() -> None:
    assert "runtime/context/session_memory" in gen_source_map.UNTRANSLATED
    for module in gen_source_map.UNTRANSLATED:
        assert gen_source_map.rust_dest(module) is None


def test_every_untranslated_module_the_pin_has_is_kept_as_the_pins_python() -> None:
    from _upstream import pinned_tree

    pin = {src[len("protocore/"):-len(".py")] for src in gen_source_map.list_sources(pinned_tree())
           if src.endswith(".py")}
    assert {module for module in gen_source_map.UNTRANSLATED if module in pin} <= _pin_python_modules()


def test_the_map_names_no_rust_file_for_session_memory() -> None:
    entries = tomllib.loads((REPO_ROOT / "export" / "SOURCE_MAP.toml").read_text(encoding="utf-8"))["files"]
    entry = next(e for e in entries if e["src"] == "protocore/runtime/context/session_memory.py")
    assert entry["kind"] == "shim"
    assert "rust" not in entry
    assert not (REPO_ROOT / "crates/protocore/src/runtime/context/session_memory.rs").exists()
