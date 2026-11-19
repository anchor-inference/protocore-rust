# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Text answers as the pin's on the interpreter the wheel runs on.

CPython 3.12, 3.13 and 3.14 carry different Unicode databases (15.0, 15.1,
16.0) and a few different texts (``textwrap``, ``ZeroDivisionError``). The
tool-retrieval analyser and the prompt templates read characters through
``str`` and ``re``; the same program runs on the pin and on the wheel, in this
interpreter, over every character of the planes Unicode assigns letters in,
and the answers must be equal.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

PROGRAM = r'''
import json, sys
if sys.argv[1] == "pin":
    sys.path.insert(0, sys.argv[2])
from protocore.prompts import JinjaPromptTemplateProvider
from protocore.runtime import text_analysis as ta

codes = [c for c in [*range(0x80, 0x32400), *range(0xE0000, 0xE01F0)] if not 0xD800 <= c <= 0xDFFF]
chars = "".join(map(chr, codes))
spaced = " ".join(map(chr, codes))
out = {
    "fold": ta.fold(chars),
    "raw_tokens": ta.raw_tokens(spaced),
    "analyze": ta.analyze(spaced),
}
provider = JinjaPromptTemplateProvider(inject_current_date=False)


def render(body, context):
    return provider._env.from_string(body).render(**context)


bodies = {
    "case": "{{ x|upper }}\x00{{ x|lower }}\x00{{ x.upper() }}\x00{{ x.lower() }}\x00{{ x.casefold() }}"
            "\x00{{ x.title() }}\x00{{ x|title }}\x00{{ x|capitalize }}\x00{{ x|wordcount }}\x00{{ [x] }}"
            "\x00{{ x.split()|length }}",
    "sigma": "{% for w in ws %}{{ w.lower() }}/{{ w.title() }}/{{ w|capitalize }};{% endfor %}",
    "wrap": "{{ x|wordwrap(7) }}\x00{{ 'one two three'|wordwrap(2) }}",
    "classes": "{% for c in cs %}{{ c.isalpha()|int }}{{ c.isalnum()|int }}{{ c.isnumeric()|int }}"
               "{{ c.isdigit()|int }}{{ c.isdecimal()|int }}{{ c.isupper()|int }}{{ c.islower()|int }}"
               "{{ c.isspace()|int }}{% endfor %}",
}
ctx = {"x": spaced, "cs": list(chars),
       "ws": ["\u0391\u03a3", "\u0391\u03a3.", "\u0391\u03a3\u0313", "\u03a3", "\u0391\u03a3\u0391",
              "\u1f08\u03a3\u0313 x", "a\u00ad\u03a3", "\u1c89\u03a3", "\U00010d50\u03a3"]}
for name, body in bodies.items():
    try:
        out[name] = render(body, ctx)
    except Exception as exc:
        out[name] = [type(exc).__name__, str(exc)]
for body in ["{{ 1.5 / 0 }}", "{{ 5 % 0.0 }}", "{{ 5 // 0 }}", "{{ 0 ** -1 }}", "{{ 'x'.count() }}",
             "{{ 'x'.find(none) }}", "{{ 'x'.replace('a') }}", "{{ [1].index(2) }}"]:
    try:
        out[body] = render(body, {})
    except Exception as exc:
        out[body] = [type(exc).__name__, str(exc)]
print(json.dumps(out))
'''


def _answers(side: str, pin: str) -> dict:
    env = {k: v for k, v in os.environ.items() if k != "PYTHONPATH"}
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    done = subprocess.run([sys.executable, "-P", "-c", PROGRAM, side, pin], capture_output=True, text=True, env=env)
    assert done.returncode == 0, done.stderr[-3000:]
    return json.loads(done.stdout)


def _pin() -> str:
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return os.environ.get("PROTOCORE_PINNED_TREE") or str(root / "export" / "pinned" / fields["commit"].strip())


def test_text_answers_as_the_pin_on_this_interpreter():
    pin = _pin()
    want, got = _answers("pin", pin), _answers("wheel", pin)
    assert set(got) == set(want)
    differ = [key for key in want if got[key] != want[key]]
    assert not differ, {key: (str(want[key])[:300], str(got[key])[:300]) for key in differ}
