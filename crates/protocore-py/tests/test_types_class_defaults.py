# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A field of a native dataclass answers on its class as the pin's dataclass does.

A dataclass without slots holds a field's default as a class attribute
(``SessionCompactionSettings.max_words == 1200``); a ``slots=True`` one holds
the slot's member descriptor (``CompactionState.retry_count``). The native
classes answer the same on the class, and an instance still reads its own
value.
"""
from __future__ import annotations

import dataclasses

import pytest

from protocore.runtime.context.compaction import CompactionState
from protocore.runtime.context.session_compaction import (
    CompactionHoldPolicy,
    CompactionProgress,
    SessionCompaction,
    SessionCompactionSettings,
    Summariser,
    SummaryPrompts,
)
from protocore.runtime.intent import IntentRecord

_UNSLOTTED = (
    CompactionHoldPolicy,
    CompactionProgress,
    SessionCompaction,
    SessionCompactionSettings,
    Summariser,
    SummaryPrompts,
)


@pytest.mark.parametrize("cls", _UNSLOTTED, ids=lambda c: c.__name__)
def test_every_default_is_a_class_attribute(cls: type) -> None:
    defaults = [f for f in dataclasses.fields(cls) if f.default is not dataclasses.MISSING]
    assert defaults
    for field in defaults:
        assert getattr(cls, field.name) == field.default, field.name


@pytest.mark.parametrize("cls", _UNSLOTTED, ids=lambda c: c.__name__)
def test_a_field_without_a_default_is_not_a_class_attribute(cls: type) -> None:
    for field in dataclasses.fields(cls):
        if field.default is dataclasses.MISSING and field.default_factory is dataclasses.MISSING:
            assert not hasattr(cls, field.name), field.name


def test_the_values_the_pin_states() -> None:
    assert SessionCompactionSettings.max_words == 1200
    assert SessionCompactionSettings.temperature == 0.2
    assert SessionCompactionSettings.retry_pauses == (5.0, 20.0)
    assert Summariser.label == ""
    assert SessionCompaction.reason == "session"
    assert CompactionProgress.parts_total == 0
    assert CompactionHoldPolicy.retry_seconds == 1800.0
    assert isinstance(SummaryPrompts.single, str) and SummaryPrompts.single


def test_an_instance_reads_its_own_value() -> None:
    settings = SessionCompactionSettings(max_words=7)
    assert settings.max_words == 7
    assert SessionCompactionSettings.max_words == 1200
    assert Summariser(provider=None, model="m", label="x").label == "x"


@pytest.mark.parametrize("cls", (CompactionState, IntentRecord), ids=lambda c: c.__name__)
def test_a_slotted_dataclass_holds_a_descriptor_per_field(cls: type) -> None:
    for field in dataclasses.fields(cls):
        descriptor = getattr(cls, field.name)
        assert hasattr(type(descriptor), "__get__"), field.name
        assert field.name in repr(descriptor)


def test_a_slotted_instance_reads_and_writes_its_own_value() -> None:
    state = CompactionState()
    assert state.retry_count == 0
    state.retry_count = 2
    assert state.retry_count == 2
    assert repr(CompactionState.retry_count) == "<member 'retry_count' of 'CompactionState' objects>"
