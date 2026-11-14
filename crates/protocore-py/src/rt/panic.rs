// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a panic of native code is in Python.
//!
//! A panic never unwinds into the interpreter: PyO3 catches it at every
//! entry point it makes (a method, a getter, a slot, a function) and the
//! drive catches it around a turn ([`super::drive::launch`]). Either way the
//! host gets PyO3's `pyo3_runtime.PanicException`. PyO3 makes that class a
//! subclass of `BaseException`, which a host's `except Exception` (a
//! handler that isolates a failing call, a server's request guard) lets
//! through as if it were `KeyboardInterrupt`. Here it becomes a subclass of
//! `RuntimeError`, once, when the extension loads: one class object for
//! every entry point of this extension, so no entry point is left out.
//!
//! The message says where the panic happened: a panic hook (chained to the
//! one installed before) records, on the panicking thread, the panic's
//! message and its location; the class's `__init__` adds the location to
//! a message that is that panic's. The drive reads the record itself on the
//! thread that caught the turn's panic ([`message`]), since the exception
//! of a turn is made on another thread.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyTuple;

thread_local! {
    /// The last panic of this thread: its message and where it happened.
    static LAST: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

static HOOKED: AtomicBool = AtomicBool::new(false);

/// The message of a panic payload, as PyO3 makes it for `PanicException`.
pub(crate) fn payload_message(payload: &(dyn std::any::Any + Send)) -> Option<String> {
    if let Some(s) = payload.downcast_ref::<&str>() {
        Some((*s).to_string())
    } else {
        payload.downcast_ref::<String>().cloned()
    }
}

fn install_hook() {
    if HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(location) = info.location() {
            let message = payload_message(info.payload()).unwrap_or_default();
            let place = format!(
                "{}:{}:{}",
                location.file(),
                location.line(),
                location.column()
            );
            // A panic inside a borrow of the cell (a panic in this hook)
            // records nothing.
            LAST.with(|last| {
                if let Ok(mut last) = last.try_borrow_mut() {
                    *last = Some((message, place));
                }
            });
        }
        previous(info);
    }));
}

/// Where the last panic of this thread happened, when its message is
/// `message`; the record is taken.
fn take_place(message: &str) -> Option<String> {
    LAST.with(|last| {
        let mut last = last.try_borrow_mut().ok()?;
        match last.take() {
            Some((said, place)) if said == message || said.is_empty() => Some(place),
            other => {
                *last = other;
                None
            }
        }
    })
}

/// `message` with the place of the panic that said it, when it is the last
/// one of this thread: `"<message> (panicked at <file>:<line>:<column>)"`.
pub(crate) fn message(message: String) -> String {
    match take_place(&message) {
        Some(place) => format!("{message} (panicked at {place})"),
        None => message,
    }
}

/// `__init__` of `PanicException`: the place of the panic its message is.
#[pyfunction]
#[pyo3(signature = (*args))]
fn _panic_message(args: &Bound<'_, PyTuple>) -> PyResult<Py<PyAny>> {
    let py = args.py();
    if args.len() == 1
        && let Ok(text) = args.get_item(0)?.extract::<String>()
        && !text.contains(" (panicked at ")
    {
        return Ok(PyTuple::new(py, [message(text)])?.into_any().unbind());
    }
    Ok(args.clone().into_any().unbind())
}

/// Make `PanicException` a `RuntimeError` that says where it happened, and
/// record the place of every panic from now on.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    install_hook();
    let class = py.get_type::<pyo3::panic::PanicException>();
    let runtime_error = py.get_type::<PyRuntimeError>();
    if !class.is_subclass(&runtime_error)? {
        class.setattr("__bases__", (runtime_error.clone(),))?;
    }
    let make = pyo3::types::PyModule::from_code(
        py,
        c"def make(base, read):
    def __init__(self, *args):
        base.__init__(self, *read(*args))
    return __init__
",
        c"<protocore panic>",
        c"_protocore_panic",
    )?;
    let read = wrap_pyfunction!(_panic_message, m)?;
    let init = make.getattr("make")?.call1((runtime_error, read))?;
    class.setattr("__init__", init)?;
    Ok(())
}
