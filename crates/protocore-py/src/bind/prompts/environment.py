# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The provider's ``_env``: the reference's ``SandboxedEnvironment``, rendering natively.

The reference provider keeps its Jinja2 environment as ``self._env``, and a
host that subclasses the provider reaches into it: it compiles a body of its
own with ``self._env.from_string(body)`` and renders it, parses a source with
``self._env.parse`` for ``jinja2.meta``, and reads a file through
``self._env.loader.get_source``. This module gives the native provider the
same attribute.

It is a real ``SandboxedEnvironment`` built with the reference's options and
the provider's allowlisted loader, so ``parse``, ``lex``, ``loader`` and the
syntax and filter checks of ``compile`` are Jinja2's own. What differs is
``from_string``: the source is compiled by Jinja2 first (a body the reference
refuses is refused here with the same exception) and then by the extension,
and the template it returns renders in the provider's own native environment
(its loader, filters, tests and sandbox), as a bundled template does. A
render raises what the reference's would: ``UndefinedError``,
``SecurityError``, ``TemplateNotFound`` and the rest of Jinja2's exceptions.

The native renderer does not read this object's ``globals``, ``filters`` or
``tests``; ``from_string`` with ``globals`` or a ``template_class`` is
refused rather than rendered without them.
"""
from __future__ import annotations

from typing import Any

import jinja2
from jinja2.sandbox import SandboxedEnvironment


class NativeTemplate:
    """A body checked by Jinja2 and rendered by the extension."""

    __slots__ = ("_body", "_renderer")

    def __init__(self, renderer: Any, body: str) -> None:
        self._renderer = renderer
        self._body = body

    def render(self, *args: Any, **kwargs: Any) -> str:
        """``Template.render``: the context is ``dict(*args, **kwargs)``."""
        return self._renderer.render(self._body, dict(*args, **kwargs))


class NativePromptEnvironment(SandboxedEnvironment):
    """The reference's environment, whose ``from_string`` renders natively."""

    def __init__(self, loader: Any, renderer: Any) -> None:
        super().__init__(
            loader=loader,
            undefined=jinja2.StrictUndefined,
            autoescape=False,
            keep_trailing_newline=False,
            trim_blocks=True,
            lstrip_blocks=True,
        )
        self._native_renderer = renderer

    def from_string(  # type: ignore[override]
        self,
        source: str | jinja2.nodes.Template,
        globals: Any = None,  # noqa: A002 - Jinja2's own keyword
        template_class: Any = None,
    ) -> NativeTemplate:
        if globals or template_class is not None:
            raise TypeError(
                "the native prompt environment renders with the provider's own globals and template class; "
                "from_string(globals=..., template_class=...) is not supported"
            )
        if not isinstance(source, str):
            raise TypeError("the native prompt environment compiles a template from its source text only")
        # Jinja2's parse and compile checks, as the reference makes them.
        self.compile(source)
        self._native_renderer.check(source)
        return NativeTemplate(self._native_renderer, source)
