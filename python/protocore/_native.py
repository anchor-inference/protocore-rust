# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# Written by hand, not by the facade generator: the pin ships only the
# interface of this module (protocore/_native.pyi). The token-estimate area
# owns it.
"""The optional native accelerator the pinned core imports when it is installed.

Upstream ships only its interface (``_native.pyi``); here the extension
provides it, and :mod:`protocore.runtime.token_counting` imports it the way
the pin does.
"""
from protocore._rs import _Unbuilt

estimate_tokens = _Unbuilt("protocore._native.estimate_tokens")

__all__ = ["estimate_tokens"]
