# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Logger factory.

Returns a module-scoped logger configured to inherit the root level. A test
overrides it through the ``caplog`` fixture; a host sets the root level at its
own entry point — the core never configures a handler, it only obtains loggers.

Stays Python because the level it defaults to, the handler chain it inherits
and the record a caller captures are all the host interpreter's own logging
machinery; a native logger would be a second, parallel one.
"""
from __future__ import annotations

import logging
from typing import Final

_DEFAULT_LEVEL: Final[int] = logging.WARNING


def get_logger(name: str) -> logging.Logger:
    """Return a module-scoped logger defaulting to WARNING.

    Core modules MUST call this rather than ``logging.getLogger`` directly, so
    one default applies everywhere and a host overrides it through standard
    logging configuration.
    """
    logger = logging.getLogger(name)
    if logger.level == logging.NOTSET:
        logger.setLevel(_DEFAULT_LEVEL)
    return logger


__all__ = [
    "_DEFAULT_LEVEL",
    "get_logger",
]
