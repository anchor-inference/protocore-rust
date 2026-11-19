# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The binding's lax reader of a ``datetime`` dump (``_rs._read_annotated(text, "datetime")``).

The table was recorded from the reader this one replaced: an RFC 3339 form
with ``T``, ``t`` or a space and ``Z``, ``z`` or ``+HH:MM`` (``-`` or U+2212)
moved to UTC; else, every trailing ``Z`` removed, a strftime-like
``%Y-%m-%d[T ]%H:%M:%S[%.f]`` read as UTC, whitespace allowed before every
number, a signed year of any width. A leap second is second 59; a UTC instant
past either end of Python's range raises what ``datetime`` raises.
"""
from __future__ import annotations

import datetime

import pytest

from protocore import _rs

UTC = datetime.timezone.utc


def at(*fields: int) -> datetime.datetime:
    return datetime.datetime(*fields, tzinfo=UTC)


TABLE = [
    ("2024-01-01T00:00:00Z", at(2024, 1, 1)),
    ("2024-01-01T00:00:00.5+05:30", at(2023, 12, 31, 18, 30, 0, 500000)),
    ("2024-01-01t00:00:00z", at(2024, 1, 1)),
    ("2024-01-01 00:00:00-00:00", at(2024, 1, 1)),
    ("2024-01-01T00:00:00\u221201:00", at(2024, 1, 1, 1)),
    ("0001-01-01T00:00:00-01:00", at(1, 1, 1, 1)),
    ("2024-06-30T23:59:60.25Z", at(2024, 6, 30, 23, 59, 59, 250000)),
    ("2024-01-01T00:00:00.1234567891Z", at(2024, 1, 1, 0, 0, 0, 123456)),
    ("2024-01-01T00:00:00.999999999", at(2024, 1, 1, 0, 0, 0, 999999)),
    ("2024-01-01T00:00:00ZZ", at(2024, 1, 1)),
    ("2024-1-2T3:4:5", at(2024, 1, 2, 3, 4, 5)),
    (" 2024-01-02 \t03:04:05.5", at(2024, 1, 2, 3, 4, 5, 500000)),
    ("2024-01-0203:04:05", at(2024, 1, 2, 3, 4, 5)),
    ("2024-02-29T12:00:00+14:00", at(2024, 2, 28, 22)),
    ("9999-12-31T23:59:59.999999Z", at(9999, 12, 31, 23, 59, 59, 999999)),
]

REFUSED = [
    "2024-01-01T00:00:00+24:00",
    "2024-01-01T00:00:00+05:60",
    "-0001-02-29 00:00:00",
    "+262143-01-01T00:00:00",
    "2023-02-29T00:00:00Z",
    "2024-01-01T00:00:00.",
    "2024-01-01",
    "x",
]

#: Read, then refused by ``datetime`` for its year.
OUT_OF_RANGE = [
    ("0001-01-01T00:00:00+01:00", "year 0 is out of range"),
    ("9999-12-31T23:59:59-01:00", "year 10000 is out of range"),
    ("+12345-01-01T00:00:00", "year 12345 is out of range"),
]


@pytest.mark.parametrize(("text", "expected"), TABLE)
def test_a_dump_reads_as_its_utc_instant(text: str, expected: datetime.datetime) -> None:
    got = _rs._read_annotated(text, "datetime")
    assert got == expected
    assert got.tzinfo is UTC
    assert (got.year, got.month, got.day, got.hour, got.minute, got.second, got.microsecond) == (
        expected.year, expected.month, expected.day, expected.hour, expected.minute, expected.second,
        expected.microsecond,
    )


@pytest.mark.parametrize("text", REFUSED)
def test_text_that_is_no_datetime_is_refused_naming_it(text: str) -> None:
    with pytest.raises(ValueError) as caught:
        _rs._read_annotated(text, "datetime")
    assert str(caught.value) == f"invalid datetime: {text}"


@pytest.mark.parametrize(("text", "message"), OUT_OF_RANGE)
def test_an_instant_past_pythons_range_raises_what_datetime_raises(text: str, message: str) -> None:
    with pytest.raises(ValueError, match=f"^{message}$"):
        _rs._read_annotated(text, "datetime")
