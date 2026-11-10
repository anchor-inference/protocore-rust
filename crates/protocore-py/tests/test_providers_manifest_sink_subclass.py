# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""InMemoryRequestManifestSink is subclassed the way a Python class is.

The pin's sink is a plain class with ``__init__(self, blobs=None)``: a test
subclass takes arguments of its own and hands the sink's on with
``super().__init__(blobs)``.
"""
from __future__ import annotations

import pytest

from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryRequestManifestSink,
)


class _Logging(InMemoryRequestManifestSink):
    def __init__(self, log: list[str], blobs: InMemoryBlobStore | None = None) -> None:
        super().__init__(blobs)
        self.log = log


def test_a_subclass_with_its_own_arguments_initialises_the_sink() -> None:
    log: list[str] = []
    sink = _Logging(log)
    assert sink.log is log
    assert isinstance(sink.blobs, InMemoryBlobStore)
    assert sink.manifests == ()


def test_a_subclass_passes_its_blob_store_through() -> None:
    blobs = InMemoryBlobStore()
    sink = _Logging([], blobs)
    assert sink.blobs is blobs


def test_the_sink_itself_takes_blobs_by_position_and_by_name() -> None:
    blobs = InMemoryBlobStore()
    assert InMemoryRequestManifestSink(blobs).blobs is blobs
    assert InMemoryRequestManifestSink(blobs=blobs).blobs is blobs
    assert isinstance(InMemoryRequestManifestSink().blobs, InMemoryBlobStore)


def test_an_unknown_argument_is_refused() -> None:
    with pytest.raises(TypeError):
        InMemoryRequestManifestSink(1, 2)
    with pytest.raises(TypeError):
        InMemoryRequestManifestSink(store=None)
