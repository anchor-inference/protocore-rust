// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine object as the crate's engine, for the bindings of the
//! modules that take an `engine` argument (`tool_deferral`, `soft_stop`,
//! `forced_terminal`, ...).
//!
//! The pin's tests hand those functions a real `QueryEngine`; on the wheel
//! that is a `QueryEngineCore` (or a subclass), and the functions run over
//! the crate engine under it: [`EngineView`] with the same `EngineSlots` the
//! turn reads, so what a function writes is what the next turn sees. Any
//! other object is refused with a `TypeError` naming its type.

use std::sync::Arc;

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;

use protocore::ports::engine_view::EngineView;
use protocore::runtime::query_engine::QueryEngine;

use super::core::QueryEngineCore;

/// The crate engine under the engine object `engine` (a handle, not a
/// copy). `AttributeError` for an object `QueryEngine.__new__` made
/// without `__init__`.
#[cfg_attr(
    not(feature = "rt-testing"),
    allow(
        dead_code,
        reason = "the shared entry of the bindings that take an engine argument; the \
                  tool_deferral bindings are its first callers"
    )
)]
pub(crate) fn native_engine(engine: &Bound<'_, PyAny>) -> PyResult<QueryEngine> {
    match engine.cast::<QueryEngineCore>() {
        Ok(core) => Ok(core.get().engine("engine")?.clone()),
        Err(_) => Err(PyTypeError::new_err(format!(
            "expected the native QueryEngine, got {}",
            engine.get_type().qualname()?
        ))),
    }
}

/// `engine` as the crate's [`EngineView`].
#[cfg_attr(
    not(feature = "rt-testing"),
    allow(
        dead_code,
        reason = "the shared entry of the bindings that take an engine argument; the \
                  tool_deferral bindings are its first callers"
    )
)]
pub(crate) fn engine_view(engine: &Bound<'_, PyAny>) -> PyResult<Arc<dyn EngineView>> {
    Ok(native_engine(engine)?.view())
}

/// What [`_engine_view_probe`] reads off a view.
#[cfg(feature = "rt-testing")]
type ViewProbe = (String, Option<String>, Option<Vec<String>>, bool);

/// For the binding's tests: what the view of `engine` reads -
/// `(effective_model_name, latest user message text or None, the
/// subagent allowlist)` - and whether it is the engine the object holds.
#[cfg(feature = "rt-testing")]
#[pyfunction]
pub(crate) fn _engine_view_probe(engine: &Bound<'_, PyAny>) -> PyResult<ViewProbe> {
    let view = engine_view(engine)?;
    let same = std::ptr::eq(native_engine(engine)?.view().slots(), view.slots());
    Ok((
        view.effective_model_name(),
        view.latest_user_message().map(|m| m.text()),
        view.effective_subagent_tool_allowlist(),
        same,
    ))
}
