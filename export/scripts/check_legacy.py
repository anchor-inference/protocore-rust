#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Check that legacy-a3/INVENTORY.md lists exactly the files left in legacy-a3/src,
and that no a3 file leaves before its translation is in the crate.

Each crate keeps the sources of the previous translation that are not ported
yet in ``crates/<crate>/legacy-a3/src/`` and one table row per file in
``crates/<crate>/legacy-a3/INVENTORY.md``. A file without a row has no owner;
a row without a file was ported and its row not removed.

Whether the translation of an a3 file is in is judged by what it provides,
not by its path:

- **The crate** (``protocore``): the public items of the file - ``pub``
  ``fn``, ``struct``, ``enum``, ``trait``, ``type``, ``const`` and ``static``
  at the top level, outside ``#[cfg(test)]`` code - are each defined by name
  somewhere in the crate's ``src/`` (outside its tests; a leading underscore
  does not count).
- **The binding** (``protocore-py``): the facade module the file binds
  (``python/protocore/<path>.py``) has no public stand-in (``_Unbuilt``) for a
  name the a3 file binds: the Python surface the a3 file gave is native now.

What the check does not find is accounted for by a row of the inventory's
table of removed items: ``| `file` | `item`, `item` | reason |``. A reason
that starts with a backticked name names what replaced the items in
``src/`` (that name must be defined there); any other reason says why the
pin has no counterpart of them.

Then a file left in ``legacy-a3/src`` whose translation is in is ported:
delete it and its row. A file deleted from ``legacy-a3/src`` after
``CHECKED_SINCE`` (git gives its last content) whose translation is not in
was deleted too early: restore it (``git show <commit>^:<path>``) or account
for what is missing.

Prints, per crate, the files left, how many have no counterpart at the pin
(``a3-only``), and how many of them are partly in already.
"""
from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
#: Deletions from legacy-a3 before this commit were judged file by file (a
#: ported path), before the item rule; the ones after it are judged here.
CHECKED_SINCE = "1a2d645"
ROW = re.compile(r"^\| `([^`]+)` \| ([^|]+) \|")
#: A row of the table of removed items: file, items, reason.
REMOVED_ROW = re.compile(r"^\| `([^`]+)` \| (`[^|]+`) \| (.+?) \|\s*$")
#: A definition at any depth: the name is the group.
DEFINITION = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|const|unsafe|extern\s+\"C\")\s+)*"
    r"(?:fn|struct|enum|trait|type|const|static|union|macro_rules!)\s+([A-Za-z_]\w*)")
#: A public item at the top level.
PUBLIC_ITEM = re.compile(r"^pub\s+(?:(?:async|const|unsafe)\s+)*(?:fn|struct|enum|trait|type|const|static)\s+"
                         r"([A-Za-z_]\w*)")
#: A macro call whose first argument is the type it defines.
MACRO_DEFINITION = re.compile(r"^\s*(?:[a-z_]\w*::)*[a-z_]\w*!\s*[({]\s*([A-Z][A-Za-z0-9_]*)\s*,")
TEST_ATTRIBUTE = re.compile(r"^\s*#\[cfg\(test\)\]")
#: A public stand-in of a facade module.
STAND_IN = re.compile(r'_Unbuilt\(\s*"protocore\.[\w.]+\.([A-Za-z]\w*)"')


def _code_lines(text: str):
    """``(line, outside test code)`` for each line of Rust source ``text``."""
    pending = False
    skip_to = None
    level = 0
    for raw in text.splitlines():
        line = re.sub(r'"(?:\\.|[^"\\])*"', '""', raw)
        line = line.split("//", 1)[0]
        opened = line.count("{") - line.count("}")
        if skip_to is not None:
            level += opened
            if level <= skip_to:
                skip_to = None
            continue
        if TEST_ATTRIBUTE.match(line):
            pending = True
            continue
        if pending and line.strip() and not line.strip().startswith("#["):
            pending = False
            if opened > 0:
                skip_to, level = level, level + opened
            elif "{" not in line and not line.rstrip().endswith(";"):
                skip_to = level  # the body opens on a later line
            continue
        level += opened
        yield raw, True


def public_items(text: str) -> set[str]:
    return {m.group(1) for line, _ in _code_lines(text) if (m := PUBLIC_ITEM.match(line))}


def crate_names(crate_dir: Path) -> set[str]:
    """The names the crate's ``src/`` defines outside its tests."""
    names: set[str] = set()
    for source in sorted((crate_dir / "src").rglob("*.rs")):
        for line, _ in _code_lines(source.read_text(encoding="utf-8", errors="replace")):
            for pattern in (DEFINITION, MACRO_DEFINITION):
                match = pattern.match(line)
                if match:
                    names.add(match.group(1).lstrip("_"))
    return names


def facade_stand_ins(rel: str) -> set[str]:
    """The public stand-ins of the facade module a binding file at ``rel`` binds."""
    module = Path(rel).with_suffix(".py")
    if module.name == "mod.py":
        module = module.with_name("__init__.py")
    facade = REPO_ROOT / "python" / "protocore" / module
    if not facade.is_file():
        return set()
    return set(STAND_IN.findall(facade.read_text(encoding="utf-8")))


def removed_items(inventory: Path) -> dict[tuple[str, str], str]:
    rows: dict[tuple[str, str], str] = {}
    if not inventory.exists():
        return rows
    for line in inventory.read_text(encoding="utf-8").splitlines():
        match = REMOVED_ROW.match(line)
        if match:
            for item in re.findall(r"`([^`]+)`", match.group(2)):
                rows[(match.group(1), item)] = match.group(3).strip()
    return rows


def missing_items(crate: str, rel: str, text: str, found: set[str], removed: dict[tuple[str, str], str],
                  problems: list[str]) -> tuple[list[str], int]:
    """What of a3 file ``rel`` is not in yet (and not accounted for), and of how many items."""
    if crate == "protocore-py":
        wanted = sorted(n for n in facade_stand_ins(rel) if re.search(rf"\b{re.escape(n)}\b", text))
        considered = len(wanted)
    else:
        items = public_items(text)
        wanted = sorted(n for n in items if n.lstrip("_") not in found)
        considered = len(items)
    missing = []
    for item in wanted:
        reason = removed.get((rel, item))
        if reason is None:
            missing.append(item)
            continue
        named = re.match(r"`([^`]+)`", reason)
        if named and named.group(1).split("::")[-1].lstrip("_") not in found:
            problems.append(f"{crate}: INVENTORY.md says {rel} `{item}` became `{named.group(1)}`, "
                            "which src/ does not define")
    return missing, considered


def deleted_files(legacy: Path) -> dict[str, tuple[str, str]]:
    """``path under src/ -> (commit, last content)`` of the files deleted from ``legacy/src`` after CHECKED_SINCE."""
    rel_root = legacy.relative_to(REPO_ROOT).as_posix() + "/src/"
    log = subprocess.run(["git", "-C", str(REPO_ROOT), "log", "--diff-filter=D", "--name-only", "--format=%H",
                          "--first-parent", "-m", f"{CHECKED_SINCE}..HEAD", "--", rel_root],
                         capture_output=True, text=True)
    if log.returncode != 0:
        raise SystemExit(f"check_legacy needs the git history from {CHECKED_SINCE}: {log.stderr.strip()[:200]}")
    out: dict[str, tuple[str, str]] = {}
    commit = ""
    for line in log.stdout.splitlines():
        if re.fullmatch(r"[0-9a-f]{40}", line):
            commit = line
        elif line.startswith(rel_root):
            rel = line[len(rel_root):]
            if rel in out or (legacy / "src" / rel).exists():
                continue  # the latest deletion only; a file restored since is judged as a file left
            shown = subprocess.run(["git", "-C", str(REPO_ROOT), "show", f"{commit}^:{line}"],
                                   capture_output=True, text=True)
            if shown.returncode == 0:
                out[rel] = (commit, shown.stdout)
    return out


def main() -> int:
    problems: list[str] = []
    summary: list[str] = []
    for legacy in sorted(REPO_ROOT.glob("crates/*/legacy-a3")):
        crate = legacy.parent.name
        files = {p.relative_to(legacy / "src").as_posix() for p in (legacy / "src").rglob("*") if p.is_file()}
        inventory = legacy / "INVENTORY.md"
        rows: dict[str, str] = {}
        for line in inventory.read_text(encoding="utf-8").splitlines() if inventory.exists() else []:
            match = ROW.match(line)
            if match and not REMOVED_ROW.match(line):
                rows[match.group(1)] = match.group(2).strip()
        problems += [f"{crate}: legacy-a3/src/{f} has no row in INVENTORY.md" for f in sorted(files - set(rows))]
        problems += [f"{crate}: INVENTORY.md lists {f}, which legacy-a3/src does not have" for f in sorted(set(rows) - files)]
        found = crate_names(legacy.parent)
        removed = removed_items(inventory)
        partly = 0
        for f in sorted(files):
            if rows.get(f, "").startswith("a3-only"):
                continue
            missing, considered = missing_items(crate, f, (legacy / "src" / f).read_text(encoding="utf-8"),
                                                found, removed, problems)
            if considered and not missing:
                problems.append(f"{crate}: legacy-a3/src/{f} is ported (all {considered} of what it provides is "
                                "in src/ or accounted for); delete the a3 copy and its row")
            elif len(missing) < considered:
                partly += 1
        for f, (commit, text) in sorted(deleted_files(legacy).items()):
            missing, _ = missing_items(crate, f, text, found, removed, problems)
            if missing:
                shown = ", ".join(missing[:8]) + (f" and {len(missing) - 8} more" if len(missing) > 8 else "")
                problems.append(f"{crate}: legacy-a3/src/{f} was deleted in {commit[:10]} before its translation "
                                f"is in: {len(missing)} not in src/ ({shown}); restore it "
                                f"(git show {commit[:10]}^:crates/{crate}/legacy-a3/src/{f}) or account for them")
        a3_only = sum(1 for f in files if rows.get(f, "").startswith("a3-only"))
        summary.append(f"{crate} {len(files)} files ({a3_only} a3-only, {partly} partly ported)")
    for line in problems:
        print(f"FAIL  {line}")
    print("legacy-a3: " + "; ".join(summary) + ("" if not problems else f"; {len(problems)} problems"))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
