// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The values an engine holds for attributes its state cannot hold.
//!
//! The pin's engine takes any value on any attribute. The native engine keeps
//! its attributes as typed state, so a value of another type (a test's
//! `_Poison`, an object where the pin keeps a bool, a value of a pin attribute
//! the native engine does not model, a list item the state's list cannot
//! hold) is kept here, as the host's own object: reading the attribute gives
//! it back, `del` and an assignment of a value the state can hold take it
//! out, and a re-arm - which starts every attribute it does not preserve
//! over - lets go of all but the preserved ones.
//!
//! While a value is held, the native engine is not used where it would read
//! it: a value of an attribute the turn reads refuses every use of the
//! engine through the engine object (`QueryEngineCore::engine`); a value of
//! one of the run's continuity records ([`SNAPSHOT_ONLY`], which only the
//! snapshot reads) refuses the snapshot. Each refusal is `UnbuiltError`
//! naming the held attributes. The checks are atomic loads; an engine with
//! nothing held pays nothing else.

use std::sync::atomic::{AtomicUsize, Ordering};

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyDict;

use crate::surface::unbuilt::UnbuiltError;

/// The run's continuity records: lists the caller owns and reads back that
/// no part of the native turn reads, only the snapshot.
pub(crate) const SNAPSHOT_ONLY: &[&str] = &[
    "active_rule_paths",
    "discovered_rules",
    "session_grants",
    "profile_audit",
    "usage_rows",
    "lanes",
    "spans",
    "last_heartbeat_ms",
];

/// What is held for an attribute the host deleted (`del engine._steer_queue`):
/// the attribute is gone, as the pin's is, until the host assigns it again.
/// A deleted name reads as `AttributeError`, is not listed by `dir`, and
/// refuses every use of the engine that would read it, the way the pin's
/// engine raises when its turn or its snapshot reads the missing attribute.
pub(crate) fn deleted_marker(py: Python<'_>) -> PyResult<&Py<PyAny>> {
    static MARKER: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    MARKER.get_or_try_init(py, || {
        Ok(py.import("builtins")?.getattr("object")?.call0()?.unbind())
    })
}

/// Whether `value`, held for an attribute, says the attribute was deleted.
pub(crate) fn is_deleted(py: Python<'_>, value: &Bound<'_, PyAny>) -> bool {
    deleted_marker(py).is_ok_and(|marker| marker.bind(py).is(value))
}

/// The uses of the engine that read the continuity records too.
fn reads_records(entry: &str) -> bool {
    entry.contains("snapshot")
}

pub(crate) struct Held {
    /// By attribute name.
    values: Py<PyDict>,
    /// How many values are held.
    all: AtomicUsize,
    /// How many of them are of attributes the turn reads.
    turn: AtomicUsize,
}

impl Held {
    pub(crate) fn new(py: Python<'_>) -> Self {
        Self {
            values: PyDict::new(py).unbind(),
            all: AtomicUsize::new(0),
            turn: AtomicUsize::new(0),
        }
    }

    /// The values by attribute name (for the collector).
    pub(crate) fn values(&self) -> &Py<PyDict> {
        &self.values
    }

    /// Whether the use `entry` of the engine is refused.
    pub(crate) fn refuses(&self, entry: &str) -> bool {
        self.turn.load(Ordering::Acquire) != 0
            || (self.all.load(Ordering::Acquire) != 0 && reads_records(entry))
    }

    /// The names held as deleted.
    pub(crate) fn deleted(&self, py: Python<'_>) -> Vec<String> {
        if self.all.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        self.values
            .bind(py)
            .iter()
            .filter(|(_, value)| is_deleted(py, value))
            .filter_map(|(name, _)| name.extract().ok())
            .collect()
    }

    /// The error of the use `entry` while values are held: the pin's
    /// `AttributeError` for an attribute the host deleted, else the
    /// `UnbuiltError` naming the attributes held.
    pub(crate) fn refusal(&self, py: Python<'_>, entry: &str) -> PyErr {
        if let Some(name) = self.deleted(py).into_iter().next() {
            return pyo3::exceptions::PyAttributeError::new_err(format!(
                "'QueryEngine' object has no attribute '{name}'"
            ));
        }
        let names: Vec<String> = self.values.bind(py).keys().extract().unwrap_or_default();
        UnbuiltError::new_err(format!(
            "{}.QueryEngine.{entry} with {} set to a value the native engine cannot hold is \
             not built yet: the native engine keeps these attributes as typed state",
            super::MODULE,
            names.join(", ")
        ))
    }

    /// The value held for `name`, if one is.
    pub(crate) fn value(&self, py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
        if self.all.load(Ordering::Acquire) == 0 {
            return Ok(None);
        }
        Ok(self.values.bind(py).get_item(name)?.map(Bound::unbind))
    }

    /// Whether a value is held for `name`.
    pub(crate) fn holds(&self, py: Python<'_>, name: &str) -> PyResult<bool> {
        Ok(self.value(py, name)?.is_some())
    }

    fn recount(&self, py: Python<'_>) -> PyResult<()> {
        let values = self.values.bind(py);
        let names: Vec<String> = values.keys().extract()?;
        let turn = names
            .iter()
            .filter(|n| !SNAPSHOT_ONLY.contains(&n.as_str()))
            .count();
        self.turn.store(turn, Ordering::Release);
        self.all.store(names.len(), Ordering::Release);
        Ok(())
    }

    pub(crate) fn hold(
        &self,
        py: Python<'_>,
        name: &str,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.values.bind(py).set_item(name, value)?;
        self.recount(py)
    }

    /// Let go of the value held for `name`; whether one was.
    pub(crate) fn unhold(&self, py: Python<'_>, name: &str) -> PyResult<bool> {
        if self.all.load(Ordering::Acquire) == 0 {
            return Ok(false);
        }
        let was = self.values.bind(py).del_item(name).is_ok();
        self.recount(py)?;
        Ok(was)
    }

    /// Let go of every held value but the ones of `keep`.
    pub(crate) fn unhold_all_but(&self, py: Python<'_>, keep: &[&str]) -> PyResult<()> {
        if self.all.load(Ordering::Acquire) == 0 {
            return Ok(());
        }
        let values = self.values.bind(py);
        let names: Vec<String> = values.keys().extract()?;
        for name in names.iter().filter(|n| !keep.contains(&n.as_str())) {
            values.del_item(name)?;
        }
        self.recount(py)
    }
}
