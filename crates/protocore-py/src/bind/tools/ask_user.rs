// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.tools.ask_user` over `protocore::tools::ask_user`.
//!
//! The five models are the model base (`frozen_py_model!`) over the crate's
//! types, their bounds and cross-field rules the crate's check functions; a
//! field of nested models reads back as instances of the nested class, as
//! the base reads it. `AskUserAnswer` and `AskUserOutput` are mutable models,
//! as the pin declares them (no `frozen=True`).
//!
//! `AskUserTool` (a `Tool`) is a Python class with native methods
//! (`native_class.rs`), made on first access to its name; the pause signal
//! it raises, `AskUserPauseRequested`, is an exception class the facade
//! carries as the pin writes it.

use protocore::tools::ask_user::{
    self as core, AskUserAnswer, AskUserInput, AskUserOption, AskUserOutput, AskUserQuestion,
};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyTuple};
use serde_json::Value;

use super::native_class::{ClassBody, MethodBody};
use crate::bind::adapters::asyncdef::{AsyncMethod, Kind};
use crate::bind::leaves::coro::{NativeCoroutine, Ready};
use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::frozen_py_model;
use crate::surface::namespace;
use crate::types::pydantic::{json_from_py, json_to_py};

pub(crate) const MODULE: &str = "protocore.tools.ask_user";

frozen_py_model!(
    PyAskUserOption,
    "AskUserOption",
    "protocore.tools.ask_user",
    AskUserOption,
    interned = [],
    host = [],
    validate = core::check_option,
);
crate::model_class_meta!(PyAskUserOption, "AskUserOption");
crate::model_pydantic_schema!(PyAskUserOption);

frozen_py_model!(
    PyAskUserQuestion,
    "AskUserQuestion",
    "protocore.tools.ask_user",
    AskUserQuestion,
    interned = [],
    host = [],
    validate = core::check_question,
);
crate::model_class_meta!(PyAskUserQuestion, "AskUserQuestion");
crate::model_pydantic_schema!(PyAskUserQuestion);

frozen_py_model!(
    PyAskUserInput,
    "AskUserInput",
    "protocore.tools.ask_user",
    AskUserInput,
    interned = [],
    host = [],
    validate = core::check_input,
);
crate::model_class_meta!(PyAskUserInput, "AskUserInput");
crate::model_pydantic_schema!(PyAskUserInput);

frozen_py_model!(
    PyAskUserAnswer,
    "AskUserAnswer",
    "protocore.tools.ask_user",
    AskUserAnswer,
    interned = [],
    host = [],
    validate = core::check_answer,
    mutable = true,
);
crate::model_class_meta!(PyAskUserAnswer, "AskUserAnswer");
crate::model_pydantic_schema!(PyAskUserAnswer);

frozen_py_model!(
    PyAskUserOutput,
    "AskUserOutput",
    "protocore.tools.ask_user",
    AskUserOutput,
    interned = [],
    host = [],
    validate = core::check_output,
    mutable = true,
);
crate::model_class_meta!(PyAskUserOutput, "AskUserOutput");
crate::model_pydantic_schema!(PyAskUserOutput);

/// `_inline_json_schema(schema)`.
#[pyfunction]
fn _inline_json_schema<'py>(schema: &Bound<'py, PyAny>) -> PyResult<Py<PyAny>> {
    let py = schema.py();
    let Value::Object(map) = json_from_py(schema)? else {
        return Ok(PyDict::new(py).into_any().unbind());
    };
    // The reference's walk is one frame a level, so it stops where the
    // interpreter's recursion limit says.
    let limit: usize = py
        .import("sys")?
        .call_method0("getrecursionlimit")?
        .extract()?;
    let inlined = core::inline_json_schema(&map, limit)
        .map_err(|too_deep| pyo3::exceptions::PyRecursionError::new_err(too_deep.to_string()))?;
    json_to_py(py, &Value::Object(inlined))
}

/// `ToolDefinition(name=, description=, parameters=ToolParameterSchema(properties=, required=))`
/// out of `schema`, the published model schema of a tool's input. The
/// classes are the contracts' (the types area's).
pub(crate) fn definition_from_schema<'py>(
    py: Python<'py>,
    name: &Bound<'py, PyAny>,
    description: &Bound<'py, PyAny>,
    schema: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let empty_dict = || PyDict::new(py).into_any();
    let properties = match schema.get_item("properties") {
        Ok(found) if found.is_instance_of::<PyDict>() => found,
        _ => empty_dict(),
    };
    let required = match schema.get_item("required") {
        Ok(found) if found.is_instance_of::<PyList>() => found,
        _ => PyList::empty(py).into_any(),
    };
    let parameters = PyDict::new(py);
    parameters.set_item("properties", properties)?;
    parameters.set_item("required", required)?;
    let parameters = facade_attr(py, "protocore.contracts.types", "ToolParameterSchema")?
        .call((), Some(&parameters))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("name", name)?;
    kwargs.set_item("description", description)?;
    kwargs.set_item("parameters", parameters)?;
    facade_attr(py, "protocore.contracts.types", "ToolDefinition")?.call((), Some(&kwargs))
}

// ---- AskUserTool ------------------------------------------------------------

fn tool_name<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Py<PyAny>> {
    Ok(slf.getattr("name_")?.unbind())
}

fn tool_definition<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Py<PyAny>> {
    let py = slf.py();
    let schema = py
        .get_type::<PyAskUserInput>()
        .call_method0("model_json_schema")?;
    let inlined = _inline_json_schema(&schema)?.into_bound(py);
    Ok(definition_from_schema(
        py,
        &slf.getattr("name_")?,
        &slf.getattr("description_")?,
        &inlined,
    )?
    .unbind())
}

/// `async def invoke(context, arguments)`: validate, then raise the pause.
fn tool_invoke(instance: &Bound<'_, PyAny>, arguments: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let py = instance.py();
    let given = arguments
        .get_item("arguments")?
        .map_or_else(|| py.None(), Bound::unbind);
    // The pause signal is an exception class the facade carries as the pin
    // writes it.
    let pause = facade_attr(py, MODULE, "AskUserPauseRequested")?.unbind();
    let work = Ready::new(move |py: Python<'_>| {
        let payload = py
            .get_type::<PyAskUserInput>()
            .call_method1("model_validate", (given.bind(py),))?;
        Err(PyErr::from_value(pause.bind(py).call1((payload,))?))
    });
    Ok(NativeCoroutine::new(py, "AskUserTool.invoke", work)?.into_any())
}

fn tool_class(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let body = ClassBody::new(
        py,
        MODULE,
        "AskUserTool",
        "Core ``AskUser`` tool. Pauses the loop pending the user's answers.",
    )?;
    let asks_user =
        facade_attr(py, "protocore.contracts.tool_roles", "ToolRole")?.getattr("asks_user")?;
    body.attr("name_", core::ASK_USER_TOOL_NAME)?
        .attr("tool_roles", PyTuple::new(py, [asks_user])?)?
        .attr("description_", core::ASK_USER_DESCRIPTION)?
        .attr("always_load", true)?
        .attr("search_hint", core::ASK_USER_SEARCH_HINT)?;
    body.property("name", tool_name as MethodBody)?
        .property("definition", tool_definition as MethodBody)?;
    let base = facade_attr(py, "protocore.contracts.tools", "Tool")?;
    let class = body.build(&[base])?;
    AsyncMethod::install(
        &class,
        "invoke",
        "self, context, arguments",
        Kind::Coroutine,
        tool_invoke,
    )?;
    // The ABC computed its abstract methods before `invoke` was put on the
    // class: compute them again, so the class can be instantiated.
    py.import("abc")?
        .call_method1("update_abstractmethods", (&class,))?;
    Ok(class.into_any().unbind())
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "AskUserTool" => Some(tool_class(py)?),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add("ASK_USER_TOOL_NAME", core::ASK_USER_TOOL_NAME)?;
    ns.add("ASK_USER_MAX_QUESTIONS", core::ASK_USER_MAX_QUESTIONS)?;
    ns.add(
        "ASK_USER_QUESTION_MAX_LENGTH",
        core::ASK_USER_QUESTION_MAX_LENGTH,
    )?;
    ns.add(
        "ASK_USER_HEADER_MAX_LENGTH",
        core::ASK_USER_HEADER_MAX_LENGTH,
    )?;
    ns.add("ASK_USER_MAX_OPTIONS", core::ASK_USER_MAX_OPTIONS)?;
    ns.add(
        "ASK_USER_OPTION_LABEL_MAX_LENGTH",
        core::ASK_USER_OPTION_LABEL_MAX_LENGTH,
    )?;
    ns.add(
        "ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH",
        core::ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH,
    )?;
    ns.add(
        "ASK_USER_PREVIEW_MAX_LENGTH",
        core::ASK_USER_PREVIEW_MAX_LENGTH,
    )?;
    ns.add("AskUserOption", m.py().get_type::<PyAskUserOption>())?;
    ns.add("AskUserQuestion", m.py().get_type::<PyAskUserQuestion>())?;
    ns.add("AskUserInput", m.py().get_type::<PyAskUserInput>())?;
    ns.add("AskUserAnswer", m.py().get_type::<PyAskUserAnswer>())?;
    ns.add("AskUserOutput", m.py().get_type::<PyAskUserOutput>())?;
    add_function(&ns, MODULE, wrap_pyfunction!(_inline_json_schema, &ns)?)?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
