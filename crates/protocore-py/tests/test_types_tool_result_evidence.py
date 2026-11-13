# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``ToolResult.evidence_records`` is a ``tuple[Any, ...]``.

Pydantic reads whatever sequence the field is given into a tuple, so a
result and what its dump reads back are equal: a JSON document, and a dump
of JSON mode, carry the records as a list. The native model holds the
caller's records as the objects they are; it holds them in a tuple too.
"""
from __future__ import annotations

from protocore.contracts.evidence import EvidenceRecord, RunTreeOrigin
from protocore.contracts.types import ToolResult


def _record(record_id: str = "r1") -> EvidenceRecord:
    return EvidenceRecord(
        record_id=record_id,
        origin=RunTreeOrigin(run_id="run", root_run_id="run", depth=0),
        producer_id="trusted-tool",
        producer_revision="revision-1",
        subject_id=f"subject-{record_id}",
        subject_reference=f"reference-{record_id}",
        digest=f"digest-{record_id}",
    )


def test_a_result_equals_what_its_json_dump_reads_back():
    result = ToolResult(tool_call_id="t1", content="output", is_error=False)
    rebuilt = ToolResult.model_validate_json(result.model_dump_json())
    assert rebuilt == result
    assert rebuilt.evidence_records == () and isinstance(rebuilt.evidence_records, tuple)
    assert hash(rebuilt.evidence_records) == hash(result.evidence_records)


def test_a_result_equals_what_its_dumps_read_back_as_mappings():
    result = ToolResult(tool_call_id="t1", content="output", metadata={"k": 1})
    for mode in ("python", "json"):
        rebuilt = ToolResult.model_validate(result.model_dump(mode=mode))
        assert rebuilt == result, mode
        assert isinstance(rebuilt.evidence_records, tuple), mode


def test_records_given_as_any_sequence_are_held_in_a_tuple():
    first, second = _record("a"), _record("b")
    as_tuple = ToolResult(tool_call_id="t", content="c", evidence_records=(first, second))
    as_list = ToolResult(tool_call_id="t", content="c", evidence_records=[first, second])
    assert isinstance(as_list.evidence_records, tuple)
    # The caller's own records, in the order given.
    assert all(held is given for held, given in zip(as_list.evidence_records, (first, second)))
    assert as_list == as_tuple
    assert ToolResult(tool_call_id="t", content="c", evidence_records=[]).evidence_records == ()


def test_a_field_left_out_and_an_empty_list_are_the_same_result():
    left_out = ToolResult(tool_call_id="t", content="c")
    assert ToolResult(tool_call_id="t", content="c", evidence_records=[]) == left_out
    assert ToolResult.model_validate({"tool_call_id": "t", "content": "c", "evidence_records": []}) == left_out


def test_a_copy_is_not_validated():
    # `model_copy(update=...)` validates nothing: the list stays a list.
    result = ToolResult(tool_call_id="t", content="c")
    assert result.model_copy() == result
    assert result.model_copy(update={"evidence_records": []}).evidence_records == []
