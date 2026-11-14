#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Check every relative link (and heading anchor) of the repository's Markdown files.

    python3 scripts/check_doc_links.py [repo-root]
"""
import re, subprocess, sys
from pathlib import Path
from urllib.parse import unquote

root = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
files = [f for f in subprocess.check_output(["git", "ls-files", "-co", "--exclude-standard", "*.md"], cwd=root, text=True).split()
         if not f.startswith(("scripts/third_party/",))]
LINK = re.compile(r"(?<!!)\[[^\]]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)|(?<!!)\[[^\]]+\]:\s*(\S+)")
def anchors(path):
    out = set()
    fence = False
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("```"):
            fence = not fence
        if fence: continue
        m = re.match(r"#+\s+(.*)", line)
        if m:
            t = re.sub(r"`", "", m.group(1)).strip().lower()
            t = re.sub(r"[^\w\- ]", "", t).replace(" ", "-")
            out.add(t)
    return out
bad = 0; n = 0
for f in files:
    p = root / f
    text = p.read_text(encoding="utf-8")
    text = re.sub(r"```.*?```", "", text, flags=re.S)
    for m in LINK.finditer(text):
        target = m.group(1) or m.group(2)
        if re.match(r"[a-z]+:", target) or target.startswith("#") and False:
            continue
        n += 1
        path, _, frag = target.partition("#")
        dest = p if not path else (p.parent / unquote(path)).resolve()
        if not dest.exists():
            print(f"MISSING {f}: {target}"); bad += 1; continue
        if frag and dest.suffix == ".md" and frag.lower() not in anchors(dest):
            print(f"ANCHOR  {f}: {target}"); bad += 1
print(f"{len(files)} md files, {n} relative links, {bad} problems")
sys.exit(1 if bad else 0)
