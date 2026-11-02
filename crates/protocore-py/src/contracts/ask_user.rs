// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyType};

use protocore::contracts::ask_user::{
    ASK_USER_HEADER_MAX_LENGTH, ASK_USER_MAX_OPTIONS, ASK_USER_MAX_QUESTIONS,
    ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH, ASK_USER_OPTION_LABEL_MAX_LENGTH,
    ASK_USER_PREVIEW_MAX_LENGTH, ASK_USER_QUESTION_MAX_LENGTH, ASK_USER_TOOL_NAME, AskUserAnswer,
    AskUserInput, AskUserOption, AskUserOutput, AskUserQuestion,
};

use crate::compat::{
    GivenFields, forbid_extra, forbid_unknown_value_keys, frozen_error, kwargs_to_value, load_json,
    load_value, py_to_value, pydantic_validation_error,
};

const OPTION_KEYS: &[&str] = &["label", "description", "preview"];
const QUESTION_KEYS: &[&str] = &[
    "question",
    "header",
    "options",
    "multiSelect",
    "allow_custom",
];
const INPUT_KEYS: &[&str] = &["questions"];
const ANSWER_KEYS: &[&str] = &["question", "selected", "custom"];
const OUTPUT_KEYS: &[&str] = &["answers"];

fn ve(py: Python<'_>, title: &str, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, title, &msg.to_string())
}

#[pyclass(subclass, name = "AskUserOption", module = "protocore.tools.ask_user")]
#[derive(Clone)]
struct PyAskUserOption {
    inner: AskUserOption,
    given: GivenFields,
}

#[pymethods]
impl PyAskUserOption {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "AskUserOption", kwargs, OPTION_KEYS)?;
        let inner: AskUserOption =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "AskUserOption", e))?;
        inner.validate().map_err(|e| ve(py, "AskUserOption", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "AskUserOption"))
    }
    #[getter]
    fn label(&self) -> String {
        self.inner.label.clone()
    }
    #[getter]
    fn description(&self) -> Option<String> {
        self.inner.description.clone()
    }
    #[getter]
    fn preview(&self) -> Option<String> {
        self.inner.preview.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let value = py_to_value(&obj)?;
        forbid_unknown_value_keys(cls.py(), "AskUserOption", &value, OPTION_KEYS)?;
        let inner: AskUserOption =
            load_value(value).map_err(|e| ve(cls.py(), "AskUserOption", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "AskUserOption", e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    subclass,
    name = "AskUserQuestion",
    module = "protocore.tools.ask_user"
)]
#[derive(Clone)]
struct PyAskUserQuestion {
    inner: AskUserQuestion,
    given: GivenFields,
}

#[pymethods]
impl PyAskUserQuestion {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "AskUserQuestion", kwargs, QUESTION_KEYS)?;
        let inner: AskUserQuestion =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "AskUserQuestion", e))?;
        inner.validate().map_err(|e| ve(py, "AskUserQuestion", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "AskUserQuestion"))
    }
    #[getter]
    fn question(&self) -> String {
        self.inner.question.clone()
    }
    #[getter]
    fn header(&self) -> Option<String> {
        self.inner.header.clone()
    }
    #[getter]
    fn options(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAskUserOption>> = self
            .inner
            .options
            .iter()
            .map(|o| {
                Py::new(
                    py,
                    PyAskUserOption {
                        inner: o.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[getter]
    #[pyo3(name = "multiSelect")]
    fn multi_select(&self) -> bool {
        self.inner.multi_select
    }
    #[getter]
    fn allow_custom(&self) -> bool {
        self.inner.allow_custom
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let value = py_to_value(&obj)?;
        forbid_unknown_value_keys(cls.py(), "AskUserQuestion", &value, QUESTION_KEYS)?;
        let inner: AskUserQuestion =
            load_value(value).map_err(|e| ve(cls.py(), "AskUserQuestion", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "AskUserQuestion", e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

#[pyclass(subclass, name = "AskUserInput", module = "protocore.tools.ask_user")]
#[derive(Clone)]
struct PyAskUserInput {
    inner: AskUserInput,
    given: GivenFields,
}

#[pymethods]
impl PyAskUserInput {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "AskUserInput", kwargs, INPUT_KEYS)?;
        let inner: AskUserInput =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "AskUserInput", e))?;
        inner.validate().map_err(|e| ve(py, "AskUserInput", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "AskUserInput"))
    }
    #[getter]
    fn questions(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAskUserQuestion>> = self
            .inner
            .questions
            .iter()
            .map(|q| {
                Py::new(
                    py,
                    PyAskUserQuestion {
                        inner: q.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let value = py_to_value(&obj)?;
        forbid_unknown_value_keys(cls.py(), "AskUserInput", &value, INPUT_KEYS)?;
        let inner: AskUserInput = load_value(value).map_err(|e| ve(cls.py(), "AskUserInput", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "AskUserInput", e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: AskUserInput = load_json(text).map_err(|e| ve(cls.py(), "AskUserInput", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "AskUserInput", e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

#[pyclass(subclass, name = "AskUserAnswer", module = "protocore.tools.ask_user")]
#[derive(Clone)]
struct PyAskUserAnswer {
    inner: AskUserAnswer,
    given: GivenFields,
}

#[pymethods]
impl PyAskUserAnswer {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "AskUserAnswer", kwargs, ANSWER_KEYS)?;
        let inner: AskUserAnswer =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "AskUserAnswer", e))?;
        inner.validate().map_err(|e| ve(py, "AskUserAnswer", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    #[getter]
    fn question(&self) -> String {
        self.inner.question.clone()
    }
    #[getter]
    fn selected(&self) -> Vec<String> {
        self.inner.selected.clone()
    }
    #[getter]
    fn custom(&self) -> Option<String> {
        self.inner.custom.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let value = py_to_value(&obj)?;
        forbid_unknown_value_keys(cls.py(), "AskUserAnswer", &value, ANSWER_KEYS)?;
        let inner: AskUserAnswer =
            load_value(value).map_err(|e| ve(cls.py(), "AskUserAnswer", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "AskUserAnswer", e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

#[pyclass(subclass, name = "AskUserOutput", module = "protocore.tools.ask_user")]
#[derive(Clone)]
struct PyAskUserOutput {
    inner: AskUserOutput,
    given: GivenFields,
}

#[pymethods]
impl PyAskUserOutput {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "AskUserOutput", kwargs, OUTPUT_KEYS)?;
        let inner: AskUserOutput =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "AskUserOutput", e))?;
        inner.validate().map_err(|e| ve(py, "AskUserOutput", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    #[getter]
    fn answers(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAskUserAnswer>> = self
            .inner
            .answers
            .iter()
            .map(|a| {
                Py::new(
                    py,
                    PyAskUserAnswer {
                        inner: a.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let value = py_to_value(&obj)?;
        forbid_unknown_value_keys(cls.py(), "AskUserOutput", &value, OUTPUT_KEYS)?;
        let inner: AskUserOutput =
            load_value(value).map_err(|e| ve(cls.py(), "AskUserOutput", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "AskUserOutput", e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "ask_user",
        "protocore._native.contracts.ask_user",
    )?;
    m.add("ASK_USER_TOOL_NAME", ASK_USER_TOOL_NAME)?;
    m.add("ASK_USER_MAX_QUESTIONS", ASK_USER_MAX_QUESTIONS)?;
    m.add("ASK_USER_QUESTION_MAX_LENGTH", ASK_USER_QUESTION_MAX_LENGTH)?;
    m.add("ASK_USER_HEADER_MAX_LENGTH", ASK_USER_HEADER_MAX_LENGTH)?;
    m.add("ASK_USER_MAX_OPTIONS", ASK_USER_MAX_OPTIONS)?;
    m.add(
        "ASK_USER_OPTION_LABEL_MAX_LENGTH",
        ASK_USER_OPTION_LABEL_MAX_LENGTH,
    )?;
    m.add(
        "ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH",
        ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH,
    )?;
    m.add("ASK_USER_PREVIEW_MAX_LENGTH", ASK_USER_PREVIEW_MAX_LENGTH)?;
    m.add_class::<PyAskUserOption>()?;
    m.add_class::<PyAskUserQuestion>()?;
    m.add_class::<PyAskUserInput>()?;
    m.add_class::<PyAskUserAnswer>()?;
    m.add_class::<PyAskUserOutput>()?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyAskUserAnswer, "AskUserAnswer");
crate::model_class_copy!(PyAskUserAnswer, "AskUserAnswer", AskUserAnswer);
crate::model_class_validate_json!(PyAskUserAnswer, "AskUserAnswer", AskUserAnswer);
crate::model_class_meta!(PyAskUserInput, "AskUserInput");
crate::model_class_copy!(PyAskUserInput, "AskUserInput", AskUserInput);
crate::model_class_meta!(PyAskUserOption, "AskUserOption");
crate::model_class_copy!(PyAskUserOption, "AskUserOption", AskUserOption);
crate::model_class_validate_json!(PyAskUserOption, "AskUserOption", AskUserOption);
crate::model_class_meta!(PyAskUserOutput, "AskUserOutput");
crate::model_class_copy!(PyAskUserOutput, "AskUserOutput", AskUserOutput);
crate::model_class_validate_json!(PyAskUserOutput, "AskUserOutput", AskUserOutput);
crate::model_class_meta!(PyAskUserQuestion, "AskUserQuestion");
crate::model_class_copy!(PyAskUserQuestion, "AskUserQuestion", AskUserQuestion);
crate::model_class_validate_json!(PyAskUserQuestion, "AskUserQuestion", AskUserQuestion);
