# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Ask the datetime fields of the contract models how they read and write a corpus of edge values.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the wheel), or from the checkout given as the first argument (the pin), and
prints one JSON object: for every input and every way in (a Python value, a
JSON document), what the field holds (``isoformat()`` and the offset), its
JSON-mode dump, its ``model_dump_json`` text, and a validation error's type,
message and context. ``test_contracts_core_datetime_parity.py`` compares the
two answers.
"""
from __future__ import annotations

import datetime
import json
import sys

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

UTC = datetime.timezone.utc


def tz(**delta) -> datetime.timezone:
    return datetime.timezone(datetime.timedelta(**delta))


#: Text a JSON document or a Python ``str`` gives the field: microseconds and
#: their cut, the first and last day Python holds (with offsets that move the
#: instant past either end), offsets with and without a colon, ``Z`` and
#: ``z`` against ``+00:00``, leap days and non-leap days, a leap second,
#: other separators, bare dates, unix times as text, and plain garbage.
TEXTS = [
    "2024-01-01T00:00:00Z",
    "2024-01-01T00:00:00z",
    "2024-01-01T00:00:00+00:00",
    "2024-01-01T00:00:00-00:00",
    "2024-01-01T00:00:00+0000",
    "2024-01-01T00:00:00",
    "2024-01-01T00:00",
    "2024-01-01 00:00:00",
    "2024-01-01t00:00:00",
    "2024-01-01_00:00:00",
    "2024-01-01T00:00:00.000001Z",
    "2024-01-01T00:00:00.999999Z",
    "2024-01-01T00:00:00.9999999Z",
    "2024-01-01T00:00:00.123456789+01:00",
    "2024-01-01T00:00:00.1",
    "2024-01-01T00:00:00,5",
    "2024-01-01T00:00:00.",
    "2024-01-01T12:34:56.500000+05:30",
    "2024-01-01T12:34:56+0530",
    "2024-01-01T12:34:56\u221205:00",
    "2024-01-01T12:34:56-23:59",
    "2024-01-01T12:34:56+23:59",
    "2024-01-01T12:34:56+24:00",
    "2024-01-01T12:34:56+05:30:15",
    "2024-01-01T12:34:56+5",
    "0001-01-01T00:00:00",
    "0001-01-01T00:00:00Z",
    "0001-01-01T00:00:00+01:00",
    "0001-01-01T00:00:00-01:00",
    "0001-01-01",
    "0000-12-31T23:59:59Z",
    "9999-12-31T23:59:59.999999",
    "9999-12-31T23:59:59.999999Z",
    "9999-12-31T23:59:59-01:00",
    "9999-12-31T23:59:59+01:00",
    "9999-12-31",
    "10000-01-01T00:00:00Z",
    "2024-02-29T23:59:59Z",
    "2023-02-29T00:00:00Z",
    "2000-02-29T00:00:00",
    "1900-02-29T00:00:00",
    "2100-02-28T23:59:59.000001+14:00",
    "2024-06-30T23:59:60Z",
    "2024-01-01T24:00:00",
    "2024-13-01T00:00:00",
    "2024-01-32T00:00:00",
    "2024-1-1T00:00:00",
    "2024-01-01",
    "2024-01-01Z",
    "1970-01-01T00:00:00Z",
    "1969-12-31T23:59:59.999999Z",
    "1700000000",
    "1700000000.5",
    "-1",
    "20000000001",
    "",
    "x",
    " 2024-01-01T00:00:00Z",
    "2024-01-01T00:00:00Z ",
]

#: Numbers the field reads as unix times: seconds, milliseconds past the
#: threshold, the ends of Python's range, fractions to the microsecond.
NUMBERS = [
    0,
    -1,
    1,
    1_700_000_000,
    1_700_000_000.123456,
    1_700_000_000.1234567,
    20_000_000_000,
    20_000_000_001,
    1_700_000_000_123,
    -62_135_596_800,
    -62_135_596_801,
    253_402_300_799,
    253_402_300_800,
    253_402_300_799_999,
    1e20,
    -0.5,
]

#: Python ``datetime`` values handed over as they are.
VALUES = {
    "naive": datetime.datetime(2024, 1, 1, 0, 0, 0, 1),
    "naive_min": datetime.datetime.min,
    "naive_max": datetime.datetime.max,
    "utc": datetime.datetime(2024, 2, 29, 23, 59, 59, 999999, tzinfo=UTC),
    "utc_min": datetime.datetime.min.replace(tzinfo=UTC),
    "utc_max": datetime.datetime.max.replace(tzinfo=UTC),
    "plus_0530": datetime.datetime(2024, 1, 1, 12, 0, tzinfo=tz(hours=5, minutes=30)),
    "minus_2359": datetime.datetime(2024, 1, 1, 12, 0, 0, 500000, tzinfo=tz(hours=-23, minutes=-59)),
    "first_day_east": datetime.datetime(1, 1, 1, 0, 30, tzinfo=tz(hours=1)),
    "last_day_west": datetime.datetime(9999, 12, 31, 23, 30, tzinfo=tz(hours=-1)),
    "offset_seconds": datetime.datetime(2024, 1, 1, tzinfo=tz(hours=1, seconds=15)),
    "date": datetime.date(2024, 1, 1),
}


def holds(value) -> object:
    if isinstance(value, datetime.datetime):
        offset = value.utcoffset()
        return ["datetime", value.isoformat(), None if offset is None else offset.total_seconds()]
    return ["other", type(value).__name__, repr(value)]


def errors(exc: Exception) -> object:
    import pydantic

    if isinstance(exc, pydantic.ValidationError):
        return ["ValidationError", [
            [e["type"], e["msg"], {k: str(v) for k, v in (e.get("ctx") or {}).items()}]
            for e in exc.errors(include_url=False)
        ]]
    return [type(exc).__name__, str(exc)]


def ask(model, field: str, build) -> object:
    try:
        made = build()
    except Exception as exc:  # noqa: BLE001 - the error is the answer
        return ["raised", errors(exc)]
    out: dict = {}
    for name, dump in (
        ("holds", lambda: holds(getattr(made, field))),
        ("json_mode", lambda: made.model_dump(mode="json")[field]),
        ("dump_json", lambda: json.loads(made.model_dump_json())[field]),
        ("python_mode", lambda: holds(made.model_dump()[field])),
    ):
        try:
            out[name] = dump()
        except Exception as exc:  # noqa: BLE001
            out[name] = ["raised", errors(exc)]
    return out


def main() -> None:
    from protocore.contracts.types import Event, Message, MessageRole

    def message_from(value):
        return lambda: Message.model_validate({"role": MessageRole.user, "content": "hi", "created_at": value})

    def message_json(value):
        return lambda: Message.model_validate_json(json.dumps({"role": "user", "content": "hi", "created_at": value}))

    def event_from(value):
        return lambda: Event.model_validate({"run_id": "r", "name": "run.started", "created_at": value})

    def event_json(value):
        return lambda: Event.model_validate_json(json.dumps({"run_id": "r", "name": "run.started", "created_at": value}))

    answers: dict = {}
    for text in TEXTS:
        answers[f"message.python {text!r}"] = ask(Message, "created_at", message_from(text))
        answers[f"message.json {text!r}"] = ask(Message, "created_at", message_json(text))
        answers[f"event.json {text!r}"] = ask(Event, "created_at", event_json(text))
    for number in NUMBERS:
        answers[f"message.python {number!r}"] = ask(Message, "created_at", message_from(number))
        answers[f"message.json {number!r}"] = ask(Message, "created_at", message_json(number))
    for name, value in VALUES.items():
        answers[f"message.python <{name}>"] = ask(Message, "created_at", message_from(value))
        answers[f"event.python <{name}>"] = ask(Event, "created_at", event_from(value))
    # A dump read back: the text the field wrote is read again to the same value.
    for text in TEXTS:
        first = answers[f"message.json {text!r}"]
        if isinstance(first, dict) and isinstance(first.get("dump_json"), str):
            answers[f"message.roundtrip {text!r}"] = ask(Message, "created_at", message_json(first["dump_json"]))
    print(json.dumps(answers, sort_keys=True))


if __name__ == "__main__":
    main()
