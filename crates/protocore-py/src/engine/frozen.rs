// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A container the engine hands out that a change in place could not reach:
//! a `dict` or `list` that reads as the pin's and refuses every change with
//! `UnbuiltError`, naming what it is and how to change it instead.
//!
//! The engine keeps some values as typed state and makes a Python object of
//! one each time it is read. Where that object is a mapping or a list inside
//! a value the engine owns (`engine._last_request_manifest`, a row of
//! `engine.profile_audit`, the `attributes` of a span the engine holds, the
//! `reserved_result_ids` of an intent record in `engine.open_intents`), a
//! change made in it would change only the object, not the engine: such a
//! container is handed out read-only, so the change fails loudly rather than
//! being lost. It is a subclass of `dict` / `list`, so it reads, compares,
//! serialises and copies as one; a copy (`dict(x)`, `x.copy()`, `copy.copy`,
//! pickling) is a plain container the host may change and assign back.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use crate::surface::unbuilt::UnbuiltError;

const FROZEN_CODE: &std::ffi::CStr = cr#"
import copy as _copy


def _classes(unbuilt):
    def _refuse(self, *args, **kwargs):
        raise unbuilt(
            f"{self._owner} cannot change in place: the native engine keeps it as typed "
            "state and this object is a copy of it; assign a changed copy instead"
        )

    class _EngineDict(dict):
        """A mapping the engine owns, read-only."""

        __slots__ = ("_owner",)
        __setitem__ = __delitem__ = __ior__ = _refuse
        clear = pop = popitem = setdefault = update = _refuse

        def __copy__(self):
            return dict(self)

        def __deepcopy__(self, memo):
            return _copy.deepcopy(_thaw(self), memo)

        def __reduce_ex__(self, protocol):
            return (dict, (_thaw(self),))

    class _EngineList(list):
        """A list the engine owns, read-only."""

        __slots__ = ("_owner",)
        __setitem__ = __delitem__ = __iadd__ = __imul__ = _refuse
        append = extend = insert = pop = remove = clear = sort = reverse = _refuse

        def __copy__(self):
            return list(self)

        def __deepcopy__(self, memo):
            return _copy.deepcopy(_thaw(self), memo)

        def __reduce_ex__(self, protocol):
            return (list, (_thaw(self),))

    def _thaw(value):
        if isinstance(value, dict):
            return {key: _thaw(item) for key, item in value.items()}
        if isinstance(value, list):
            return [_thaw(item) for item in value]
        return value

    def freeze(value, owner):
        if isinstance(value, dict):
            made = _EngineDict({key: freeze(item, owner) for key, item in value.items()})
        elif isinstance(value, list):
            made = _EngineList(freeze(item, owner) for item in value)
        else:
            return value
        made._owner = owner
        return made

    return freeze
"#;

/// `freeze(value, owner)`: `value` with every `dict` and `list` in it
/// made read-only, the refusal naming `owner`.
fn freeze_function(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
    let function = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file = std::ffi::CString::new(file)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let module = PyModule::from_code(py, FROZEN_CODE, &file, c"protocore._rs._engine_frozen")?;
        Ok(module
            .getattr("_classes")?
            .call1((py.get_type::<UnbuiltError>(),))?
            .unbind())
    })?;
    Ok(function.bind(py))
}

/// `value` (a Python object made of the engine's state) with its mappings
/// and lists read-only; `owner` names it in the refusal
/// (`"protocore.runtime.query_engine.QueryEngine._last_request_manifest"`).
pub(crate) fn freeze<'py>(value: Bound<'py, PyAny>, owner: &str) -> PyResult<Bound<'py, PyAny>> {
    if !value.is_instance_of::<PyDict>() && !value.is_instance_of::<PyList>() {
        return Ok(value);
    }
    let py = value.py();
    freeze_function(py)?.call1(PyTuple::new(
        py,
        [value, pyo3::types::PyString::new(py, owner).into_any()],
    )?)
}
