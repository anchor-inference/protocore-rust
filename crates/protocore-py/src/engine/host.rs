// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The crate's `EngineHost` for a Python engine object.
//!
//! The crate asks it what the host put on the instance (the bit of the
//! host-attribute mask, read without the GIL), calls such an attribute or a
//! replaced `_persist_snapshot` through the drive's trampoline (in the
//! consumer's task, as the reference awaits it in `run`'s body), and tells
//! it when the drive enters and leaves `driving_turn`, which is where
//! `_current_turn_task` is set to the consuming task and cleared.

use std::sync::Arc;

use pyo3::prelude::*;
use pyo3::types::PyTuple;
use serde_json::Value;

use protocore::ports::drive::CallCx;
use protocore::ports::{HostValue, PortError, PortFuture};
use protocore::runtime::query_engine::{EngineHost, HostBuildContext, HostContextBundle};

use super::history::EngineHistory;
use pyo3::types::PyList;

use crate::compat::convert::{FromHost, ToHost};
use crate::compat::host::drive_of;
use crate::rt::drive::DriveShared;

use super::core::{CONFIG_SLOT, EngineCell, LLM_SLOT, QueryEngineCore};
use crate::compat::convert::host_object;
use crate::rt::gil::py_enter;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::llm::LlmProvider;
use pyo3::types::PyDict;

/// `_persist_snapshot` as the host may replace it on the instance.
const PERSIST_SNAPSHOT: &str = "_persist_snapshot";

/// `persist_snapshot` as the host may replace it on the instance: what a
/// turn policy calls (`engine.persist_snapshot()`).
const POLICY_PERSIST_SNAPSHOT: &str = "persist_snapshot";

const MESSAGE: &str = "protocore.contracts.types.Message";
const TOOL_DEFINITION: &str = "protocore.contracts.types.ToolDefinition";

pub(crate) struct BindingHost {
    cell: Arc<EngineCell>,
    /// `weakref.ref(engine)`: the Python object, without a cycle through the
    /// crate's engine that holds this host.
    engine: Arc<Py<PyAny>>,
    /// A token-estimate factor the drive learned that the Python config does
    /// not carry yet; written back on the loop's thread as the drive ends.
    calibration: Arc<LevelLock<Option<f64>>>,
}

impl BindingHost {
    pub(crate) fn new(cell: Arc<EngineCell>, engine: Py<PyAny>) -> Self {
        Self {
            cell,
            engine: Arc::new(engine),
            calibration: Arc::new(LevelLock::new(Level::Cell, None)),
        }
    }
}

/// A tool surface as the facade's `ToolDefinition` objects: what
/// `build_context(tools=...)` is handed for as long as the surface is equal
/// to `surface` and the facade's class is still `class`, so a round over
/// the same surface hands the same objects and makes none.
pub(crate) struct ToolObjects {
    surface: Arc<[protocore::contracts::types::ToolDefinition]>,
    class: Py<PyAny>,
    objects: Vec<Py<PyAny>>,
}

impl ToolObjects {
    /// The objects of `surface`: the kept ones when nothing changed, made
    /// (and kept in `slot`) otherwise.
    fn of(
        py: Python<'_>,
        slot: &LevelLock<Option<Arc<ToolObjects>>>,
        surface: &Arc<[protocore::contracts::types::ToolDefinition]>,
    ) -> PyResult<Arc<ToolObjects>> {
        let class = crate::compat::convert::facade_class(py, TOOL_DEFINITION)?;
        if let Some(kept) = slot.with(|kept| kept.clone())
            && kept.class.bind(py).is(&class)
            && (Arc::ptr_eq(&kept.surface, surface) || *kept.surface == **surface)
        {
            return Ok(kept);
        }
        let objects = surface
            .iter()
            .map(|tool| crate::compat::convert::model_to_host(py, TOOL_DEFINITION, tool))
            .collect::<PyResult<Vec<_>>>()?;
        let made = Arc::new(ToolObjects {
            surface: surface.clone(),
            class: class.unbind(),
            objects,
        });
        slot.with(|kept| *kept = Some(made.clone()));
        Ok(made)
    }
}

/// `self.config = replace(self.config, rc=self.config.rc.model_copy(
/// update={"token_estimate_calibration": factor}))`, unless it already says
/// so.
pub(crate) fn write_calibration(py: Python<'_>, weak: &Py<PyAny>, factor: f64) -> PyResult<()> {
    let engine = engine_object(py, weak)?;
    let core = engine.cast::<QueryEngineCore>()?.get();
    let config = engine.getattr("config")?;
    let rc = config.getattr("rc")?;
    if rc
        .getattr("token_estimate_calibration")?
        .extract::<f64>()
        .is_ok_and(|current| current == factor)
    {
        return Ok(());
    }
    let update = PyDict::new(py);
    update.set_item("token_estimate_calibration", factor)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("update", update)?;
    let calibrated = rc.call_method("model_copy", (), Some(&kwargs))?;
    core.follow_manager_rc(py, &calibrated)?;
    let fields = PyDict::new(py);
    fields.set_item("rc", calibrated)?;
    let replaced = py
        .import("dataclasses")?
        .getattr("replace")?
        .call((config,), Some(&fields))?;
    core.keep_object(py, CONFIG_SLOT, &replaced)
}

pub(crate) fn report_calibration(outcome: PyResult<()>) {
    if let Err(err) = outcome {
        tracing::error!("engine.config did not follow the learned calibration: {err}");
    }
}

fn engine_object<'py>(py: Python<'py>, weak: &Py<PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let engine = weak.bind(py).call0()?;
    if engine.is_none() {
        return Err(pyo3::exceptions::PyReferenceError::new_err(
            "the engine object is gone",
        ));
    }
    Ok(engine)
}

fn no_drive(what: &str) -> PortError {
    PortError::exception(
        ["builtins.RuntimeError", "builtins.Exception"],
        format!("{what} of a Python engine is called only in a drive of the binding"),
    )
}

impl EngineHost for BindingHost {
    fn has_attr(&self, name: &str) -> bool {
        self.cell.host_has(name)
    }

    fn call_attr<'a>(
        &'a self,
        cx: &CallCx,
        name: &str,
        args: Vec<Value>,
    ) -> PortFuture<'a, HostValue> {
        let Some(drive) = drive_of(cx) else {
            return protocore::ports::ready(Err(no_drive(name)));
        };
        let weak = self.engine.clone();
        let name = name.to_string();
        Box::pin(drive.inline(
            move |py| {
                let engine = engine_object(py, &weak)?;
                let args = args
                    .into_iter()
                    .map(|a| a.to_host(py))
                    .collect::<PyResult<Vec<_>>>()?;
                Ok(engine
                    .getattr(name.as_str())?
                    .call1(PyTuple::new(py, args)?)?
                    .unbind())
            },
            |_py, value| {
                HostValue::from_host(&value)
                    .map_err(|e| crate::rt::host_error::port_error_from_py(value.py(), e))
            },
        ))
    }

    fn call_attr_with_engine<'a>(&'a self, cx: &CallCx, name: &str) -> PortFuture<'a, HostValue> {
        let Some(drive) = drive_of(cx) else {
            return protocore::ports::ready(Err(no_drive(name)));
        };
        let weak = self.engine.clone();
        let name = name.to_string();
        Box::pin(drive.inline(
            move |py| {
                let engine = engine_object(py, &weak)?;
                Ok(engine
                    .getattr(name.as_str())?
                    .call1((engine.clone(),))?
                    .unbind())
            },
            |_py, value| {
                HostValue::from_host(&value)
                    .map_err(|e| crate::rt::host_error::port_error_from_py(value.py(), e))
            },
        ))
    }

    fn call_attr_truthy(&self, cx: &CallCx, name: &str) -> Result<bool, PortError> {
        let Some(drive) = drive_of(cx) else {
            return Err(no_drive(name));
        };
        let weak = self.engine.clone();
        let name = name.to_string();
        drive.inline_blocking(
            move |py| {
                Ok(engine_object(py, &weak)?
                    .getattr(name.as_str())?
                    .call0()?
                    .unbind())
            },
            |py, value| {
                value
                    .is_truthy()
                    .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        )
    }

    fn call_with_engine_sync(&self, cx: &CallCx, name: &str) -> Result<(), PortError> {
        let Some(drive) = drive_of(cx) else {
            return Err(no_drive(name));
        };
        let weak = self.engine.clone();
        let name = name.to_string();
        drive.inline_blocking(
            move |py| {
                let engine = engine_object(py, &weak)?;
                engine.getattr(name.as_str())?.call1((engine.clone(),))?;
                Ok(py.None())
            },
            |_py, _value| Ok(()),
        )
    }

    fn host_rule_files<'a>(
        &'a self,
        cx: &CallCx,
    ) -> PortFuture<'a, protocore::runtime::query_engine::HostRuleFiles> {
        let Some(drive) = drive_of(cx) else {
            return protocore::ports::ready(Err(no_drive("rule_files")));
        };
        let weak = self.engine.clone();
        Box::pin(drive.inline(
            move |py| {
                let engine = engine_object(py, &weak)?;
                Ok(rule_files_helper(py)?.call1((engine,))?.unbind())
            },
            |py, value| {
                value
                    .extract::<(Vec<(String, String)>, Vec<String>)>()
                    .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        ))
    }

    fn host_rule_file_tuples(
        &self,
        cx: &CallCx,
    ) -> Result<protocore::runtime::query_engine::HostRuleFiles, PortError> {
        let Some(drive) = drive_of(cx) else {
            return Err(no_drive("rule_files"));
        };
        let weak = self.engine.clone();
        drive.inline_blocking(
            move |py| {
                let engine = engine_object(py, &weak)?;
                Ok(rule_files_helper(py)?
                    .getattr("__globals__")?
                    .get_item("_rule_file_tuples")?
                    .call1((engine,))?
                    .unbind())
            },
            |py, value| {
                value
                    .extract::<(Vec<(String, String)>, Vec<String>)>()
                    .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        )
    }

    fn host_request_estimate(&self) -> bool {
        self.cell
            .host_request_estimate
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn host_estimate_request_prompt_tokens(
        &self,
        cx: &CallCx,
        request: &protocore::contracts::llm::LLMRequest,
    ) -> Result<i64, PortError> {
        let Some(drive) = drive_of(cx) else {
            return Err(no_drive("estimate_request_prompt_tokens"));
        };
        let weak = self.engine.clone();
        let request = request.clone();
        drive.inline_blocking(
            move |py| {
                let engine = engine_object(py, &weak)?;
                let request = crate::compat::convert::model_to_host(
                    py,
                    "protocore.contracts.llm.LLMRequest",
                    &request,
                )?;
                Ok(crate::bind::leaves::facade_attr(
                    py,
                    "protocore.runtime.request_budget",
                    "estimate_request_prompt_tokens",
                )?
                .call1((request, engine.getattr("config")?.getattr("rc")?))?
                .unbind())
            },
            |py, value| {
                value
                    .extract::<i64>()
                    .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        )
    }

    fn host_lifecycle(&self) -> bool {
        self.cell
            .host_lifecycle
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn host_fire_lifecycle<'a>(
        &'a self,
        cx: &CallCx,
        point: protocore::contracts::types::HookEvent,
        payload: serde_json::Map<String, serde_json::Value>,
    ) -> PortFuture<
        'a,
        (
            protocore::contracts::middleware::LifecycleOutcome,
            Option<protocore::runtime::events::envelope::TurnEvent>,
        ),
    > {
        let Some(drive) = drive_of(cx) else {
            return protocore::ports::ready(Err(no_drive("fire_lifecycle")));
        };
        let weak = self.engine.clone();
        Box::pin(drive.inline(
            move |py| {
                let engine = engine_object(py, &weak)?;
                let point =
                    crate::bind::leaves::facade_attr(py, "protocore.contracts.types", "HookEvent")?
                        .call1((point.as_str(),))?;
                let payload =
                    crate::types::pydantic::json_to_py(py, &serde_json::Value::Object(payload))?;
                Ok(crate::bind::leaves::facade_attr(
                    py,
                    "protocore.runtime.correctness_bind",
                    "fire_lifecycle",
                )?
                .call1((engine, point, payload))?
                .unbind())
            },
            |py, value| {
                (|| -> PyResult<_> {
                    let pair = value.cast::<PyTuple>()?;
                    let outcome = crate::compat::convert::model_from_host(
                        &pair.get_item(0)?,
                        "protocore.contracts.middleware.LifecycleOutcome",
                    )?;
                    let event = pair.get_item(1)?;
                    let event = if event.is_none() {
                        None
                    } else {
                        Some(crate::rt::callable::turn_event_from_py(&event)?)
                    };
                    Ok((outcome, event))
                })()
                .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        ))
    }

    fn host_manager(&self) -> bool {
        self.cell
            .host_manager
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn host_compaction_pass<'a>(
        &'a self,
        cx: &CallCx,
        call: protocore::runtime::query_engine::HostPassCall,
    ) -> PortFuture<'a, protocore::runtime::query_engine::HostPassOutcome> {
        let Some(drive) = drive_of(cx) else {
            return protocore::ports::ready(Err(no_drive("context_manager.force_compaction")));
        };
        let weak = self.engine.clone();
        Box::pin(drive.inline(
            move |py| {
                crate::bind::context_manager::host_pass::start(
                    py,
                    &engine_object(py, &weak)?,
                    &call,
                )
            },
            |py, value| {
                crate::bind::context_manager::host_pass::finish(py, &value)
                    .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        ))
    }

    fn host_has_proactive_work(
        &self,
        cx: &CallCx,
        force: bool,
        protect_tail_from_index: Option<i64>,
        llm_tiers: bool,
    ) -> Result<bool, PortError> {
        let Some(drive) = drive_of(cx) else {
            return Err(no_drive("context_manager.has_proactive_work"));
        };
        let weak = self.engine.clone();
        drive.inline_blocking(
            move |py| {
                let engine = engine_object(py, &weak)?;
                let kwargs = pyo3::types::PyDict::new(py);
                kwargs.set_item("force", force)?;
                kwargs.set_item("protect_tail_from_index", protect_tail_from_index)?;
                kwargs.set_item("llm_tiers", llm_tiers)?;
                Ok(engine
                    .getattr("context_manager")?
                    .getattr("has_proactive_work")?
                    .call(
                        (
                            engine.getattr("history")?,
                            engine.getattr("compaction_state")?,
                        ),
                        Some(&kwargs),
                    )?
                    .unbind())
            },
            |py, value| {
                value
                    .is_truthy()
                    .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        )
    }

    fn host_build_context(&self) -> bool {
        self.cell
            .host_build_context
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn host_build_context_call(
        &self,
        cx: &CallCx,
        call: HostBuildContext,
    ) -> Result<HostContextBundle, PortError> {
        let Some(drive) = drive_of(cx) else {
            return Err(no_drive("context_manager.build_context"));
        };
        let weak = self.engine.clone();
        let cell = self.cell.clone();
        drive.inline_blocking(
            move |py| {
                let engine = engine_object(py, &weak)?;
                let tools = ToolObjects::of(py, &cell.tool_objects, &call.tools)?;
                build_context_of_host(py, &engine, call, &tools)
            },
            |py, value| {
                host_bundle(&value).map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
            },
        )
    }

    fn persist_history(&self, cx: &CallCx) -> Option<Result<(), PortError>> {
        let Some(drive) = drive_of(cx) else {
            return Some(Err(no_drive("persist_history")));
        };
        let weak = self.engine.clone();
        Some(drive.inline_blocking(
            move |py| {
                let engine = engine_object(py, &weak)?;
                crate::bind::window::persist::persist_history(py, engine.as_any())?;
                Ok(py.None())
            },
            |_py, _value| Ok(()),
        ))
    }

    fn modified_core_policies(
        &self,
    ) -> Result<Vec<Arc<dyn protocore::ports::policy::TurnPolicy>>, PortError> {
        if !crate::bind::query_a::core_policies::any_modified() {
            return Ok(Vec::new());
        }
        py_enter(|py| {
            crate::bind::query_a::core_policies::modified(py)
                .map(|changed| {
                    changed
                        .iter()
                        .map(|policy| crate::compat::detect::turn_policy(policy.bind(py)))
                        .collect()
                })
                .map_err(|e| crate::rt::host_error::port_error_from_py(py, e))
        })
    }

    fn policy_persist_snapshot<'a>(&'a self, cx: &CallCx) -> Option<PortFuture<'a, ()>> {
        if !self.cell.host_has(POLICY_PERSIST_SNAPSHOT) {
            return None;
        }
        let Some(drive) = drive_of(cx) else {
            return Some(protocore::ports::ready(Err(no_drive(
                POLICY_PERSIST_SNAPSHOT,
            ))));
        };
        let weak = self.engine.clone();
        Some(Box::pin(drive.inline(
            move |py| {
                Ok(engine_object(py, &weak)?
                    .call_method0(POLICY_PERSIST_SNAPSHOT)?
                    .unbind())
            },
            |_py, _value| Ok(()),
        )))
    }

    fn persist_snapshot<'a>(&'a self, cx: &CallCx) -> Option<PortFuture<'a, ()>> {
        if !self.cell.host_has(PERSIST_SNAPSHOT) {
            return None;
        }
        let Some(drive) = drive_of(cx) else {
            return Some(protocore::ports::ready(Err(no_drive(PERSIST_SNAPSHOT))));
        };
        let weak = self.engine.clone();
        Some(Box::pin(drive.inline(
            move |py| {
                Ok(engine_object(py, &weak)?
                    .call_method0(PERSIST_SNAPSHOT)?
                    .unbind())
            },
            |_py, _value| Ok(()),
        )))
    }

    /// `engine.llm = chain.current()` and `engine.config =
    /// replace(engine.config, model_name=...)` (`query.py:3306-3307`): the
    /// Python object's own attributes follow the crate's swap. The provider
    /// the host gave is its own object again; one without a host object
    /// (a provider of native code only) leaves `engine.llm` as it was.
    fn provider_replaced(&self, llm: &Arc<dyn LlmProvider>, model_name: Option<&str>) {
        let provider = llm.host_object();
        let model_name = model_name.map(str::to_owned);
        let weak = self.engine.clone();
        let outcome = py_enter(|py| -> PyResult<()> {
            let engine = engine_object(py, &weak)?;
            let core = engine.cast::<QueryEngineCore>()?.get();
            if let Some(provider) = provider.as_ref().and_then(|v| host_object(py, v)) {
                core.keep_object(py, LLM_SLOT, &provider)?;
            }
            if let Some(model_name) = model_name {
                let kwargs = PyDict::new(py);
                kwargs.set_item("model_name", model_name)?;
                let config = py
                    .import("dataclasses")?
                    .getattr("replace")?
                    .call((engine.getattr("config")?,), Some(&kwargs))?;
                core.keep_object(py, CONFIG_SLOT, &config)?;
            }
            Ok(())
        });
        if let Err(err) = outcome {
            // The crate has already moved; a host object that cannot follow
            // is a fault of the binding, said where it happened.
            tracing::error!("engine.llm / engine.config did not follow the provider swap: {err}");
        }
    }

    /// The Python config follows what the native engine learned, so the
    /// next admission, which makes the native config again from it, keeps
    /// the factor. Held until the drive ends, and written then on the
    /// loop's thread: a worker of the drive does not take the GIL for it.
    fn calibration_changed(&self, factor: f64) {
        self.calibration.with(|pending| *pending = Some(factor));
    }

    fn enter_drive(&self, cx: &CallCx) -> Result<(), PortError> {
        let Some(drive) = drive_of(cx) else {
            return Ok(());
        };
        // On the loop's thread, in order with the drive's requests: the
        // consumer sees the task set before the drive's first event.
        let scope = cx.scope().clone();
        let cell = self.cell.clone();
        drive.on_loop(move |py| {
            let task = scope
                .host()
                .and_then(|h| h.downcast_ref::<DriveShared>())
                .and_then(|d| d.consumer_task(py).map(Bound::unbind));
            cell.set_current_task(task);
        });
        Ok(())
    }

    fn leave_drive(&self, cx: &CallCx) {
        let learned = self.calibration.with(Option::take);
        let Some(drive) = drive_of(cx) else {
            self.cell.set_current_task(None);
            if let Some(factor) = learned {
                let weak = self.engine.clone();
                report_calibration(py_enter(|py| write_calibration(py, &weak, factor)));
            }
            return;
        };
        // Before the drive's end reaches the consumer (the same queue).
        let cell = self.cell.clone();
        let weak = self.engine.clone();
        drive.on_loop(move |py| {
            cell.set_current_task(None);
            if let Some(factor) = learned {
                report_calibration(write_calibration(py, &weak, factor));
            }
        });
    }
}

/// `engine.context_manager.build_context(history=llm_history,
/// tools=tool_defs, system_prompt_sections=engine.config.system_prompt_sections,
/// skill_index_block=..., skills_loaded=engine._skill_loaded_bundles)`, the
/// keywords and their order as the reference's turn passes them
/// (`query.py:2713-2719`). The history is a list holding the engine
/// history's own objects.
fn build_context_of_host(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    call: HostBuildContext,
    tools: &ToolObjects,
) -> PyResult<Py<PyAny>> {
    let history = engine.getattr("history")?;
    let history = match history.cast::<EngineHistory>() {
        Ok(own) => own.borrow().view_objects(py, &call.history)?,
        Err(_) => call
            .history
            .iter()
            .map(|message| crate::compat::convert::model_to_host(py, MESSAGE, &**message))
            .collect::<PyResult<_>>()?,
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item("history", PyList::new(py, history)?)?;
    kwargs.set_item(
        "tools",
        PyList::new(py, tools.objects.iter().map(|tool| tool.bind(py)))?,
    )?;
    kwargs.set_item(
        "system_prompt_sections",
        engine
            .getattr("config")?
            .getattr("system_prompt_sections")?,
    )?;
    kwargs.set_item("skill_index_block", call.skill_index_block)?;
    kwargs.set_item("skills_loaded", engine.getattr("_skill_loaded_bundles")?)?;
    Ok(engine
        .getattr("context_manager")?
        .getattr("build_context")?
        .call((), Some(&kwargs))?
        .unbind())
}

/// The fields of the `ContextBundle` a host's `build_context` returned that
/// the request is built from. An object without one of them is a
/// `TypeError` naming it: the reference's turn fails on the same read
/// later, with less to say.
fn host_bundle(bundle: &Bound<'_, PyAny>) -> PyResult<HostContextBundle> {
    let field = |name: &str| -> PyResult<Bound<'_, PyAny>> {
        bundle.getattr_opt(name)?.ok_or_else(|| {
            let kind = bundle
                .get_type()
                .qualname()
                .map(|q| q.to_string())
                .unwrap_or_else(|_| "object".to_string());
            pyo3::exceptions::PyTypeError::new_err(format!(
                "engine.context_manager.build_context returned {kind}, not a ContextBundle: it \
                 has no '{name}', and the native turn builds the request from a bundle's \
                 messages, tools, system_prompt_sections, active_language and budgets"
            ))
        })
    };
    let messages = crate::bind::context_manager::common::messages_of(&field("messages")?)?;
    // The extension's own definitions are read as they stand, without a
    // dump; any other object through its dump.
    let tools = field("tools")?
        .try_iter()?
        .map(|tool| {
            let tool = tool?;
            match crate::types::contracts::types::tool_definition_of(&tool)? {
                Some(native) => Ok(native),
                None => crate::compat::convert::model_from_host(&tool, TOOL_DEFINITION),
            }
        })
        .collect::<PyResult<Vec<_>>>()?;
    let system_prompt_sections = field("system_prompt_sections")?
        .try_iter()?
        .map(|section| section?.extract::<String>())
        .collect::<PyResult<Vec<_>>>()?;
    let active_language: String = field("active_language")?.extract()?;
    let max_context: i64 = field("budgets")?.getattr("max_context")?.extract()?;
    Ok(HostContextBundle::new(
        messages,
        tools,
        system_prompt_sections,
        active_language,
        max_context,
    ))
}

/// `_rule_file_tuples` / `list_rule_files()` / `_rule_project_roots`
/// (`query.py:1371-1404`) over the host's engine object.
const RULE_FILES: &std::ffi::CStr = c"import inspect\n\ndef _rule_file_tuples(engine):\n    files = getattr(engine, 'rule_files', None)\n    out = [(str(item[0]), str(item[1])) for item in files] if files else []\n    raw = getattr(engine, 'rule_project_roots', ()) or ()\n    return out, [str(item) for item in raw]\n\nasync def _rule_files(engine):\n    files = getattr(engine, 'rule_files', None)\n    out = [(str(item[0]), str(item[1])) for item in files] if files else []\n    if not out:\n        loader = getattr(engine, 'list_rule_files', None)\n        if callable(loader):\n            loaded = loader()\n            if inspect.isawaitable(loaded):\n                loaded = await loaded\n            out = [(str(item[0]), str(item[1])) for item in (loaded or [])]\n    raw = getattr(engine, 'rule_project_roots', ()) or ()\n    return out, [str(item) for item in raw]\n";

fn rule_files_helper(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file = std::ffi::CString::new(file)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let module = PyModule::from_code(py, RULE_FILES, &file, c"protocore._rs._rule_files")?;
        Ok(module.getattr("_rule_files")?.unbind())
    })?;
    Ok(made.bind(py))
}
