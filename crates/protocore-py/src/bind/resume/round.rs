// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_this_round_messages(engine)` (`query.py:7631`) of
//! `protocore.runtime.query`:
//! the crate's round boundary over `engine.history` as the host holds it
//! (any object with a `history` sequence of messages). The round is the
//! host's own message objects, a new list as the reference's slice is.

use pyo3::prelude::*;
use pyo3::types::PyList;

use protocore::runtime::query::this_round_start;

use crate::bind::context_manager::common::messages_of;

/// `engine.history` and the index the round starts at.
fn round_of<'py>(engine: &Bound<'py, PyAny>) -> PyResult<(Bound<'py, PyAny>, usize)> {
    let history = engine.getattr("history")?;
    let messages = messages_of(&history)?;
    let start = this_round_start(messages.iter().map(|m| m.as_ref()));
    Ok((history, start))
}

#[pyfunction]
#[pyo3(name = "_this_round_messages")]
fn this_round_messages<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    let (history, start) = round_of(engine)?;
    let items: Vec<Bound<'py, PyAny>> = history.try_iter()?.skip(start).collect::<PyResult<_>>()?;
    PyList::new(engine.py(), items)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, "protocore.runtime.query")?;
    ns.add_function(wrap_pyfunction!(this_round_messages, &ns)?)?;
    Ok(())
}
