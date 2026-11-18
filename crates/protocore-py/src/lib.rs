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
mod types;

#[pymodule]
fn _rs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    // First: a panic of anything registered after this is a RuntimeError
    // that says where it happened.
    rt::panic::register(m)?;
    surface::namespace::publish(m, "protocore", "__version__", protocore::VERSION)?;
    m.add("UPSTREAM_COMMIT", protocore::UPSTREAM_COMMIT)?;
    surface::register(m)?;
    rt::register(m)?;
    compat::register(m)?;
    types::register(m)?;
    bind::register(m)?;
    engine::register(m)?;
    native_provider::register(m)?;
    // Last: every class registered above that the pin declares gets the
    // annotations its class body states.
    types::model_meta::declare_annotations(m)?;
    // Then the pin's signatures, on every class and function the
    // extension cannot state one for itself.
    surface::facade_signatures::apply(m)?;
    Ok(())
}
