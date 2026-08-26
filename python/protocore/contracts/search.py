# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Search contracts — native models, Python Protocol."""
from __future__ import annotations

from collections.abc import Sequence
from typing import Any, Protocol, runtime_checkable

from protocore._native.contracts.search import Hit, IndexDoc


class SearchError(Exception):
    """Base for search-index domain errors."""


@runtime_checkable
class ISearchIndex(Protocol):
    async def index(self, doc: IndexDoc) -> None: ...

    async def search(
        self,
        query: str,
        tenant_id: str,
        *,
        filters: dict[str, Any] | None = None,
        limit: int = 20,
    ) -> Sequence[Hit]: ...

    async def delete(self, doc_id: str, tenant_id: str) -> bool: ...


__all__ = ["Hit", "ISearchIndex", "IndexDoc", "SearchError"]
