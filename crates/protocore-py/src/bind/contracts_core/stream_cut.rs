// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The notice of a stream cut (`protocore.contracts.llm`: `stream_cut_notice`,
//! `closing_as_stream_cut` and their private parts).
//!
//! The reference binds the notice to the task that closes the stream through a
//! `ContextVar` and `asyncio.current_task()`: a provider written in Python
//! reads it in the `finally` or `except GeneratorExit` of its generator, which
//! runs in the context of the task that closes it. The two functions are
//! therefore the reference's own, over the interpreter's context machinery,
//! and run in the module this file builds; the loop closes a host's stream
//! through [`close_as_cut`] so that its provider sees the notice
//! ([`crate::compat::stream`]) and a native provider's stream, closed by the
//! host's loop, reads it ([`current_notice`]).

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

const MODULE: &str = "protocore.contracts.llm";

const SOURCE: &str = r#"
from __future__ import annotations

import asyncio
from collections.abc import Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from typing import Any

_STREAM_CUT: ContextVar[StreamCutNotice | None] = ContextVar("protocore_stream_cut", default=None)
_CLOSED: Any = object()


def _running_task() -> Any:
    try:
        return asyncio.current_task()
    except RuntimeError:
        return None


def stream_cut_notice() -> StreamCutNotice | None:
    """The notice of the stream cut being closed now, or ``None`` for any other close.

    Only the task that is closing the stream gets it: a task started while the
    notice is set (a finaliser, a task a host callback spawns) inherits the
    context but is not the closer, and sees ``None``.
    """
    notice = _STREAM_CUT.get()
    if notice is None or notice._closer is not _running_task():
        return None
    return notice


@contextmanager
def closing_as_stream_cut(notice: StreamCutNotice) -> Iterator[StreamCutNotice]:
    """Make ``notice`` the one :func:`stream_cut_notice` returns while the block runs.

    The block closes the stream: a generator's ``finally`` and ``except
    GeneratorExit`` run in the context of the task that closes it, which is
    the task that runs the block. The notice is bound to that task and the
    variable is reset on leaving the block.
    """
    notice._closer = _running_task()
    token = _STREAM_CUT.set(notice)
    try:
        yield notice
    finally:
        _STREAM_CUT.reset(token)
        notice._closer = _CLOSED


async def close_as_cut(iterator: Any, notice_class: Any, finish_reason: Any) -> Any:
    notice = notice_class()
    notice.finish_reason = finish_reason
    aclose = getattr(iterator, "aclose", None)
    if aclose is not None:
        with closing_as_stream_cut(notice):
            await aclose()
    return notice.usage, notice.estimated
"#;

static HELPERS: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

/// The module the functions run in, built once.
fn helpers(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    Ok(HELPERS
        .get_or_try_init(py, || -> PyResult<Py<PyModule>> {
            let source = std::ffi::CString::new(SOURCE)
                .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
            let module = PyModule::from_code(
                py,
                &source,
                c"<protocore._rs: stream cut>",
                c"protocore._rs_stream_cut",
            )?;
            module.delattr("__file__")?;
            for name in [
                "stream_cut_notice",
                "closing_as_stream_cut",
                "_running_task",
            ] {
                let function = module.getattr(name)?;
                function.setattr("__module__", MODULE)?;
            }
            Ok(module.unbind())
        })?
        .bind(py))
}

/// The notice of the stream cut the running task is closing, `None` for any
/// other close (`stream_cut_notice()`).
pub(crate) fn current_notice(py: Python<'_>) -> PyResult<Option<Bound<'_, PyAny>>> {
    let notice = helpers(py)?.getattr("stream_cut_notice")?.call0()?;
    Ok((!notice.is_none()).then_some(notice))
}

/// The coroutine that closes `iterator` as a stream cut: it makes a notice
/// that says how the loop finishes the message (`finish_reason`), closes the
/// iterator under it and answers `(usage, estimated)` of what the provider
/// recorded on it.
pub(crate) fn close_as_cut<'py>(
    py: Python<'py>,
    iterator: &Bound<'py, PyAny>,
    finish_reason: Option<&str>,
) -> PyResult<Bound<'py, PyAny>> {
    let class = crate::bind::leaves::facade_attr(py, MODULE, "StreamCutNotice")?;
    helpers(py)?
        .getattr("close_as_cut")?
        .call1((iterator, class, finish_reason))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let module = helpers(py)?;
    for name in [
        "_STREAM_CUT",
        "_CLOSED",
        "_running_task",
        "stream_cut_notice",
        "closing_as_stream_cut",
    ] {
        crate::surface::namespace::publish(m, MODULE, name, module.getattr(name)?)?;
    }
    Ok(())
}
