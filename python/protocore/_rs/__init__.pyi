# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# Type stubs of the extension module protocore._rs (a stub package: an
# import finds the compiled module beside it first). It declares the stand-in
# the facade binds for a name whose native translation has not landed
# (crates/protocore-py/src/surface/unbuilt.rs); every other name of the
# extension - what the areas publish, root names and the per-module
# namespaces protocore._rs.<module> alike - is typed Any until its area
# states a type for it.
from typing import Any, Never

class UnbuiltError(NotImplementedError):
    """A name of the package whose native translation is not in this build."""

class _Unbuilt:
    """The stand-in for a name that is not built yet: imports, prints, raises on use."""

    __name__: str
    __qualname__: str
    __module__: str
    __unbuilt__: str
    def __init__(self, qualname: str) -> None: ...
    def __call__(self, *args: Any, **kwargs: Any) -> Never: ...
    def __getattr__(self, name: str) -> Never: ...
    def __getitem__(self, item: Any) -> _Unbuilt: ...
    def __or__(self, other: Any) -> Any: ...
    def __ror__(self, other: Any) -> Any: ...
    def __mro_entries__(self, bases: tuple[Any, ...]) -> tuple[type, ...]: ...

def unbuilt_names() -> list[str]:
    """Every name the facade bound to a stand-in, in the order it did so."""

def unbuilt_hits() -> int:
    """How many times a stand-in refused to be used in this process."""

def __getattr__(name: str) -> Any: ...
