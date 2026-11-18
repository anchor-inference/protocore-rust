# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The private names of the carrier, the ledger, the wire format, result
eviction and image retention against the pin's own.

Each helper is called with the same arguments on the facade's module and on
the pin's module (loaded from the pinned checkout under a private name), and
the answers - or the exceptions - must be the same; each constant must equal
the pin's, a compiled pattern by its text and flags.
"""
from __future__ import annotations

import re

import pytest

import protocore.runtime.context.carrier as carrier
import protocore.runtime.context.ledger as ledger
import protocore.runtime.result_eviction as result_eviction
import protocore.runtime.tool_image_retention as retention
import protocore.runtime.wire_format as wire_format
from protocore._rs import unbuilt_names
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_roles import ToolRoleMap
from protocore.contracts.types import (
    ImageRefBlock,
    Message,
    MessageRole,
    TextBlock,
    ToolResultBlock,
    ToolResultImage,
    ToolUseBlock,
)

from test_ctx_values import _load

MODULES = {
    carrier: "runtime/context/carrier.py",
    ledger: "runtime/context/ledger.py",
    wire_format: "runtime/wire_format.py",
    result_eviction: "runtime/result_eviction.py",
    retention: "runtime/tool_image_retention.py",
}

LISTED = [
    "carrier._FENCE_RE", "carrier._HEADING_NAMES", "carrier._HEADING_RE", "carrier._SUMMARY_KEY_RE",
    "carrier._THINK_RE", "carrier._allocate", "carrier._canonical_heading", "carrier._clamp_section",
    "carrier._cut_line", "carrier._from_json", "carrier._heading_alternation", "carrier._normalise",
    "carrier._scrub_echo", "carrier._sectionise", "carrier._strip_fences", "carrier._strip_reasoning",
    "carrier._unescape_json_fragment",
    "ledger._CLOSE_TAG", "ledger._CONTEXT_MAX_CHARS", "ledger._DISTINCT_LINES_READ",
    "ledger._ERROR_LINE_MAX_CHARS", "ledger._FILE_SUFFIXES", "ledger._IDENTIFIER_MAX_CHARS", "ledger._MAX_ERRORS",
    "ledger._MAX_FILES", "ledger._MAX_IDENTIFIERS", "ledger._MAX_OPEN", "ledger._MAX_OPERATOR",
    "ledger._OPEN_ITEM_MAX_CHARS", "ledger._OPEN_TAG", "ledger._OPERATOR_CUT_MIN_TOKENS", "ledger._PATH_KEYS",
    "ledger._ROLE_ACTIONS", "ledger._SHAPES", "ledger._SIGNATURE_RE", "ledger._TRANSCRIPT_SOURCE",
    "ledger._arguments", "ledger._clip", "ledger._context", "ledger._cut_marker", "ledger._cut_to_tokens",
    "ledger._first_line", "ledger._identifier_lines", "ledger._is_noise", "ledger._path_argument",
    "ledger._quote_line", "ledger._tool_action",
    "result_eviction._call_path", "result_eviction._normalised_path",
    "tool_image_retention._PLACEHOLDER_PROBE", "tool_image_retention._evictions",
    "wire_format._PARSE_RE", "wire_format._b64", "wire_format._unb64",
]


def _pin(module):
    return _load(MODULES[module])


def _same(ours, theirs, *args, **kwargs):
    """Both calls answer alike, or both raise the same exception type with the same text."""
    try:
        want = theirs(*args, **kwargs)
    except Exception as error:  # noqa: BLE001 - the pin's exception is the expectation
        with pytest.raises(type(error)) as raised:
            ours(*args, **kwargs)
        assert str(raised.value) == str(error), (args, kwargs)
        return None
    got = ours(*args, **kwargs)
    assert got == want, (args, kwargs, got, want)
    assert type(got) is type(want), (args, kwargs)
    return got


def _pattern(ours, theirs) -> None:
    assert isinstance(ours, re.Pattern)
    assert (ours.pattern, ours.flags) == (theirs.pattern, theirs.flags)


def test_every_name_of_the_group_is_built() -> None:
    left = set(unbuilt_names())
    assert not [n for n in LISTED if f"protocore.runtime.{'context.' if n.split('.')[0] in ('carrier', 'ledger') else ''}{n}" in left]


def test_constants_are_the_pins() -> None:
    pin = _pin(carrier)
    for name in ("_HEADING_RE", "_THINK_RE", "_FENCE_RE", "_SUMMARY_KEY_RE"):
        _pattern(getattr(carrier, name), getattr(pin, name))
    assert carrier._HEADING_NAMES == pin._HEADING_NAMES
    assert list(carrier._HEADING_NAMES) == list(pin._HEADING_NAMES)
    pin = _pin(ledger)
    for name in ("_OPEN_TAG", "_CLOSE_TAG", "_MAX_OPERATOR", "_MAX_FILES", "_MAX_IDENTIFIERS", "_MAX_ERRORS",
                 "_MAX_OPEN", "_OPERATOR_CUT_MIN_TOKENS", "_TRANSCRIPT_SOURCE", "_ERROR_LINE_MAX_CHARS",
                 "_OPEN_ITEM_MAX_CHARS", "_IDENTIFIER_MAX_CHARS", "_DISTINCT_LINES_READ", "_CONTEXT_MAX_CHARS",
                 "_FILE_SUFFIXES", "_PATH_KEYS"):
        assert getattr(ledger, name) == getattr(pin, name), name
        assert type(getattr(ledger, name)) is type(getattr(pin, name)), name
    _pattern(ledger._SIGNATURE_RE, pin._SIGNATURE_RE)
    assert len(ledger._SHAPES) == len(pin._SHAPES)
    for ours, theirs in zip(ledger._SHAPES, pin._SHAPES, strict=True):
        assert ours[0] == theirs[0] and ours[2] is theirs[2]
        _pattern(ours[1], theirs[1])
    assert [(str(r), a) for r, a in ledger._ROLE_ACTIONS] == [(str(r), a) for r, a in pin._ROLE_ACTIONS]
    assert all(type(r).__name__ == "ToolRole" for r, _ in ledger._ROLE_ACTIONS)
    _pattern(wire_format._PARSE_RE, _pin(wire_format)._PARSE_RE)
    assert retention._PLACEHOLDER_PROBE == _pin(retention)._PLACEHOLDER_PROBE


REPLIES = [
    "", "x", "<think>a</think>b", "<THINK>open", "a</think>tail</think>end", "pre<think>x</think>mid<think>y",
    "```json\n## Progress\nok\n```", "  ```  \nline\n```py", '{"summary": "x"}', '{"a": "1", "b": " ", "c": 2}',
    '{"summary": "unterm\\n', '{"summary": "a\\"b"}', '{ "summary" : "half \\u00', "[1, 2]", "{broken",
    "{}", '{"summary": 3}', "İstanbul <think>ı</think> x",
]


def test_carrier_helpers_answer_as_the_pin() -> None:
    pin = _pin(carrier)
    rc = LoopConstants()
    assert carrier._heading_alternation() == pin._heading_alternation()
    for found in ("progress", "Facts & values", "facts  and\tvalues", "OPEN", "notes", "", "Decisions and constraints"):
        _same(carrier._canonical_heading, pin._canonical_heading, found)
    for text in REPLIES:
        _same(carrier._strip_reasoning, pin._strip_reasoning, text)
        _same(carrier._strip_fences, pin._strip_fences, text)
        _same(carrier._from_json, pin._from_json, text)
        _same(carrier._normalise, pin._normalise, text)
    for fragment in ("", "abc", "a\\nb", 'a\\"', "a\\u00e", "\\", "tail\\", 'x"y'):
        _same(carrier._unescape_json_fragment, pin._unescape_json_fragment, fragment)
    lines = ["## Progress", "Write the summary of the transcript above under the five headings.", "real",
             "**Open**: a thing", "Open questions remain", "", "### Failures — boom", "notes"]
    for sentences in ((), ("write the summary of the transcript above",), ("nothing matches here at all",)):
        got = carrier._scrub_echo(list(lines), sentences)
        want = pin._scrub_echo(list(lines), sentences)
        assert got == want
    same_list = list(lines)
    assert carrier._scrub_echo(same_list, ())[0] is same_list
    got, want = carrier._sectionise(list(lines)), pin._sectionise(list(lines))
    assert got == want and list(got[0]) == list(want[0])
    for line in ("", "one", "a b c d e f g h i j k l m n o p", "x" * 400):
        for budget in (-1, 0, 1, 3, 8, 50):
            _same(carrier._cut_line, pin._cut_line, line, budget, rc)
    for budget in (-5, 0, 3, 9, 10, 30, 1000):
        _same(carrier._clamp_section, pin._clamp_section, ["short", "a longer line of words " * 5, "end"], budget, rc)
        _same(carrier._clamp_section, pin._clamp_section, [], budget, rc)
    for sizes in ({}, {"Notes": 40}, {"Progress": 10, "Notes": 100}, {"Open": 500, "Failures": 2, "Progress": 70},
                  {"Facts and values": 1000, "Decisions and constraints": 1, "Open": 0}, {"Elsewhere": 3}):
        for budget in (-1, 0, 16, 100, 5000):
            got = _same(carrier._allocate, pin._allocate, dict(sizes), budget)
            if got is not None:
                assert list(got) == list(pin._allocate(dict(sizes), budget))


def test_wire_format_helpers_answer_as_the_pin() -> None:
    pin = _pin(wire_format)
    for text in ("", "a", "tool_name", "Привет", "a|b\n", "😀"):
        _same(wire_format._b64, pin._b64, text)
        _same(wire_format._unb64, pin._unb64, pin._b64(text))
    for token in ("", "YQ", "YQ=", "YQ==", "Y", "!!!!", "YW Jj", "_-8=", "/w==", "w6", "é"):
        _same(wire_format._unb64, pin._unb64, token)


def _use(name: str, args: str, call_id: str = "c1") -> ToolUseBlock:
    return ToolUseBlock(tool_call_id=call_id, name=name, arguments_json=args)


def test_eviction_and_retention_helpers_answer_as_the_pin() -> None:
    pin = _pin(result_eviction)
    for path in (None, "", ".", "./a/b/", "a//b/../c", "/x/./y", "//net/p", "///root", "../..", "a/.."):
        _same(result_eviction._normalised_path, pin._normalised_path, path)
    roles = ToolRoleMap(roles={"Read": ["reads_path"], "Write": ["writes_path"]})
    spellings = ("path", "file_path")
    for args in ('{"path": "./a/b"}', '{"file_path": "x/../y"}', '{"other": 1}', "not json", '{"path": ""}',
                 '["path"]', '{"path": 3}'):
        for name in ("Read", "Write", "Other"):
            for given in (spellings, ()):
                _same(result_eviction._call_path, pin._call_path, _use(name, args), roles=roles, spellings=given)
    pin = _pin(retention)
    image = ToolResultImage(mime_type="image/png", blob_ref="blob-1")

    def result(count: int, call: str) -> Message:
        return Message(role=MessageRole.tool, content_blocks=[
            ToolResultBlock(tool_call_id=call, content="r", images=[image] * count)])

    history = [result(2, "a"), Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")]),
               result(0, "b"), result(3, "c"), result(1, "d")]
    for keep in (None, 0, 1, 2, 10):
        for batch in (1, 2, 4):
            rc = LoopConstants(tool_result_image_keep=keep, tool_result_image_evict_batch=batch)
            for upto in range(len(history) + 1):
                got = retention._evictions(history[:upto], rc)
                assert got == pin._evictions(history[:upto], rc)
                assert list(got) == list(pin._evictions(history[:upto], rc))


def test_ledger_helpers_answer_as_the_pin() -> None:
    pin = _pin(ledger)
    rc = LoopConstants()
    texts = ["", "   ", "short", "line one\nline two is here\nthree", "a " * 300, "x" * 500, "  padded \n\n",
             "word\n" + "y" * 300]
    for text in texts:
        for limit in (-3, 0, 1, 5, 10, 240):
            _same(ledger._clip, pin._clip, text, limit)
        _same(ledger._first_line, pin._first_line, text)
        for room in (-1, 0, 1, 5, 50, 10_000):
            _same(ledger._cut_to_tokens, pin._cut_to_tokens, text, room, rc)
    for kind, value in (("number", "1999"), ("number", "2101"), ("number", "١٩٩٩"), ("number", "abc"),
                        ("domain", "a.b.py"), ("domain", "a.b.com"), ("id", "abc-def"), ("id", "ab-1"),
                        ("id", "abcd-12"), ("path", "/a/b"), ("path", "./a"), ("path", "/a/b/c"),
                        ("file", "x.py"), ("file", "x.12"), ("file", "dir/x"), ("url", "http://x")):
        _same(ledger._is_noise, pin._is_noise, kind, value)
    line = "the value deadbeef1234 appears " + "in a long line of filler words " * 8
    for value in ("deadbeef1234", "absent", "", "words"):
        for text in (line, "short line deadbeef1234", ""):
            _same(ledger._context, pin._context, text, value)
    roles = ToolRoleMap(roles={"Read": ["reads_path"], "Write": ["writes_path"], "Edit": ["edits_path", "reads_path"],
                               "Grep": ["searches_workspace"]})
    for name in ("Read", "Write", "Edit", "Grep", "Other"):
        _same(ledger._tool_action, pin._tool_action, name, roles)
    for args in ("", "{}", '{"path": " a.py "}', '{"file": "b"}', "[1]", "nope", '{"target": 3, "filename": "c"}'):
        block = _use("Read", args)
        got = ledger._arguments(block)
        assert got == pin._arguments(block)
        assert ledger._arguments(block) is not got
        _same(ledger._path_argument, pin._path_argument, pin._arguments(block), roles)
    for quote in (ledger.OperatorQuote("t"), ledger.OperatorQuote("t", "blob x", "reply to AskUser")):
        theirs = pin.OperatorQuote(quote.text, quote.source, quote.label)
        for text in ("", "hello"):
            assert ledger._quote_line(quote, text) == pin._quote_line(theirs, text)
        for missing in (0, 7, -1):
            assert ledger._cut_marker(quote, missing) == pin._cut_marker(theirs, missing)
    ordered = [(0, ("v1", ["path", 0, "ctx with v1"])), (1, ("v2", ["id", 1, "ctx with v1"])),
               (2, ("v3", ["id", 2])), (3, ("v3", ["id", 2, ""])), (4, ("v4", ["id", 2, "no match"]))]
    assert ledger._identifier_lines(ordered) == pin._identifier_lines(ordered)
    assert ledger._identifier_lines([]) == []


def test_helpers_reject_what_the_pin_rejects() -> None:
    assert ImageRefBlock  # the types this module reads are the facade's
    with pytest.raises(TypeError):
        carrier._cut_line("a", "1", LoopConstants())  # type: ignore[arg-type]
    with pytest.raises(KeyError):
        carrier._allocate({"Elsewhere": 1}, 10)
