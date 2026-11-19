# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Ask the datetime fields of the contract models how they read and write a corpus of edge values.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the wheel), or from the checkout given as the first argument (the pin), and
prints one JSON object: for every model field declared ``datetime`` (found
from the models' own ``model_fields``), every input and every way in (a
Python value, a JSON document, a Python ``str``, keywords; a ``datetime``
object as an assignment and a ``model_copy`` update), what the field holds (its type, ``isoformat()``, the
offset to the microsecond, the type and name of its ``tzinfo``, ``fold``, and
whether it is the very object given), its python-mode and JSON-mode dumps,
its ``model_dump_json`` text, what a pickle, a copy and a validation of the
dump read back, and the full text of a validation error.
``test_contracts_core_datetime_parity.py`` compares the two answers.
"""
from __future__ import annotations

import copy
import datetime
import decimal
import importlib
import json
import pickle
import sys
import typing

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

#: More text, asked of every datetime field of every model: offsets at the
#: ends of their range on the first and last day, microseconds against them,
#: offsets Python writes with seconds, and the bare forms.
WIDE_TEXTS = [
    "0001-01-01T00:00:00+23:59",
    "0001-01-01T00:00:00.000001-23:59",
    "9999-12-31T23:59:59.999999-23:59",
    "9999-12-31T23:59:59.999999+23:59",
    "2024-03-31T02:30:00+02:00",
    "2024-10-27T02:30:00.250000+01:00",
    "2024-01-01T00:00:00.000001+00:01",
    "2024-01-01T00:00:00-00:01",
    "2024-01-01T00:00:00+01:00:15",
    "2024-01-01T00:00:00+01:00:15.5",
    "2024-01-01T00:00:00.999999999+12:45",
    "2024-01-01T00:00:00+12:45",
    "2024-01-01T00:00",
    "2024-01-01",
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


class Opaque:
    """An object no field reads, with a stable ``repr`` for the error text."""

    def __repr__(self) -> str:
        return "Opaque()"


class NoOffset(datetime.tzinfo):
    """A ``tzinfo`` that knows no offset: the value is naive to Python."""

    def utcoffset(self, dt):
        return None

    def tzname(self, dt):
        return "nowhere"

    def dst(self, dt):
        return None

    def __reduce__(self):
        return (NoOffset, ())


class Moment(datetime.datetime):
    """A subclass of ``datetime``, kept as the object it is."""


class Day(datetime.date):
    """A subclass of ``date``."""


def _zone(name: str):
    import zoneinfo

    return zoneinfo.ZoneInfo(name)


def _values() -> dict:
    return {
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


def _wide_values() -> dict:
    berlin = _zone("Europe/Berlin")
    return {
        "naive_fold": datetime.datetime(2024, 1, 1, 12, fold=1),
        "naive_micro": datetime.datetime(2024, 1, 1, 0, 0, 0, 999999),
        "zone_berlin": datetime.datetime(2024, 7, 1, 12, 0, 0, 123456, tzinfo=berlin),
        "zone_berlin_fold0": datetime.datetime(2024, 10, 27, 2, 30, tzinfo=berlin),
        "zone_berlin_fold1": datetime.datetime(2024, 10, 27, 2, 30, fold=1, tzinfo=berlin),
        "zone_berlin_gap0": datetime.datetime(2024, 3, 31, 2, 30, tzinfo=berlin),
        "zone_berlin_gap1": datetime.datetime(2024, 3, 31, 2, 30, fold=1, tzinfo=berlin),
        "zone_new_york": datetime.datetime(2024, 11, 3, 1, 30, fold=1, tzinfo=_zone("America/New_York")),
        "zone_kolkata": datetime.datetime(2024, 1, 1, tzinfo=_zone("Asia/Kolkata")),
        "zone_kathmandu": datetime.datetime(2024, 1, 1, tzinfo=_zone("Asia/Kathmandu")),
        "zone_chatham": datetime.datetime(2024, 1, 1, tzinfo=_zone("Pacific/Chatham")),
        "zone_lord_howe": datetime.datetime(2024, 4, 7, 1, 45, fold=1, tzinfo=_zone("Australia/Lord_Howe")),
        "zone_utc": datetime.datetime(2024, 1, 1, tzinfo=_zone("UTC")),
        "zone_first_day_lmt": datetime.datetime(1, 1, 1, 12, tzinfo=_zone("Asia/Tokyo")),
        "zone_last_day": datetime.datetime(9999, 12, 31, 23, 59, 59, 999999, tzinfo=_zone("America/Los_Angeles")),
        "zone_old_lmt": datetime.datetime(1850, 6, 1, 12, tzinfo=_zone("Europe/Amsterdam")),
        "fixed_zero": datetime.datetime(2024, 1, 1, tzinfo=tz()),
        "fixed_named": datetime.datetime(2024, 1, 1, tzinfo=datetime.timezone(datetime.timedelta(hours=3), "MSK")),
        "offset_seconds_negative": datetime.datetime(2024, 1, 1, tzinfo=tz(seconds=-59)),
        "offset_seconds_positive": datetime.datetime(2024, 1, 1, tzinfo=tz(seconds=59)),
        "offset_micro_half": datetime.datetime(2024, 1, 1, tzinfo=tz(microseconds=500000)),
        "offset_micro_half_negative": datetime.datetime(2024, 1, 1, tzinfo=tz(microseconds=-500000)),
        "offset_micro_one": datetime.datetime(2024, 1, 1, tzinfo=tz(microseconds=1)),
        "offset_micro_one_negative": datetime.datetime(2024, 1, 1, tzinfo=tz(microseconds=-1)),
        "offset_seconds_micro": datetime.datetime(
            2024, 1, 1, 0, 0, 0, 7, tzinfo=tz(hours=-5, seconds=-30, microseconds=-250000)
        ),
        "offset_almost_day": datetime.datetime(2024, 1, 1, tzinfo=tz(hours=23, minutes=59, seconds=59, microseconds=999999)),
        "offset_almost_day_negative": datetime.datetime(
            2024, 1, 1, tzinfo=tz(hours=-23, minutes=-59, seconds=-59, microseconds=-999999)
        ),
        "offset_first_day_seconds": datetime.datetime(1, 1, 1, tzinfo=tz(hours=1, seconds=1)),
        "offset_last_day_seconds": datetime.datetime(9999, 12, 31, 23, 59, 59, tzinfo=tz(hours=-1, seconds=-1)),
        "tzinfo_without_offset": datetime.datetime(2024, 1, 1, tzinfo=NoOffset()),
        "subclass": Moment(2024, 1, 1, 12, tzinfo=tz(hours=2)),
        "subclass_naive": Moment(2024, 1, 1, 12),
        "date_min": datetime.date.min,
        "date_max": datetime.date.max,
        "date_leap": datetime.date(2024, 2, 29),
        "date_subclass": Day(2024, 1, 1),
        "time": datetime.time(1, 2),
        "time_aware": datetime.time(1, 2, tzinfo=UTC),
        "bytes": b"2024-01-01T00:00:00+05:30",
        "bytes_naive": b"2024-01-01T00:00:00",
        "bytearray": bytearray(b"2024-01-01"),
        "decimal": decimal.Decimal("1700000000.5"),
        "int": 1_700_000_000,
        "float": 1.5,
        "bool": True,
        "nan": float("nan"),
        "inf": float("inf"),
        "none": None,
        "object": Opaque(),
        "list": ["2024-01-01"],
    }


#: What each model needs besides its datetime fields, as Python values and as
#: JSON. A datetime field the model requires gets ``REQUIRED_STAMP`` unless it
#: is the field asked.
BASES = {
    "Message": {"role": "user", "content": "hi"},
    "Event": {"run_id": "r", "name": "run.started"},
    "Run": {"id": "run-1", "tenant_id": "t", "session_id": "s"},
    "RunState": {"run_id": "r", "tenant_id": "t", "status": "running"},
    "Session": {"id": "s", "tenant_id": "t"},
    "Todo": {"content": "c"},
    "BlobMetadata": {"ref": "b", "tenant_id": "t", "content_type": "text/plain", "size_bytes": 1, "sha256": "0" * 64},
    "AgentEnvelope": {"kind": "task", "payload": "p"},
    "MemoryProvenance": {},
    "MemoryRecord": {"id": "m", "tenant_id": "t", "scope": "user", "text": "fact"},
    "WorkspaceUnit": {
        "id": "w", "tenant_id": "t", "scope": "session", "scope_key": "k", "path": "a.txt",
        "size_bytes": 1, "sha256": "0" * 64,
    },
    "EvidenceRecord": {
        "record_id": "e", "origin": {"run_id": "r", "root_run_id": "r", "depth": 0},
        "producer_id": "p", "producer_revision": "1", "subject_id": "s", "subject_reference": "ref",
        "digest": "sha256:" + "0" * 64,
    },
    "DeliverableDeclaration": {"path": "out.txt"},
    "VerificationRecord": {"deliverable_path": "out.txt", "exists": True},
    "AttemptRecord": {"agent_id": "a"},
}
REQUIRED_STAMP = "2024-01-01T00:00:00Z"
MODULES = [
    "protocore.contracts.types",
    "protocore.contracts.memory",
    "protocore.contracts.workspace",
    "protocore.contracts.evidence",
    "protocore.contracts.attempt_ledger",
]


def targets() -> dict:
    """Every ``(model, field)`` whose declaration is ``datetime`` or ``datetime | None``,
    read off the models' ``model_fields``: name -> (class, [(field, optional, required)])."""
    found: dict = {}
    for module_name in MODULES:
        module = importlib.import_module(module_name)
        for name, cls in sorted(vars(module).items()):
            if not isinstance(cls, type) or getattr(cls, "__module__", None) != module_name:
                continue
            fields = getattr(cls, "model_fields", None)
            if not isinstance(fields, dict):
                continue
            stamps = []
            for field, info in fields.items():
                annotation = info.annotation
                args = typing.get_args(annotation)
                if annotation is datetime.datetime or datetime.datetime in args:
                    stamps.append((field, type(None) in args, info.is_required()))
            if stamps:
                found[name] = (cls, stamps)
    return found


def holds(value, given=None) -> object:
    if isinstance(value, datetime.datetime):
        offset = value.utcoffset()
        zone = value.tzinfo
        try:
            zone_name = value.tzname()
        except Exception as exc:  # noqa: BLE001
            zone_name = f"raised {type(exc).__name__}"
        return [
            "datetime",
            type(value).__name__,
            value.isoformat(),
            None if offset is None else offset / datetime.timedelta(microseconds=1),
            type(zone).__name__,
            zone_name,
            value.fold,
            value is given,
        ]
    if isinstance(value, datetime.date):
        return ["date", type(value).__name__, value.isoformat(), value is given]
    return ["other", type(value).__name__, repr(value)]


def errors(exc: BaseException) -> object:
    import pydantic

    if isinstance(exc, pydantic.ValidationError):
        return ["ValidationError", [
            [e["type"], e["msg"], {k: str(v) for k, v in (e.get("ctx") or {}).items()}]
            for e in exc.errors(include_url=False)
        ], str(exc)]
    return [type(exc).__name__, str(exc)]


def attempt(read) -> object:
    try:
        return read()
    except Exception as exc:  # noqa: BLE001 - the error is the answer
        return ["raised", errors(exc)]


def ask(model, field: str, build, given=None, wide: bool = False) -> object:
    try:
        made = build()
    except Exception as exc:  # noqa: BLE001 - the error is the answer
        return ["raised", errors(exc)]
    out: dict = {
        "holds": attempt(lambda: holds(getattr(made, field), given)),
        "json_mode": attempt(lambda: made.model_dump(mode="json")[field]),
        "dump_json": attempt(lambda: json.loads(made.model_dump_json())[field]),
        "python_mode": attempt(lambda: holds(made.model_dump()[field], given)),
    }
    if wide:
        out["python_mode_is_attribute"] = attempt(lambda: made.model_dump()[field] is getattr(made, field))
        out["python_mode_selected"] = attempt(
            lambda: holds(made.model_dump(include={field}, exclude_none=True).get(field), given)
        )
        out["json_mode_selected"] = attempt(lambda: made.model_dump(mode="json", include={field}).get(field))
        out["pickled"] = attempt(lambda: holds(getattr(pickle.loads(pickle.dumps(made)), field)))
        out["copied"] = attempt(lambda: holds(getattr(made.model_copy(), field), given))
        out["deep_copied"] = attempt(lambda: holds(getattr(copy.deepcopy(made), field)))
        out["revalidated"] = attempt(lambda: holds(getattr(model.model_validate(made.model_dump()), field), given))
        out["revalidated_equal"] = attempt(lambda: model.model_validate(made.model_dump()) == made)
        out["json_read_back"] = attempt(lambda: holds(getattr(model.model_validate_json(made.model_dump_json()), field)))
        out["json_read_back_equal"] = attempt(lambda: model.model_validate_json(made.model_dump_json()) == made)
        out["hash_stable"] = attempt(lambda: hash(made) == hash(model.model_validate(made.model_dump())))
    return out


def _shape(answer):
    if isinstance(answer, str):
        return "".join("9" if c.isdigit() else c for c in answer)
    if isinstance(answer, list):
        return [_shape(item) for item in answer]
    if isinstance(answer, dict):
        return {key: _shape(item) for key, item in answer.items()}
    return answer


def _jsonable(value):
    if hasattr(value, "value"):
        return value.value
    return value


def wide_answers(answers: dict) -> None:
    found = targets()
    answers["targets"] = {
        name: [list(stamp) for stamp in stamps] for name, (_, stamps) in sorted(found.items())
    }
    texts = list(dict.fromkeys(TEXTS + WIDE_TEXTS))
    values = {**_values(), **_wide_values()}
    for name, (cls, stamps) in sorted(found.items()):
        base = dict(BASES.get(name, {}))
        for other, _optional, required in stamps:
            if required:
                base[other] = REQUIRED_STAMP
        frozen = bool(cls.model_config.get("frozen"))
        for field, _optional, _required in stamps:
            prefix = f"wide.{name}.{field}"

            def python(value, field=field, cls=cls, base=base):
                return lambda: cls.model_validate({**base, field: value})

            def keywords(value, field=field, cls=cls, base=base):
                return lambda: cls(**{**base, field: value})

            def from_json(value, field=field, cls=cls, base=base):
                document = {k: _jsonable(v) for k, v in base.items()}
                return lambda: cls.model_validate_json(json.dumps({**document, field: value}))

            if field not in base:
                # The default is the time of the call: its shape is the answer.
                answers[f"{prefix} omitted"] = _shape(
                    ask(cls, field, lambda cls=cls, base=base: cls.model_validate(base), wide=True)
                )
            for text in texts:
                answers[f"{prefix}.json {text!r}"] = ask(cls, field, from_json(text), wide=True)
                answers[f"{prefix}.python {text!r}"] = ask(cls, field, python(text))
            for number in NUMBERS:
                answers[f"{prefix}.json {number!r}"] = ask(cls, field, from_json(number))
            for value_name, value in values.items():
                answers[f"{prefix}.python <{value_name}>"] = ask(cls, field, python(value), given=value, wide=True)
                answers[f"{prefix}.keywords <{value_name}>"] = ask(cls, field, keywords(value), given=value)
                # Neither `model_copy(update=...)` nor an assignment to a model
                # without `validate_assignment` validates; a value of another
                # type than the field's is a question of every field, not of
                # these, so only `datetime` objects are asked here.
                if not isinstance(value, datetime.datetime):
                    continue
                answers[f"{prefix}.update <{value_name}>"] = ask(
                    cls, field, lambda value=value, cls=cls, base=base, field=field: cls.model_validate(base).model_copy(update={field: value}),
                    given=value,
                )
                if not frozen:
                    def assigned(value=value, cls=cls, base=base, field=field):
                        made = cls.model_validate(base)
                        setattr(made, field, value)
                        return made

                    answers[f"{prefix}.assigned <{value_name}>"] = ask(cls, field, assigned, given=value, wide=True)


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
    for name, value in _values().items():
        answers[f"message.python <{name}>"] = ask(Message, "created_at", message_from(value), given=value)
        answers[f"event.python <{name}>"] = ask(Event, "created_at", event_from(value), given=value)
    # A dump read back: the text the field wrote is read again to the same value.
    for text in TEXTS:
        first = answers[f"message.json {text!r}"]
        if isinstance(first, dict) and isinstance(first.get("dump_json"), str):
            answers[f"message.roundtrip {text!r}"] = ask(Message, "created_at", message_json(first["dump_json"]))
    wide_answers(answers)
    print(json.dumps(answers, sort_keys=True))


if __name__ == "__main__":
    main()
