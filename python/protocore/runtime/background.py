# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Session-scoped background tasks: statuses, timeouts, wake, adopt, reap.

The loop never holds a subprocess. A pool talks to a runner — a sandbox worker
in production, a test double in a suite — and the decisions it makes are
native. The two classes that drive a real process group stay here, because
they are the host interpreter's own subprocess plumbing rather than anything
this translation has an opinion about.
"""
from __future__ import annotations

from typing import Any, Literal, Protocol

from protocore._native.runtime.background import (
    TERMINAL_STATUSES,
    BackgroundPool,
    BackgroundTask,
    FakeHandle,
    FakeRunner,
    adopt_notice,
    clip_output,
    collect_wake,
    compute_hard_timeout_seconds,
    decide_foreground,
    mark_orphaned_on_worker_death,
    new_task_id,
    pool_is_full,
    reap_is_safe,
    refuse_notify_when_disabled,
    running_count,
)
from protocore.contracts.runtime_constants import RuntimeConstants

BackgroundStatus = Literal[
    "queued",
    "running",
    "succeeded",
    "failed",
    "timed_out",
    "stopped",
    "orphaned",
]
AdoptDecision = Literal[
    "continue",
    "adopt",
    "kill_cancel",
    "kill_pool_full",
    "kill_disabled",
]


class ProcessHandle(Protocol):
    pid: int | None
    start_token: str
    worker_id: str

    async def kill_group(self) -> None: ...

    async def snapshot(self) -> tuple[BackgroundStatus, str]: ...


class ProcessRunner(Protocol):
    async def spawn(
        self,
        command: str,
        *,
        timeout_seconds: int,
        session_id: str,
        tenant_id: str,
    ) -> ProcessHandle: ...


class LocalProcessGroupHandle:
    """A real OS process group started with ``start_new_session=True``."""

    def __init__(
        self,
        proc: Any,
        *,
        start_token: str,
        worker_id: str,
        timeout_seconds: int,
    ) -> None:
        self.proc = proc
        self.pid: int | None = proc.pid
        self.start_token = start_token
        self.worker_id = worker_id
        self.timeout_seconds = timeout_seconds
        self._chunks: list[str] = []
        self._status: BackgroundStatus = "running"
        self._watch: Any = None
        # Held for the task's lifetime. A bare ``create_task`` keeps only a weak
        # reference, so an unreferenced pump can be collected mid-read and the
        # process output silently stops accumulating.
        self._pump_task: Any = None

    def start_watchers(self) -> None:
        import asyncio

        self._watch = asyncio.create_task(self._watch_proc())
        if self.proc.stdout is not None:
            self._pump_task = asyncio.create_task(self._pump())

    async def _pump(self) -> None:
        # ``start_watchers`` only starts the pump when there is a stdout to
        # read, but the check is repeated here rather than asserted: an
        # ``assert`` is compiled out under ``-O``, which would turn a missing
        # stream into an ``AttributeError`` inside a detached task nobody
        # awaits.
        if self.proc.stdout is None:
            return
        while True:
            chunk = await self.proc.stdout.read(4096)
            if not chunk:
                return
            self._chunks.append(chunk.decode("utf-8", errors="replace"))

    async def _watch_proc(self) -> None:
        import asyncio

        try:
            await asyncio.wait_for(self.proc.wait(), timeout=self.timeout_seconds)
        except TimeoutError:
            await self.kill_group()
            self._status = "timed_out"
            return
        code = self.proc.returncode
        if self._status == "stopped":
            return
        self._status = "succeeded" if code == 0 else "failed"

    async def kill_group(self) -> None:
        import os
        import signal

        if self.proc.returncode is not None:
            if self._status == "running":
                self._status = "stopped"
            return
        pid = self.proc.pid
        try:
            os.killpg(pid, signal.SIGKILL)
        except ProcessLookupError:
            self.proc.kill()
        try:
            await self.proc.wait()
        except (ProcessLookupError, ChildProcessError):
            # The group kill above already reaped it; there is nothing to wait
            # for. Any other failure is a real one and belongs to the caller.
            pass
        self._status = "stopped"

    async def snapshot(self) -> tuple[BackgroundStatus, str]:
        return self._status, "".join(self._chunks)

    def extend_timeout(self, seconds: int) -> None:
        self.timeout_seconds = seconds


class LocalProcessGroupRunner:
    """Shipped runner: a real process group, not a recorded handle.

    Production prefers a sandbox-worker runner; this class is the process-group
    implementation used where a live command is wanted, and the fallback when
    no sandbox manager is wired.
    """

    worker_id = "local-pg"

    async def spawn(
        self,
        command: str,
        *,
        timeout_seconds: int,
        session_id: str,
        tenant_id: str,
    ) -> LocalProcessGroupHandle:
        import asyncio
        from uuid import uuid4

        proc = await asyncio.create_subprocess_exec(
            "/bin/sh",
            "-c",
            command,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.STDOUT,
            start_new_session=True,
        )
        handle = LocalProcessGroupHandle(
            proc,
            start_token=f"pg-{proc.pid}-{uuid4().hex[:8]}",
            worker_id=self.worker_id,
            timeout_seconds=timeout_seconds,
        )
        handle.start_watchers()
        return handle


__all__ = [
    "TERMINAL_STATUSES",
    "AdoptDecision",
    "BackgroundPool",
    "BackgroundStatus",
    "BackgroundTask",
    "FakeHandle",
    "FakeRunner",
    "LocalProcessGroupHandle",
    "LocalProcessGroupRunner",
    "ProcessHandle",
    "ProcessRunner",
    "adopt_notice",
    "clip_output",
    "collect_wake",
    "compute_hard_timeout_seconds",
    "decide_foreground",
    "mark_orphaned_on_worker_death",
    "new_task_id",
    "pool_is_full",
    "reap_is_safe",
    "refuse_notify_when_disabled",
    "running_count",
]
