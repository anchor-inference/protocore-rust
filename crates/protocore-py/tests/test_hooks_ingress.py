# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The wheel's ``protocore.ingress`` against the pin's.

``AgentEnvelope`` is a model of the types area; until the extension builds
it, the test puts a model with the pin's fields and validator in the facade
module (the binding reads it from there on every call). The parse's steps
and their errors - the decode, the JSON parse, the validation, and what is
not caught - must be the pin's.
"""
from __future__ import annotations

import json
import uuid
from datetime import UTC, datetime
from typing import Any

import pytest
from pydantic import BaseModel, ConfigDict, Field, field_validator

import protocore.contracts.types as facade_types
from protocore.constants import MAX_ENVELOPE_PAYLOAD_CHARS
from protocore.contracts.types import EnvelopeKind
from protocore.ingress import EnvelopeParseError, parse_envelope, serialize_envelope
from protocore.json_utils import OutputParserException


class AgentEnvelope(BaseModel):
    """The pin's model (``protocore/contracts/types.py``)."""

    model_config = ConfigDict(frozen=True)

    id: str = Field(default_factory=lambda: str(uuid.uuid4()))
    kind: EnvelopeKind
    payload: str
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("payload")
    @classmethod
    def _cap_payload(cls, value: str) -> str:
        if len(value) > MAX_ENVELOPE_PAYLOAD_CHARS:
            raise ValueError(f"envelope payload exceeds {MAX_ENVELOPE_PAYLOAD_CHARS} chars")
        return value


@pytest.fixture(autouse=True)
def _model(monkeypatch):
    monkeypatch.setattr(facade_types, "AgentEnvelope", AgentEnvelope)


def test_round_trip_and_the_serialised_form() -> None:
    original = AgentEnvelope(kind=EnvelopeKind.task, payload="Тест \u2028 \x7f",
                             metadata={"n": 1.5, "big": 10**20, "e": 1e16, "list": [None, True]})
    raw = serialize_envelope(original)
    assert raw == json.dumps(original.model_dump(mode="json"), ensure_ascii=False, separators=(",", ":"))
    assert parse_envelope(raw) == original
    assert parse_envelope(raw.encode("utf-8")) == original


def test_every_failure_is_an_envelope_parse_error_chained_from_its_cause() -> None:
    with pytest.raises(EnvelopeParseError, match="^invalid JSON envelope: ") as raised:
        parse_envelope("not json")
    assert isinstance(raised.value.__cause__, OutputParserException)
    with pytest.raises(EnvelopeParseError, match="^envelope schema mismatch: ") as raised:
        parse_envelope('{"foo": "bar"}')
    assert type(raised.value.__cause__).__name__ == "ValidationError"
    with pytest.raises(EnvelopeParseError) as raised:
        parse_envelope(b"\xff\xfe{invalid}")
    assert str(raised.value) == (
        "envelope is not valid UTF-8: 'utf-8' codec can't decode byte 0xff in position 0: invalid start byte")
    assert isinstance(raised.value.__cause__, UnicodeDecodeError)
    oversize = json.dumps({"kind": "task", "payload": "x" * (MAX_ENVELOPE_PAYLOAD_CHARS + 1)})
    with pytest.raises(EnvelopeParseError, match="exceeds"):
        parse_envelope(oversize)


def test_what_the_reference_does_not_catch_is_not_caught() -> None:
    # An integer past the digit limit is a ValueError of the JSON parse,
    # which the reference lets through.
    with pytest.raises(ValueError) as raised:
        parse_envelope('{"kind": "task", "payload": "x", "metadata": {"n": ' + "1" * 5000 + "}}")
    assert not isinstance(raised.value, EnvelopeParseError)
    with pytest.raises(TypeError):
        parse_envelope(12)  # type: ignore[arg-type]
