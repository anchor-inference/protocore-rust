# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``_CORE_TURN_POLICIES`` beyond ``apply``.

The reference's set is a ``TurnPolicyRegistry`` with ``policies``, ``at`` and
``merged_with``. The core's policies are native and are not handed to a host
as policy objects, so those names answer ``UnbuiltError`` - which ``hasattr``
passes on rather than reporting ``False``, so a host that probes the set for
them learns it at once instead of quietly taking another path.
"""
from __future__ import annotations

import pytest

from protocore._rs import UnbuiltError
from protocore.runtime.query import _CORE_TURN_POLICIES


@pytest.mark.parametrize("name", ["policies", "at", "merged_with"])
def test_the_registry_api_is_a_loud_refusal(name: str) -> None:
    with pytest.raises(UnbuiltError, match=name):
        getattr(_CORE_TURN_POLICIES, name)
    with pytest.raises(UnbuiltError):
        hasattr(_CORE_TURN_POLICIES, name)
    assert getattr(_CORE_TURN_POLICIES, "apply")


def test_a_name_the_registry_never_had_is_an_attribute_error() -> None:
    assert not hasattr(_CORE_TURN_POLICIES, "no_such_member")
    with pytest.raises(AttributeError):
        _CORE_TURN_POLICIES.no_such_member  # noqa: B018
