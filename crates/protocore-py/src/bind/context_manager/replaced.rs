// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tier functions a host has put in the place of the manager's own.
//!
//! The pin's manager looks `run_tier1_truncation`, `run_tier2_summarisation`,
//! `run_tier3_fold` and `run_floor` up in its module at every call
//! (`runtime/context/manager.py:402, 637, 657, 708`), so a host that
//! replaces one (`monkeypatch.setattr("protocore.runtime.context.manager.
//! run_floor", ...)`, a fault injected into a tier) changes what a pass does.
//! The crate's manager calls the tiers through `PassTiers`; this is the
//! implementation that, for each tier the host replaced, calls the host's
//! function with the arguments the pin passes it (keyword for keyword), in the
//! awaiting task, and takes what it raises as the pass takes a tier's error.
//!
//! **A replacement that returns.** The pass works on its own view of the
//! history and its own state and ledger, and writes them back when it ends; a
//! replacement that returns a result would have to change them through the
//! objects it was given, which the pass would then have to read back. That is
//! not carried: a replacement that returns ends the pass with `UnbuiltError`
//! (an exception outside `except Exception`, so it is not read as the tier
//! failing). One that raises, which is what a fault injected into a tier does,
//! is carried in full. The history the replacement is given is the pass's view
//! at that point (earlier tiers' changes included), written to the caller's
//! list before the call; the state is the caller's object as the pass started
//! (its fields are written back when the pass ends, so a replacement that
//! reads them sees the values from before the pass).

use std::convert::Infallible;
use std::sync::Arc;

use futures::future::BoxFuture;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PySlice, PyTuple};

use protocore::ports::{CallCx, PortError, Raised};
use protocore::runtime::context::compaction::{
    CompactionError, CompactionHistory, CompactionModel, CompactionState, FloorOptions,
    FloorResult, FoldOptions, Tier1Options, Tier1Result, Tier2Options, Tier2Result, Tier3Result,
};
use protocore::runtime::context::ledger::Ledger;
use protocore::runtime::context::manager::{PassTiers, TierArgs};

use super::common::HostHistory;
use super::manager::Recording;
use crate::bind::leaves::facade_attr;
use crate::compat::host::drive_of;
use crate::types::pydantic::json_to_py;

const MANAGER: &str = "protocore.runtime.context.manager";
/// The extension's own namespace of the compaction module: where the tier
/// functions the facade imports come from.
const NATIVE_COMPACTION: &str = "protocore._rs.runtime.context.compaction";
const LEDGER: &str = "protocore.runtime.context.ledger";

/// The four tier names of the manager's module.
const TIERS: [&str; 4] = [
    "run_tier1_truncation",
    "run_tier2_summarisation",
    "run_tier3_fold",
    "run_floor",
];

/// The functions the host has put in the place of the tiers, by tier.
#[derive(Default)]
pub(super) struct Replaced {
    functions: [Option<Arc<Py<PyAny>>>; 4],
}

impl Replaced {
    /// What the manager's module holds now, against what the extension built:
    /// a name that is another object has been replaced.
    pub(super) fn read(py: Python<'_>) -> PyResult<Self> {
        let modules = py.import("sys")?.getattr("modules")?;
        let manager = modules.get_item(MANAGER)?;
        let native = modules.get_item(NATIVE_COMPACTION)?;
        let mut functions: [Option<Arc<Py<PyAny>>>; 4] = Default::default();
        for (slot, name) in functions.iter_mut().zip(TIERS) {
            let held = manager.getattr(name)?;
            if !held.is(&native.getattr(name)?) {
                *slot = Some(Arc::new(held.unbind()));
            }
        }
        Ok(Self { functions })
    }
}

/// Whether a tier of the manager's module is replaced
/// (`monkeypatch.setattr("protocore.runtime.context.manager.run_floor", f)`):
/// the reference's turn reaches it through the engine's manager, so the
/// turn's passes go through the host's manager then, whose pass carries the
/// replacement ([`Replaced`]).
pub(crate) fn tiers_replaced(py: Python<'_>) -> PyResult<bool> {
    Ok(Replaced::read(py)?.functions.iter().any(Option::is_some))
}

/// The caller's objects a replacement is handed, as the pass was given them.
pub(super) struct HostArgs {
    pub history: Py<PyAny>,
    pub state: Py<PyAny>,
    pub rc: Py<PyAny>,
    pub blob_store: Py<PyAny>,
    pub tool_roles: Py<PyAny>,
    pub llm: Py<PyAny>,
    pub prompts: Py<PyAny>,
    pub model_name: String,
    pub observability: Option<Py<PyAny>>,
    pub record_request: Option<Py<PyAny>>,
    pub read: Arc<HostHistory>,
}

/// A Python object of an optional host value, `None` for none.
fn opt(py: Python<'_>, value: &Option<Py<PyAny>>) -> Py<PyAny> {
    value
        .as_ref()
        .map_or_else(|| py.None(), |v| v.clone_ref(py))
}

fn ledger_py(py: Python<'_>, ledger: &Option<Ledger>) -> PyResult<Py<PyAny>> {
    match ledger {
        None => Ok(py.None()),
        Some(ledger) => Ok(facade_attr(py, LEDGER, "Ledger")?
            .call_method1("from_dict", (json_to_py(py, &ledger.to_dict())?,))?
            .unbind()),
    }
}

/// The arguments of a replacement call: the positional ones and the keywords.
type Built<'py> = (Vec<Py<PyAny>>, Bound<'py, PyDict>);

/// The tiers of a pass: the host's where it replaced them, the crate's
/// (noting whether tier 2 returned) elsewhere.
pub(super) struct Hosted {
    pub replaced: Replaced,
    pub host: Arc<HostArgs>,
    pub recording: Recording,
}

impl Hosted {
    /// Call the host's `function` the way the pin calls the tier, after the
    /// pass's view of the history has been written to the caller's list.
    /// `build` makes the arguments under the GIL.
    fn call<'a, T: Send + 'static>(
        &self,
        cx: &'a CallCx,
        name: &'static str,
        function: Arc<Py<PyAny>>,
        view: &CompactionHistory,
        build: impl for<'py> FnOnce(Python<'py>, &HostArgs) -> PyResult<Built<'py>> + Send + 'static,
    ) -> BoxFuture<'a, Result<T, CompactionError>> {
        let host = self.host.clone();
        let view = view.clone();
        Box::pin(async move {
            let Some(drive) = drive_of(cx) else {
                return Err(CompactionError::Port(PortError::exception(
                    [
                        "builtins.RuntimeError",
                        "builtins.Exception",
                        "builtins.BaseException",
                    ],
                    "a replaced tier is called only in a drive of the binding",
                )));
            };
            let call = drive.inline(
                move |py| {
                    let items = host.read.answer(py, &view)?;
                    host.history
                        .bind(py)
                        .set_item(PySlice::full(py), PyList::new(py, items)?)?;
                    let (positional, kwargs) = build(py, &host)?;
                    let positional = PyTuple::new(py, positional)?;
                    Ok(function.bind(py).call(positional, Some(&kwargs))?.unbind())
                },
                move |_py, _value| -> Result<Infallible, PortError> {
                    Err(PortError::Base(Raised::new(
                        [
                            "protocore._rs.UnbuiltError",
                            "builtins.NotImplementedError",
                            "builtins.BaseException",
                        ],
                        format!(
                            "{MANAGER}.{name} was replaced by a function that returned; the \
                             native pass carries a replacement that raises, not one that returns \
                             a result"
                        ),
                    )))
                },
            );
            match call.await {
                Ok(never) => match never {},
                Err(error) => Err(CompactionError::Port(error)),
            }
        })
    }
}

fn kwargs<'py>(
    py: Python<'py>,
    items: Vec<(&'static str, Py<PyAny>)>,
) -> PyResult<Bound<'py, PyDict>> {
    let out = PyDict::new(py);
    for (key, value) in items {
        out.set_item(key, value)?;
    }
    Ok(out)
}

fn int(py: Python<'_>, value: Option<i64>) -> Py<PyAny> {
    match value {
        Some(v) => v
            .into_pyobject(py)
            .map_or_else(|_| py.None(), |o| o.into_any().unbind()),
        None => py.None(),
    }
}

fn flag(py: Python<'_>, value: bool) -> Py<PyAny> {
    PyBool::new(py, value).to_owned().into_any().unbind()
}

fn text(py: Python<'_>, value: &str) -> PyResult<Py<PyAny>> {
    Ok(value.into_pyobject(py)?.into_any().unbind())
}

impl PassTiers for Hosted {
    fn tier1<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        threshold: i64,
        options: &'a Tier1Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier1Result, CompactionError>> {
        let Some(function) = self.replaced.functions[0].clone() else {
            return self
                .recording
                .tier1(args, history, threshold, options, ledger);
        };
        let ledger = ledger.map(|l| l.clone());
        let tenant = args.store.tenant_id.clone();
        let options = options.clone();
        self.call(args.cx, TIERS[0], function, history, move |py, host| {
            let items = vec![
                ("history", host.history.clone_ref(py)),
                ("blob_store", host.blob_store.clone_ref(py)),
                ("tenant_id", text(py, &tenant)?),
                ("rc", host.rc.clone_ref(py)),
                ("truncation_threshold_tokens", int(py, Some(threshold))),
                ("keep_recent_turns", int(py, options.keep_recent_turns)),
                (
                    "protect_tail_from_index",
                    int(py, options.protect_tail_from_index),
                ),
                ("mask_by_age", flag(py, options.mask_by_age)),
                ("free_target_tokens", int(py, options.free_target_tokens)),
                ("ledger", ledger_py(py, &ledger)?),
            ];
            Ok((Vec::new(), kwargs(py, items)?))
        })
    }

    fn tier2<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a Tier2Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier2Result, CompactionError>> {
        let Some(function) = self.replaced.functions[1].clone() else {
            return self
                .recording
                .tier2(args, history, model, state, options, ledger);
        };
        let ledger = ledger.map(|l| l.clone());
        let tenant = args.store.tenant_id.clone();
        let options = options.clone();
        self.call(args.cx, TIERS[1], function, history, move |py, host| {
            let items = vec![
                ("history", host.history.clone_ref(py)),
                ("compaction_llm", host.llm.clone_ref(py)),
                ("state", host.state.clone_ref(py)),
                ("rc", host.rc.clone_ref(py)),
                ("model_name", text(py, &host.model_name)?),
                ("observability", opt(py, &host.observability)),
                (
                    "protect_tail_from_index",
                    int(py, options.protect_tail_from_index),
                ),
                ("free_target_tokens", int(py, options.free_target_tokens)),
                ("record_request", opt(py, &host.record_request)),
                ("prompts", host.prompts.clone_ref(py)),
                ("keep_recent_turns", int(py, options.keep_recent_turns)),
                (
                    "compact_seeded_history",
                    flag(py, options.compact_seeded_history),
                ),
                (
                    "seeds_first_keep_turns",
                    int(py, options.seeds_first_keep_turns),
                ),
                (
                    "seeded_answers_budget_tokens",
                    int(py, options.seeded_answers_budget_tokens),
                ),
                ("retry_failed_units", flag(py, options.retry_failed_units)),
                ("blob_store", host.blob_store.clone_ref(py)),
                ("tenant_id", text(py, &tenant)?),
                ("ledger", ledger_py(py, &ledger)?),
                ("roles", host.tool_roles.clone_ref(py)),
            ];
            Ok((Vec::new(), kwargs(py, items)?))
        })
    }

    fn fold<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a FoldOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier3Result, CompactionError>> {
        let Some(function) = self.replaced.functions[2].clone() else {
            return self
                .recording
                .fold(args, history, model, state, options, ledger);
        };
        let ledger = ledger.map(|l| l.clone());
        let tenant = args.store.tenant_id.clone();
        let options = options.clone();
        self.call(args.cx, TIERS[2], function, history, move |py, host| {
            let items = vec![
                ("history", host.history.clone_ref(py)),
                ("compaction_llm", host.llm.clone_ref(py)),
                ("state", host.state.clone_ref(py)),
                ("rc", host.rc.clone_ref(py)),
                ("model_name", text(py, &host.model_name)?),
                ("observability", opt(py, &host.observability)),
                (
                    "protect_tail_from_index",
                    int(py, options.protect_tail_from_index),
                ),
                ("record_request", opt(py, &host.record_request)),
                ("prompts", host.prompts.clone_ref(py)),
                ("keep_recent_turns", int(py, options.keep_recent_turns)),
                (
                    "compact_seeded_history",
                    flag(py, options.compact_seeded_history),
                ),
                (
                    "seeds_first_keep_turns",
                    int(py, options.seeds_first_keep_turns),
                ),
                ("blob_store", host.blob_store.clone_ref(py)),
                ("tenant_id", text(py, &tenant)?),
                ("ledger", ledger_py(py, &ledger)?),
                ("roles", host.tool_roles.clone_ref(py)),
            ];
            Ok((Vec::new(), kwargs(py, items)?))
        })
    }

    fn floor<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        free_target_tokens: i64,
        options: &'a FloorOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<FloorResult, CompactionError>> {
        let Some(function) = self.replaced.functions[3].clone() else {
            return self
                .recording
                .floor(args, history, free_target_tokens, options, ledger);
        };
        let ledger = ledger.map(|l| l.clone());
        let tenant = args.store.tenant_id.clone();
        let options = options.clone();
        self.call(args.cx, TIERS[3], function, history, move |py, host| {
            // `run_floor(history, rc, free_target_tokens=..., ...)`: the
            // history and the constants positionally (`manager.py:708`).
            let items = vec![
                ("free_target_tokens", int(py, Some(free_target_tokens))),
                ("keep_recent_turns", int(py, options.keep_recent_turns)),
                (
                    "protect_tail_from_index",
                    int(py, options.protect_tail_from_index),
                ),
                (
                    "compact_seeded_history",
                    flag(py, options.compact_seeded_history),
                ),
                (
                    "seeds_first_keep_turns",
                    int(py, options.seeds_first_keep_turns),
                ),
                (
                    "seeded_answers_budget_tokens",
                    int(py, options.seeded_answers_budget_tokens),
                ),
                ("ledger", ledger_py(py, &ledger)?),
                ("roles", host.tool_roles.clone_ref(py)),
                ("blob_store", host.blob_store.clone_ref(py)),
                ("tenant_id", text(py, &tenant)?),
            ];
            Ok((
                vec![host.history.clone_ref(py), host.rc.clone_ref(py)],
                kwargs(py, items)?,
            ))
        })
    }
}
