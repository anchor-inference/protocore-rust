# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The agent-facing memory verbs — ``Remember`` / ``Recall`` / ``Forget``.

Three verbs and no more. Recall doubles as search — it IS a ranked lexical
query — so a separate search verb would be surface without behaviour.

The inputs, the scope resolution and everything the model reads back are
native; the three classes here are the ``Tool`` adapters that hold the store
and call into them, the same shape the ``AskUser`` tool takes.

A memory's text is untrusted: written by a model, possibly in another session,
and re-entering context on recall. It is scanned on the way in, so poison never
reaches the store, and on the way out, so a row that was poisoned before the
write-side scan existed is replaced by a placeholder rather than rendered back
into the prompt. Nothing here aborts a run: a store that is unavailable becomes
an error result the model can read and route around.
"""
from __future__ import annotations

from typing import Any, ClassVar

from protocore._native.tools.memory import (
    _EMPTY_ALLOWLIST_FALLBACK,
    DEFAULT_MEMORY_KIND,
    FORGET_TOOL_NAME,
    MEMORY_ALLOWED_SCOPES_CONTEXT_KEY,
    MEMORY_ENABLED_CONTEXT_KEY,
    MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY,
    MEMORY_SCOPE_CONTEXT_KEY,
    MEMORY_SCOPE_KEY_CONTEXT_KEY,
    MEMORY_SCOPE_KEYS_CONTEXT_KEY,
    MEMORY_TOOL_NAMES,
    MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY,
    NO_MATCHING_MEMORIES,
    RECALL_DEFAULT_LIMIT,
    RECALL_MAX_LIMIT,
    RECALL_QUERY_MAX_LENGTH,
    RECALL_TOOL_NAME,
    REMEMBER_TEXT_MAX_LENGTH,
    REMEMBER_TOOL_NAME,
    ForgetInput,
    RecallInput,
    RememberInput,
    _allowed_recall_scopes,
    _allowed_scope_values,
    _ambient_scope_keys,
    _blocked_write_error,
    _call_id,
    _definition_from_model,
    _forget_result_content,
    _injected_scope_key,
    _memory_disabled,
    _memory_disabled_error,
    _non_fatal_error,
    _normalise_kind,
    _recall_line,
    _remember_result_content,
    _resolve_scope,
    _resolved_max_records_per_scope,
    _resolved_similarity_threshold,
)
from protocore.contracts.memory import (
    IMemory,
    IMemoryContentScanner,
    MemoryStoreUnavailableError,
    blocked_memory_placeholder,
)
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import ToolDefinition, ToolResult


class RememberTool(Tool):
    """``remember`` — idempotently persist a memory.

    The result says which branch fired, so a re-stated fact is visibly
    de-duplicated rather than silently written twice.
    """

    name_: ClassVar[str] = REMEMBER_TOOL_NAME
    description_: ClassVar[str] = (
        "Save a durable fact, decision, or lesson to long-term memory so you "
        "can recall it later (this turn or a future one). Idempotent: "
        "re-saving the same fact merges or skips, never duplicates. Use for "
        "reusable knowledge (schemas, ID mappings, conventions, things that "
        "failed), not raw data dumps."
    )
    #: Retrieval hint for the tool-search corpus only — never advertised to the
    #: model. Keeps a Russian discovery query matching without bloating the
    #: schema the model actually reads.
    search_hint: ClassVar[str] = (
        "memory remember save store fact note persist long-term "
        "память запомнить запомни сохранить заметка факт"
    )

    def __init__(self, store: IMemory, *, scanner: IMemoryContentScanner | None = None) -> None:
        self._store = store
        self._scanner = scanner

    @property
    def name(self) -> str:
        return self.name_

    @property
    def definition(self) -> ToolDefinition:
        return _definition_from_model(self.name_, self.description_, RememberInput)

    async def invoke(
        self,
        context: ToolContext,
        arguments: dict[str, Any],
    ) -> ToolResult:
        payload = RememberInput.model_validate(arguments)
        call_id = _call_id(context)
        if _memory_disabled(context):
            return _memory_disabled_error(call_id)
        # Scanned BEFORE the write, so poison never reaches the store and can
        # never be re-injected by a later recall. The kind is scanned too: it
        # is model-chosen and rendered verbatim into recall output, so a benign
        # text with a malicious kind would otherwise slip past both the write
        # refusal and the recall placeholder.
        if self._scanner is not None:
            threat = self._scanner.scan(payload.text) or self._scanner.scan(payload.kind)
            if threat:
                return _blocked_write_error(call_id, threat)
        scope, scope_key = _resolve_scope(context, payload.scope, payload.scope_key)
        try:
            result = await self._store.write(
                context.tenant_id,
                scope,
                scope_key,
                payload.text,
                kind=payload.kind,
                similarity_threshold=_resolved_similarity_threshold(context),
                max_records_per_scope=_resolved_max_records_per_scope(context),
            )
        except MemoryStoreUnavailableError as exc:
            return _non_fatal_error(call_id, f"memory unavailable: {exc}")
        return ToolResult(
            tool_call_id=call_id,
            content=_remember_result_content(
                result.decision.value, result.record.id, scope, result.record.kind
            ),
            metadata={
                "memory_id": result.record.id,
                "decision": result.decision.value,
                "scope": scope.value,
                "scope_key": scope_key,
                "version": result.record.version,
            },
        )


class RecallTool(Tool):
    """``recall`` — ranked lexical search over memory; also the search verb.

    Lexical ranking is the path that finds the exact identifier a vector-only
    store misses.
    """

    name_: ClassVar[str] = RECALL_TOOL_NAME
    description_: ClassVar[str] = (
        "Search your long-term memory and return the most relevant saved facts, "
        "ranked. Keyword/lexical search: pass exact tokens (SKUs, order IDs, "
        "table/column names, file paths) for precise recall. Use this before "
        "re-deriving something you may already know or before re-querying a "
        "flaky data source."
    )
    #: Retrieval hint for the tool-search corpus only.
    search_hint: ClassVar[str] = (
        "memory recall search retrieve lookup saved facts "
        "память вспомнить вспомни найти поиск сохранённые факты"
    )

    def __init__(self, store: IMemory, *, scanner: IMemoryContentScanner | None = None) -> None:
        self._store = store
        # Applied to RECALLED rows, against a record that was poisoned on disk
        # before any write-side scan saw it — a sister session sharing a
        # non-session scope, say.
        self._scanner = scanner

    @property
    def name(self) -> str:
        return self.name_

    @property
    def definition(self) -> ToolDefinition:
        return _definition_from_model(self.name_, self.description_, RecallInput)

    async def invoke(
        self,
        context: ToolContext,
        arguments: dict[str, Any],
    ) -> ToolResult:
        payload = RecallInput.model_validate(arguments)
        call_id = _call_id(context)
        if _memory_disabled(context):
            return _memory_disabled_error(call_id)

        kinds = [payload.kind] if payload.kind else None
        try:
            if payload.scope is not None:
                scope, scope_key = _resolve_scope(context, payload.scope, payload.scope_key)
                hits = await self._store.search(
                    context.tenant_id,
                    payload.query,
                    scopes=[scope],
                    scope_keys={scope: scope_key},
                    kinds=kinds,
                    limit=payload.limit,
                )
            else:
                recall_scopes = _allowed_recall_scopes(context)
                # An EMPTY clipped list — not an absent one — means the tenant
                # may reach no scope this call can address, and recall is a
                # no-op. Handing the store an empty list would be read as "use
                # the defaults", silently widening past the allow-list.
                if recall_scopes is not None and not recall_scopes:
                    return ToolResult(
                        tool_call_id=call_id,
                        content=NO_MATCHING_MEMORIES,
                        metadata={"count": 0},
                    )
                hits = await self._store.search(
                    context.tenant_id,
                    payload.query,
                    scopes=recall_scopes,
                    scope_keys=_ambient_scope_keys(context),
                    kinds=kinds,
                    limit=payload.limit,
                )
        except MemoryStoreUnavailableError as exc:
            return _non_fatal_error(call_id, f"memory unavailable: {exc}")

        if not hits:
            return ToolResult(
                tool_call_id=call_id,
                content=NO_MATCHING_MEMORIES,
                metadata={"count": 0},
            )
        lines = [
            _recall_line(
                i,
                h.record.id,
                h.record.scope,
                self._safe_recall_kind(h.record.kind),
                self._safe_recall_text(h.record.text),
            )
            for i, h in enumerate(hits)
        ]
        return ToolResult(
            tool_call_id=call_id,
            content="\n".join(lines),
            metadata={
                "count": len(hits),
                "memory_ids": [h.record.id for h in hits],
            },
        )

    def _safe_recall_text(self, text: str) -> str:
        """The row's text, or a placeholder when it trips the scanner.

        The raw text is replaced and never echoed, so the payload cannot
        re-enter context, while the model still sees that something was
        filtered. No scanner wired means the text passes through.
        """
        if self._scanner is None:
            return text
        threat = self._scanner.scan(text)
        if threat:
            return blocked_memory_placeholder(text, reason=threat)
        return text

    def _safe_recall_kind(self, kind: str) -> str:
        """The row's kind, or a placeholder when it trips the scanner.

        The kind is rendered verbatim into the recall line, so a record whose
        KIND rather than text carries the payload has to be neutralised here
        too — otherwise the same content re-enters context through that field.
        """
        if self._scanner is None:
            return kind
        threat = self._scanner.scan(kind)
        if threat:
            return blocked_memory_placeholder(kind, reason=threat)
        return kind


class ForgetTool(Tool):
    """``forget`` — delete one memory by id."""

    name_: ClassVar[str] = FORGET_TOOL_NAME
    description_: ClassVar[str] = (
        "Delete a saved memory by its id (idempotent — already-gone is fine). "
        "Use to remove a fact that is now wrong or no longer useful."
    )
    #: Retrieval hint for the tool-search corpus only.
    search_hint: ClassVar[str] = (
        "memory forget delete remove erase "
        "память забыть забудь удалить стереть"
    )

    def __init__(self, store: IMemory) -> None:
        self._store = store

    @property
    def name(self) -> str:
        return self.name_

    @property
    def definition(self) -> ToolDefinition:
        return _definition_from_model(self.name_, self.description_, ForgetInput)

    async def invoke(
        self,
        context: ToolContext,
        arguments: dict[str, Any],
    ) -> ToolResult:
        payload = ForgetInput.model_validate(arguments)
        call_id = _call_id(context)
        if _memory_disabled(context):
            return _memory_disabled_error(call_id)
        try:
            removed = await self._store.delete(context.tenant_id, payload.memory_id)
        except MemoryStoreUnavailableError as exc:
            return _non_fatal_error(call_id, f"memory unavailable: {exc}")
        return ToolResult(
            tool_call_id=call_id,
            content=_forget_result_content(payload.memory_id, removed),
            metadata={"removed": removed, "memory_id": payload.memory_id},
        )


def build_memory_tools(
    store: IMemory,
    *,
    scanner: IMemoryContentScanner | None = None,
) -> list[Tool]:
    """The three memory tools, bound to ``store``.

    The one wiring entry point a host calls. Returned in name order so the
    registry's cache-prefix sort invariant holds.

    ``scanner`` is threaded into the two verbs that touch untrusted text —
    write and read. ``forget`` takes no text, so it needs none.
    """
    return [
        ForgetTool(store),
        RecallTool(store, scanner=scanner),
        RememberTool(store, scanner=scanner),
    ]


__all__ = [
    "DEFAULT_MEMORY_KIND",
    "FORGET_TOOL_NAME",
    "MEMORY_ALLOWED_SCOPES_CONTEXT_KEY",
    "MEMORY_ENABLED_CONTEXT_KEY",
    "MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY",
    "MEMORY_SCOPE_CONTEXT_KEY",
    "MEMORY_SCOPE_KEYS_CONTEXT_KEY",
    "MEMORY_SCOPE_KEY_CONTEXT_KEY",
    "MEMORY_TOOL_NAMES",
    "MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY",
    "RECALL_DEFAULT_LIMIT",
    "RECALL_MAX_LIMIT",
    "RECALL_QUERY_MAX_LENGTH",
    "RECALL_TOOL_NAME",
    "REMEMBER_TEXT_MAX_LENGTH",
    "REMEMBER_TOOL_NAME",
    "_EMPTY_ALLOWLIST_FALLBACK",
    "ForgetInput",
    "ForgetTool",
    "RecallInput",
    "RecallTool",
    "RememberInput",
    "RememberTool",
    "_allowed_recall_scopes",
    "_allowed_scope_values",
    "_ambient_scope_keys",
    "_blocked_write_error",
    "_call_id",
    "_definition_from_model",
    "_injected_scope_key",
    "_memory_disabled",
    "_memory_disabled_error",
    "_non_fatal_error",
    "_normalise_kind",
    "_resolve_scope",
    "_resolved_max_records_per_scope",
    "_resolved_similarity_threshold",
    "build_memory_tools",
]
