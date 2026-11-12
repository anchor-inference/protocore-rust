// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of constants, events and the leaf runtime modules.
//!
//! Each submodule publishes the names of one or two modules of the package
//! into the extension's namespace of that module
//! (`crate::surface::namespace`), and `export/facade/native.d/leaves.toml`
//! lists them. The enumerations (`EventName`, `EventType`, `LoopState`,
//! `ChainOperator`, `ToolArgumentSlot`) and the exceptions stay the facade's
//! Python classes, copied from the pin; the native code reads their members
//! from the facade module when it runs, never while the extension loads (the
//! facade imports the extension). A value built from those members
//! (`TERMINAL_STATES`) is published lazily, through the namespace's
//! `__getattr__`, at the point the facade module imports it.

use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyModule, PyTuple};

pub(crate) mod budgets;
mod chain_parser;

pub(crate) use budgets::{PyRunWorkLedger, PySubagentTreeBudget};
pub(crate) use chain_parser::slotted_frozen_error;
mod constants;
pub(crate) mod coro;
pub(crate) mod events;
mod loop_state;
mod tool_arguments;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    coro::register(m)?;
    constants::register(m)?;
    events::register(m)?;
    loop_state::register(m)?;
    chain_parser::register(m)?;
    tool_arguments::register(m)?;
    budgets::register(m)?;
    Ok(())
}

/// The package module `module` as it stands now: from `sys.modules` while it
/// is still being imported (the facade module asks the extension for a name
/// halfway through its own body), imported otherwise.
pub(crate) fn facade_module<'py>(py: Python<'py>, module: &str) -> PyResult<Bound<'py, PyAny>> {
    let modules = py.import("sys")?.getattr("modules")?;
    match modules.cast::<PyDict>()?.get_item(module)? {
        Some(found) => Ok(found),
        None => Ok(py.import(module)?.into_any()),
    }
}

/// `module.name` of the facade.
pub(crate) fn facade_attr<'py>(
    py: Python<'py>,
    module: &str,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    facade_module(py, module)?.getattr(name)
}

/// A builder of names the namespace answers on first access.
pub(crate) type LazyBuild = fn(Python<'_>, &str) -> PyResult<Option<Py<PyAny>>>;

/// Give the namespace of `qualname` a module `__getattr__` that builds a
/// name with `build` on first access and keeps it.
pub(crate) fn publish_lazy(
    m: &Bound<'_, PyModule>,
    qualname: &'static str,
    build: LazyBuild,
) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, qualname)?;
    let target: Py<PyModule> = ns.clone().unbind();
    let getattr = PyCFunction::new_closure(
        m.py(),
        Some(c"__getattr__"),
        None,
        move |args: &Bound<'_, PyTuple>,
              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let py = args.py();
            let name: String = args.get_item(0)?.extract()?;
            match build(py, &name)? {
                Some(value) => {
                    target.bind(py).setattr(name.as_str(), value.bind(py))?;
                    Ok(value)
                }
                None => Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                    "module 'protocore._rs{}' has no attribute '{name}'",
                    &qualname["protocore".len()..]
                ))),
            }
        },
    )?;
    ns.setattr("__getattr__", getattr)?;
    Ok(())
}

/// Give a function the module its pin counterpart reports.
pub(crate) fn add_function(
    ns: &Bound<'_, PyModule>,
    module: &str,
    function: Bound<'_, PyCFunction>,
) -> PyResult<()> {
    function.setattr("__module__", module)?;
    ns.add_function(function)
}
