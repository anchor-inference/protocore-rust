// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.tool_roles.ToolRoleMap` as a Python object, with
//! `EMPTY_TOOL_ROLE_MAP` and `narrow_tool_capabilities`.
//!
//! The map itself is `protocore::contracts::tool_roles::ToolRoleMap`. The two
//! enumerations stay the facade's Python `StrEnum`s (`ToolRole`,
//! `ToolArgumentSlot`, copied from the pin): the map takes their members, or
//! their values as text, and hands back members of those same classes, so
//! `ToolRole.reads_path in m.roles_of("Read")` and `m.roles["Read"] ==
//! frozenset({ToolRole.reads_path})` read as they do on the reference. `roles`
//! and `argument_aliases` are read-only mappings, as the reference's
//! `MappingProxyType`s are; equality compares the two mappings; the map is
//! unhashable, like the reference's frozen dataclass over two mapping proxies.

use protocore::contracts::tool_roles::{
    BYTE_PRODUCING_ROLES, REPEAT_SAFE_ROLES, STATE_CHANGING_ROLES, ToolArgumentSlot, ToolRole,
    ToolRoleMap, WORKSPACE_INSPECTION_ROLES, WORKSPACE_MUTATION_ROLES, narrow_tool_capabilities,
};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyFrozenSet, PyString, PyTuple, PyType};

const MODULE: &str = "protocore.contracts.tool_roles";

static TOOL_ROLE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static ARGUMENT_SLOT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// The facade's enumeration class `name`, read from its module on first use
/// (the module imports this extension, so it cannot be read at load time).
fn enumeration<'py>(
    py: Python<'py>,
    cell: &'static PyOnceLock<Py<PyAny>>,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let class = cell.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        Ok(py.import(MODULE)?.getattr(name)?.unbind())
    })?;
    Ok(class.bind(py).clone())
}

fn role_member<'py>(py: Python<'py>, role: ToolRole) -> PyResult<Bound<'py, PyAny>> {
    enumeration(py, &TOOL_ROLE, "ToolRole")?.call1((role.as_str(),))
}

fn slot_member<'py>(py: Python<'py>, slot: ToolArgumentSlot) -> PyResult<Bound<'py, PyAny>> {
    enumeration(py, &ARGUMENT_SLOT, "ToolArgumentSlot")?.call1((slot.as_str(),))
}

/// The text of a `StrEnum` member or of a plain string; `None` for anything
/// else.
fn text_of(value: &Bound<'_, PyAny>) -> Option<String> {
    value
        .cast::<PyString>()
        .ok()
        .and_then(|text| text.to_str().ok().map(str::to_owned))
}

/// A role being asked about: anything that is not one is held by no name.
fn asked_role(value: &Bound<'_, PyAny>) -> Option<ToolRole> {
    text_of(value).and_then(|text| ToolRole::from_value(&text))
}

/// A role being declared: anything that is not one is refused.
fn declared_role(value: &Bound<'_, PyAny>) -> PyResult<ToolRole> {
    asked_role(value).ok_or_else(|| {
        PyValueError::new_err(format!(
            "{} is not a ToolRole",
            value
                .repr()
                .map(|r| r.to_string())
                .unwrap_or_else(|_| "?".into())
        ))
    })
}

fn declared_slot(value: &Bound<'_, PyAny>) -> PyResult<ToolArgumentSlot> {
    text_of(value)
        .and_then(|text| ToolArgumentSlot::from_value(&text))
        .ok_or_else(|| {
            PyValueError::new_err(format!(
                "{} is not a ToolArgumentSlot",
                value
                    .repr()
                    .map(|r| r.to_string())
                    .unwrap_or_else(|_| "?".into())
            ))
        })
}

/// A name being asked about: `None`, an empty name and anything that is not
/// text are held by no role.
fn asked_name(value: Option<&Bound<'_, PyAny>>) -> Option<String> {
    value.and_then(text_of)
}

/// `{str(name): frozenset(roles)}` of the reference, over any mapping.
fn read_roles(roles: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<(String, Vec<ToolRole>)>> {
    let mut out = Vec::new();
    let Some(roles) = roles.filter(|r| !r.is_none()) else {
        return Ok(out);
    };
    for entry in roles.call_method0("items")?.try_iter()? {
        let (name, held): (Bound<'_, PyAny>, Bound<'_, PyAny>) = entry?.extract()?;
        let mut declared = Vec::new();
        for role in held.try_iter()? {
            declared.push(declared_role(&role?)?);
        }
        out.push((name.str()?.to_str()?.to_owned(), declared));
    }
    Ok(out)
}

/// `{slot: tuple(dict.fromkeys(names))}` of the reference, over any mapping.
fn read_aliases(
    aliases: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<(ToolArgumentSlot, Vec<String>)>> {
    let mut out = Vec::new();
    let Some(aliases) = aliases.filter(|a| !a.is_none()) else {
        return Ok(out);
    };
    for entry in aliases.call_method0("items")?.try_iter()? {
        let (slot, names): (Bound<'_, PyAny>, Bound<'_, PyAny>) = entry?.extract()?;
        let mut spelled = Vec::new();
        for name in names.try_iter()? {
            spelled.push(name?.extract::<String>()?);
        }
        out.push((declared_slot(&slot)?, spelled));
    }
    Ok(out)
}

fn read_only(mapping: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let py = mapping.py();
    Ok(py
        .import("types")?
        .getattr("MappingProxyType")?
        .call1((mapping,))?
        .unbind())
}

fn frozen_roles<'py>(
    py: Python<'py>,
    roles: impl IntoIterator<Item = ToolRole>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    let members = roles
        .into_iter()
        .map(|role| role_member(py, role))
        .collect::<PyResult<Vec<_>>>()?;
    PyFrozenSet::new(py, &members)
}

/// The dataclass fields of `ToolRoleMap`, in order.
const ROLE_MAP_FIELDS: [&str; 2] = ["roles", "argument_aliases"];

/// The host's statement of what its tools do, as the runtime sees it.
#[pyclass(
    frozen,
    name = "ToolRoleMap",
    module = "protocore.contracts.tool_roles"
)]
pub struct PyToolRoleMap {
    pub(crate) inner: ToolRoleMap,
}

#[pymethods]
impl PyToolRoleMap {
    #[new]
    #[pyo3(signature = (roles=None, argument_aliases=None))]
    fn new(
        roles: Option<&Bound<'_, PyAny>>,
        argument_aliases: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: ToolRoleMap::declare(read_roles(roles)?, read_aliases(argument_aliases)?),
        })
    }

    /// Build a map from a host's declarations, normalising the containers.
    #[classmethod]
    #[pyo3(signature = (roles=None, *, argument_aliases=None))]
    fn declare(
        _cls: &Bound<'_, PyType>,
        roles: Option<&Bound<'_, PyAny>>,
        argument_aliases: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Self::new(roles, argument_aliases)
    }

    /// The same map plus one more tool.
    #[pyo3(signature = (name, *roles))]
    fn with_tool(&self, name: &Bound<'_, PyAny>, roles: &Bound<'_, PyTuple>) -> PyResult<Self> {
        let declared = roles
            .iter()
            .map(|role| declared_role(&role))
            .collect::<PyResult<Vec<_>>>()?;
        let name = name.str()?.to_str()?.to_owned();
        Ok(Self {
            inner: self.inner.with_tool(&name, declared),
        })
    }

    #[getter]
    fn roles(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for (name, held) in self.inner.roles() {
            out.set_item(name, frozen_roles(py, held.iter().copied())?)?;
        }
        read_only(&out)
    }

    #[getter]
    fn argument_aliases(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for (slot, names) in self.inner.argument_aliases() {
            out.set_item(slot_member(py, slot)?, PyTuple::new(py, names)?)?;
        }
        read_only(&out)
    }

    #[pyo3(signature = (name))]
    fn roles_of<'py>(
        &self,
        py: Python<'py>,
        name: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyFrozenSet>> {
        let name = asked_name(name);
        frozen_roles(py, self.inner.roles_of(name.as_deref()))
    }

    fn has_role(&self, name: Option<&Bound<'_, PyAny>>, role: &Bound<'_, PyAny>) -> bool {
        let name = asked_name(name);
        asked_role(role).is_some_and(|role| self.inner.has_role(name.as_deref(), role))
    }

    fn has_any_role(
        &self,
        name: Option<&Bound<'_, PyAny>>,
        roles: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let name = asked_name(name);
        let mut asked = Vec::new();
        for role in roles.try_iter()? {
            asked.extend(asked_role(&role?));
        }
        Ok(self.inner.has_any_role(name.as_deref(), &asked))
    }

    /// Every declared name carrying at least one of `roles`.
    #[pyo3(signature = (*roles))]
    fn names_with<'py>(
        &self,
        py: Python<'py>,
        roles: &Bound<'py, PyTuple>,
    ) -> PyResult<Bound<'py, PyFrozenSet>> {
        let asked: Vec<ToolRole> = roles.iter().filter_map(|r| asked_role(&r)).collect();
        PyFrozenSet::new(py, self.inner.names_with(&asked))
    }

    /// The one name in `role`, or `None` when there is not exactly one.
    fn sole_name(&self, role: &Bound<'_, PyAny>) -> Option<String> {
        asked_role(role).and_then(|role| self.inner.sole_name(role))
    }

    /// Every spelling the host accepts for `slot`, in priority order.
    fn aliases<'py>(
        &self,
        py: Python<'py>,
        slot: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let slot = text_of(slot).and_then(|text| ToolArgumentSlot::from_value(&text));
        match slot {
            Some(slot) => PyTuple::new(py, self.inner.aliases(slot)),
            None => Ok(PyTuple::empty(py)),
        }
    }

    fn __bool__(&self) -> bool {
        self.inner.is_declared()
    }

    fn __richcmp__(&self, other: &Bound<'_, PyAny>, op: CompareOp) -> Py<PyAny> {
        let py = other.py();
        let Ok(other) = other.cast::<PyToolRoleMap>() else {
            return py.NotImplemented();
        };
        let equal = self.inner == other.get().inner;
        match op {
            CompareOp::Eq => equal
                .into_pyobject(py)
                .map(|b| b.to_owned().into_any().unbind()),
            CompareOp::Ne => (!equal)
                .into_pyobject(py)
                .map(|b| b.to_owned().into_any().unbind()),
            _ => Ok(py.NotImplemented()),
        }
        .unwrap_or_else(|_| py.NotImplemented())
    }

    /// Unhashable, like the reference: a frozen dataclass hashes its fields,
    /// and a mapping proxy hashes the dict it shows, which has no hash.
    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        Err(crate::types::interpreter::unhashable_dict(py))
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(crate::bind::leaves::slotted_frozen_error(
            py,
            "ToolRoleMap",
            name,
            &ROLE_MAP_FIELDS,
            false,
        ))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(crate::bind::leaves::slotted_frozen_error(
            py,
            "ToolRoleMap",
            name,
            &ROLE_MAP_FIELDS,
            true,
        ))
    }

    /// `copy.copy` keeps the two mappings, as the slotted dataclass's
    /// `__reduce_ex__` state does.
    fn __copy__(slf: &Bound<'_, Self>) -> Self {
        Self {
            inner: slf.get().inner.clone(),
        }
    }

    /// Neither pickles nor deep-copies, like the reference: its fields are
    /// mapping proxies, which `pickle` and `copy.deepcopy` refuse.
    #[pyo3(signature = (memo=None))]
    fn __deepcopy__(&self, memo: Option<&Bound<'_, PyAny>>) -> PyResult<()> {
        let _ = memo;
        Err(PyTypeError::new_err("cannot pickle 'mappingproxy' object"))
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let roles = slf.getattr("roles")?.repr()?;
        let aliases = slf.getattr("argument_aliases")?.repr()?;
        Ok(format!(
            "ToolRoleMap(roles={roles}, argument_aliases={aliases})"
        ))
    }

    fn __reduce__(&self) -> PyResult<()> {
        Err(PyTypeError::new_err("cannot pickle 'mappingproxy' object"))
    }

    #[classattr]
    fn __match_args__() -> (&'static str, &'static str) {
        (ROLE_MAP_FIELDS[0], ROLE_MAP_FIELDS[1])
    }
}

/// The subset of `offered` a narrower context may keep.
#[pyfunction]
#[pyo3(name = "narrow_tool_capabilities", signature = (offered, *, roles, withhold=None))]
fn py_narrow_tool_capabilities<'py>(
    py: Python<'py>,
    offered: &Bound<'py, PyAny>,
    roles: &Bound<'py, PyToolRoleMap>,
    withhold: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    let mut names = Vec::new();
    for name in offered.try_iter()? {
        names.push(name?.extract::<String>()?);
    }
    let withheld = match withhold {
        None => vec![ToolRole::NeverDelegated],
        Some(withhold) => {
            let mut asked = Vec::new();
            for role in withhold.try_iter()? {
                asked.extend(asked_role(&role?));
            }
            asked
        }
    };
    PyFrozenSet::new(
        py,
        narrow_tool_capabilities(names, &roles.get().inner, &withheld),
    )
}

/// A set of roles as the reference states it: a `frozenset` of the facade's
/// `ToolRole` members.
fn role_set<'py>(py: Python<'py>, roles: &[ToolRole]) -> PyResult<Bound<'py, PyFrozenSet>> {
    let members = roles
        .iter()
        .map(|role| role_member(py, *role))
        .collect::<PyResult<Vec<_>>>()?;
    PyFrozenSet::new(py, members)
}

/// `{str(name): frozenset(roles)}` behind a read-only view, as the reference's
/// `_freeze_roles` does it.
#[pyfunction]
#[pyo3(name = "_freeze_roles")]
fn py_freeze_roles<'py>(
    py: Python<'py>,
    declarations: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let frozen = PyDict::new(py);
    for entry in declarations.call_method0("items")?.try_iter()? {
        let (name, roles): (Bound<'_, PyAny>, Bound<'_, PyAny>) = entry?.extract()?;
        frozen.set_item(
            name.str()?,
            PyFrozenSet::new(py, roles.try_iter()?.collect::<PyResult<Vec<_>>>()?)?,
        )?;
    }
    py.import("types")?
        .getattr("MappingProxyType")?
        .call1((frozen,))
}

/// `{slot: tuple(dict.fromkeys(names))}` behind a read-only view, as the
/// reference's `_freeze_aliases` does it.
#[pyfunction]
#[pyo3(name = "_freeze_aliases")]
fn py_freeze_aliases<'py>(
    py: Python<'py>,
    declarations: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let frozen = PyDict::new(py);
    let from_keys = py.get_type::<PyDict>().getattr("fromkeys")?;
    for entry in declarations.call_method0("items")?.try_iter()? {
        let (slot, names): (Bound<'_, PyAny>, Bound<'_, PyAny>) = entry?.extract()?;
        let unique = from_keys.call1((names,))?;
        frozen.set_item(
            slot,
            PyTuple::new(py, unique.try_iter()?.collect::<PyResult<Vec<_>>>()?)?,
        )?;
    }
    py.import("types")?
        .getattr("MappingProxyType")?
        .call1((frozen,))
}

/// The role sets, which hold the facade's enumeration members and so are made
/// on first access, once the module that defines the enumeration is loaded.
fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    let roles: &[ToolRole] = match name {
        "WORKSPACE_MUTATION_ROLES" => &WORKSPACE_MUTATION_ROLES,
        "BYTE_PRODUCING_ROLES" => &BYTE_PRODUCING_ROLES,
        "WORKSPACE_INSPECTION_ROLES" => &WORKSPACE_INSPECTION_ROLES,
        "REPEAT_SAFE_ROLES" => &REPEAT_SAFE_ROLES,
        "STATE_CHANGING_ROLES" => &STATE_CHANGING_ROLES,
        _ => return Ok(None),
    };
    Ok(Some(role_set(py, roles)?.into_any().unbind()))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyToolRoleMap>()?;
    ns.add(
        "EMPTY_TOOL_ROLE_MAP",
        Py::new(
            m.py(),
            PyToolRoleMap {
                inner: ToolRoleMap::default(),
            },
        )?,
    )?;
    let narrow = wrap_pyfunction!(py_narrow_tool_capabilities, &ns)?;
    narrow.setattr("__module__", MODULE)?;
    ns.add_function(narrow)?;
    for function in [
        wrap_pyfunction!(py_freeze_roles, &ns)?,
        wrap_pyfunction!(py_freeze_aliases, &ns)?,
    ] {
        function.setattr("__module__", MODULE)?;
        ns.add_function(function)?;
    }
    crate::bind::leaves::publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
