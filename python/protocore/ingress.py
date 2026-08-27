# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Single ingress contract — native defensive envelope parse."""
from __future__ import annotations

from protocore._native.ingress import (
    EnvelopeParseError,
    parse_envelope,
    serialize_envelope,
)

__all__ = ["EnvelopeParseError", "parse_envelope", "serialize_envelope"]
