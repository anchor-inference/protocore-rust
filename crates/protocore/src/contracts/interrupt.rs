// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/interrupt.py @ 0e80b0c: what a run is
//! waiting for, stated as a value rather than as a latch.

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::contracts::types::str_enum;

str_enum!(
    /// What kind of wait an interrupt stands for.
    InterruptKind {
        /// A gate parked the call before the tool was reached. Nothing ran.
        Approval = "approval",
        /// The tool ran far enough to ask a person something and is holding.
        Question = "question",
        /// The call was handed outside the run; its result arrives by another route.
        ExternalCall = "external_call",
    }
);

str_enum!(
    /// What was decided about one open interrupt.
    InterruptDecision {
        /// Run the parked call, optionally with corrected arguments.
        Approve = "approve",
        /// Do not run it. The refusal is recorded as the call's result.
        Deny = "deny",
        /// The answer to what was asked, or the result that arrived from outside.
        Answer = "answer",
        /// No decision will ever come. The call is closed as never having run.
        Abandon = "abandon",
    }
);

impl InterruptKind {
    /// The decisions that may resolve an interrupt of this kind (`LEGAL_DECISIONS`).
    pub fn legal_decisions(self) -> &'static [InterruptDecision] {
        use InterruptDecision as D;
        match self {
            Self::Approval => &[D::Approve, D::Deny, D::Abandon],
            Self::Question | Self::ExternalCall => &[D::Answer, D::Abandon],
        }
    }
}

/// A resolution map that does not answer the interrupts actually open.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct InterruptResolutionError(pub String);

/// The hex digits of an interrupt id after its prefix.
const INTERRUPT_ID_HEX_DIGITS: usize = 16;

/// A fresh identity for one wait: `int_` and sixteen hex digits.
pub fn new_interrupt_id() -> String {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("int_{}", &hex[..INTERRUPT_ID_HEX_DIGITS])
}

/// An integer that is not a bool.
fn int_of(value: Option<&Value>) -> Option<i64> {
    value?.as_i64()
}

/// One thing a run is waiting for, with an identity a host can quote.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingInterrupt {
    /// The interrupt's id, which a resolution quotes.
    pub interrupt_id: String,
    /// What the run waits for: an approval or an answer.
    pub kind: InterruptKind,
    /// The tool call the run parked.
    pub tool_call_id: String,
    /// The name of that tool.
    pub tool_name: String,
    /// What the host shows the person deciding (arguments, question, ...).
    pub payload: Map<String, Value>,
    /// When the interrupt was opened, in epoch milliseconds.
    pub created_at_ms: i64,
    /// When it lapses, in epoch milliseconds; `None` is never.
    pub expires_at_ms: Option<i64>,
}

impl PendingInterrupt {
    /// Whether this wait can no longer be answered at `now_ms`.
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.expires_at_ms.is_some_and(|expires| now_ms >= expires)
    }

    /// The interrupt as the JSON object the reference writes.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("interrupt_id".into(), self.interrupt_id.clone().into());
        out.insert("kind".into(), self.kind.as_str().into());
        out.insert("tool_call_id".into(), self.tool_call_id.clone().into());
        out.insert("tool_name".into(), self.tool_name.clone().into());
        out.insert("payload".into(), Value::Object(self.payload.clone()));
        out.insert("created_at_ms".into(), self.created_at_ms.into());
        out.insert(
            "expires_at_ms".into(),
            self.expires_at_ms.map_or(Value::Null, Value::from),
        );
        out
    }

    /// Read one back, refusing a record whose kind this build cannot place.
    pub fn from_dict(data: &Map<String, Value>) -> Result<Self, InterruptResolutionError> {
        let raw_kind = data.get("kind").cloned().unwrap_or(Value::Null);
        let kind = python_str(&raw_kind)
            .parse::<InterruptKind>()
            .map_err(|_| {
                InterruptResolutionError(format!(
                    "pending interrupt names an unknown kind {}",
                    python_repr(&raw_kind)
                ))
            })?;
        let interrupt_id = match data.get("interrupt_id") {
            Some(Value::String(id)) if !id.is_empty() => id.clone(),
            _ => {
                return Err(InterruptResolutionError(
                    "pending interrupt has no interrupt_id".into(),
                ));
            }
        };
        let tool_call_id = match data.get("tool_call_id") {
            Some(Value::String(id)) if !id.is_empty() => id.clone(),
            _ => {
                return Err(InterruptResolutionError(format!(
                    "pending interrupt {} has no tool_call_id",
                    python_repr(&Value::String(interrupt_id))
                )));
            }
        };
        Ok(Self {
            interrupt_id,
            kind,
            tool_call_id,
            tool_name: data
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            payload: data
                .get("payload")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            created_at_ms: int_of(data.get("created_at_ms")).unwrap_or(0),
            expires_at_ms: int_of(data.get("expires_at_ms")),
        })
    }
}

/// `str(value)` of a JSON value the way Python prints it.
fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => crate::json_utils::marker::text(other),
    }
}

/// `repr(value)` of a JSON scalar the way Python prints it.
fn python_repr(value: &Value) -> String {
    match value {
        Value::String(text) => format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'")),
        other => python_str(other),
    }
}

/// The decision on one open interrupt.
#[derive(Clone, Debug, PartialEq)]
pub struct InterruptResolution {
    /// The interrupt this resolves.
    pub interrupt_id: String,
    /// Approve, deny or answer.
    pub decision: InterruptDecision,
    /// The tool's arguments as approved, when the approver changed them.
    pub updated_input: Option<Map<String, Value>>,
    /// The answer to the tool's question.
    pub answer: Option<String>,
    /// Why the decision was taken, passed to the model with a denial.
    pub reason: Option<String>,
}

impl InterruptResolution {
    /// A resolution of `interrupt_id` with `decision` and nothing else.
    pub fn new(interrupt_id: impl Into<String>, decision: InterruptDecision) -> Self {
        Self {
            interrupt_id: interrupt_id.into(),
            decision,
            updated_input: None,
            answer: None,
            reason: None,
        }
    }

    /// The resolution as the JSON object the reference writes.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("interrupt_id".into(), self.interrupt_id.clone().into());
        out.insert("decision".into(), self.decision.as_str().into());
        out.insert(
            "updated_input".into(),
            self.updated_input
                .clone()
                .map_or(Value::Null, Value::Object),
        );
        out.insert(
            "answer".into(),
            self.answer.clone().map_or(Value::Null, Value::String),
        );
        out.insert(
            "reason".into(),
            self.reason.clone().map_or(Value::Null, Value::String),
        );
        out
    }

    /// A resolution from its JSON object, refused when a field has the wrong type.
    pub fn from_dict(data: &Map<String, Value>) -> Result<Self, InterruptResolutionError> {
        let raw = data.get("decision").cloned().unwrap_or(Value::Null);
        let decision = python_str(&raw).parse::<InterruptDecision>().map_err(|_| {
            InterruptResolutionError(format!(
                "resolution names an unknown decision {}",
                python_repr(&raw)
            ))
        })?;
        let interrupt_id = match data.get("interrupt_id") {
            Some(Value::String(id)) if !id.is_empty() => id.clone(),
            _ => {
                return Err(InterruptResolutionError(
                    "resolution has no interrupt_id".into(),
                ));
            }
        };
        Ok(Self {
            interrupt_id,
            decision,
            updated_input: data
                .get("updated_input")
                .and_then(Value::as_object)
                .cloned(),
            answer: data
                .get("answer")
                .and_then(Value::as_str)
                .map(str::to_owned),
            reason: data
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }
}

/// The durable form of everything a run is waiting for.
pub fn serialise_interrupts(interrupts: &[PendingInterrupt]) -> Vec<Value> {
    interrupts
        .iter()
        .map(|item| Value::Object(item.to_dict()))
        .collect()
}

/// Read the durable form back, or refuse it.
pub fn deserialise_interrupts(
    value: &Value,
) -> Result<Vec<PendingInterrupt>, InterruptResolutionError> {
    let items = match value {
        Value::Null => return Ok(Vec::new()),
        Value::Array(items) => items,
        other => {
            return Err(InterruptResolutionError(format!(
                "pending interrupts must be a list, got {}",
                python_type_name(other)
            )));
        }
    };
    items
        .iter()
        .map(|item| match item {
            Value::Object(map) => PendingInterrupt::from_dict(map),
            other => Err(InterruptResolutionError(format!(
                "pending interrupt must be a mapping, got {}",
                python_type_name(other)
            ))),
        })
        .collect()
}

fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Add `interrupt` to the open set, keyed on the call it parks: a call
/// already parked keeps its identity and creation time.
pub fn park_interrupt(
    interrupts: &[PendingInterrupt],
    interrupt: PendingInterrupt,
) -> Vec<PendingInterrupt> {
    let mut out = interrupts.to_vec();
    if let Some(existing) = out
        .iter_mut()
        .find(|existing| existing.tool_call_id == interrupt.tool_call_id)
    {
        let tool_name = if interrupt.tool_name.is_empty() {
            existing.tool_name.clone()
        } else {
            interrupt.tool_name
        };
        *existing = PendingInterrupt {
            interrupt_id: existing.interrupt_id.clone(),
            kind: interrupt.kind,
            tool_call_id: interrupt.tool_call_id,
            tool_name,
            payload: interrupt.payload,
            created_at_ms: existing.created_at_ms,
            expires_at_ms: interrupt.expires_at_ms,
        };
        return out;
    }
    out.push(interrupt);
    out
}

/// Drop the wait that has been answered, by either of its two names.
pub fn release_interrupt(
    interrupts: &[PendingInterrupt],
    interrupt_id: Option<&str>,
    tool_call_id: Option<&str>,
) -> Vec<PendingInterrupt> {
    interrupts
        .iter()
        .filter(|item| {
            !(interrupt_id == Some(item.interrupt_id.as_str())
                || tool_call_id == Some(item.tool_call_id.as_str()))
        })
        .cloned()
        .collect()
}

/// The interrupt with id `interrupt_id` among `interrupts`.
pub fn find_interrupt<'a>(
    interrupts: &'a [PendingInterrupt],
    interrupt_id: &str,
) -> Option<&'a PendingInterrupt> {
    interrupts
        .iter()
        .find(|item| item.interrupt_id == interrupt_id)
}

/// The interrupt that parked the tool call `tool_call_id`.
pub fn find_interrupt_for_call<'a>(
    interrupts: &'a [PendingInterrupt],
    tool_call_id: &str,
) -> Option<&'a PendingInterrupt> {
    interrupts
        .iter()
        .find(|item| item.tool_call_id == tool_call_id)
}

/// The interrupts of one kind, in order.
pub fn interrupts_of_kind(
    interrupts: &[PendingInterrupt],
    kind: InterruptKind,
) -> Vec<PendingInterrupt> {
    interrupts
        .iter()
        .filter(|item| item.kind == kind)
        .cloned()
        .collect()
}

/// Python's `repr` of a list of strings.
fn repr_list<'a>(items: impl IntoIterator<Item = &'a str>) -> String {
    let parts: Vec<String> = items
        .into_iter()
        .map(|item| python_repr(&Value::String(item.to_owned())))
        .collect();
    format!("[{}]", parts.join(", "))
}

/// Pair every open interrupt with its decision, or refuse the map.
pub fn plan_resolution(
    interrupts: &[PendingInterrupt],
    resolutions: &IndexMap<String, InterruptResolution>,
    allow_partial: bool,
    now_ms: Option<i64>,
) -> Result<Vec<(PendingInterrupt, InterruptResolution)>, InterruptResolutionError> {
    let fail = |message: String| Err(InterruptResolutionError(message));
    let repr = |text: &str| python_repr(&Value::String(text.to_owned()));
    for (interrupt_id, resolution) in resolutions {
        if resolution.interrupt_id != *interrupt_id {
            return fail(format!(
                "resolution filed under {} names interrupt {}",
                repr(interrupt_id),
                repr(&resolution.interrupt_id)
            ));
        }
        let Some(pending) = find_interrupt(interrupts, interrupt_id) else {
            let mut open: Vec<&str> = interrupts
                .iter()
                .map(|item| item.interrupt_id.as_str())
                .collect();
            open.sort_unstable();
            open.dedup();
            return fail(format!(
                "no interrupt {} is open on this run; open: {}",
                repr(interrupt_id),
                repr_list(open)
            ));
        };
        let legal = pending.kind.legal_decisions();
        if !legal.contains(&resolution.decision) {
            let mut names: Vec<&str> = legal.iter().map(|decision| decision.as_str()).collect();
            names.sort_unstable();
            return fail(format!(
                "interrupt {} is a {} and cannot be resolved by {}; it takes one of {}",
                repr(interrupt_id),
                pending.kind,
                resolution.decision,
                repr_list(names)
            ));
        }
        if resolution.decision == InterruptDecision::Answer
            && resolution.answer.as_deref().unwrap_or("").trim().is_empty()
        {
            return fail(format!(
                "interrupt {} is answered with nothing; an empty answer would be written to the transcript as the \
                 reply to a question that was really asked",
                repr(interrupt_id)
            ));
        }
        if let Some(now) = now_ms
            && pending.is_expired(now)
            && resolution.decision != InterruptDecision::Abandon
        {
            let expires = pending
                .expires_at_ms
                .map_or("None".to_owned(), |value| value.to_string());
            return fail(format!(
                "interrupt {} expired at {expires}; it cannot be resolved by {} any more. Abandon it to clear the wait.",
                repr(interrupt_id),
                resolution.decision
            ));
        }
        if resolution.updated_input.is_some() && resolution.decision != InterruptDecision::Approve {
            return fail(format!(
                "interrupt {} carries corrected arguments on a {}, which never runs the call",
                repr(interrupt_id),
                resolution.decision
            ));
        }
    }
    if !allow_partial {
        let undecided: Vec<&str> = interrupts
            .iter()
            .filter(|item| !resolutions.contains_key(&item.interrupt_id))
            .map(|item| item.interrupt_id.as_str())
            .collect();
        if !undecided.is_empty() {
            return fail(format!(
                "this run is waiting on {} interrupt(s) and the resolution map answers {}; {} would be left parked. \
                 Answer them all, or pass allow_partial to say that is what you mean.",
                interrupts.len(),
                resolutions.len(),
                repr_list(undecided)
            ));
        }
    }
    Ok(interrupts
        .iter()
        .filter_map(|item| {
            resolutions
                .get(&item.interrupt_id)
                .map(|resolution| (item.clone(), resolution.clone()))
        })
        .collect())
}
