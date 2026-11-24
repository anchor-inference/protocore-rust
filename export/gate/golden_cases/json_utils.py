#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of ``protocore.json_utils``, answered by the pin.

Run with the reference environment's interpreter and the pinned checkout first
on ``sys.path``; prints one JSON object per line, which
``export/gate/golden/json_utils.jsonl`` holds and
``crates/protocore/tests/golden_json_utils.rs`` replays on the crate:

    PYTHONHASHSEED=0 PYTHONDONTWRITEBYTECODE=1 target/gate/venv-reference/bin/python -P \\
        export/gate/golden_cases/json_utils.py <pinned tree> \\
        > export/gate/golden/json_utils.jsonl

A few answers depend on the interpreter's version, so the hand-written cases
are also answered by CPython 3.12, 3.13 and 3.15 (an interpreter with the pin's
dependencies); the second argument ``hand`` leaves the generated ones out:

    ... python3.12 -P export/gate/golden_cases/json_utils.py <pinned tree> hand \\
        > export/gate/golden/json_utils-py312.jsonl

Each line is ``{"case": <function>, "input": ..., "expect": ...}``. Values are
written in a tagged form both sides produce (``{"int": "12"}``,
``{"float": repr}``, ``{"cp": [code points]}`` for text with a lone
surrogate, ``{"dict": [[key, value], ...]}`` in insertion order,
``{"tuple": [...]}``, ...); an exception is
``{"raise": <class>, "message": str(exc), "cause": <kind>}`` where the kind
is ``null``, ``"suppressed"`` (``from None``), ``"JSONDecodeError"`` or
``"literal"`` (raised from the literal rescue's refusal).

Cases: ``json.loads`` (refusals with their positions, NaN, surrogates, the
integer digit limit), the literal rescue, ``strip_thinking``, the depth bound,
the lenient and strict parses, candidate extraction, repair (hand-written and
5 000 generated truncations), ``_atomise``, the streaming accumulator and the
robust stream parser over chunk sequences, ``_json_diff``.
"""
from __future__ import annotations

import ast
import json
import random
import sys
import warnings

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    # Ask the pin again and compare with the file in the tree (the gate runs this).
    sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/json_utils.py", "json_utils.jsonl", ["{tree}"])
                     or check("export/gate/golden_cases/json_utils.py", "json_utils-py312.jsonl", ["{tree}", "hand"],
                              version="3.12.13")
                     or check("export/gate/golden_cases/json_utils.py", "json_utils-py313.jsonl", ["{tree}", "hand"],
                              version="3.13.12")
                     or check("export/gate/golden_cases/json_utils.py", "json_utils-py315.jsonl", ["{tree}", "hand"],
                              version="3.15.2"))

sys.path.insert(0, sys.argv[1])

from protocore import json_utils as ju  # noqa: E402

warnings.simplefilter("ignore")

SEED = 20261103
GENERATED_TRUNCATIONS = 5000
GENERATED_LITERALS = 1500
GENERATED_STREAMS = 150
# Nesting of a generated document; deeper ones only make the file larger.
GENERATED_DEPTH = 2


def enc(value):
    if value is None or value is True or value is False:
        return value
    kind = type(value)
    if kind is int:
        return {"int": str(value)}
    if kind is float:
        return {"float": repr(value)}
    if kind is complex:
        return {"complex": [repr(value.real), repr(value.imag)]}
    if kind is str:
        if any(0xD800 <= ord(c) <= 0xDFFF for c in value):
            return {"cp": [ord(c) for c in value]}
        return value
    if kind is bytes:
        return {"bytes": value.hex()}
    if value is Ellipsis:
        return {"ellipsis": True}
    if kind is tuple:
        return {"tuple": [enc(item) for item in value]}
    if kind is list:
        return [enc(item) for item in value]
    if kind is dict:
        return {"dict": [[enc(k), enc(v)] for k, v in value.items()]}
    if kind is set:
        return {"set": len(value)}
    raise TypeError(f"no golden form for {kind.__name__}")


def cause_of(exc):
    cause = exc.__cause__
    if cause is None:
        return "suppressed" if exc.__suppress_context__ else None
    if isinstance(cause, json.JSONDecodeError):
        return "JSONDecodeError"
    return "literal"


def raised(exc):
    return {"raise": type(exc).__name__, "message": str(exc), "cause": cause_of(exc)}


def answer(call):
    try:
        return {"value": enc(call())}
    except (ValueError, TypeError, OverflowError, RecursionError) as exc:
        return raised(exc)


def emit(case, inp, expect):
    print(json.dumps({"case": case, "input": inp, "expect": expect}, ensure_ascii=True))


def text_cases(case, texts, call):
    for text in texts:
        emit(case, enc(text), answer(lambda: call(text)))


# --- corpora ------------------------------------------------------------------

LOADS = [
    '{"a": 1}', '{"a": 1,}', "[1,]", '{"a" 1}', "[1 2]", '"\\x"', "NaN", "-Infinity", "Infinity",
    "-", "1.", "1e", "1e+", "1e+5", "1E-2", "01", "-0", "-0.0", "1.5e3", "[", "{", "", " ", "\ufeff1",
    '"a\x01"', '"\\u12"', '"abc', '{"a":1}x', "[1,2", '{"a"', '{"a":', "tru", "nul", "nulll", "true ",
    '"\\ud800"', '"\\ud800\\udc00"', '"\\ud800\\u0041"', '"\\ud800\\uzzzz"', '"\\udc00\\ud800"',
    '"\\ud800\\ud800"', '"\\ud800"x', '"\\u00e9\\u4e2d"', '"\\ud83d\\ude00"', '"\\ud83d\\ude0"',
    '"\\ud83d\\u"', '"\\ud83d\\', '"\\u0041', '"\\u004"', '"\\', '"\\/\\b\\f\\n\\r\\t\\"\\\\"',
    '["é",\n x]', '{"a":\n\n  }', "\t\n\r [1]\n", "[1]\x0b", "[1e400, -1e400, 1e-400]",
    "1" * 4300, "1" * 4301, "-" + "9" * 5000, "123456789012345678901234567890",
    '{"a": 1, "b": 2, "a": 3}', '{"": {"": []}}', '[[[[]]]]', '{"x": [1, {"y": null}]}',
    '"lone \ud800 raw"', '{"\ud83d": "\ude00"}', "[NaN, Infinity, -Infinity]", "[-Infinit]",
    "[Nan]", "[1.0e+]", "[.5]", "[5.]", "[-]", "[+1]", "[0x10]", "[1_000]", '{"a":1 , "b" :2 }',
    '["a\\u0000b"]', '"\x7f\x80"', "\u3000[1]", "[1]\u3000",
]

LITERALS = [
    "{'a': 1}", "{'a': True, 'b': None, 'c': False}", "[1, 2,]", "{'a': 1,}", "[(1, 2), (3,)]",
    "{1: 'x', True: 'y', 1.0: 'z'}", "{(1, 2): 3}", "{...: 1}", "[...]", "{'a': {1, 2}}", "[set()]",
    "{'a': b'x'}", "{b'k': 1}", "[1j]", "{1j: 2}", "[1 + 2j]", "{1+2j: 'c', 0j: 'z', 0: 'o'}",
    "[-1, +2, -0.0, -0x10]", "[--1]", "[-True]", "[1_000, 0x_ff, 0o17, 0b1, 1e5, 1.e5, .5, 1.]",
    "[01]", "[0123.5, 01e1]", "[1_]", "[1__0]", "['a' 'b']", "[b'a' 'b']", "[f'a']", "[t'a']",
    "[u'a', R'b\\n', rb'c', Br'd']", "['''a\nb''']", "['a\\\nb']", "['a\nb']", "[1, # c\n 2]",
    "[1, \\\n 2]", "[1] # x", "['\\N{BULLET}']", "['\\N{bullet}']", "['\\N{NOT A NAME}']",
    "[1]\x00", "[\u00a0 1]", "[1], [2]", "{'a': 1}, {'b': 2}", "['\\x41\\u0041\\U00000041\\101\\a\\v\\0']",
    "['\\U00110000']", "[b'\\u0041']", "[b'\u00e9']", "['\\d']", "['\\777']", "[b'\\777']",
    "['\\ud800']", "['\ud800']", "[Truex]", "[1e]", "[1e+]", "[1.5j]", "[0_0, 00]", "[0b12]",
    "[0o8]", "[1 2]", "[1,,]", "[,]", "[ ]", "{}", "{'a':}", "{'a'}", "{'a': 1, **b}",
    "[r'\\']", "[r'\\'']", "[1 + 2]", "[2j + 1]", "[+-1]", "[(1)]", "[()]", "[(1,)]", "[(-1)+2j]",
    "[-(1)]", "[-(-1)]", "[1 - 0j]", "{'k': -0.0 - 0j}", "[1 + 2j + 3j]", "[1if 1 else 2]",
    "[\"a\" 'b' '''c''']", "{[1]: 2}", "{{1}: 2}", "{1: [1], 1: 2}", "[1 # x\n]", "[1;]",
    "[. ..]", "[1.__class__]", "[1 .real]", "[0xFFj]", "[1e5_0]", "[1_0e1_0]", "[1.5_5]",
    "[0_1]", "[0e0]", "[00.5]", "[1.0e]", "['''a''' '''b''']", "['''a'''']", "[\"\"\"\"\"\"]",
    "['a'\n'b']", "[U'a']", "[bR'a']", "[rU'a']", "[ub'a']", "[Rb'\\x']", "[f'{1}']",
    "{'a': [1, {'b': (2, 3)}], 'c': 'd'}", "{'nested': {'k': [True, False, None]}}",
    "['\u00e9\u4e2d\U0001f600']", "{'a': 1e999}", "[" + "1" * 400 + " + 1j]", "{'x': 1, 'x': 2}",
    "{1 - 0j: 'a', -0.0 + 0j: 'b', 2 - 1j: 'c'}", "['a', 'b',\n 'c']", "[\n  1,\n  2\n]", "{'a':1}\n", "{'a':1}\n\n  ", "\n{'a':1}", "\n {'a':1}",
    "\x0c{'a':1}", "\x0c {'a':1}", "{'a':1}\x0c", "[\"x\" \\\n \"y\"]", "[1]\\\n", "[1] \\ x",
    "[0x" + "f" * 50 + "]", "[" + "9" * 700 + "]", "[" + "0" * 700 + "]", "[ſet()]", "[Ｔｒｕｅ]",
    "[set ( )]", "[set(())]", "[set()()]", "{'a': not 1}", "[lambda: 1]", "[x]", "[None]",
]

THINKING = [
    "before <thinking>hidden</thinking> after", "<think>foo</think>bar", "<THINK>a</think>b",
    "<think>a</THINKING>b", "<think>reasoning never closed {\"a\"", "Thinking Process:\nstep 1\n\n{\"a\": 1}",
    "  thinking process: x\n \n\n [1]", "THINKING PROCESS:\n\n\n[1]", "Thinking Process:\n\n x {1}",
    "Thinking Process: a\n\nb\n\n[1]", "Thinking Process:\n\n\n", "<th\u0130nk>x</th\u0131nK>y",
    "<thin\u212a>x", "Thinking Proce\u017fs:\n\n{}", "<think><think>a</think>b</think>c",
    "x<thinking>\ud800</thinking>y", "<thinkx>a</think>", "<think>a</thinkx>b", "a</think>b",
    "Thinking Process:\n\u3000\n{1}", "Thinking Process:\n\x1c\n[1]", "\x1cThinking Process:\n\n[1]",
    "Thinking Process:\r\n\r\n{}", "Thinking Process:\n\n\n\n{}", "pre Thinking Process:\n\n{}",
]

MIXED = [
    'prefix {"a": 1} middle {"b": 2} suffix', '{"outer": {"inner": [1, 2]}}', '{"x": "{not json}"}',
    "", "no objects here", 'a } b { "c": 1 } d', '{"a": [1, 2', '{a: 1} {"b": 2}', '{"k": "\\"}"} {"z": 1}',
    '\\{"a": 1}', '{"a": 1}}{"b": 2}', '"{"a": 1}"', '{"a": NaN} {"b": 1e999}', '{"d": {"e": {}}}',
    "<think>{\"hidden\": 1}</think>{\"shown\": 2}", '{"a": "\ud800"}', '[{"in": "list"}]',
    'noise\n```json\n{"a": 1}\n```\nmore noise', '{"a": 1}', "```json\n{\"x\": 1}\n```",
    "prefix [1, 2, 3] suffix", "```\n{\"y\": 2}\n```", "```json{}```", "```js\n[1]\n```",
    "```JSON\n{\"a\": 1}\n```", "```javascript\n{\"a\": 1}```", "``````", "````", "```",
    "```json```", "``` json \n{}\n```", "x ```{1}``` y ```[2]```", "{'a': 1}", "{\"a\": 1, \"b\": [1, 2,",
    "[1, 2] {\"a\": 1}", "} {", "[{]}", '{"a": (1, 2)}', '{"a": {1, 2}}', "[1e999, NaN]",
    "plain text without any json", "not json", '["a", "b"]', "42", '"foo"', "null", " null ", "[null]", "  \n  ", "\ufeff{}",
    '{"a": 1} trailing', 'leading {"a": 1}', "{" + "x" * 50 + "}", '{"t": true, "f": false, "n": null}',
    "Thinking Process:\n\n{\"a\": 1}", "<think>x</think>[1, 2]", "{{}}", "[[], {}]", "{\"\": \"\"}",
]

PARTIAL = [
    '{"a": 1, "b": [1, 2]}', '{"a": 1, "b": "incomp', '{"a": 1, "b": 2,}', '{"a": 1, "c":', '{"a": 1, "c": }',
    "totally not json", "", '{"a": "with \\"quotes\\" inside"}', '{"a": "unclosed', "[1, 2, 3",
    'prefix text {"k": 1} suffix', '{"facts": [{"text": "a", "confidence": 0.9}, {"te', '{"a": 1, "te',
    '{"a"', '{"a', "{", "[", '{"a": [1, {"b": 2', '{"a": "x\\', '{"a": "x\\u00', '{"a": "\\ud83d',
    '{"a": "\\ud83d\\ude00', '[1, 2, ', '[1, 2,', '{"a": tru', '{"a": nul', '{"a": 1.', '{"a": -',
    '{"a": 1e', "{'a': 1, 'b'", "{'a': 'x", '{"a": [}', '{"a": ]', "[{]", '{"a": 1}}', '[1]]]',
    '{"a": "b" "c"}', '{"a": "trailing space   ', '{"a": "\t tab', '{"k\\"": 1, "', '{"a": {"b": {"c": [',
    '{"a": "\ud800 raw', '{"a": NaN', '{"a": Infinity, "b": -Inf', "<think>x</think>{\"a\": 1",
    "Thinking Process:\n\n{\"a\": [1, 2", '{"a": 1, "b": {"c', '{"a": [1, 2, {"x"', '[{"a": 1}, {"b"',
    '{"a":1,"b":2', '  {"a": 1  ', '{"set": {"partial"}', '[["a"], ["b"', '{"emoji": "\U0001f600',
]

STREAMS = [
    ['{"a": 1}'], ['{"a":', ' 1, "b":', " [1, 2]", "}"], ['{"a": "value with {nested} braces"}'],
    ['{"a": 1}', '{"b": 2}'], ['garbage {"a": 1}'], ['{"a": 1} tail {"b": 2}'], ['{"partial":'],
    ['{"a": 1, '], ['{"a": 1', ""], ['{"a": 1, "b":'], ["totally not json"],
    ['{"name": ', '"x", "count": 1}'], ['{"a": ', '1, "b": ', "2}"], ['{"a": 1, "b": '],
    ['{"a": 1', ', "b": 2}'], ["{'a': ", "1}"], ['{"a": "x', "<thi", 'nk>y"}'], ["[1, ", "2, ", "3]"],
    ['{"a": [1, 2', "]}"], ['{"x": "\\ud83d', '\\ude00"}'], ['{"x": "\\ud83d"', ", \"y\": 1}"],
    ['{"a": tr', "ue}"], ['{"a": 1.', "5}"], ['{"a": 1000.', "0", "}"], ['{"a": NaN', ", \"b\": 1}"],
    ['{"a": "sp  ', "  ", 'x"}'], ['{"k": [', "]", "}"], ['{"a"', ": 1}"], ['{"a": {', '"b": 1', "}}"],
    ['{"a": "\\', 'n"}'], ['{"a": "\\u00', 'e9"}'], ['{"a": "\x01"}'], ['{"a": 1,', ' "a": 2}'],
    ['{"a": [1, 2,', " 3]}"], ['{"a": }'], ["[}"], ['{"a": 1}}'], ["]", "[1]"],
    ["{" * 300 + "1"], ['{"deep": ' + "[" * 250], ["[NaN, ", " ", "1"], ['{"a": [NaN', "]", ', "b"', ": 1"],
    ["[NaN", "]x"], ['{"n": NaN', ", ", '"m": NaN', "}"], ["null"], ["nu", "ll"], ["42"], ['"x"'], [" true "],
]

WARNED = [
    r"['\d', '\q']", r"['\d\q']", r"[b'\d']", r"['\777']", r"[b'\400\d']", r"['\d\777']",
    "['''\n\\d''']", "[\n'\\d']", r"['a' '\d']", r"[r'\d']", r"['\8']", r"[b'\u1234']", r"['\400']",
    "['\\\u00e9']", "['''\n\\d''', \n'\\q']", "['a\\\nb\\d']",
]

DIFFS = [
    ({"a": 1}, [1]), ({"a": 1, "b": 2}, {"a": 1, "c": 3}), ([1, 2], [1, 2, 3]), ([1, 2], [1, 2]), (1, 2),
    (1, 1), ({"a/b": 1, "c~d": 2}, {"a/b": 9, "c~d": 2}), ({"a": {"b": 1}}, {"a": {"b": 2, "c": 3}}),
    (1, True), (1, 1.0), ("x", "x"), (None, None), ({"a": [1]}, {"a": [2]}), ({}, {}), ({"~/": 1}, {}),
]


# --- generated documents (the shape of the pin's own property test) --------------

SCALARS = (0, 1, -2, 3.5, 1e3, True, False, None, "", "ascii", "кириллица", 'q"uo\\te', "tab\tnl\n",
           " leading", "trailing  ", "  pad  ", "emoji \U0001f600", "ӿ", "日本語", 12345678901234567890123,
           -0.0, 1e300, 2.5e-8)


def random_value(rnd, depth=0):
    roll = rnd.random()
    if depth > GENERATED_DEPTH or roll < 0.25:
        return rnd.choice(SCALARS)
    if roll < 0.6:
        return {
            (f"k{i}" if rnd.random() < 0.8 else f'к\\"{i}'): random_value(rnd, depth + 1)
            for i in range(rnd.randint(0, 4))
        }
    return [random_value(rnd, depth + 1) for _ in range(rnd.randint(0, 4))]


def pythonish(text, rnd):
    """Turn some JSON into what a small model writes instead."""
    out = text
    if rnd.random() < 0.5:
        out = out.replace('"', "'")
    if rnd.random() < 0.3:
        out = out.replace("true", "True").replace("false", "False").replace("null", "None")
    if rnd.random() < 0.2:
        out = out.replace(", ", ",\n ")
    if rnd.random() < 0.2:
        out = out.replace("]", ",]")
    return out


LITERAL_ATOMS = ["1", "-1", "+2", "1.5", "-0.0", "1e3", "0x1f", "0o7", "0b1", "1_0", "1j", "1+2j", "2-1j",
                 "'a'", '"b"', "'''c'''", "r'\\d'", "b'x'", "u'u'", "'\\x41'", "'\\u00e9'", "'\\d'",
                 "True", "False", "None", "...", "set()", "()", "(1,)", "x", "f'z'", "'é'", "01", "1_",
                 "1e", "--1", "-True", "'a' 'b'", "[1]", "{}", "{1}", "[]", "nan", "inf"]


def random_literal(rnd, depth=0):
    roll = rnd.random()
    if depth > 3 or roll < 0.35:
        return rnd.choice(LITERAL_ATOMS)
    sep = rnd.choice([", ", ",", " , ", ",\n", ", # c\n"])
    items = [random_literal(rnd, depth + 1) for _ in range(rnd.randint(0, 3))]
    trail = "," if items and rnd.random() < 0.2 else ""
    if roll < 0.6:
        pairs = [f"{random_literal(rnd, 9)}: {item}" for item in items]
        return "{" + sep.join(pairs) + trail + "}"
    if roll < 0.85:
        return "[" + sep.join(items) + trail + "]"
    return "(" + sep.join(items) + trail + ")"


def main():
    rnd = random.Random(SEED)
    emit("python", None, list(sys.version_info[:2]))
    text_cases("loads", LOADS, json.loads)
    text_cases("parse_any", LOADS + LITERALS, ju._parse_any)
    text_cases("strip_thinking", THINKING + MIXED, ju.strip_thinking)
    for text in LOADS + MIXED + PARTIAL:
        for depth in (0, 1, 2, 5, 200):
            emit("exceeds", [enc(text), depth], ju._exceeds_nesting_depth(text, depth))
    text_cases("extract_slice", MIXED + PARTIAL + LITERALS, ju._extract_json_slice)
    corpus = LOADS + MIXED + PARTIAL + THINKING
    text_cases("parse_complete_json_any", corpus, ju.parse_complete_json_any)
    text_cases("parse_complete_json", corpus, ju.parse_complete_json)
    text_cases("is_strict_json_text", corpus, ju.is_strict_json_text)
    text_cases("structured_json_candidates", corpus, ju.structured_json_candidates)
    text_cases("structured_json_strings", corpus + LITERALS, ju.structured_json_strings)
    parser = ju.PartialJSONParser()
    text_cases("partial", corpus + LITERALS, lambda t: list(parser.parse_with_flag(t)))
    text_cases("repair", PARTIAL + MIXED, parser.repair)
    for text in PARTIAL + MIXED + ["", '"a\\"b" \t\n c', '"open \\']:
        emit("atomise", enc(text), [[a.kind, enc(a.text), a.closed] for a in ju._atomise(text)])
    deep = '{"a":' * 300 + "1" + "}" * 300
    for text, depth in ((deep, 200), (deep, 400), ('{"a":' * 10 + "1" + "}" * 10, 5), ("[[1]]", 1)):
        emit("parse_complete_json_any_depth", [enc(text), depth],
             answer(lambda: ju.parse_complete_json_any(text, max_depth=depth)))
        emit("partial_depth", [enc(text), depth],
             answer(lambda: list(ju.PartialJSONParser(max_depth=depth).parse_with_flag(text))))

    def stream(chunks, emit_partial=True):
        streaming = ju.StreamingJSONParser()
        accum = []
        for chunk in chunks:
            accum.append(answer(lambda: streaming.consume(chunk)))
        robust = ju.RobustStreamingJSONParser()
        outs = []
        for chunk in chunks:
            outs.append(answer(lambda: robust.consume(chunk, emit_partial=emit_partial)))
        final = answer(lambda: robust.finalize("".join(chunks)))
        return {"streaming": accum, "buffer": enc(streaming.buffer_text), "robust": outs, "finalize": final}

    for chunks in STREAMS:
        for emit_partial in (True, False):
            emit("stream", [[enc(c) for c in chunks], emit_partial], stream(chunks, emit_partial))
    for source in WARNED:
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            try:
                ast.literal_eval(source)
            except (SyntaxError, ValueError, TypeError):
                pass
        emit("warnings", enc(source), [[str(w.message), w.lineno] for w in caught
                                       if issubclass(w.category, SyntaxWarning)])
    for old, new in DIFFS:
        patches = ju._json_diff(old, new)
        emit("diff", [enc(old), enc(new)], sorted(
            ([p["op"], p["path"], enc(p.get("value"))] for p in patches), key=lambda p: (p[0], p[1])
        ))

    if len(sys.argv) > 2 and sys.argv[2] == "hand":
        return
    # Generated: truncated documents through repair, the parses and the stream.
    for index in range(GENERATED_TRUNCATIONS):
        document = json.dumps(random_value(rnd), ensure_ascii=rnd.random() < 0.5)
        if rnd.random() < 0.3:
            document = pythonish(document, rnd)
        truncated = document[: rnd.randint(1, len(document))]
        emit("partial", enc(truncated), answer(lambda: list(parser.parse_with_flag(truncated))))
        if index % 5 == 0:
            emit("parse_complete_json_any", enc(truncated), answer(lambda: ju.parse_complete_json_any(truncated)))
            emit("structured_json_strings", enc(truncated), answer(lambda: ju.structured_json_strings(truncated)))
            emit("loads", enc(truncated), answer(lambda: json.loads(truncated)))
    for _ in range(GENERATED_STREAMS):
        document = json.dumps(random_value(rnd), ensure_ascii=rnd.random() < 0.5)
        truncated = document[: rnd.randint(1, len(document))]
        size = rnd.choice([1, 2, 3, 7, 64])
        chunks = [truncated[i : i + size] for i in range(0, len(truncated), size)]
        emit("stream", [[enc(c) for c in chunks], True], stream(chunks))
    # Generated: Python-literal-shaped text through the rescue.
    for _ in range(GENERATED_LITERALS):
        literal = random_literal(rnd)
        if not literal.startswith(("{", "[")):
            literal = "[" + literal + "]"
        emit("parse_any", enc(literal), answer(lambda: ju._parse_any(literal)))
        emit("literal_eval_accepts", enc(literal), _literal_kind(literal))


def _literal_kind(text):
    """Whether ``ast.literal_eval`` accepts the text, and the kind of refusal."""
    try:
        ast.literal_eval(text)
    except SyntaxError:
        return "SyntaxError"
    except ValueError:
        return "ValueError"
    except TypeError:
        return "TypeError"
    except OverflowError:
        return "OverflowError"
    return "ok"


if __name__ == "__main__":
    main()
