# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An integer past 64 bits in a ``dict[str, Any]`` field is the integer, and a dictionary is a dictionary.

The wheel's documents are JSON values, whose numbers stop at 64 bits, so an
integer past them stands in a document as an object of one key. What the pin
does must not depend on that stand-in:

- a dictionary written like it (by a host, or by a model in the arguments of a
  tool call) stays a dictionary through every dump, snapshot, resume, copy and
  pickle, before the process has met a wide integer and after;
- a wide integer survives ``pickle`` into a process that never met one, and is
  the integer to the crate's own text (the fingerprint of a call, the text of a
  digest), and its text of more than 4300 digits is written and read as the pin
  does (written; refused on reading, as the pin's reader refuses it);
- the fields of a snapshot that the pin keeps a wide integer in are the
  counters of a run (and one list), which a resume refuses loudly (deviation
  13); the history, which holds host data, takes it.

``test_types_big_integer_markers_probe.py``, ``test_types_big_integer_arguments_probe.py``
and ``test_resume_big_integer_fields_probe.py`` ask the pinned checkout, on the
reference interpreter, and the wheel.
"""
from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

from pin_compare import differ, fixture_of

HERE = Path(__file__).parent
markers = fixture_of(HERE / "test_types_big_integer_markers_probe.py", "markers")
arguments = fixture_of(HERE / "test_types_big_integer_arguments_probe.py", "arguments")
fields = fixture_of(HERE / "test_resume_big_integer_fields_probe.py", "fields")

#: where the pin keeps a wide integer planted in a snapshot, outside the history: the counters of a run, and a list
PIN_KEEPS = {
    "circuit_breaker_trip_caps:dict-key", "message_calls_admitted:scalar",
    "identical_tool_counts:dict-key", "last_heartbeat_ms:scalar", "last_observed_prompt_tokens:scalar",
    "longfile_active_file_bytes:scalar", "longfile_active_file_lines:scalar", "longfile_appends_per_path:dict-key",
    "longfile_forced_appends:scalar", "longfile_forced_finalizes:scalar", "longfile_mutation_deltas:list-item",
    "longfile_salvage_seq:scalar", "loop_guard_nudge_count:scalar", "pending_reads_forced_attempts:scalar",
    "pointer_answer_repair_attempts:scalar", "reasoning_length_cut_count:scalar", "request_overhead_tokens_raw:scalar",
    "run_deadline_elapsed_seconds:scalar", "run_started_epoch:scalar", "self_verify_extra_turns_used:scalar",
    "session_grants:list-item", "terminal_call_forced_attempts:scalar", "tool_call_ledger_seq:scalar",
    "tool_precondition_attempts:scalar", "tool_precondition_calls:scalar", "tool_precondition_index:scalar",
    "turn_count:scalar", "turns_since_last_byte_adding_mutation:scalar",
}


def test_every_answer_is_the_pins(markers: tuple[dict, dict]) -> None:
    pin, wheel = markers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_arguments_of_a_call_are_the_pins(arguments: tuple[dict, dict]) -> None:
    pin, wheel = arguments
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_probes_see_what_they_are_about(markers: tuple[dict, dict], arguments: tuple[dict, dict]) -> None:
    pin, _ = markers
    assert pin["shape digits before any integer: dump"]["value"] == {"k": {"$protocore.int": "123456789012345678901"}, "plain": "int:1"}
    assert pin["shape json text after an integer: dump_json text"]["value"].count('{"$protocore.int":"[1,2]"}') == 1
    assert pin["wide: other process"]["value"]["dump"].startswith("{'n': 1180591620717411303424")
    assert pin["huge: dump"]["value"]["huge"].startswith("int:<16601 bits")
    assert pin["huge: read from text past the limit"] == {"raised": "ValidationError"}
    assert arguments[0]["a lookalike"]["value"]["tool saw"] == [{
        "a": {"$protocore.int": "12"}, "b": {"$protocore.int": "x"}, "c": {"$protocore.int": "[1,2]"}}]


def test_a_snapshot_field_takes_what_the_pin_keeps_or_refuses_loudly(fields: tuple[dict, dict]) -> None:
    pin, wheel = fields
    assert {k for k, v in pin.items() if v == "kept" and not k.startswith("history")} == PIN_KEEPS
    for key, kept in pin.items():
        if key.startswith("history"):
            assert wheel[key] == kept, key
        elif key in PIN_KEEPS:
            # A counter past 2**53 is refused (deviation 13); nothing is dropped silently.
            assert wheel[key] in ("kept", "resume raised ValueError"), (key, wheel[key])
        else:
            assert wheel[key] in (kept, "resume raised ValueError", "resume raised ValidationError"), (key, wheel[key])
    assert wheel["history: message metadata"] == "kept" and wheel["history: nested metadata"] == "kept"


def test_a_dictionary_shaped_like_a_stand_in_stays_a_dictionary_in_a_fresh_process() -> None:
    code = (
        "from protocore.contracts.types import Message\n"
        "shape = {'a': {'$protocore.int': '12'}, 'b': {'$protocore.int': 'x'}, 'c': {'$protocore.int': '[1,2]'}}\n"
        "def check():\n"
        "    m = Message(role='user', metadata=dict(shape))\n"
        "    assert m.model_dump()['metadata'] == shape\n"
        "    assert Message.model_validate_json(m.model_dump_json()).metadata == shape\n"
        "    assert '[1,2]' in m.model_dump_json() and '\"$protocore.int\":\"[1,2]\"' in m.model_dump_json()\n"
        "check()\n"
        "Message(role='user', metadata={'n': 2**70})\n"
        "check()\n"
        "print('ok')\n"
    )
    done = subprocess.run([sys.executable, "-P", "-c", code], capture_output=True, text=True)
    assert done.returncode == 0 and done.stdout.strip() == "ok", done.stderr[-2000:]
