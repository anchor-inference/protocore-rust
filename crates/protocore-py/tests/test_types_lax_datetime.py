# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The binding's reader of a ``datetime`` dump (``_rs._read_annotated(text, "datetime")``).

A dump of a ``datetime`` field is read back as Pydantic reads the text: a
naive value stays naive, an offset stays that offset (with pydantic-core's
``TzInfo``), and the wall clock is the one the text states, never moved to
UTC. Text Pydantic refuses is not read: the reader hands back ``None`` and the
dump keeps the text. The expected value is Pydantic's own reading of the same
text (``TypeAdapter(datetime)``, the version the pin declares).
"""
from __future__ import annotations

import datetime

import pydantic
import pydantic_core
import pytest

from protocore import _rs

ADAPTER = pydantic.TypeAdapter(datetime.datetime)

READ = [
    "2024-01-01T00:00:00Z",
    "2024-01-01T00:00:00z",
    "2024-01-01T00:00:00+00:00",
    "2024-01-01T00:00:00-00:00",
    "2024-01-01T00:00:00.5+05:30",
    "2024-01-01 00:00:00-23:59",
    "2024-01-01t00:00:00+23:59",
    "2024-01-01T00:00:00\u221201:00",
    "2024-01-01T00:00:00",
    "2024-01-01T00:00",
    "2024-01-01",
    "2024-01-01T00:00:00.1234567891Z",
    "2024-01-01T00:00:00.999999999",
    "2024-02-29T12:00:00+14:00",
    "0001-01-01T00:00:00+01:00",
    "0001-01-01T00:00:00-01:00",
    "9999-12-31T23:59:59-01:00",
    "9999-12-31T23:59:59.999999Z",
    "1700000000",
]

REFUSED = [
    "2024-01-01T00:00:00+24:00",
    "2024-01-01T00:00:00+05:60",
    "2023-02-29T00:00:00Z",
    "2024-01-01T00:00:00.",
    "2024-01-01T00:00:00ZZ",
    "2024-06-30T23:59:60.25Z",
    "+12345-01-01T00:00:00",
    "x",
]


def _parts(value: datetime.datetime) -> tuple:
    return (
        type(value),
        value.isoformat(),
        value.utcoffset(),
        type(value.tzinfo),
        value.fold,
    )


@pytest.mark.parametrize("text", READ)
def test_a_dump_reads_as_pydantic_reads_its_text(text: str) -> None:
    expected = ADAPTER.validate_python(text)
    got = _rs._read_annotated(text, "datetime")
    assert _parts(got) == _parts(expected)
    if expected.tzinfo is not None:
        assert isinstance(got.tzinfo, pydantic_core.TzInfo)


@pytest.mark.parametrize("text", REFUSED)
def test_text_pydantic_refuses_is_left_as_it_is(text: str) -> None:
    with pytest.raises(pydantic.ValidationError):
        ADAPTER.validate_python(text)
    assert _rs._read_annotated(text, "datetime") is None
