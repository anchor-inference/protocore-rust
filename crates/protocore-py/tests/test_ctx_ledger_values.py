# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A persisted ledger with a value ``int()`` / ``float()`` refuses is refused
as the pin refuses it, on the wheel."""
from __future__ import annotations

import pytest

from protocore.runtime.context.ledger import Ledger, ledger_from_history
from protocore.contracts.types import Message, MessageRole


def test_a_string_that_is_no_number_is_the_pins_value_error() -> None:
    with pytest.raises(ValueError, match=r"invalid literal for int\(\) with base 10: 'many'"):
        Ledger.from_dict({"operator_dropped": "many"})
    with pytest.raises(ValueError, match=r"could not convert string to float: 'soon'"):
        Ledger.from_dict({"plan_at": "soon"})


def test_a_value_of_the_wrong_type_is_the_pins_type_error() -> None:
    with pytest.raises(TypeError, match=r"not 'list'"):
        Ledger.from_dict({"seeded_dropped": [1]})


def test_the_ledger_of_a_message_refuses_the_reader_of_the_history() -> None:
    from protocore.runtime.context.ledger import LEDGER_METADATA_KEY

    message = Message(
        role=MessageRole.user,
        content_blocks=[],
        metadata={LEDGER_METADATA_KEY: {"operator_dropped": "many"}},
    )
    with pytest.raises(ValueError, match="invalid literal"):
        ledger_from_history([message])


def test_what_int_takes_is_read_as_it_does() -> None:
    held = Ledger.from_dict({"operator_dropped": " 7 ", "seeded_dropped": 2.9, "plan_at": "1e2"})
    assert (held.operator_dropped, held.seeded_dropped, held.plan_at) == (7, 2, 100.0)
