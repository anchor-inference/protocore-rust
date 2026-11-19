// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Python `QueryEngineConfig` as the crate's.
//!
//! The Python object stays the host's (`engine.config is cfg`); the crate's
//! config is made from it when the engine is built, when `engine.config` is
//! assigned and when a run is admitted - so a value `object.__setattr__`
//! changed before the run is the one the turn reads. Collaborators become
//! ports through the same detector the engine's ports use; the object itself
//! travels as `host`, handed back as itself.

use std::collections::BTreeSet;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyString;
use serde_json::{Map, Value};

use protocore::contracts::evidence::VerificationDelivery;
use protocore::contracts::types::ToolPrecondition;
use protocore::ports::HostValue;
use protocore::ports::contract as c;
use protocore::runtime::query_engine::QueryEngineConfig;
use protocore::runtime::query_engine::config::DiscoveredTool;

use crate::compat::convert::{FromHost, enum_value, model_from_host};
use crate::compat::detect;
use crate::types::tool_roles::PyToolRoleMap;

fn string(cfg: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    cfg.getattr(name)?.extract()
}

fn opt_string(cfg: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<String>> {
    cfg.getattr(name)?.extract()
}

fn strings<C: FromIterator<String>>(cfg: &Bound<'_, PyAny>, name: &str) -> PyResult<C> {
    cfg.getattr(name)?
        .try_iter()?
        .map(|item| item.and_then(|i| i.extract::<String>()))
        .collect()
}

fn present<'py>(cfg: &Bound<'py, PyAny>, name: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    let value = cfg.getattr(name)?;
    Ok((!value.is_none()).then_some(value))
}

/// The crate's config of the Python config `cfg` for the engine object
/// behind `weak` (`weakref.ref(engine)`): [`config_to_native`] and the
/// self-verify trigger, which the reference calls with the engine itself.
pub(crate) fn engine_config(
    cfg: &Bound<'_, PyAny>,
    weak: &Py<PyAny>,
) -> PyResult<QueryEngineConfig> {
    let mut out = config_to_native(cfg)?;
    out.pre_terminal_self_verify_call = super::self_verify::self_verify_call(cfg, weak)?;
    out.pre_dispatch_terminal_verify_call = super::self_verify::pre_dispatch_call(cfg, weak)?;
    Ok(out)
}

/// The crate's config of the Python config `cfg`.
pub(crate) fn config_to_native(cfg: &Bound<'_, PyAny>) -> PyResult<QueryEngineConfig> {
    // The configuration is read at once, its constants and all: run with\nthe stack a walk keeps in hand, on a segment when a small host thread\nhas less.
    protocore::exec::stack::grow(move || {
        let mut out = QueryEngineConfig::new(
            string(cfg, "run_id")?,
            string(cfg, "tenant_id")?,
            string(cfg, "session_id")?,
            string(cfg, "model_name")?,
        );
        out.account_id = string(cfg, "account_id")?;
        out.subagent_id = opt_string(cfg, "subagent_id")?;
        out.parent_run_id = opt_string(cfg, "parent_run_id")?;
        out.root_run_id = string(cfg, "root_run_id")?;
        out.run_depth = cfg.getattr("run_depth")?.extract()?;
        out.verification_delivery = match present(cfg, "verification_delivery")? {
            Some(v) => Some(
                serde_json::from_value::<VerificationDelivery>(Value::String(enum_value(&v)?))
                    .map_err(|e| PyValueError::new_err(e.to_string()))?,
            ),
            None => None,
        };
        out.system_prompt_sections = strings(cfg, "system_prompt_sections")?;
        out.tool_visibility_policy =
            c::ToolVisibilityPolicy::from_host(&cfg.getattr("tool_visibility_policy")?)?;
        out.pinned_skill_names = strings::<BTreeSet<String>>(cfg, "pinned_skill_names")?;
        out.rc = c::SharedLoopConstants::from_host(&cfg.getattr("rc")?)?;
        out.execution_profile = string(cfg, "execution_profile")?;
        out.run_mode = string(cfg, "run_mode")?;
        out.thinking_enabled = cfg.getattr("thinking_enabled")?.is_truthy()?;
        out.reasoning_effort = string(cfg, "reasoning_effort")?;
        out.expected_terminal_tool = opt_string(cfg, "expected_terminal_tool")?;
        out.cache_observer = present(cfg, "cache_observer")?.map(|o| detect::cache_observer(&o));
        out.request_manifest_sink =
            present(cfg, "request_manifest_sink")?.map(|o| detect::request_manifest_sink(&o));
        out.reasoning_effort_classifier = present(cfg, "reasoning_effort_classifier")?
            .map(|o| detect::reasoning_effort_classifier(&o));
        out.turn_context_provider =
            present(cfg, "turn_context_provider")?.map(|o| detect::turn_context_provider(&o));
        out.pre_terminal_self_verify_trigger = present(cfg, "pre_terminal_self_verify_trigger")?
            .map(|o| HostValue::from_host(&o))
            .transpose()?;
        out.pre_dispatch_terminal_verify_trigger =
            present(cfg, "pre_dispatch_terminal_verify_trigger")?
                .map(|o| HostValue::from_host(&o))
                .transpose()?;
        out.resilience_classifier =
            present(cfg, "resilience_classifier")?.map(|o| detect::resilience_classifier(&o));
        let roles = cfg.getattr("tool_roles")?;
        out.tool_roles = roles.cast::<PyToolRoleMap>()?.get().inner.clone();
        out.work_session_id = string(cfg, "work_session_id")?;
        out.subagent_tool_allowlist = strings::<BTreeSet<String>>(cfg, "subagent_tool_allowlist")?;
        out.discovered_tools = cfg
            .getattr("discovered_tools")?
            .try_iter()?
            .map(|item| {
                let item = item?;
                if let Ok(name) = item.cast::<PyString>() {
                    Ok(DiscoveredTool::Name(name.to_str()?.to_string()))
                } else {
                    Ok(DiscoveredTool::Entry(Map::<String, Value>::from_host(
                        &item,
                    )?))
                }
            })
            .collect::<PyResult<_>>()?;
        out.loaded_tool_groups = strings(cfg, "loaded_tool_groups")?;
        out.tool_rules_mark_key = string(cfg, "tool_rules_mark_key")?;
        out.tool_rules_session_id = opt_string(cfg, "tool_rules_session_id")?;
        out.cache_key = opt_string(cfg, "cache_key")?;
        out.trimmed_tool_result_ids = strings(cfg, "trimmed_tool_result_ids")?;
        out.tool_group_loads = cfg
            .getattr("tool_group_loads")?
            .call_method0("items")?
            .try_iter()?
            .map(|item| item?.extract::<(String, String)>())
            .collect::<PyResult<_>>()?;
        out.tool_preconditions = cfg
            .getattr("tool_preconditions")?
            .try_iter()?
            .map(|item| {
                model_from_host::<ToolPrecondition>(
                    &item?,
                    "protocore.contracts.types.ToolPrecondition",
                )
            })
            .collect::<PyResult<_>>()?;
        out.prompt_provider =
            present(cfg, "prompt_provider")?.map(|o| detect::prompt_provider(&o).0);
        out.host = Some(HostValue::from_host(cfg)?);
        out.validate()
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(out)
    })
}
