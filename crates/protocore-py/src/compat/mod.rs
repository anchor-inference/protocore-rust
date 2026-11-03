// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python objects of the host adapted to the crate's ports.
//!
//! * [`host`] - a host object and how a port calls it: async methods in the
//!   consumer's task (the trampoline), sync methods through the trampoline
//!   or, for an object marked [`thread_safe`], on the worker; [`Shape`] - one
//!   call, by the pin's names;
//! * [`convert`] - the values crossing a call;
//! * [`stream`] - an async iterator of the host as a `PortStream`, without
//!   prefetch;
//! * [`ports`] - an adapter per port of the crate;
//! * [`native`] - the registry of native classes implementing a port and
//!   the routing of a native or partial port; [`detect`] - which lane an
//!   object takes (native, partial, compat);
//! * `testing` - a stub engine over an `ArcSwap<Ports>` and a native port
//!   class for the binding's own tests (feature `rt-testing`).
//!
//! Published in `protocore._rs.native`: `thread_safe` and `compat_info()`
//! (what the adapters did in this process), and in `protocore._rs.compat`:
//! `call_shapes()` (every call the adapters make, by the pin's names).
//!
//! [`Shape`]: host::Shape

// The engine's turns reach the adapters once the engine lands; until then
// the stub engine of `testing` is their only caller.
#![cfg_attr(
    not(feature = "rt-testing"),
    allow(
        dead_code,
        reason = "the engine's turns use the adapters once they land"
    )
)]

use std::sync::atomic::Ordering;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use crate::surface::namespace::module;

pub(crate) mod convert;
pub(crate) mod detect;
pub(crate) mod host;
pub(crate) mod native;
pub(crate) mod ports;
pub(crate) mod stream;
#[cfg(feature = "rt-testing")]
pub(crate) mod testing;
pub(crate) mod thread_safe;

/// Every call the adapters make: `(protocol, method, kind, positional,
/// keywords)`, by the pin's names.
#[pyfunction]
fn call_shapes(py: Python<'_>) -> PyResult<Bound<'_, PyList>> {
    let out = PyList::empty(py);
    for shape in ports::all_shapes() {
        out.append(PyTuple::new(
            py,
            [
                shape.protocol.into_pyobject(py)?.into_any(),
                shape.method.into_pyobject(py)?.into_any(),
                shape.kind.as_str().into_pyobject(py)?.into_any(),
                PyTuple::new(py, shape.pos)?.into_any(),
                PyTuple::new(py, shape.kw)?.into_any(),
            ],
        )?)?;
    }
    Ok(out)
}

/// Every Protocol of the pin a host object can stand in for.
#[pyfunction]
fn port_protocols() -> Vec<&'static str> {
    detect::PORTS.iter().map(|(p, _)| *p).collect()
}

/// What the adapters did in this process.
#[pyfunction]
fn compat_info(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let d = PyDict::new(py);
    let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    d.set_item("async_calls", get(&host::ASYNC_CALLS))?;
    d.set_item("sync_trampoline_calls", get(&host::SYNC_TRAMPOLINE_CALLS))?;
    d.set_item("sync_thread_safe_calls", get(&host::SYNC_THREAD_SAFE_CALLS))?;
    d.set_item("partial_native_calls", get(&detect::PARTIAL_NATIVE_CALLS))?;
    d.set_item("partial_host_calls", get(&detect::PARTIAL_HOST_CALLS))?;
    d.set_item("made_native", get(&detect::MADE_NATIVE))?;
    d.set_item("made_partial", get(&detect::MADE_PARTIAL))?;
    d.set_item("made_compat", get(&detect::MADE_COMPAT))?;
    Ok(d)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let native = module(m, "protocore.native")?;
    native.add_function(wrap_pyfunction!(thread_safe::thread_safe, &native)?)?;
    native.add_function(wrap_pyfunction!(compat_info, &native)?)?;
    let ns = module(m, "protocore.compat")?;
    ns.add_function(wrap_pyfunction!(call_shapes, &ns)?)?;
    ns.add_function(wrap_pyfunction!(port_protocols, &ns)?)?;
    #[cfg(feature = "rt-testing")]
    testing::register(&native)?;
    Ok(())
}
