# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""export/scripts/check_legacy.py: an a3 file leaves legacy-a3 only once its translation is in."""
from __future__ import annotations

import importlib.util
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]

A3_MEMORY = """\
pub const NO_MATCHING_MEMORIES: &str = "No matching memories.";
pub struct RememberInput { pub text: String }
pub fn remember_result_content(id: &str) -> String { format!("stored {id}") }
fn private_helper() {}
#[cfg(test)]
mod tests {
    pub fn only_in_tests() {}
}
"""
#: The port so far: the inputs, not the results.
PORTED_INPUTS = "pub struct RememberInput { pub text: String }\n"
PORTED_ALL = PORTED_INPUTS + (
    "pub const NO_MATCHING_MEMORIES: &str = \"No matching memories.\";\n"
    "pub fn remember_result_content(id: &str) -> String { id.into() }\n")

INVENTORY = """\
| File (under `src/`) | Owner | Lines | Note |
|---|---|---:|---|
{rows}
## Removed items

| File (under `src/`) | Items | Replaced by, or why there is none |
|---|---|---|
{removed}
"""
MEMORY_ROW = "| `tools/memory.rs` | tools | 7 | translation of protocore/tools/memory.py |"


def _load():
    spec = importlib.util.spec_from_file_location("_check_legacy", ROOT / "export" / "scripts" / "check_legacy.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _git(repo: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True, text=True,
                          env={"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
                               "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid",
                               "PATH": "/usr/bin:/bin", "HOME": str(repo)}).stdout.strip()


class Tree:
    """A repository with one crate and its legacy-a3 copy of a memory module."""

    def __init__(self, root: Path, monkeypatch, crate: str = "protocore") -> None:
        self.root, self.crate = root, crate
        self.legacy = root / "crates" / crate / "legacy-a3"
        self.write(f"crates/{crate}/legacy-a3/src/tools/memory.rs", A3_MEMORY)
        self.write(f"crates/{crate}/src/tools/memory.rs", PORTED_INPUTS)
        self.inventory(rows=MEMORY_ROW)
        _git(root, "init", "-q")
        self.commit("the a3 copy")
        self.check = _load()
        monkeypatch.setattr(self.check, "REPO_ROOT", root)
        monkeypatch.setattr(self.check, "CHECKED_SINCE", _git(root, "rev-parse", "HEAD"))

    def write(self, rel: str, text: str) -> None:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def inventory(self, rows: str = "", removed: str = "") -> None:
        self.write(f"crates/{self.crate}/legacy-a3/INVENTORY.md", INVENTORY.format(rows=rows, removed=removed))

    def commit(self, message: str) -> None:
        _git(self.root, "add", "-A")
        _git(self.root, "commit", "-q", "-m", message)

    def delete_memory(self) -> None:
        (self.legacy / "src" / "tools" / "memory.rs").unlink()
        self.inventory()
        self.commit("delete the a3 memory tools")

    def run(self, capsys) -> tuple[int, str]:
        code = self.check.main()
        return code, capsys.readouterr().out


@pytest.fixture
def tree(tmp_path, monkeypatch) -> Tree:
    return Tree(tmp_path, monkeypatch)


def test_a_partly_ported_file_stays(tree, capsys):
    code, out = tree.run(capsys)
    assert code == 0, out
    assert "1 partly ported" in out


def test_a_file_deleted_before_its_translation_is_in_fails(tree, capsys):
    # The path of the port holds code (the inputs), but the results are not
    # in: a path-level check let this deletion pass.
    tree.delete_memory()
    code, out = tree.run(capsys)
    assert code == 1
    assert "tools/memory.rs was deleted in" in out
    assert "2 not in src/ (NO_MATCHING_MEMORIES, remember_result_content)" in out
    assert "git show" in out
    # Items of tests and private items are not asked for.
    assert "only_in_tests" not in out and "private_helper" not in out


def test_a_deletion_passes_once_every_item_is_in_or_accounted_for(tree, capsys):
    tree.delete_memory()
    tree.write("crates/protocore/src/tools/memory.rs", PORTED_ALL)
    code, out = tree.run(capsys)
    assert code == 0, out
    tree.write("crates/protocore/src/tools/memory.rs", PORTED_INPUTS + "pub fn stored_content() {}\n")
    tree.inventory(removed="| `tools/memory.rs` | `remember_result_content` | `stored_content` |\n"
                           "| `tools/memory.rs` | `NO_MATCHING_MEMORIES` | not at the pin |")
    code, out = tree.run(capsys)
    assert code == 0, out


def test_a_replacement_the_inventory_names_must_exist(tree, capsys):
    tree.delete_memory()
    tree.inventory(removed="| `tools/memory.rs` | `remember_result_content`, `NO_MATCHING_MEMORIES` | "
                           "`stored_content`: renamed |")
    code, out = tree.run(capsys)
    assert code == 1
    assert "became `stored_content`, which src/ does not define" in out


def test_a_file_left_whose_translation_is_in_must_go(tree, capsys):
    tree.write("crates/protocore/src/tools/memory.rs", PORTED_ALL)
    code, out = tree.run(capsys)
    assert code == 1
    assert "legacy-a3/src/tools/memory.rs is ported (all 3 of what it provides" in out


def test_a_binding_leaves_only_when_its_facade_has_no_stand_in_for_it(tmp_path, monkeypatch, capsys):
    tree = Tree(tmp_path, monkeypatch, crate="protocore-py")
    tree.write("crates/protocore-py/legacy-a3/src/tools/memory.rs", "fn bind() { let _ = \"RememberTool\"; }\n")
    tree.write("python/protocore/tools/memory.py",
               'RememberTool = _Unbuilt("protocore.tools.memory.RememberTool")\n'
               '_helper = _Unbuilt("protocore.tools.memory._helper")\n')
    tree.commit("the binding and its facade")
    tree.delete_memory()
    code, out = tree.run(capsys)
    assert code == 1
    assert "1 not in src/ (RememberTool)" in out
    tree.write("python/protocore/tools/memory.py", "from protocore._rs import RememberTool\n")
    code, out = tree.run(capsys)
    assert code == 0, out


def test_the_tree_keeps_the_a3_files_whose_translation_is_not_in():
    run = subprocess.run(["python3", str(ROOT / "export" / "scripts" / "check_legacy.py")],
                         capture_output=True, text=True, cwd=ROOT)
    assert run.returncode == 0, run.stdout + run.stderr
    for rel in ("tools/memory.rs", "tests_support/adapters.rs"):
        assert (ROOT / "crates" / "protocore" / "legacy-a3" / "src" / rel).is_file()
