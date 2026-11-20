# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A private step of a pin class that its native class never calls cannot be redefined in silence.

The pin's ``ToolDispatcher.dispatch`` calls ``self._post_tool_use``; a host's
subclass that redefines it changes what the pin does. The native dispatcher
never looks the name up, so the subclass is refused when its class statement
runs, and an instance refuses the name when it is assigned
(``surface/unbuilt/overrides.rs``). Every other name passes as before.
"""
from __future__ import annotations

import pytest

from protocore._rs import UnbuiltError, unbuilt_steps
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message
from protocore.hooks.manager import HookManager
from protocore.runtime.context.manager import ContextManager
from protocore.runtime.tool_dispatch import ToolDispatcher
from protocore.runtime.tool_permission import ToolPermissionGate
from protocore.runtime.tool_registry import ToolRegistry
from protocore.runtime.turn_policies.provider_failure import ProviderFailurePolicy
from protocore.contracts.tool_roles import EMPTY_TOOL_ROLE_MAP
from protocore.tests_support.adapters import InMemoryBlobStore, InMemoryLLMProvider


def _dispatcher() -> ToolDispatcher:
    return ToolDispatcher(registry=ToolRegistry(), permission_gate=ToolPermissionGate(roles=EMPTY_TOOL_ROLE_MAP))


def test_a_subclass_redefining_a_dispatcher_step_is_refused_at_its_class_statement() -> None:
    with pytest.raises(UnbuiltError, match=r"ToolDispatcher\._post_tool_use is not built yet: .*_Audited"):
        class _Audited(ToolDispatcher):
            async def _post_tool_use(self, *args, **kwargs):  # noqa: ANN002, ANN003
                return None


def test_a_deeper_subclass_is_refused_too() -> None:
    class _Plain(ToolDispatcher):
        pass

    with pytest.raises(UnbuiltError, match=r"_record_tool_error"):
        class _Deeper(_Plain):
            def _record_tool_error(self, *args, **kwargs):  # noqa: ANN002, ANN003
                return None


def test_a_subclass_that_redefines_only_public_methods_is_built() -> None:
    class _Recording(ToolDispatcher):
        def __init__(self) -> None:
            self.calls: list[str] = []

        async def dispatch(self, **kwargs):  # noqa: ANN003
            if False:
                yield None

    assert _Recording().calls == []


def test_an_instance_refuses_a_step_and_takes_any_other_name() -> None:
    dispatcher = _dispatcher()
    with pytest.raises(UnbuiltError, match=r"ToolDispatcher\._fail is not built yet: ToolDispatcher object"):
        dispatcher._fail = lambda *a, **k: None
    assert "_fail" not in vars(dispatcher)
    dispatcher.note = 3
    assert dispatcher.note == 3


def test_a_context_manager_refuses_its_passes_on_a_subclass_and_an_instance() -> None:
    with pytest.raises(UnbuiltError, match=r"ContextManager\._run_pass"):
        class _Custom(ContextManager):
            def _run_pass(self, *args, **kwargs):  # noqa: ANN002, ANN003
                return None

    class _Fine(ContextManager):
        def needs_compaction(self, *args, **kwargs):  # noqa: ANN002, ANN003
            return False

    assert _Fine.needs_compaction(None) is False

    manager = ContextManager(rc=LoopConstants(model_context_window=4096), blob_store=InMemoryBlobStore(),
                             compaction_llm=InMemoryLLMProvider())
    with pytest.raises(UnbuiltError, match=r"ContextManager\._token_estimator is not built yet: ContextManager object"):
        manager._token_estimator = object()
    manager.a_hosts_note = 1
    assert manager.a_hosts_note == 1


def test_a_hook_manager_and_a_policy_refuse_their_steps() -> None:
    with pytest.raises(UnbuiltError, match=r"HookManager\._call_around"):
        class _Hooks(HookManager):
            async def _call_around(self, *args, **kwargs):  # noqa: ANN002, ANN003
                return None

    with pytest.raises(UnbuiltError, match=r"ProviderFailurePolicy\._recover"):
        class _Policy(ProviderFailurePolicy):
            def _recover(self, *args, **kwargs):  # noqa: ANN002, ANN003
                return None


def test_a_model_subclass_redefining_a_validator_is_refused_and_a_field_subclass_is_not() -> None:
    with pytest.raises(UnbuiltError, match=r"Message\._validate_blocks"):
        class _Strict(Message):
            def _validate_blocks(self):  # noqa: ANN202
                return self

    class _Tagged(Message):
        tag: str | None = None

    assert _Tagged.model_fields["tag"].default is None


def test_the_table_names_every_refused_class() -> None:
    rows = unbuilt_steps()
    classes = {row["class"] for row in rows}
    assert "protocore.runtime.tool_dispatch.ToolDispatcher" in classes
    assert all(row["names"] and row["why"] for row in rows)
    dispatcher = next(r for r in rows if r["class"].endswith(".ToolDispatcher"))
    assert dispatcher["instance"] is True and "_post_tool_use" in dispatcher["names"]
