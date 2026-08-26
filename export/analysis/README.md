# Static portability analysis of protocore-community

Rerun (from this directory, after `uv pip install --python .venv/bin/python radon lizard complexipy`):

```bash
SRC=../../../protocore-community/protocore
PY=.venv/bin/python
$PY port_scan.py "$SRC" --json port-scan.json
$PY -m radon cc "$SRC" -s -j > radon-cc.json
$PY -m radon mi "$SRC" -s -j > radon-mi.json
$PY -m radon raw "$SRC" -j > radon-raw.json
$PY -m lizard -l python -C 15 -L 80 -a 8 -w "$SRC" > lizard.txt
.venv/bin/complexipy "$SRC" --plain --ignore-complexity --top 40 --color no > complexipy-top.txt
ruff check "$SRC" --select C901,PLR0911,PLR0912,PLR0913,PLR0915 --output-format=json > ruff-complexity.json
```

Findings: [`REPORT.md`](REPORT.md). Tree scanned: `protocore-community/protocore/` at pin `c326b1a` (not tests).
