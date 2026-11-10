# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A refusal of a field's value is titled with the class called, as Pydantic titles it.

The refusals of a canonical-object field (``EvidenceRecord.metadata``) and of a
non-finite float under a bound (``LoopConstants``) are raised before the class
is read; ``model_validate`` and ``model_validate_json`` of a Python subclass
name the subclass, as the base's other refusals do.
"""
from __future__ import annotations

import pytest
from pydantic_core import ValidationError

from protocore.contracts.evidence import EvidenceRecord
from protocore.contracts.runtime_constants import LoopConstants


class _Record(EvidenceRecord):
    pass


class _Constants(LoopConstants):
    pass


def _title(error: ValidationError) -> str:
    return error.title


@pytest.mark.parametrize("cls", [EvidenceRecord, _Record])
def test_a_metadata_key_that_is_not_text_names_the_class_called(cls) -> None:
    with pytest.raises(ValidationError) as caught:
        cls.model_validate({"metadata": {1: 2}})
    assert _title(caught.value) == cls.__name__


@pytest.mark.parametrize("cls", [LoopConstants, _Constants])
def test_a_float_a_bound_refuses_names_the_class_called(cls) -> None:
    for call in (
        lambda: cls.model_validate({"compaction_target_ratio": float("nan")}),
        lambda: cls(compaction_target_ratio=float("nan")),
    ):
        with pytest.raises(ValidationError) as caught:
            call()
        assert _title(caught.value) == cls.__name__


def test_a_refusal_of_one_class_does_not_title_the_next_with_its_name() -> None:
    with pytest.raises(ValidationError):
        _Record.model_validate({"metadata": {1: 2}})
    with pytest.raises(ValidationError) as caught:
        EvidenceRecord.model_validate({"metadata": {1: 2}})
    assert _title(caught.value) == "EvidenceRecord"
