#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Remove compiled extensions left in ``python/`` by an older build.

git ignores every ``.so``/``.pyd``/``.dylib``/``.dll`` (see ``.gitignore``),
so an extension an earlier layout dropped into the source tree - say
``python/protocore/_native.abi3.so`` from before the extension became
``protocore._rs`` - stays there unseen. The checks that read ``python/`` then
fail far from the cause (``gen_facade.py --check`` calls such a file "not
generated"), and a build may pack it.

The package's one extension is ``protocore._rs``
(``[tool.maturin] module-name`` in ``pyproject.toml``); a copy of it at
``python/protocore/_rs.<tag>.so`` (``maturin develop``) is the current module
and is left alone. Every other ignored extension file under ``python/`` is
stale: it is removed and named on standard output, one line each.

    clean_stale_extensions.py           # remove the stale files, name each
    clean_stale_extensions.py --check   # name them and fail, remove nothing

The last line is a summary; the exit status is 0 when nothing stale is left,
1 otherwise (``--check`` with stale files, or a file that could not be removed).
"""
from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path, PurePosixPath

REPO_ROOT = Path(__file__).resolve().parents[2]
SOURCE = "python"
PACKAGE = "protocore"
SUFFIXES = (".so", ".pyd", ".dylib", ".dll")


def current_module_name() -> str:
    """The last part of ``[tool.maturin] module-name`` (``_rs``)."""
    import tomllib  # noqa: PLC0415

    with open(REPO_ROOT / "pyproject.toml", "rb") as handle:
        name = tomllib.load(handle)["tool"]["maturin"]["module-name"]
    package, _, module = name.rpartition(".")
    if package != PACKAGE:
        raise SystemExit(f"pyproject.toml names the extension {name}, not a module of {PACKAGE}")
    return module


def is_current(rel: PurePosixPath, module: str) -> bool:
    """``rel`` (relative to ``python/``) is the package's own extension."""
    return (len(rel.parts) == 2 and rel.parts[0] == PACKAGE
            and rel.name.split(".", 1)[0] == module and rel.suffix in (".so", ".pyd"))


def ignored_extensions(root: Path = REPO_ROOT) -> list[PurePosixPath]:
    """Extension files under ``python/`` that git ignores, relative to ``python/``."""
    out = subprocess.run(
        ["git", "-C", str(root), "ls-files", "--others", "--ignored", "--exclude-standard", "-z", "--", SOURCE],
        capture_output=True, check=True,
    )
    found = []
    for raw in out.stdout.split(b"\0"):
        if not raw:
            continue
        path = PurePosixPath(raw.decode("utf-8", "surrogateescape"))
        if path.suffix in SUFFIXES:
            found.append(path.relative_to(SOURCE))
    return sorted(found)


def stale(root: Path = REPO_ROOT, module: str | None = None) -> list[PurePosixPath]:
    module = module or current_module_name()
    return [rel for rel in ignored_extensions(root) if not is_current(rel, module)]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="name stale files and fail; remove nothing")
    parser.add_argument("--root", type=Path, default=REPO_ROOT, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    module = current_module_name()
    found = stale(args.root, module)
    left = 0
    for rel in found:
        shown = f"{SOURCE}/{rel}"
        if args.check:
            print(f"stale extension {shown}: an older build's file, not {PACKAGE}.{module}; remove it")
            left += 1
            continue
        try:
            (args.root / SOURCE / rel).unlink()
        except OSError as error:
            print(f"stale extension {shown}: cannot remove it ({error})")
            left += 1
        else:
            print(f"removed stale extension {shown} (an older build's file, not {PACKAGE}.{module})")
    if not found:
        print(f"no stale extension under {SOURCE}/")
    elif left:
        print(f"{left} stale extension file(s) left under {SOURCE}/")
    else:
        print(f"removed {len(found)} stale extension file(s) under {SOURCE}/")
    return 1 if left else 0


if __name__ == "__main__":
    sys.exit(main())
