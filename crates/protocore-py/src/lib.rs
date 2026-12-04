// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore._rs` — PyO3 extension for the drop-in Python package.
//!
//! The binding is laid out by what it does: `rt` runs the native turn on the
//! host's event loop, `compat` adapts host objects to the crate's ports,
//! `types` makes native types Python objects, `bind` gives the crate's
//! modules their Python names, `engine` is `QueryEngine` as a Python object,
//! and `surface` is what the facade reads besides the bound types. Each
//! subtree registers its own names.

use pyo3::prelude::*;

mod bind;
mod compat;
mod engine;
mod gc;
mod log_bridge;
mod native_provider;
mod rt;
mod surface;
mod symbols;
mod types;

/// The interpreter the crate's text analysis answers as (a test aid).
#[cfg(feature = "rt-testing")]
#[pyfunction]
fn _text_analysis_python_minor() -> u32 {
    protocore::runtime::text_analysis::python_minor()
}

#[pymodule]
fn _rs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    // First: a panic of anything registered after this is a RuntimeError
    // that says where it happened.
    rt::panic::register(m)?;
    // Before anything analyses text: the text analysis answers as the
    // running interpreter (its Unicode database, its `re`).
    let minor: u32 = m
        .py()
        .import("sys")?
        .getattr("version_info")?
        .getattr("minor")?
        .extract()?;
    protocore::runtime::text_analysis::set_python_minor(minor);
    #[cfg(feature = "rt-testing")]
    m.add_function(wrap_pyfunction!(_text_analysis_python_minor, m)?)?;
    surface::namespace::publish(m, "protocore", "__version__", protocore::VERSION)?;
    m.add("UPSTREAM_COMMIT", protocore::UPSTREAM_COMMIT)?;
    surface::register(m)?;
    rt::register(m)?;
    compat::register(m)?;
    types::register(m)?;
    bind::register(m)?;
    engine::register(m)?;
    native_provider::register(m)?;
    // Once every class is: the private steps of a pin class its native
    // class does not call are refused where a host would redefine them.
    surface::unbuilt::overrides::install(m)?;
    // Last: every class registered above that the pin declares gets the
    // annotations its class body states.
    types::model_meta::declare_annotations(m)?;
    // Then the pin's signatures, on every class and function the
    // extension cannot state one for itself.
    surface::facade_signatures::apply(m)?;
    Ok(())
}
