# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``protocore.json_utils`` on the wheel against the pin, object for object.

One scenario script exercises the module - the parses, repair, the stream
parsers, ``JsonOutputParser`` with a Pydantic model, the helpers over Python
objects, the published constants - and writes what it saw as JSON (values in a
tagged form that keeps ``NaN``, lone surrogates, big integers, key kinds and
identities apart; exceptions with their class, message, cause class and
``__suppress_context__``). It runs twice in child interpreters: once with the
pinned checkout first on ``sys.path`` (its package is also called
``protocore``), once on the installed wheel. The two transcripts must be
equal. ``PROTOCORE_PINNED_TREE`` names the checkout (the gate sets it),
otherwise the one under ``export/pinned/``.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


SCENARIO = r"""
import ast, json, random, sys, warnings
if sys.argv[1]:
    sys.path.insert(0, sys.argv[1])
from pydantic import BaseModel
from protocore import json_utils as ju

out = {}

def enc(value, seen=None):
    kind = type(value)
    if value is None or kind is bool:
        return value
    if kind is int:
        return {"int": hex(value)}
    if kind is float:
        return {"float": repr(value)}
    if kind is complex:
        return {"complex": [repr(value.real), repr(value.imag)]}
    if kind is str:
        return {"str": [ord(c) for c in value]} if any(0xD800 <= ord(c) <= 0xDFFF for c in value) else value
    if kind is bytes:
        return {"bytes": value.hex()}
    if value is Ellipsis:
        return "<Ellipsis>"
    if kind is tuple:
        return {"tuple": [enc(v) for v in value]}
    if kind is list:
        return [enc(v) for v in value]
    if kind is dict:
        return {"dict": [[enc(k), enc(v)] for k, v in value.items()]}
    if isinstance(value, BaseModel):
        return {"model": type(value).__name__, "dump": enc(value.model_dump())}
    return {"other": kind.__name__}

def raised(exc):
    cause = exc.__cause__
    return {"raise": type(exc).__name__, "message": str(exc),
            "cause": None if cause is None else type(cause).__name__,
            "cause_message": None if not isinstance(cause, json.JSONDecodeError) else
                [cause.msg, cause.pos, cause.lineno, cause.colno, enc(cause.doc)],
            "suppress": exc.__suppress_context__}

def call(f, *args, **kwargs):
    try:
        return {"value": enc(f(*args, **kwargs))}
    except (ValueError, TypeError, OverflowError, RecursionError) as exc:
        return raised(exc)

# --- corpora and generated text ---------------------------------------------------

TEXTS = [
    '{"a": 1}', '{"a": 1,}', '[1,]', 'not json', '', '   ', '["a", "b"]', '42', '"foo"',
    '<thinking>r</thinking>{"a": 1}', 'Thinking Process:\nx\n\n{"a": [1, 2', '{"a": NaN, "b": -Infinity}',
    '{"s": "\\ud83d", "t": "\ud800raw"}', '1' * 4400, '{"n": ' + '9' * 30 + '}', "{'a': 1, 'b': (2, 3)}",
    "{1: 'x', True: 'y', (1, 2): 'z'}", "{b'k': 1}", "{1j: 2}", "{...: 1}", "{'a': b'x'}", "[" + "1" * 400 + " + 1j]",
    "{'a': '\\d'}", "{'a': '\\N{BULLET}'}", "{'a': '\\N{bullet}', 'b': '\\777'}", "[ſet()]", "[Ｔｒｕｅ]",
    'prefix {"a": 1} middle {"b": 2}', '```json\n{"x": 1}\n```', '{"facts": [{"t": 1}, {"te',
    '{"a": "unclosed', '{"a": 1, "c":', '[1, 2, 3', '{"a": {"b": [1, {"c": ', '{"deep": ' + '[' * 250,
    '{"a":' * 300 + '1' + '}' * 300, '{"x": "{not json}"}', '\ufeff{"a": 1}', '{"a": 1}\x1c',
]

rnd = random.Random(20261103)
SCALARS = [0, -1, 2.5, 1e300, True, False, None, "", "x y ", "кл\"ю\\ч", "\U0001f600", 12345678901234567890123]

def value(depth=0):
    roll = rnd.random()
    if depth > 2 or roll < 0.3:
        return rnd.choice(SCALARS)
    if roll < 0.65:
        return {f"k{i}": value(depth + 1) for i in range(rnd.randint(0, 3))}
    return [value(depth + 1) for _ in range(rnd.randint(0, 3))]

GENERATED = []
for _ in range(300):
    doc = json.dumps(value(), ensure_ascii=rnd.random() < 0.5)
    if rnd.random() < 0.3:
        doc = doc.replace('"', "'").replace("true", "True").replace("null", "None")
    GENERATED.append(doc[: rnd.randint(1, len(doc))])

with warnings.catch_warnings():
    warnings.simplefilter("ignore")
    for name in ("parse_complete_json_any", "parse_complete_json", "is_strict_json_text",
                 "structured_json_candidates", "structured_json_strings", "strip_thinking",
                 "_parse_any", "_extract_json_slice", "_atomise"):
        f = getattr(ju, name)
        if name == "_atomise":
            g = lambda t: [(a.kind, a.text, a.closed) for a in f(t)]
        else:
            g = f
        out[name] = [call(g, t) for t in TEXTS + GENERATED]
    parser = ju.PartialJSONParser()
    out["parse_with_flag"] = [call(parser.parse_with_flag, t) for t in TEXTS + GENERATED]
    out["repair"] = [call(parser.repair, t) for t in TEXTS + GENERATED]
    out["depth_bound"] = [call(ju.parse_complete_json_any, '[[[1]]]', max_depth=d) for d in (0, 2, 3, 10**18, -(10**18))]
    out["exceeds"] = [ju._exceeds_nesting_depth(t, 3) for t in TEXTS]

# --- warnings, the digit limit -------------------------------------------------------

with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    out["warned_value"] = call(ju.parse_complete_json_any, "{'a': '\\d', 'b': '''\n\\q'''}")
out["warned"] = [[w.category.__name__, str(w.message), w.filename, w.lineno] for w in caught]
with warnings.catch_warnings():
    warnings.simplefilter("error")
    out["warning_as_error"] = call(ju.parse_complete_json_any, "{'a': '\\d'}")
previous = sys.get_int_max_str_digits()
sys.set_int_max_str_digits(1000)
out["digit_limit"] = [call(json_loader, t) for json_loader in (ju.parse_complete_json, ju.is_strict_json_text, ju._parse_any)
                      for t in ('{"a": ' + '7' * 1200 + '}', '[' + '7' * 900 + ']')]
sys.set_int_max_str_digits(0)
out["no_digit_limit"] = call(ju.parse_complete_json, '{"a": ' + '7' * 5000 + '}')
sys.set_int_max_str_digits(previous)

# --- streams -----------------------------------------------------------------------

def stream(chunks, emit_partial=True):
    robust = ju.RobustStreamingJSONParser()
    seen = []
    for chunk in chunks:
        result = call(robust.consume, chunk, emit_partial=emit_partial)
        seen.append(result)
    seen.append(call(robust.finalize, "".join(chunks)))
    seen.append([enc(robust.streaming.buffer_text), robust._recheck, robust._last_partial is ju._UNSET,
                 robust._view.supported, robust._view.tree_dirty])
    return seen

out["streams"] = []
for doc in GENERATED[:150]:
    size = rnd.choice([1, 2, 3, 7, 64])
    out["streams"].append(stream([doc[i:i + size] for i in range(0, len(doc), size)]))
for chunks in (['{"a": "x', "<thi", 'nk>y"}'], ['{"a": NaN', ", \"b\": 1}"], ['{"a": 1} tail {"b": 2}'],
               ['{"x": "\\ud83d', '\\ude00"}'], ["{" * 300 + "1"], ['{"a": 1, "b":'], ["totally not json"]):
    out["streams"].append(stream(chunks))
    out["streams"].append(stream(chunks, emit_partial=False))
accumulator = ju.StreamingJSONParser()
out["accumulator"] = [call(accumulator.consume, c) for c in ['g {"a":', ' [1, 2]}', '{"b"', ': 2} {"c": 3}']]
out["accumulator_state"] = [accumulator.buffer_text, accumulator._depth, accumulator.max_depth]

# The same snapshot object is not handed out twice; finished containers are shared.
robust = ju.RobustStreamingJSONParser()
first = robust.consume('{"done": {"x": 1}, "open": [1')
second = robust.consume(', 2')
out["sharing"] = [first["done"] is second["done"], first is second, first["open"] is second["open"]]

# --- JsonOutputParser ---------------------------------------------------------------

class Sample(BaseModel):
    name: str
    count: int
    tags: list[str] = []

typed = ju.JsonOutputParser(Sample)
plain = ju.JsonOutputParser()
out["instructions"] = [typed.get_format_instructions(), plain.get_format_instructions()]
out["typed"] = [call(typed.parse, t) for t in ('{"name": "x", "count": 3}', '{"name": "x", "count": "no"}', "nope")]
out["result"] = [call(typed.parse_result, g) for g in (['{"name": "y", "count": 2}'], [{"text": '{"name": "z", "count": 1}'}], [])]
out["result_partial"] = call(plain.parse_result, ['{"a": 1, "b": '], partial=True)
stream_out = plain.parse_stream(['{"a": 1', ', "b": 2', '}'], yield_diffs=True)
out["stream_is_lazy"] = type(stream_out).__name__ != "list"
out["diffs"] = [enc(sorted(map(json.dumps, step)) if isinstance(step, list) else step) for step in stream_out]
out["typed_stream"] = [enc(v) for v in typed.parse_stream(['{"name": ', '"x", "count": 1}'], include_partial=False)]
out["final"] = [call(plain.parse_stream_final, c) for c in (['{"a": ', '1}'], ['{"a": 1, "b": '], ["nothing"])]
broken = typed.parse_stream(['{"name": "x", "count": "bad"}', '{"name": "y", "count": 1}'])
out["broken_stream"] = [call(next, broken), call(lambda: list(broken))]

# --- helpers over Python objects ------------------------------------------------------

class Opaque:
    def __str__(self):
        return "opaque-str"

class WithText:
    text = "attr-text"

out["coerce"] = [ju._coerce_generation_text(g) for g in ("s", WithText(), {"text": "d"}, {"text": 1}, Opaque(), 5)]
out["normalise"] = [call(ju._normalise_literal, v) for v in ({"a": (1, [2, (3,)])}, [{1, 2}], {"k": b"x"}, (1j,), 1.5)]
out["diff"] = [sorted(json.dumps(p, sort_keys=True, default=repr) for p in ju._json_diff(a, b))
               for a, b in (({"a": 1, "b": 2}, {"a": 1, "c": 3}), ([1], [1, 2]), (1, True), ({"a/b": {"c~": 1}}, {"a/b": {"c~": 2}}),
                            (float("nan"), float("nan")), (Sample(name="a", count=1), Sample(name="a", count=2)))]
out["diff_path"] = ju._json_diff(1, 2, "/root")
out["pointer"] = ju._escape_json_pointer_token("a~/b")

# --- the published constants ----------------------------------------------------------

out["patterns"] = [(p.pattern, p.flags) for p in (ju._THINK_TAG_RE, ju._THINK_TAG_UNCLOSED_RE,
                                                   ju._THINKING_PROCESS_PREFIX_RE, ju._JSON_FENCE_RE)]
out["constants"] = [repr(getattr(ju, name)) for name in (
    "_ATOM_STRING", "_ATOM_SPACE", "_ATOM_CHAR", "_JSON_WHITESPACE", "_THINK_TAG_LOOKBEHIND",
    "_ST_BEFORE", "_ST_VALUE", "_ST_OBJ_KEY", "_ST_OBJ_COLON", "_ST_AFTER", "_ST_STRING", "_ST_TOKEN",
    "_ST_DONE", "_ESC_NONE", "_ESC_BACKSLASH", "_ESC_HEX", "_SIMPLE_ESCAPES", "_SURROGATE_HIGH_FIRST",
    "_SURROGATE_HIGH_LAST", "_SURROGATE_LOW_FIRST", "_SURROGATE_LOW_LAST", "_SURROGATE_BASE",
    "_SURROGATE_SHIFT", "_UNICODE_ESCAPE_DIGITS", "_JSON_SCALARS")]
out["sets"] = [sorted(ju._HEX_DIGITS), sorted(ju._TOKEN_CHARS)]
out["sentinels"] = [type(ju._UNSET).__name__, ju._UNSET is not ju._AMBIGUOUS]
atom = ju._Atom("char", "x")
frame = ju._Frame({}, is_object=True, slot=None)
out["records"] = [atom.kind, atom.text, atom.closed, frame.is_object, frame.key, frame.slot]
view = ju._IncrementalPartialView()
view.consume('{"a": [1, "b')
snap = view.snapshot()
out["view"] = [enc(snap), view.supported, view.tree_dirty, enc(view.pending)]
view.consume('" <think>')
out["view_after_think"] = [view.supported]
out["generic"] = ju.JsonOutputParser[Sample](Sample).get_format_instructions() == typed.get_format_instructions()
out["subclass"] = issubclass(ju.JSONNestingDepthExceeded, ju.OutputParserException)

print(json.dumps(out, default=repr))
"""


def _run(tree: str) -> dict:
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", PYTHONHASHSEED="0")
    done = subprocess.run([sys.executable, "-P", "-c", SCENARIO, tree], capture_output=True, text=True,
                          env=env, check=False)
    assert done.returncode == 0, done.stderr[-4000:]
    return json.loads(done.stdout)


@pytest.fixture(scope="module")
def transcripts() -> tuple[dict, dict]:
    tree = _pinned_tree()
    if not (tree / "protocore").is_dir():
        pytest.skip(f"no pinned checkout at {tree}")
    return _run(str(tree)), _run("")


SECTIONS = [
    "parse_complete_json_any", "parse_complete_json", "is_strict_json_text", "structured_json_candidates",
    "structured_json_strings", "strip_thinking", "_parse_any", "_extract_json_slice", "_atomise",
    "parse_with_flag", "repair", "depth_bound", "exceeds", "warned_value", "warned", "warning_as_error",
    "digit_limit", "no_digit_limit", "streams", "accumulator", "accumulator_state", "sharing",
    "instructions", "typed", "result", "result_partial", "stream_is_lazy", "diffs", "typed_stream", "final",
    "broken_stream", "coerce", "normalise", "diff", "diff_path", "pointer", "patterns", "constants", "sets",
    "sentinels", "records", "view", "view_after_think", "generic", "subclass",
]


@pytest.mark.parametrize("section", SECTIONS)
def test_the_wheel_answers_as_the_pin(transcripts: tuple[dict, dict], section: str) -> None:
    pin, wheel = transcripts
    assert section in pin, f"the scenario wrote no {section}"
    if isinstance(pin[section], list) and isinstance(wheel[section], list) and len(pin[section]) == len(wheel[section]):
        for index, (theirs, mine) in enumerate(zip(pin[section], wheel[section], strict=True)):
            assert mine == theirs, f"{section}[{index}]"
    assert wheel[section] == pin[section]


def test_the_classes_are_the_extension_s() -> None:
    from protocore import json_utils
    from protocore._rs import json_utils as native

    for name in ("PartialJSONParser", "StreamingJSONParser", "RobustStreamingJSONParser", "JsonOutputParser",
                 "strip_thinking", "parse_complete_json_any", "_json_diff", "_IncrementalPartialView"):
        assert getattr(json_utils, name) is getattr(native, name), name
