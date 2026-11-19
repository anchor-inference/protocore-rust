#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the prompt templates, taken from the pinned package.

Run in the reference environment (the pinned package and its Jinja2):

    python export/gate/golden_cases/prompts.py --pinned <checkout of the pin>

A few answers depend on the interpreter (``textwrap`` of 3.13 breaks a long
word differently; 3.13 and 3.14 word ``ZeroDivisionError`` otherwise), so
the synthetic corpus is also answered by every version of the gate's
``matrix`` (``reference_env.toml``), each into its own file,
``export/gate/golden/prompts-py3<minor>.jsonl``:

    python3.14 export/gate/golden_cases/prompts.py --pinned <checkout> --synthetic \
        --out export/gate/golden/prompts-py314.jsonl

Two corpora, one file (``export/gate/golden/prompts.jsonl``, one case per
line):

* ``recorded`` - every ``JinjaPromptTemplateProvider.render`` call the pin's
  own test suite makes (``tests/``), with the context it was called with, the
  registry and the template files it rendered from, and what the pin returned
  or raised. The suite is run once under a recording plugin; ``current_date``
  the provider would inject is written into the recorded context, so a case
  does not depend on the day it is replayed. Calls whose context holds a value
  the case format cannot carry (an object that is not None, bool, int, float,
  str, list, tuple or dict) are counted and left out.
* ``synthetic`` - the cases below: every bundled template with the edges of its
  own context, and short templates over the language (whitespace control,
  values as Python prints them, filters, tests, methods, control flow, macros,
  includes) and over its errors.

A case:

    {"id", "corpus", "files": {name: source} | null (the bundled templates),
     "registry": {name: file} | null, "include_allowlist": [file] | null,
     "name", "context", "expect": {"ok": text} | {"error": class, "message": text}}

Values in ``context``: JSON for None, bool, int, float, str and list;
``{"$tuple": [...]}``, ``{"$dict": [[key, value], ...]}`` (a dict whose keys
are not all strings, or one starting with ``$``), ``{"$float": "nan"}``,
``{"$int": "<digits>"}`` for an int beyond 64 bits. A JSON object is a dict
with string keys, in its order.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import subprocess
import sys
import tempfile
from pathlib import Path

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    # Ask the pin again and compare with the files in the tree (the gate runs this).
    import tomllib

    sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import REFERENCE_ENV, check

    _matrix = tomllib.loads(REFERENCE_ENV.read_text(encoding="utf-8")).get("matrix", [])
    raise SystemExit(
        check("export/gate/golden_cases/prompts.py", "prompts.jsonl", ["--pinned", "{tree}", "--out", "{out}"],
              to_file=True)
        or any(check("export/gate/golden_cases/prompts.py", f"prompts-py3{version.split('.')[1]}.jsonl",
                     ["--pinned", "{tree}", "--synthetic", "--out", "{out}"], version=version, to_file=True)
               for version in _matrix))

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
OUT = REPO / "export" / "gate" / "golden" / "prompts.jsonl"
FIXED_DATE = "2026-05-19"
RECORD_ENV = "PROMPTS_GOLDEN_RECORD"
#: Stands for the case's template directory in a message that names it.
TEMPLATE_DIR = "<template_dir>"


class Unencodable(Exception):
    pass


def encode(value):
    t = type(value)
    if value is None or t is bool or t is str:
        return value
    if t is int:
        return value if -(2**63) <= value < 2**63 else {"$int": str(value)}
    if t is float:
        if math.isnan(value):
            return {"$float": "nan"}
        if math.isinf(value):
            return {"$float": "inf" if value > 0 else "-inf"}
        return value
    if t is list:
        return [encode(v) for v in value]
    if t is tuple:
        return {"$tuple": [encode(v) for v in value]}
    if t is dict:
        if all(type(k) is str and not k.startswith("$") for k in value):
            return {k: encode(v) for k, v in value.items()}
        return {"$dict": [[encode(k), encode(v)] for k, v in value.items()]}
    raise Unencodable(f"{t.__module__}.{t.__qualname__}")


def decode(value):
    if isinstance(value, list):
        return [decode(v) for v in value]
    if isinstance(value, dict):
        if set(value) == {"$tuple"}:
            return tuple(decode(v) for v in value["$tuple"])
        if set(value) == {"$dict"}:
            return {decode(k): decode(v) for k, v in value["$dict"]}
        if set(value) == {"$float"}:
            return float(value["$float"])
        if set(value) == {"$int"}:
            return int(value["$int"])
        return {k: decode(v) for k, v in value.items()}
    return value


def outcome(call):
    """``{"ok": text}`` or ``{"error": class, "message": text}`` of ``call()``."""
    try:
        return {"ok": call()}
    except Exception as exc:  # noqa: BLE001 - the class is the result
        cls = type(exc)
        name = cls.__qualname__ if cls.__module__ == "builtins" else f"{cls.__module__}.{cls.__qualname__}"
        return {"error": name, "message": str(exc)}


# --------------------------------------------------------------------------
# Recording plugin (written to a temporary module and loaded with -p)
# --------------------------------------------------------------------------

PLUGIN = r'''
import datetime, json, os, sys
sys.path.insert(0, os.environ["PROMPTS_GOLDEN_HERE"])
import prompts as _golden
from protocore.prompts import jinja_provider as _jp

_OUT = open(os.environ["PROMPTS_GOLDEN_RECORD"], "a", encoding="utf-8")
_STATS = {"calls": 0, "unencodable": {}}
_ORIG = _jp.JinjaPromptTemplateProvider.render


def _files(provider):
    if provider._template_dir == _jp.BUNDLED_TEMPLATE_DIR:
        return None
    out = {}
    for path in sorted(provider._template_dir.rglob("*")):
        if path.is_file():
            try:
                out[str(path.relative_to(provider._template_dir))] = path.read_text(encoding="utf-8")
            except (UnicodeDecodeError, OSError):
                pass
    return out


def _render(self, name, context=None):
    _STATS["calls"] += 1
    ctx = dict(context or {})
    injected = self._inject_current_date and "current_date" not in ctx
    if injected:
        # The day the suite runs on must not reach the recording: the case is
        # rendered once more with a fixed date, while the test keeps its own.
        ctx["current_date"] = _golden.FIXED_DATE
    try:
        encoded = _golden.encode(ctx)
    except _golden.Unencodable as exc:
        key = str(exc)
        _STATS["unencodable"][key] = _STATS["unencodable"].get(key, 0) + 1
        encoded = None
    if injected and encoded is not None:
        try:
            recorded = {"ok": _ORIG(self, name, ctx)}
        except Exception as exc:
            recorded = _expect_error(exc)
        _write(self, name, encoded, recorded)
        encoded = None
    try:
        result = _ORIG(self, name, context)
    except Exception as exc:
        if encoded is not None:
            _write(self, name, encoded, _expect_error(exc))
        raise
    if encoded is not None:
        _write(self, name, encoded, {"ok": result})
    return result


def _expect_error(exc):
    cls = type(exc)
    return {"error": cls.__qualname__ if cls.__module__ == "builtins" else f"{cls.__module__}.{cls.__qualname__}",
            "message": str(exc)}


def _write(self, name, encoded, expect):
    files = _files(self)
    if files is not None and "message" in expect:
        expect = dict(expect, message=expect["message"].replace(str(self._template_dir), _golden.TEMPLATE_DIR))
    registry = None if files is None and dict(self._registry) == dict(_jp.BUNDLED_TEMPLATES) else dict(self._registry)
    allow = self._env.loader._allowed_for_include
    allow = None if allow == _jp._BUNDLED_INCLUDE_ALLOWLIST else sorted(allow)
    _OUT.write(json.dumps({"files": files, "registry": registry, "include_allowlist": allow,
                           "name": name, "context": encoded, "expect": expect}, ensure_ascii=False) + "\n")


def pytest_configure(config):
    _jp.JinjaPromptTemplateProvider.render = _render


def pytest_unconfigure(config):
    _OUT.write(json.dumps({"stats": _STATS}) + "\n")
    _OUT.close()
'''


def record(pinned: Path, workdir: Path) -> tuple[list[dict], dict]:
    plugin_dir = workdir / "plugin"
    plugin_dir.mkdir()
    (plugin_dir / "prompts_golden_recorder.py").write_text(PLUGIN, encoding="utf-8")
    out = workdir / "record.jsonl"
    env = dict(os.environ)
    env[RECORD_ENV] = str(out)
    env["PROMPTS_GOLDEN_HERE"] = str(HERE)
    env["PYTHONPATH"] = os.pathsep.join([str(plugin_dir), env.get("PYTHONPATH", "")])
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    cmd = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "-p", "prompts_golden_recorder",
           "-x", "--no-header", "-o", "addopts=", "tests"]
    proc = subprocess.run(cmd, cwd=pinned, env=env, capture_output=True, text=True)
    tail = proc.stdout.strip().splitlines()[-1:] if proc.stdout else []
    if proc.returncode != 0:
        sys.stderr.write(proc.stdout[-4000:] + proc.stderr[-4000:])
        raise SystemExit(f"the pin's suite failed under the recorder (exit {proc.returncode})")
    cases, stats = [], {}
    for line in out.read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        if "stats" in row:
            stats = row["stats"]
        else:
            cases.append(row)
    stats["suite"] = tail[0] if tail else ""
    return cases, stats


# --------------------------------------------------------------------------
# Synthetic cases
# --------------------------------------------------------------------------

ENV_FULL = {
    "file_read": True, "file_write": True, "shell_profile": "default", "network_allowed": True,
    "package_install": True, "server_hosting": True, "long_running_processes": True,
}
ENV_NONE = {
    "file_read": False, "file_write": False, "shell_profile": "disabled", "network_allowed": False,
    "package_install": False, "server_hosting": False, "long_running_processes": False,
}
LEADER_BASE = {
    "current_date": FIXED_DATE, "persona_md": None, "agent_descriptions": None,
    "environment_capabilities": None, "capabilities": None, "finalization_contract_block": None,
}


def bundled_cases():
    """The bundled templates over the edges of their own contexts."""
    out = []

    def add(name, ctx):
        out.append((name, ctx))

    for visible in (None, True, False):
        for persona in (None, "", "# Persona\nYou are «X» & <y>.\n\n- item 'q' \"dq\""):
            for agents in (None, {}, {"coder": "Writes code", "ревьюер": "Проверяет код", "x": ""}):
                ctx = dict(LEADER_BASE, persona_md=persona, agent_descriptions=agents)
                if visible is not None:
                    ctx["workspace_visible_to_user"] = visible
                add("leader_system", ctx)
    for caps in (None, {}, {"delegation": True, "delegation_max": 3, "planning": True},
                 {"delegation": True, "delegation_max": 0, "planning": False},
                 {"delegation": False, "delegation_max": 5, "planning": True},
                 {"delegation": True, "delegation_max": 2.5, "planning": 1},
                 {"delegation": True, "delegation_max": None, "planning": None}):
        add("leader_system", dict(LEADER_BASE, capabilities=caps))
    for env in (None, {}, ENV_FULL, ENV_NONE, dict(ENV_FULL, shell_profile="restricted"),
                dict(ENV_NONE, file_read=True, shell_profile="weird")):
        add("leader_system", dict(LEADER_BASE, environment_capabilities=env))
        add("environment_manifest", {"environment_capabilities": env if env else ENV_NONE})
    mcp = [
        {"name": "GitHub", "description": "Issues & PRs", "tool_names": ["gh_a", "gh_b"]},
        {"name": "Empty", "description": "", "tool_names": []},
        {"name": "OnlyName"},
        {"description": None, "tool_names": ("t1", "t2")},
        {"name": 7, "description": 1.5, "tool_names": [1, None, True, 2.0]},
    ]
    for sets in (None, [], mcp):
        add("leader_system", dict(LEADER_BASE, mcp_sets=sets))
    for extra in ({"project_knowledge_available": True}, {"project_knowledge_available": False},
                  {"user_memory_block": "<memory>\nfact one\n</memory>"}, {"user_memory_block": ""},
                  {"finalization_contract_block": "<finalization_contract>\n{\"a\": 1}\n</finalization_contract>"},
                  {"finalization_contract_directive_enabled": False},
                  {"finalization_contract_directive_enabled": True}):
        add("leader_system", dict(LEADER_BASE, **extra))
    full = dict(LEADER_BASE, persona_md="P", agent_descriptions={"a": "b"}, environment_capabilities=ENV_FULL,
                capabilities={"delegation": True, "delegation_max": 4, "planning": True}, mcp_sets=mcp[:1],
                project_knowledge_available=True, user_memory_block="M", finalization_contract_block="F",
                workspace_visible_to_user=False)
    add("leader_system", full)
    for agents in (None, {}, {"solver": "Solves", "b": "c"}):
        add("planner", {"agent_descriptions": agents})
    sub_base = {"base_system_prompt": "Base.", "current_date": FIXED_DATE, "agent_id": "w-1", "task_description": None,
                "output_format": None, "environment_capabilities": None, "extra_context": None,
                "forwarded_source_refs": None}
    for over in ({}, {"task_description": "Do it", "output_format": "JSON"}, {"environment_capabilities": ENV_FULL},
                 {"forwarded_source_refs": ("r1",)}, {"forwarded_source_refs": ["a", "b", "c"]},
                 {"forwarded_source_refs": ()}, {"extra_context": "ctx\nline2"},
                 {"base_system_prompt": "", "agent_id": 42}):
        add("subagent_contract", dict(sub_base, **over))
    add("finalization", {})
    add("finalize_prose_gate_repair", {})
    add("terminal_tool_nudge_write_first", {})
    add("tool_result_interrupted", {})
    add("tool_result_pairing_repair", {})
    for tool in ("Finalize", "", "Ответ"):
        add("terminal_tool_nudge", {"terminal_tool": tool})
    for ctx in ({"tool_name": "Write", "partial_length": 4096, "chunk_bytes": 1024, "chunk_bytes_lines": 20,
                 "chunk_count_estimate": 10},
                {"tool_name": "Edit", "partial_length": 0, "chunk_bytes": 1.5, "chunk_bytes_lines": None,
                 "chunk_count_estimate": 1e16}):
        add("tool_call_truncation_recovery_en", ctx)
        add("tool_call_truncation_recovery_ru", ctx)
    add("tool_call_truncation_resume", {"tool_name": "Write"})
    for tcid in ("toolu_7", "call 'x'", 12):
        add("result_eviction", {"tool_call_id": tcid})
    for kept, dropped, fresh in ((10, 20, 3), (0, 0, 0), (1.5, -1, True)):
        add("result_stale_trim", {"kept_chars": kept, "dropped_chars": dropped, "fresh_count": fresh})
    for count, keep in ((1, 1), (2, 3), (0, 0), (1.0, 2)):
        add("tool_image_elided", {"count": count, "keep": keep})
    for content in ("plain", "", "line1\nline2\n", "<untrusted-tool-output id=\"x\">\n{{ not a tag }}"):
        add("untrusted_tool_output", {"tool_name": "Read", "fence_id": "f00d", "content": content})
    for words in (100, 0, 12.5, "many"):
        add("compaction_turn_summary", {"budget_words": words})
        add("compaction_fold_summary", {"budget_words": words, "item_count": 3, "operator_count": 0})
    # Errors of the bundled templates: what is missing, and where.
    add("leader_system", {})
    add("leader_system", {"current_date": FIXED_DATE})
    add("leader_system", dict(LEADER_BASE, environment_capabilities={"file_read": True}))
    add("leader_system", dict(LEADER_BASE, capabilities={"planning": True}))
    add("leader_system", dict(LEADER_BASE, mcp_sets=[None]))
    add("subagent_contract", {"current_date": FIXED_DATE})
    add("environment_manifest", {})
    add("result_eviction", {})
    add("tool_image_elided", {"count": 2})
    add("planner", {})
    return out


VALUES = {
    "none": None, "t": True, "f": False, "i": 42, "neg": -7, "big": 2**62, "huge": 2**70, "zero": 0,
    "fl": 1.0, "fl2": 0.1 + 0.2, "fl3": 1e16, "fl4": 1e-5, "fl5": -0.0, "fl6": 123456789.125, "fl7": 1.5e300,
    "nan": float("nan"), "inf": float("inf"), "s": "hello world", "q": "it's \"quoted\"", "uni": "Привет\tмир\n",
    "empty": "", "lst": [1, "a", None, True, 2.5], "tup": ("x", 1), "one": ("solo",), "nested": {"a": [1, {"b": (2,)}]},
    "d": {"z": 1, "a": 2, "m": 3}, "ik": {1: "one", 2: "two"}, "words": ["banana", "Apple", "cherry", "apple"],
    "nums": [3, 1, 2, 3], "people": [{"name": "Ann", "age": 30, "ok": True}, {"name": "bob", "age": 25, "ok": False},
                                     {"name": "Cy", "age": 30, "ok": True}],
    "text": "  Line one\nline two\n\nline four  ", "ctl": "\x00\x07\x7f\xa0\u200b\U0001F600",
}

SYNTHETIC = [
    # Whitespace control.
    ("ws_trim_blocks", "{% if t %}\nyes\n{% endif %}\nafter"),
    ("ws_lstrip", "  {% if t %}\n    in\n  {% endif %}\nend"),
    ("ws_minus", "a  {%- if t -%}  b  {%- endif -%}  c"),
    ("ws_plus", "  {%+ if t %}x{% endif %}\n"),
    ("ws_var_minus", "a \n {{- s -}} \n b"),
    ("ws_comment", "a\n  {# comment #}\nb\n{#- c -#}\n  c"),
    ("ws_trailing_one", "text\n"),
    ("ws_trailing_two", "text\n\n"),
    ("ws_crlf", "a\r\nb{% if t %}\r\n c\r\n{% endif %}\r\n"),
    ("ws_cr", "a\rb\r"),
    ("ws_raw", "{% raw %}\n  {{ not }} {% this %}\n{% endraw %}\nx"),
    ("ws_for", "{% for x in nums %}\n  - {{ x }}\n{% endfor %}\ndone"),
    ("ws_for_minus", "{%- for x in nums -%}\n{{ x }},\n{%- endfor %}"),
    ("ws_nested", "<\n{% for x in nums %}\n  {% if x > 1 %}\n    [{{ x }}]\n  {% endif %}\n{% endfor %}\n>"),
    ("ws_set_block", "{% set v %}\n  inner {{ i }}\n{% endset %}\n[{{ v }}]"),
    ("ws_macro", "{% macro m(a) %}\n  <{{ a }}>\n{% endmacro %}\n{{ m(1) }}|{{ m('b') }}"),
    ("ws_tabs", "\t{% if t %}\n\tx\n\t{% endif %}\n"),
    # Values as Python prints them.
    ("val_scalars", "{{ none }}|{{ t }}|{{ f }}|{{ i }}|{{ neg }}|{{ big }}|{{ huge }}|{{ zero }}"),
    ("val_floats", "{{ fl }}|{{ fl2 }}|{{ fl3 }}|{{ fl4 }}|{{ fl5 }}|{{ fl6 }}|{{ fl7 }}|{{ nan }}|{{ inf }}"),
    ("val_strings", "{{ s }}|{{ q }}|{{ uni }}|{{ empty }}|{{ ctl }}"),
    ("val_containers", "{{ lst }}|{{ tup }}|{{ one }}|{{ nested }}|{{ d }}|{{ ik }}"),
    ("val_repr_strings", "{{ [q, uni, ctl, empty] }}"),
    ("val_literals", "{{ [1, 'a', none, true, 1.5] }}|{{ (1,) }}|{{ () }}|{{ 'x' }}|{{ 7 // 2 }}|{{ 7 / 2 }}|{{ 2 ** 10 }}|{{ 7 % 3 }}"),
    ("val_float_math", "{{ 0.1 + 0.2 }}|{{ 10 / 4 }}|{{ 1 / 3 }}|{{ 2 * 1.5 }}|{{ 1e3 }}|{{ 3 - 1.0 }}"),
    ("val_concat", "{{ s ~ '!' }}|{{ 'n' ~ i }}|{{ 'b' ~ t }}|{{ 'x' ~ none }}"),
    ("val_concat_float", "{{ 'f' ~ fl }}|{{ 'g' ~ fl3 }}"),
    ("val_dict_literal", "{{ {'b': 1, 'a': 2} }}"),
    ("val_compare", "{{ 1 == 1.0 }}|{{ t == 1 }}|{{ 'a' < 'b' }}|{{ [1] == [1] }}|{{ none == none }}|{{ 'a' in s }}|{{ 'z' not in s }}|{{ 2 in nums }}"),
    ("val_slice", "{{ s[1:4] }}|{{ s[-3:] }}|{{ lst[1] }}|{{ lst[-1] }}|{{ nums[::-1] }}|{{ s[::2] }}"),
    ("val_attr_item", "{{ d.z }}|{{ d['a'] }}|{{ nested.a[1].b }}|{{ people[0].name }}|{{ ik[1] }}"),
    ("val_mult", "{{ 'ab' * 3 }}|{{ [1] * 2 }}|{{ lst + [9] }}|{{ -i }}|{{ not t }}"),
    # Filters.
    ("f_join", "{{ lst|join(', ') }}|{{ nums|join }}|{{ s|join('-') }}|{{ d|join(',') }}|{{ people|join(';', attribute='name') }}|{{ tup|join(d=' + ') }}"),
    ("f_default", "{{ missing|default('dflt') }}|{{ none|default('x') }}|{{ empty|default('e', true) }}|{{ missing|d }}|{{ zero|default(5, boolean=true) }}"),
    ("f_case", "{{ s|upper }}|{{ 'ÄßX'|lower }}|{{ 'straße'|upper }}|{{ s|title }}|{{ \"o'neil mc-d (x)\"|title }}|{{ 'hELLO wORLD'|capitalize }}|{{ i|upper }}"),
    ("f_trim", "[{{ text|trim }}]|[{{ '..x..'|trim('.') }}]|[{{ '\\x1cx\\x1f'|trim }}]"),
    ("f_length", "{{ s|length }}|{{ lst|length }}|{{ d|count }}|{{ uni|length }}|{{ ctl|length }}"),
    ("f_first_last", "{{ nums|first }}|{{ nums|last }}|{{ s|first }}|{{ words|min }}|{{ words|max }}|{{ nums|sum }}|{{ nums|max }}"),
    ("f_sort", "{{ words|sort }}|{{ words|sort(reverse=true) }}|{{ words|sort(case_sensitive=true) }}|{{ people|sort(attribute='age') }}"),
    ("f_unique", "{{ words|unique|list }}|{{ nums|unique|list }}|{{ words|unique(case_sensitive=true)|list }}"),
    ("f_reverse_list", "{{ nums|reverse|list }}|{{ s|reverse }}|{{ s|list }}|{{ d|list }}"),
    ("f_round", "{{ 2.5|round }}|{{ 3.5|round }}|{{ 2.675|round(2) }}|{{ 3|round }}|{{ 1.55|round(1, 'floor') }}|{{ 1.51|round(1, 'ceil') }}|{{ -0.5|round }}"),
    ("f_int_float", "{{ '42'|int }}|{{ '3.7'|int }}|{{ 'x'|int }}|{{ 'x'|int(9) }}|{{ 3.9|int }}|{{ '0x1A'|int(0, 16) }}|{{ '2'|float }}|{{ 'nan'|float }}|{{ 'q'|float }}|{{ t|int }}|{{ i|float }}"),
    ("f_abs", "{{ neg|abs }}|{{ -1.5|abs }}"),
    ("f_replace", "{{ s|replace('o', '0') }}|{{ s|replace('l', 'L', 2) }}|{{ 'ab'|replace('', '-') }}"),
    ("f_center", "[{{ 'ab'|center(7) }}]|[{{ 'abc'|center(6) }}]|[{{ 'x'|center }}]|[{{ 'long'|center(2) }}]"),
    ("f_indent", "{{ text|indent }}|{{ 'a\\nb\\n\\nc'|indent(2, true) }}|{{ 'a\\n\\nb'|indent('> ', blank=true) }}|{{ 'one'|indent(first=true) }}"),
    ("f_truncate", "{{ 'The quick brown fox jumps over'|truncate(15) }}|{{ 'The quick brown fox jumps'|truncate(9, true) }}|{{ 'short'|truncate(10) }}|{{ 'abcdefghijkl'|truncate(5, end='~', leeway=0) }}"),
    ("f_wordcount", "{{ s|wordcount }}|{{ 'a-b c_d, e'|wordcount }}|{{ ''|wordcount }}"),
    ("f_escape", "{{ '<a href=\"x\">&\\'</a>'|e }}|{{ '<b>'|escape }}|{{ i|e }}|{{ '<i>'|safe }}|{{ '<x>'|forceescape }}"),
    ("f_tojson", "{{ d|tojson }}|{{ lst|tojson }}|{{ '<&>\\'é'|tojson }}|{{ nested|tojson }}|{{ none|tojson }}|{{ fl|tojson }}|{{ tup|tojson }}"),
    ("f_tojson_indent", "{{ nested|tojson(indent=2) }}"),
    ("f_format", "{{ '%s-%s'|format(1, 'b') }}|{{ '%d items'|format(3) }}|{{ '%.2f'|format(3.14159) }}|{{ '%5s|%-5s|'|format('a', 'b') }}|{{ '%r'|format(s) }}|{{ '%03d'|format(7) }}|{{ '100%%'|format() }}"),
    ("f_string", "{{ none|string }}|{{ lst|string }}|{{ t|string ~ '!' }}|{{ fl3|string }}"),
    ("f_dictsort", "{{ d|dictsort }}|{{ d|dictsort(reverse=true) }}|{{ d|dictsort(by='value') }}"),
    ("f_items", "{% for k, v in d|items %}{{ k }}={{ v }};{% endfor %}"),
    ("f_map_select", "{{ people|map(attribute='name')|join(',') }}|{{ nums|select('odd')|list }}|{{ nums|reject('odd')|list }}|{{ people|selectattr('ok')|map(attribute='name')|list }}|{{ people|rejectattr('age', 'eq', 30)|map(attribute='name')|list }}|{{ words|map('upper')|list }}"),
    ("f_batch_slice", "{{ nums|batch(3)|list }}|{{ nums|batch(3, 'x')|list }}|{{ nums|slice(2)|list }}"),
    ("f_groupby", "{% for g in people|groupby('age') %}{{ g.grouper }}:{{ g.list|map(attribute='name')|join('/') }};{% endfor %}"),
    ("f_attr", "{{ people[0]|attr('name') }}|{{ d|attr('z') }}"),
    ("f_pprint", "{{ d|pprint }}|{{ lst|pprint }}"),
    ("f_sum_attr", "{{ people|sum(attribute='age') }}|{{ [1.5, 2]|sum }}|{{ nums|sum(start=10) }}"),
    ("f_filter_block", "{% filter upper %}hello {{ s }}{% endfilter %}"),
    ("f_striptags", "{{ '<p>a  <b>b</b></p>'|striptags }}"),
    ("f_urlencode", "{{ 'a b&c'|urlencode }}"),
    ("f_wordwrap", "{{ 'aaa bbb ccc ddd'|wordwrap(7) }}"),
    ("f_filesizeformat", "{{ 1000000|filesizeformat }}"),
    ("f_xmlattr", "<a{{ {'href': 'x'}|xmlattr }}>"),
    ("f_striptags_entities", "{{ '<!-- c <b> -->x<i>y</i>  &amp; &lt;b&gt; &copy &notit; &#65;&#x42;&#128;&#0;&#xD800; &NotEqualTilde; &zz;'|striptags }}"),
    ("f_wordwrap_more", "{{ text|wordwrap(5) }}|{{ 'a-very-long-hyphenated-word and em--dash x'|wordwrap(8) }}|{{ 'abcdefghij'|wordwrap(3, false) }}|{{ 'one two three'|wordwrap(4, wrapstring='/') }}|{{ 'x-y-z abc'|wordwrap(3, break_on_hyphens=false) }}"),
    ("f_attr_missing_map", "{{ people|map(attribute='zzz')|join(',') }}"),
    ("f_attr_missing_map_default", "{{ people|map(attribute='zzz', default='D')|join(',') }}|{{ people|map(attribute='name')|join(',') }}|{{ [[1, 2], [3, 4]]|map(attribute=1)|join(',') }}"),
    ("f_attr_missing_sort", "{{ words|sort(attribute='zzz')|join(',') }}"),
    ("f_attr_missing_sort_one", "{{ ['b']|sort(attribute='zzz')|join(',') }}"),
    ("f_attr_missing_sum", "{{ nums|sum(attribute='zzz') }}"),
    ("f_attr_missing_unique", "{{ words|unique(attribute='zzz')|list }}"),
    ("f_attr_missing_min", "{{ words|min(attribute='zzz') }}"),
    ("f_attr_missing_groupby", "{% for g in words|groupby('zzz') %}{{ g.grouper }}{% endfor %}"),
    ("f_attr_missing_groupby_default", "{% for g in words|groupby('zzz', default='Q') %}{{ g.grouper }}{{ g.list|length }}{% endfor %}"),
    ("f_attr_missing_selectattr", "{{ people|selectattr('zzz', 'defined')|list|length }}|{{ people|rejectattr('zzz', 'undefined')|list|length }}"),
    ("f_attr_missing_selectattr_truth", "{{ people|selectattr('zzz')|list|length }}"),
    ("f_attr_missing_join", "{{ people|join(',', attribute='zzz') }}"),
    ("f_attr_missing_dotted", "{{ people|map(attribute='name.zzz')|join(',') }}"),
    ("f_attr_dotted", "{{ [{'a': {'b': 2}}, {'a': {'b': 1}}]|sort(attribute='a.b')|map(attribute='a.b')|join(',') }}|{{ people|max(attribute='age')|attr('name') }}|{{ people|sum(attribute='age') }}"),
    # Tests.
    ("t_basic", "{{ missing is defined }}|{{ s is defined }}|{{ missing is undefined }}|{{ none is none }}|{{ i is number }}|{{ s is string }}|{{ d is mapping }}|{{ lst is sequence }}|{{ s is iterable }}|{{ i is odd }}|{{ i is even }}|{{ i is divisibleby 6 }}"),
    ("t_compare", "{{ i is eq 42 }}|{{ i is gt 1 }}|{{ i is lt 1 }}|{{ 'a' is in s }}|{{ s is lower }}|{{ 'AB' is upper }}|{{ t is boolean }}|{{ fl is float }}|{{ i is integer }}|{{ t is true }}|{{ f is false }}|{{ none is sameas none }}"),
    ("t_callable", "{{ s.upper is callable }}|{{ s is callable }}"),
    # Python methods.
    ("m_dict", "{{ d.get('z') }}|{{ d.get('q') }}|{{ d.get('q', 'dflt') }}|{{ d.keys()|list }}|{{ d.values()|list }}|{% for k, v in d.items() %}{{ k }}{{ v }}{% endfor %}"),
    ("m_str", "{{ s.upper() }}|{{ '  x '.strip() }}|{{ s.split() }}|{{ 'a,b,,c'.split(',') }}|{{ 'a b c'.split(' ', 1) }}|{{ s.startswith('he') }}|{{ s.endswith(('x', 'ld')) }}|{{ s.replace('l', '_') }}|{{ ', '.join(words) }}|{{ s.title() }}|{{ s.capitalize() }}|{{ s.count('o') }}|{{ s.find('w') }}|{{ s.find('z') }}"),
    ("m_str_more", "{{ 'abc'.isalpha() }}|{{ '123'.isdigit() }}|{{ 'x'.center(5, '*') }}|{{ '7'.zfill(3) }}|{{ 'a\\nb'.splitlines() }}|{{ 'Ab'.lower() }}|{{ 'xxa'.lstrip('x') }}|{{ 'axx'.rstrip('x') }}"),
    ("m_list", "{{ nums.count(3) }}|{{ nums.index(2) }}"),
    ("m_str_format", "{{ '{} and {}'.format('a', 'b') }}"),
    # Control flow.
    ("c_loop", "{% for x in words %}{{ loop.index }}/{{ loop.length }}{{ '*' if loop.first }}{{ '$' if loop.last }}:{{ x }} {% endfor %}"),
    ("c_loop_more", "{% for x in nums %}{{ loop.index0 }}{{ loop.revindex }}{{ loop.revindex0 }}{{ loop.cycle('a', 'b') }} {% endfor %}"),
    ("c_loop_prev_next", "{% for x in nums %}[{{ loop.previtem|default('-') }}<{{ x }}>{{ loop.nextitem|default('-') }}]{% endfor %}"),
    ("c_loop_else", "{% for x in [] %}x{% else %}empty{% endfor %}"),
    ("c_loop_filter", "{% for x in nums if x > 1 %}{{ x }}{% endfor %}"),
    ("c_loop_dict", "{% for k in d %}{{ k }}{% endfor %}|{% for k in ik %}{{ k }}{% endfor %}"),
    ("c_loop_unpack", "{% for a, b in [(1, 2), (3, 4)] %}{{ a + b }}{% endfor %}"),
    ("c_loop_recursive", "{% for item in [{'n': 1, 'c': [{'n': 2, 'c': []}]}] recursive %}{{ item.n }}{{ loop(item.c) }}{% endfor %}"),
    ("c_if_chain", "{% if i < 10 %}a{% elif i < 50 %}b{% else %}c{% endif %}"),
    ("c_set", "{% set x = i * 2 %}{% set a, b = 1, 2 %}{{ x }}{{ a }}{{ b }}"),
    ("c_namespace", "{% set ns = namespace(total=0) %}{% for x in nums %}{% set ns.total = ns.total + x %}{% endfor %}{{ ns.total }}"),
    ("c_scope", "{% set x = 1 %}{% for i in nums %}{% set x = i %}{% endfor %}{{ x }}"),
    ("c_with", "{% with y = 5 %}{{ y }}{% endwith %}"),
    ("c_macro_defaults", "{% macro m(a, b='B', c=none) %}{{ a }}{{ b }}{{ c }}{% endmacro %}{{ m(1) }}|{{ m(1, c=3) }}"),
    ("c_macro_varargs", "{% macro m() %}{{ varargs }}{{ kwargs }}{% endmacro %}{{ m(1, 2, x=3) }}"),
    ("c_call_block", "{% macro wrap() %}<{{ caller() }}>{% endmacro %}{% call wrap() %}inside {{ s }}{% endcall %}"),
    ("c_range", "{{ range(3)|list }}|{{ range(1, 10, 3)|list }}|{{ range(5, 0, -2)|list }}"),
    ("c_dict_global", "{{ dict(a=1, b=2) }}"),
    ("c_inline_if", "[{{ 'yes' if t else 'no' }}][{{ 'yes' if f }}]"),
    ("c_whitespace_in_tags", "{{s}}{{  i  }}{%if t%}y{%endif%}"),
    ("c_do_ext", "{% do lst.append(1) %}"),
    ("c_loop_controls", "{% for x in nums %}{% if x == 2 %}{% break %}{% endif %}{{ x }}{% endfor %}"),
    # Errors.
    ("e_missing", "{{ missing }}"),
    ("e_missing_attr", "{{ d.nope }}"),
    ("e_missing_key", "{{ d['nope'] }}"),
    ("e_none_attr", "{{ none.x }}"),
    ("e_list_index", "{{ lst[10] }}"),
    ("e_in_if", "{% if missing %}x{% endif %}"),
    ("e_compare", "{% if d.nope == 1 %}x{% endif %}"),
    ("e_iter", "{% for x in missing %}{% endfor %}"),
    ("e_macro_param", "{% macro m(a) %}{{ a }}{% endmacro %}{{ m() }}"),
    ("e_unsafe_class", "{{ ''.__class__ }}"),
    ("e_unsafe_chain", "{{ ''.__class__.__mro__[1].__subclasses__() }}"),
    ("e_unsafe_len", "{{ s.__len__ }}"),
    ("e_underscore_missing", "{{ i._y }}"),
    ("e_unsafe_defined", "{{ s.__class__ is defined }}"),
    ("e_unknown_filter", "{{ s|nofilter }}"),
    ("e_unknown_test", "{{ s is notest }}"),
    ("e_unknown_filter_dead", "{% if false %}{{ s|nofilter }}{% endif %}ok"),
    ("e_syntax", "{% if x %}"),
    ("e_syntax_expr", "{{ 1 + }}"),
    ("e_syntax_for", "{% for x in nums %}{{ x }}"),
    ("e_syntax_macro", "{% macro m() %}x"),
    ("e_syntax_nested", "{% for x in nums %}{% if x %}y{% endif %}"),
    ("e_div_float", "{{ 1.5 / 0 }}|"),
    ("e_mod_zero", "{{ 5 % 0 }}"),
    ("e_floordiv_zero", "{{ 5 // 0 }}"),
    ("e_loop_var_attr", "{% for t in [none] %}{{ t.x }}{% endfor %}"),
    ("e_loop_var_method", "{% for t in [none] %}{{ t.get('x') }}{% endfor %}"),
    ("e_missing_method", "{{ missing.get(1) }}"),
    ("e_nested_missing", "{{ d.a.b }}"),
    ("e_missing_filter_arg", "{{ missing|upper }}"),
    ("e_str_dunder_chain", "{{ s.__class__.__name__ }}"),
    ("e_unknown_func", "{{ foo() }}"),
    ("e_unknown_method", "{{ s.foo() }}"),
    ("e_type_add", "{{ 1 + 'a' }}"),
    ("e_unpack", "{% for a, b in [1] %}{% endfor %}"),
    ("e_range_big", "{{ range(200000)|length }}"),
    ("e_div_zero", "{{ 1 / 0 }}"),
    ("e_join_missing", "{{ missing|join(',') }}"),
    ("e_print_missing_in_macro_arg", "{% macro m(x) %}{{ x }}{% endmacro %}{{ m(missing) }}"),
    # Answers that differ between the interpreters (the golden files of the
    # matrix carry their own): ZeroDivisionError, str methods' argument
    # errors, list.index, and the Unicode database of str.
    ("v_mod_float_zero", "{{ 5 % 0.0 }}"),
    ("v_floordiv_float_zero", "{{ 1.5 // 0 }}"),
    ("v_bool_floordiv_zero", "{{ true // 0 }}"),
    ("v_zero_negative_power", "{{ 0 ** -1 }}"),
    ("v_count_no_arg", "{{ s.count() }}"),
    ("v_find_none", "{{ s.find(none) }}"),
    ("v_index_int", "{{ s.index(1) }}"),
    ("v_count_bad_bound", "{{ s.count(1, 'x') }}"),
    ("v_replace_one_arg", "{{ s.replace('x') }}"),
    ("v_replace_int", "{{ s.replace(1, 'x') }}"),
    ("v_startswith_no_arg", "{{ s.startswith() }}"),
    ("v_list_index_missing", "{{ nums.index(9) }}"),
    ("v_tuple_index_missing", "{{ tup.index(9) }}"),
    ("v_unicode_case", "{% set x = 'Ᲊᲊ 𐵐𐵰 𐵁 𮯰 ꟋꟜ 𞗐 ǅx ß ΑΣ ΑΣ. ἈΣ̓ Σ ﬁ İ' %}{{ x|upper }}|{{ x|lower }}|{{ x.upper() }}|{{ x.lower() }}|"
                       "{{ x.casefold() }}|{{ x.title() }}|{{ x|title }}|{{ x|capitalize }}|{{ x.capitalize() }}"),
    ("v_unicode_classes", "{% set x = 'Ᲊᲊ 𐵐𐵰 𐵁 𮯰 ꟋꟜ 𞗐 ǅx ß ΑΣ ΑΣ. ἈΣ̓ Σ ﬁ İ' %}{% for w in x.split() %}{{ w.isalpha() }}{{ w.isalnum() }}"
                          "{{ w.isnumeric() }}{{ w.isdigit() }}{{ w.isdecimal() }}{{ w.isupper() }}"
                          "{{ w.islower() }}{{ w.isspace() }},{% endfor %}|{{ x|wordcount }}|{{ [x] }}|"
                          "{{ x.split() }}|{{ x|wordwrap(3) }}"),
]

INCLUDES = [
    ("i_macros", {"macros.j2": "{% macro hello(n) %}HELLO {{ n }}{% endmacro %}",
                  "main.j2": "{% from \"macros.j2\" import hello %}\n{{ hello(s) }}"}),
    ("i_import_as", {"macros.j2": "{% macro hi() %}hi{% endmacro %}",
                     "main.j2": "{% import 'macros.j2' as m %}{{ m.hi() }}"}),
    ("i_include_context", {"environment_manifest.j2": "[{{ s }}|{{ i }}]\n",
                           "main.j2": "a\n{% include 'environment_manifest.j2' %}\nb"}),
    ("i_disallowed", {"secret.j2": "LEAKED", "main.j2": "{% include \"secret.j2\" %}"}),
    ("i_missing_allowed", {"main.j2": "{% include 'macros.j2' %}"}),
    ("i_bad_included", {"macros.j2": "{% if %}", "main.j2": "{% include 'macros.j2' %}"}),
    ("i_extends", {"macros.j2": "<{% block b %}base{% endblock %}>",
                   "main.j2": "{% extends 'macros.j2' %}{% block b %}child {{ super() }}{% endblock %}"}),
    ("i_include_ignore", {"main.j2": "{% include 'secret.j2' ignore missing %}x"}),
    ("i_dotdot", {"main.j2": "{% include '../macros.j2' %}"}),
    ("i_missing_entry", {}),
    ("i_html_name", {"main.html": "<{{ '<&>' }}>"}),
    ("i_import_without_context", {"macros.j2": "{% macro hello() %}[{{ s|default('N') }}]{% endmacro %}{% set top = i|default(0) %}",
                                  "main.j2": "{% from 'macros.j2' import hello %}{{ hello() }}|{% import 'macros.j2' as m %}{{ m.top }}"
                                             "|{% from 'macros.j2' import hello as h2 with context %}{{ h2() }}"
                                             "|{% import 'macros.j2' as m2 with context %}{{ m2.top }}"}),
    ("i_import_without_context_undefined", {"macros.j2": "{% macro hello() %}[{{ s }}]{% endmacro %}",
                                            "main.j2": "{% from 'macros.j2' import hello %}{{ hello() }}"}),
]


def synthetic_cases():
    out = []
    for cid, body in SYNTHETIC:
        out.append({"id": cid, "files": {"main.j2": body}, "registry": {"main": "main.j2"}, "include_allowlist": None,
                    "name": "main", "context": dict(VALUES)})
    for cid, files in INCLUDES:
        registry = {"main": "main.html" if cid == "i_html_name" else "main.j2"}
        out.append({"id": cid, "files": files, "registry": registry, "include_allowlist": None, "name": "main",
                    "context": {"s": "S", "i": 3}})
    out.append({"id": "i_unknown_name", "files": {"main.j2": "x"}, "registry": {"main": "main.j2", "b": "b.j2"},
                "include_allowlist": None, "name": "nope", "context": {}})
    out.append({"id": "i_custom_allowlist", "files": {"main.j2": "{% include 'other.j2' %}", "other.j2": "O{{ i }}"},
                "registry": {"main": "main.j2"}, "include_allowlist": ["other.j2"], "name": "main", "context": {"i": 1}})
    return out


def render_case(case, workdir: Path):
    """What the pin gives for ``case`` (files written to a fresh directory)."""
    from protocore.prompts import JinjaPromptTemplateProvider

    kwargs = {"inject_current_date": False}
    if case["files"] is not None:
        d = Path(tempfile.mkdtemp(dir=workdir))
        for name, body in case["files"].items():
            path = d / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(body.encode("utf-8"))
        kwargs["template_dir"] = d
    if case["registry"] is not None:
        kwargs["registry"] = case["registry"]
    if case["include_allowlist"] is not None:
        kwargs["include_allowlist"] = frozenset(case["include_allowlist"])
    provider = JinjaPromptTemplateProvider(**kwargs)
    ctx = case["context"]
    result = outcome(lambda: provider.render(case["name"], ctx))
    if "message" in result and "template_dir" in kwargs:
        result["message"] = result["message"].replace(str(kwargs["template_dir"]), TEMPLATE_DIR)
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--pinned", type=Path, required=True, help="checkout of the pin (its tests/ are recorded)")
    parser.add_argument("--out", type=Path, default=OUT)
    parser.add_argument("--synthetic", action="store_true",
                        help="the synthetic corpus only (the pin's suite is not recorded)")
    args = parser.parse_args()
    import jinja2

    import protocore

    print(f"protocore {protocore.__file__} jinja2 {jinja2.__version__} python {sys.version.split()[0]}")
    rows = []
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        recorded, stats = ([], {}) if args.synthetic else record(args.pinned.resolve(), work)
        seen = set()
        for row in recorded:
            key = hashlib.sha256(json.dumps([row["files"], row["registry"], row["include_allowlist"], row["name"],
                                             row["context"]], sort_keys=True).encode()).hexdigest()
            if key in seen:
                continue
            seen.add(key)
            rows.append({"id": f"rec_{key[:12]}", "corpus": "recorded", **row})
        n_recorded = len(rows)
        for idx, (name, ctx) in enumerate(bundled_cases()):
            case = {"id": f"bundled_{idx:03d}_{name}", "corpus": "synthetic", "files": None, "registry": None,
                    "include_allowlist": None, "name": name, "context": ctx}
            case["expect"] = render_case(case, work)
            case["context"] = encode(case["context"])
            rows.append(case)
        for case in synthetic_cases():
            case["corpus"] = "synthetic"
            case["expect"] = render_case(case, work)
            case["context"] = encode(case["context"])
            rows.append(case)
    # A recorded case is checked against what the pin gives on replay too.
    with tempfile.TemporaryDirectory() as tmp:
        replay_diff = 0
        for row in rows[:n_recorded]:
            again = render_case({**row, "context": decode(row["context"])}, Path(tmp))
            if again != row["expect"]:
                replay_diff += 1
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("w", encoding="utf-8") as fh:
        for row in rows:
            fh.write(json.dumps(row, ensure_ascii=False, sort_keys=False) + "\n")
    errors = sum(1 for r in rows if "error" in r["expect"])
    print(f"recorded calls={stats.get('calls')} unique={n_recorded} unencodable={stats.get('unencodable')} "
          f"replay_differs={replay_diff} suite={stats.get('suite')!r}")
    print(f"cases={len(rows)} synthetic={len(rows) - n_recorded} errors={errors} -> {args.out}")
    return 1 if replay_diff else 0


if __name__ == "__main__":
    sys.exit(main())
