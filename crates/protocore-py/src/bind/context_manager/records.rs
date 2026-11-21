// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The dataclasses of `protocore.runtime.context.session_compaction`.
//!
//! Each is the pin's frozen dataclass as a native class: the fields as the
//! caller gave them, an `__init__` that binds positional and keyword
//! arguments the way a generated dataclass `__init__` does, equality and
//! hashing over the fields, the dataclass `repr`, `FrozenInstanceError` on
//! assignment, and the attributes `dataclasses` reads (`fields`, `replace`,
//! `asdict`, `__match_args__`). The logic they carry (`rules`, `words_for`,
//! `apply`, the hold policy) is the crate's.

use protocore::runtime::context::session_compaction as core;
use pyo3::exceptions::{PyAttributeError, PyKeyError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple, PyType};

use crate::surface::namespace;

pub(super) const MODULE: &str = "protocore.runtime.context.session_compaction";

// ---- the generic dataclass ------------------------------------------------------------

/// A field's default.
#[derive(Clone, Copy)]
pub(super) enum Def {
    Required,
    Int(i64),
    Float(f64),
    Str(&'static str),
    EmptyTuple,
    Strs(&'static [&'static str]),
    Floats(&'static [f64]),
    /// A text of the crate's default prompts.
    Prompt(fn(&core::SummaryPrompts) -> String),
}

impl Def {
    fn make(self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        Ok(Some(match self {
            Def::Required => return Ok(None),
            Def::Int(n) => n.into_pyobject(py)?.into_any().unbind(),
            Def::Float(f) => f.into_pyobject(py)?.into_any().unbind(),
            Def::Str(s) => PyString::new(py, s).into_any().unbind(),
            Def::EmptyTuple => PyTuple::empty(py).into_any().unbind(),
            Def::Strs(items) => PyTuple::new(py, items)?.into_any().unbind(),
            Def::Floats(items) => PyTuple::new(py, items)?.into_any().unbind(),
            Def::Prompt(text) => PyString::new(py, &text(&core::SummaryPrompts::default()))
                .into_any()
                .unbind(),
        }))
    }
}

/// A field: its name, its annotation as the pin writes it, its default.
pub(super) type FieldSpec = (&'static str, &'static str, Def);

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn quoted(names: &[&str]) -> String {
    let quoted: Vec<String> = names.iter().map(|n| format!("'{n}'")).collect();
    match quoted.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// The arguments of a generated dataclass `__init__`: positional first, then
/// keyword; a missing required one, a repeated one and an unknown keyword are
/// `TypeError`s worded as Python words them.
fn bind_args(
    py: Python<'_>,
    class: &str,
    fields: &[FieldSpec],
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Vec<Py<PyAny>>> {
    let mut signature = String::from("self");
    for (name, _, default) in fields {
        signature.push_str(", ");
        signature.push_str(name);
        if !matches!(default, Def::Required) {
            signature.push_str("=None");
        }
    }
    crate::types::interpreter::check_method_call(
        py,
        &format!("{class}.__init__"),
        &signature,
        args,
        kwargs,
    )?;
    if args.len() > fields.len() {
        return Err(PyTypeError::new_err(format!(
            "{class}.__init__() takes {} positional argument{} but {} were given",
            fields.len() + 1,
            plural(fields.len() + 1),
            args.len() + 1
        )));
    }
    let mut values: Vec<Option<Py<PyAny>>> = fields.iter().map(|_| None).collect();
    for (i, arg) in args.iter().enumerate() {
        values[i] = Some(arg.unbind());
    }
    if let Some(kwargs) = kwargs {
        for (key, value) in kwargs.iter() {
            let name: String = key.extract()?;
            let Some(at) = fields.iter().position(|(n, _, _)| *n == name) else {
                return Err(crate::types::interpreter::unexpected_keyword(
                    py,
                    &format!("{class}.__init__"),
                    std::iter::once("self").chain(fields.iter().map(|(n, _, _)| *n)),
                    &name,
                ));
            };
            if values[at].is_some() {
                return Err(PyTypeError::new_err(format!(
                    "{class}.__init__() got multiple values for argument '{name}'"
                )));
            }
            values[at] = Some(value.unbind());
        }
    }
    let mut missing = Vec::new();
    let mut out = Vec::with_capacity(fields.len());
    for ((name, _, default), value) in fields.iter().zip(values) {
        match value {
            Some(value) => out.push(value),
            None => match default.make(py)? {
                Some(value) => out.push(value),
                None => {
                    missing.push(*name);
                    out.push(py.None());
                }
            },
        }
    }
    if !missing.is_empty() {
        return Err(PyTypeError::new_err(format!(
            "{class}.__init__() missing {} required positional argument{}: {}",
            missing.len(),
            plural(missing.len()),
            quoted(&missing)
        )));
    }
    Ok(out)
}

/// Give `class` the dataclass attributes of a frozen dataclass with `fields`.
fn shape(py: Python<'_>, class: &Bound<'_, PyType>, fields: &[FieldSpec]) -> PyResult<()> {
    let dataclasses = py.import("dataclasses")?;
    let field = dataclasses.getattr("field")?;
    let spec = PyList::empty(py);
    for (name, annotation, default) in fields {
        let item = match default.make(py)? {
            None => PyTuple::new(py, [name, annotation])?,
            Some(value) => {
                let kwargs = PyDict::new(py);
                kwargs.set_item("default", value)?;
                PyTuple::new(
                    py,
                    [
                        name.into_pyobject(py)?.into_any(),
                        annotation.into_pyobject(py)?.into_any(),
                        field.call((), Some(&kwargs))?,
                    ],
                )?
            }
        };
        spec.append(item)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("frozen", true)?;
    let model = dataclasses
        .getattr("make_dataclass")?
        .call((class.name()?, spec), Some(&kwargs))?;
    for attr in [
        "__dataclass_fields__",
        "__dataclass_params__",
        "__match_args__",
    ] {
        class.setattr(attr, model.getattr(attr)?)?;
    }
    Ok(())
}

/// What the generated `__setattr__` / `__delattr__` of a frozen dataclass
/// without slots raises for every name, a field or not: the instance's class
/// is the one the method names.
fn frozen_error(py: Python<'_>, name: &str, delete: bool) -> PyErr {
    let verb = if delete { "delete" } else { "assign to" };
    match py
        .import("dataclasses")
        .and_then(|m| m.getattr("FrozenInstanceError"))
        .and_then(|kind| kind.call1((format!("cannot {verb} field '{name}'"),)))
    {
        Ok(error) => PyErr::from_value(error),
        Err(error) => error,
    }
}

fn eq_tuple<'py>(py: Python<'py>, values: &[Py<PyAny>]) -> PyResult<Bound<'py, PyTuple>> {
    PyTuple::new(py, values.iter().map(|v| v.bind(py)))
}

/// A frozen dataclass of the module as a native class.
///
/// `record!(Rust, "Name", FIELDS, { methods })`: the generic part, and the
/// class's own methods inside the same `#[pymethods]` block.
macro_rules! record {
    ($Rs:ident, $name:literal, $fields:ident, { $($extra:tt)* }) => {
        #[pyclass(name = $name, module = "protocore.runtime.context.session_compaction", frozen)]
        pub(crate) struct $Rs {
            pub(super) values: Vec<Py<PyAny>>,
        }

        #[allow(
            dead_code,
            reason = "the macro emits the accessors for every record class, and not every class uses each"
        )]
        impl $Rs {
            pub(super) fn get(&self, py: Python<'_>, name: &str) -> Py<PyAny> {
                let at = $fields
                    .iter()
                    .position(|(n, _, _)| *n == name)
                    .expect("a field of the class");
                self.values[at].clone_ref(py)
            }

            /// A new object over `values`, in field order.
            pub(super) fn make(py: Python<'_>, values: Vec<Py<PyAny>>) -> PyResult<Py<Self>> {
                Py::new(py, Self { values })
            }
        }

        #[pymethods]
        impl $Rs {
            #[new]
            #[pyo3(signature = (*args, **kwargs))]
            fn __new__(
                py: Python<'_>,
                args: &Bound<'_, PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<Self> {
                Ok(Self {
                    values: bind_args(py, $name, &$fields, args, kwargs)?,
                })
            }

            #[classattr]
            fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
                let names: Vec<&str> = $fields.iter().map(|(n, _, _)| *n).collect();
                Ok(PyTuple::new(py, names)?.unbind())
            }

            /// The value of the field `name`, which the class's field
            /// descriptors read (`types::dataclass`).
            fn __protocore_field__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
                self.__getattr__(py, name)
            }

            fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
                match $fields.iter().position(|(n, _, _)| *n == name) {
                    Some(at) => Ok(self.values[at].clone_ref(py)),
                    None => Err(PyAttributeError::new_err(format!(
                        "'{}' object has no attribute '{name}'",
                        $name
                    ))),
                }
            }

            fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
                Err(frozen_error(py, name, false))
            }

            fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
                Err(frozen_error(py, name, true))
            }

            fn __richcmp__(
                slf: &Bound<'_, Self>,
                other: &Bound<'_, PyAny>,
                op: CompareOp,
            ) -> PyResult<Py<PyAny>> {
                let py = slf.py();
                if !matches!(op, CompareOp::Eq | CompareOp::Ne)
                    || !other.get_type().is(slf.get_type())
                {
                    return Ok(py.NotImplemented());
                }
                let Ok(other) = other.cast::<Self>() else {
                    return Ok(py.NotImplemented());
                };
                let equal = eq_tuple(py, &slf.get().values)?.eq(eq_tuple(py, &other.get().values)?)?;
                let answer = if matches!(op, CompareOp::Eq) { equal } else { !equal };
                Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
            }

            fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
                eq_tuple(py, &self.values)?.hash()
            }

            /// The field values, the caller's objects; frozen, so a cycle is
            /// broken elsewhere, as a tuple's is.
            fn __traverse__(
                &self,
                visit: pyo3::PyVisit<'_>,
            ) -> Result<(), pyo3::PyTraverseError> {
                crate::gc::guarded(|| crate::gc::Trace::trace(&self.values, &visit))
            }

            fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
                let mut parts = Vec::new();
                for ((name, _, _), value) in $fields.iter().zip(&self.values) {
                    parts.push(format!("{name}={}", value.bind(py).repr()?));
                }
                Ok(format!("{}({})", $name, parts.join(", ")))
            }

            fn __reduce__<'py>(
                slf: &Bound<'py, Self>,
            ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
                let py = slf.py();
                Ok((slf.get_type().into_any(), eq_tuple(py, &slf.get().values)?))
            }

            $($extra)*
        }
    };
}

// ---- reading what the host passes -------------------------------------------------------

fn attr<'py>(obj: &Bound<'py, PyAny>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    obj.getattr(name)
}

fn int_of(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<i64> {
    attr(obj, name)?.extract()
}

fn float_of(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<f64> {
    attr(obj, name)?.extract()
}

fn str_of(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    attr(obj, name)?.extract()
}

fn strings_of(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<Vec<String>> {
    attr(obj, name)?
        .try_iter()?
        .map(|item| item?.extract())
        .collect()
}

/// The error `str.format_map` raised, as the Python exception.
pub(super) fn format_error(error: &core::FormatError) -> PyErr {
    match error.class {
        "AttributeError" => PyAttributeError::new_err(error.message.clone()),
        "KeyError" => PyKeyError::new_err(error.message.clone()),
        _ => PyValueError::new_err(error.message.clone()),
    }
}

/// The crate's prompts of a `SummaryPrompts` of the host.
pub(super) fn prompts_of(obj: &Bound<'_, PyAny>) -> PyResult<core::SummaryPrompts> {
    Ok(core::SummaryPrompts {
        sections: strings_of(obj, "sections")?,
        section_rules: str_of(obj, "section_rules")?,
        single: str_of(obj, "single")?,
        part: str_of(obj, "part")?,
        merge_notes: str_of(obj, "merge_notes")?,
        merge: str_of(obj, "merge")?,
        base_rule: str_of(obj, "base_rule")?,
        focus: str_of(obj, "focus")?,
        retry: str_of(obj, "retry")?,
    })
}

/// The crate's settings of a `SessionCompactionSettings` of the host.
pub(super) fn settings_of(obj: &Bound<'_, PyAny>) -> PyResult<core::SessionCompactionSettings> {
    Ok(core::SessionCompactionSettings {
        max_words: int_of(obj, "max_words")?,
        words_per_window_tokens: int_of(obj, "words_per_window_tokens")?,
        words_cap: int_of(obj, "words_cap")?,
        tokens_per_word: int_of(obj, "tokens_per_word")?,
        min_output_tokens: int_of(obj, "min_output_tokens")?,
        max_output_tokens: int_of(obj, "max_output_tokens")?,
        chunk_tokens: int_of(obj, "chunk_tokens")?,
        parallel_calls: int_of(obj, "parallel_calls")?,
        merge_rounds_max: int_of(obj, "merge_rounds_max")?,
        call_timeout_seconds: float_of(obj, "call_timeout_seconds")?,
        retry_pauses: attr(obj, "retry_pauses")?
            .try_iter()?
            .map(|p| p?.extract())
            .collect::<PyResult<_>>()?,
        temperature: float_of(obj, "temperature")?,
        operator_passages_kept: int_of(obj, "operator_passages_kept")?,
        assistant_chars: int_of(obj, "assistant_chars")?,
        note_chars: int_of(obj, "note_chars")?,
        tool_argument_chars: int_of(obj, "tool_argument_chars")?,
        tool_result_chars: int_of(obj, "tool_result_chars")?,
    })
}

fn hold_of(obj: &Bound<'_, PyAny>) -> PyResult<core::CompactionHold> {
    let until = attr(obj, "until")?;
    Ok(core::CompactionHold {
        prompt_tokens: int_of(obj, "prompt_tokens")?,
        failures: int_of(obj, "failures")?,
        until: if until.is_none() {
            None
        } else {
            Some(until.extract()?)
        },
        reason: str_of(obj, "reason")?,
    })
}

fn hold_to_py(py: Python<'_>, hold: &core::CompactionHold) -> PyResult<Py<PyCompactionHold>> {
    PyCompactionHold::make(
        py,
        vec![
            hold.prompt_tokens.into_pyobject(py)?.into_any().unbind(),
            hold.failures.into_pyobject(py)?.into_any().unbind(),
            match hold.until {
                None => py.None(),
                Some(until) => until.into_pyobject(py)?.into_any().unbind(),
            },
            PyString::new(py, &hold.reason).into_any().unbind(),
        ],
    )
}

fn optional_hold(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Option<core::CompactionHold>> {
    match obj {
        Some(hold) if !hold.is_none() => Ok(Some(hold_of(hold)?)),
        _ => Ok(None),
    }
}

// ---- the classes ---------------------------------------------------------------------------

pub(super) const PROMPTS: [FieldSpec; 9] = [
    (
        "sections",
        "tuple[str, ...]",
        Def::Strs(&core::DEFAULT_SECTIONS),
    ),
    (
        "section_rules",
        "str",
        Def::Str(core::DEFAULT_SECTION_RULES),
    ),
    ("single", "str", Def::Prompt(|p| p.single.clone())),
    ("part", "str", Def::Prompt(|p| p.part.clone())),
    ("merge_notes", "str", Def::Prompt(|p| p.merge_notes.clone())),
    ("merge", "str", Def::Prompt(|p| p.merge.clone())),
    ("base_rule", "str", Def::Prompt(|p| p.base_rule.clone())),
    ("focus", "str", Def::Prompt(|p| p.focus.clone())),
    ("retry", "str", Def::Prompt(|p| p.retry.clone())),
];

pub(super) const SETTINGS: [FieldSpec; 17] = [
    ("max_words", "int", Def::Int(1200)),
    ("words_per_window_tokens", "int", Def::Int(100)),
    ("words_cap", "int", Def::Int(8000)),
    ("tokens_per_word", "int", Def::Int(3)),
    ("min_output_tokens", "int", Def::Int(6000)),
    ("max_output_tokens", "int", Def::Int(32_000)),
    ("chunk_tokens", "int", Def::Int(30_000)),
    ("parallel_calls", "int", Def::Int(6)),
    ("merge_rounds_max", "int", Def::Int(4)),
    ("call_timeout_seconds", "float", Def::Float(180.0)),
    (
        "retry_pauses",
        "tuple[float, ...]",
        Def::Floats(&[5.0, 20.0]),
    ),
    ("temperature", "float", Def::Float(0.2)),
    ("operator_passages_kept", "int", Def::Int(400)),
    ("assistant_chars", "int", Def::Int(8000)),
    ("note_chars", "int", Def::Int(12_000)),
    ("tool_argument_chars", "int", Def::Int(1000)),
    ("tool_result_chars", "int", Def::Int(1500)),
];

pub(super) const SUMMARISER: [FieldSpec; 3] = [
    ("provider", "ILLMProvider", Def::Required),
    ("model", "str", Def::Required),
    ("label", "str", Def::Str("")),
];

pub(super) const INPUT: [FieldSpec; 2] = [
    ("previous", "str", Def::Required),
    ("transcript", "str", Def::Required),
];

pub(super) const PROGRESS: [FieldSpec; 4] = [
    ("stage", "str", Def::Required),
    ("parts_total", "int", Def::Int(0)),
    ("parts_done", "int", Def::Int(0)),
    ("summariser", "str", Def::Str("")),
];

pub(super) const COMPACTION: [FieldSpec; 11] = [
    ("summary", "Message", Def::Required),
    ("summary_text", "str", Def::Required),
    ("source", "tuple[Message, ...]", Def::Required),
    ("carried", "tuple[Message, ...]", Def::Required),
    ("tail", "tuple[Message, ...]", Def::Required),
    ("summariser", "str", Def::Required),
    ("failures", "tuple[str, ...]", Def::EmptyTuple),
    ("parts", "int", Def::Int(1)),
    ("merge_rounds", "int", Def::Int(0)),
    ("section_problem", "str", Def::Str("")),
    ("reason", "str", Def::Str("session")),
];

pub(super) const HOLD: [FieldSpec; 4] = [
    ("prompt_tokens", "int", Def::Required),
    ("failures", "int", Def::Required),
    ("until", "float | None", Def::Required),
    ("reason", "str", Def::Required),
];

pub(super) const POLICY: [FieldSpec; 4] = [
    ("growth_ratio", "float", Def::Float(0.1)),
    ("retry_seconds", "float", Def::Float(1800.0)),
    ("retry_max_seconds", "float", Def::Float(6.0 * 3600.0)),
    ("min_freed_ratio", "float", Def::Float(0.1)),
];

record!(PySummaryPrompts, "SummaryPrompts", PROMPTS, {
    /// `rules()`: the section rules with the headings in.
    fn rules(slf: &Bound<'_, Self>) -> PyResult<String> {
        let prompts = prompts_of(slf.as_any())?;
        prompts.rules().map_err(|e| format_error(&e))
    }
});

record!(
    PySessionCompactionSettings,
    "SessionCompactionSettings",
    SETTINGS,
    {
        /// `words_for(window)`: the summary's length budget.
        fn words_for(slf: &Bound<'_, Self>, window: i64) -> PyResult<i64> {
            Ok(settings_of(slf.as_any())?.words_for(window))
        }

        fn output_tokens_for(slf: &Bound<'_, Self>, words: i64) -> PyResult<i64> {
            Ok(settings_of(slf.as_any())?.output_tokens_for(words))
        }
    }
);

record!(PySummariser, "Summariser", SUMMARISER, {
    /// How reports name this rung; the model name when empty.
    #[getter]
    fn name(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let label = self.get(py, "label");
        if label.bind(py).is_truthy()? {
            Ok(label)
        } else {
            Ok(self.get(py, "model"))
        }
    }
});

record!(PySummaryInput, "SummaryInput", INPUT, {});

record!(PyCompactionProgress, "CompactionProgress", PROGRESS, {});

record!(PySessionCompaction, "SessionCompaction", COMPACTION, {
    #[getter]
    fn replaced(&self, py: Python<'_>) -> PyResult<usize> {
        self.get(py, "source").bind(py).len()
    }

    #[getter]
    fn kept(&self, py: Python<'_>) -> PyResult<usize> {
        self.get(py, "tail").bind(py).len()
    }

    /// The history as of the moment the summary was made, with the summary
    /// in place.
    #[getter]
    fn history<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let mut items = vec![self.get(py, "summary").into_bound(py)];
        for name in ["carried", "tail"] {
            for item in self.get(py, name).bind(py).try_iter()? {
                items.push(item?);
            }
        }
        PyTuple::new(py, items)
    }

    /// Whether `history` still starts with exactly the messages this
    /// summary replaces.
    fn applies_to(&self, py: Python<'_>, history: &Bound<'_, PyAny>) -> PyResult<bool> {
        let source = self.get(py, "source");
        let source = source.bind(py);
        if history.len()? < source.len()? {
            return Ok(false);
        }
        for (before, now) in source.try_iter()?.zip(history.try_iter()?) {
            if !before?.is(&now?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `history` with the summarised prefix replaced; everything after it is
    /// kept as it is now.
    fn apply<'py>(
        &self,
        py: Python<'py>,
        history: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        if !self.applies_to(py, history)? {
            return Err(PyValueError::new_err(core::STALE_COMPACTION));
        }
        let out = PyList::empty(py);
        out.append(self.get(py, "summary"))?;
        for item in self.get(py, "carried").bind(py).try_iter()? {
            out.append(item?)?;
        }
        let from = self.get(py, "source").bind(py).len()?;
        let rest = history.get_item(pyo3::types::PySlice::new(py, from as isize, isize::MAX, 1))?;
        for item in rest.try_iter()? {
            out.append(item?)?;
        }
        Ok(out)
    }
});

record!(PyCompactionHold, "CompactionHold", HOLD, {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (name, _, _) in HOLD.iter() {
            out.set_item(*name, self.get(py, name))?;
        }
        Ok(out)
    }

    /// The hold a host stored, or `None` for nothing or something unreadable.
    #[classmethod]
    fn from_dict<'py>(
        cls: &Bound<'py, PyType>,
        raw: &Bound<'py, PyAny>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let py = cls.py();
        if !raw.is_instance_of::<PyDict>() {
            return Ok(None);
        }
        let attempt = || -> PyResult<Bound<'py, PyAny>> {
            let builtins = py.import("builtins")?;
            let until = raw.call_method1("get", ("until",))?;
            let kwargs = PyDict::new(py);
            kwargs.set_item(
                "prompt_tokens",
                builtins
                    .getattr("int")?
                    .call1((raw.get_item("prompt_tokens")?,))?,
            )?;
            kwargs.set_item(
                "failures",
                builtins
                    .getattr("int")?
                    .call1((raw.get_item("failures")?,))?,
            )?;
            kwargs.set_item(
                "until",
                if until.is_none() {
                    until
                } else {
                    builtins.getattr("float")?.call1((until,))?
                },
            )?;
            kwargs.set_item(
                "reason",
                builtins.getattr("str")?.call1((raw.get_item("reason")?,))?,
            )?;
            cls.call((), Some(&kwargs))
        };
        match attempt() {
            Ok(hold) => Ok(Some(hold)),
            Err(error)
                if error.is_instance_of::<PyKeyError>(py)
                    || error.is_instance_of::<PyTypeError>(py)
                    || error.is_instance_of::<PyValueError>(py) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
});

record!(PyCompactionHoldPolicy, "CompactionHoldPolicy", POLICY, {
    #[pyo3(signature = (hold, *, prompt_tokens, window, now))]
    fn holds(
        slf: &Bound<'_, Self>,
        hold: Option<&Bound<'_, PyAny>>,
        prompt_tokens: i64,
        window: i64,
        now: f64,
    ) -> PyResult<bool> {
        let policy = policy_of(slf.as_any())?;
        Ok(policy.holds(optional_hold(hold)?.as_ref(), prompt_tokens, window, now))
    }

    #[pyo3(signature = (hold, *, prompt_tokens, now))]
    fn after_failure(
        slf: &Bound<'_, Self>,
        hold: Option<&Bound<'_, PyAny>>,
        prompt_tokens: i64,
        now: f64,
    ) -> PyResult<Py<PyCompactionHold>> {
        let policy = policy_of(slf.as_any())?;
        let made = policy.after_failure(optional_hold(hold)?.as_ref(), prompt_tokens, now);
        hold_to_py(slf.py(), &made)
    }

    /// The hold after a pass that worked: `None` unless it left the prompt
    /// over the trigger or freed little.
    #[pyo3(signature = (hold, *, prompt_before, prompt_after, trigger_tokens))]
    fn after_pass(
        slf: &Bound<'_, Self>,
        hold: Option<&Bound<'_, PyAny>>,
        prompt_before: i64,
        prompt_after: i64,
        trigger_tokens: i64,
    ) -> PyResult<Option<Py<PyCompactionHold>>> {
        let policy = policy_of(slf.as_any())?;
        policy
            .after_pass(
                optional_hold(hold)?.as_ref(),
                prompt_before,
                prompt_after,
                trigger_tokens,
            )
            .map(|made| hold_to_py(slf.py(), &made))
            .transpose()
    }
});

fn policy_of(obj: &Bound<'_, PyAny>) -> PyResult<core::CompactionHoldPolicy> {
    Ok(core::CompactionHoldPolicy {
        growth_ratio: float_of(obj, "growth_ratio")?,
        retry_seconds: float_of(obj, "retry_seconds")?,
        retry_max_seconds: float_of(obj, "retry_max_seconds")?,
        min_freed_ratio: float_of(obj, "min_freed_ratio")?,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    macro_rules! add {
        ($Rs:ident, $name:literal, $fields:ident) => {{
            let class = py.get_type::<$Rs>();
            shape(py, &class, &$fields)?;
            ns.add($name, class)?;
        }};
    }
    add!(PySummaryPrompts, "SummaryPrompts", PROMPTS);
    add!(
        PySessionCompactionSettings,
        "SessionCompactionSettings",
        SETTINGS
    );
    add!(PySummariser, "Summariser", SUMMARISER);
    add!(PySummaryInput, "SummaryInput", INPUT);
    add!(PyCompactionProgress, "CompactionProgress", PROGRESS);
    add!(PySessionCompaction, "SessionCompaction", COMPACTION);
    add!(PyCompactionHold, "CompactionHold", HOLD);
    add!(PyCompactionHoldPolicy, "CompactionHoldPolicy", POLICY);
    ns.add_class::<PyMissing>()?;
    Ok(())
}

/// `_Missing(dict)`: leaves an unknown placeholder in place, so a host text
/// with its own braces formats.
#[pyclass(
    extends = pyo3::types::PyDict,
    name = "_Missing",
    module = "protocore.runtime.context.session_compaction"
)]
pub(crate) struct PyMissing;

#[pymethods]
impl PyMissing {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        PyMissing
    }

    fn __missing__(&self, key: &str) -> String {
        format!("{{{key}}}")
    }
}
