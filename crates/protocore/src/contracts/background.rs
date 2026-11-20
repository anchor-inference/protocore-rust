// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/background.py @ 0e80b0c.
//!
//! The session work pool as the loop sees it: one pool holds two kinds of
//! work - a shell command started in the background and a child run started
//! by delegation - told apart by [`TaskKind`]. This module holds the data:
//! the record of a unit of work ([`TaskRecord`]), what the pool needs to mint
//! one ([`WorkSpec`]), the agent behind a record of kind `agent`
//! ([`AgentRef`]), the read-only view the loop reads any pool's record
//! through ([`BackgroundTaskView`]), and the one line a finished task is
//! described by ([`describe_finished_task`]). The pool itself
//! (`IBackgroundTaskPool`, `IWorkPool`) and the handle over launched work
//! (`WorkHandle`, `StartWork`) are ports
//! (`crate::ports`).

use serde::{Serialize, Serializer};

/// Statuses from which a task never reports anything again
/// (`BACKGROUND_TERMINAL_STATUSES`).
pub const BACKGROUND_TERMINAL_STATUSES: [&str; 5] =
    ["succeeded", "failed", "timed_out", "stopped", "orphaned"];

/// Whether `status` is one of [`BACKGROUND_TERMINAL_STATUSES`].
pub fn is_terminal_status(status: &str) -> bool {
    BACKGROUND_TERMINAL_STATUSES.contains(&status)
}

/// The status a record is minted in.
pub const MINTED_STATUS: &str = "pending";

/// The two kinds of work one pool holds (`TaskKind`, a `Literal`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TaskKind {
    /// A shell command started in the background.
    #[default]
    Command,
    /// A child run started by delegation.
    Agent,
}

impl TaskKind {
    /// Both kinds, in declaration order.
    pub const ALL: [TaskKind; 2] = [TaskKind::Command, TaskKind::Agent];

    /// The literal the reference spells this kind with.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskKind::Command => "command",
            TaskKind::Agent => "agent",
        }
    }

    /// The kind spelled `value`.
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl Serialize for TaskKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Which agent a record of kind `agent` is running, and as which run
/// (`AgentRef`, a frozen dataclass). `child_run_id` is empty until the child
/// run has an id of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub struct AgentRef {
    /// The agent's registered name.
    pub name: String,
    /// The child run's id; empty until the child run has one.
    pub child_run_id: String,
}

impl AgentRef {
    /// A reference with no child run id yet.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            child_run_id: String::new(),
        }
    }
}

/// What the loop reads off a task record (`BackgroundTaskView`): read-only,
/// so a pool may keep its own record type and narrow `status` its own way.
pub trait BackgroundTaskView {
    /// Pool-unique task id.
    fn id(&self) -> &str;
    /// Lifecycle status, e.g. `running` / `succeeded`.
    fn status(&self) -> &str;
    /// `command` or `agent`.
    fn kind(&self) -> &str;
    /// Short human-facing name, or empty.
    fn label(&self) -> &str;
    /// Process exit status, or `None` for work without one.
    fn exit_code(&self) -> Option<i64>;
    /// Why the work failed, or empty.
    fn error(&self) -> &str;
    /// How long the work ran, or `None` while it runs.
    fn duration_seconds(&self) -> Option<f64>;
    /// The agent behind a record of kind `agent`.
    fn agent(&self) -> Option<&AgentRef>;
}

/// Everything the pool needs to mint a record before the work starts
/// (`WorkSpec`, a frozen dataclass).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct WorkSpec {
    /// The session the work belongs to.
    pub session_id: String,
    /// Whether it is a command or an agent.
    pub kind: TaskKind,
    /// A short label for listings and notifications.
    pub label: String,
    /// The tool call that started the work.
    pub tool_call_id: String,
    /// Whether the session is notified when the work finishes.
    pub notify_on_finish: bool,
    /// How long the work is expected to take, in seconds, when the caller knows.
    pub expected_seconds: Option<f64>,
    /// After how many seconds the work is stopped; `None` is no limit.
    pub timeout_seconds: Option<f64>,
    /// The agent and child run, for work of kind `agent`.
    pub agent: Option<AgentRef>,
    /// Which run's obligation this work is, when not the session's; empty
    /// means the session owns it.
    pub owner_scope: String,
}

impl WorkSpec {
    /// A spec with every field but the session at its default.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Self::default()
        }
    }
}

/// One unit of pool work, of either kind (`TaskRecord`, a mutable
/// dataclass): minted pending, then running, then terminal.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TaskRecord {
    /// The record's id, minted by the pool.
    pub id: String,
    /// The session the work belongs to.
    pub session_id: String,
    /// Whether it is a command or an agent.
    pub kind: TaskKind,
    /// The scope that owns the record; only that scope may see or stop it.
    pub owner_scope: String,
    /// `pending`, `running` or a terminal status.
    pub status: String,
    /// A short label for listings and notifications.
    pub label: String,
    /// When the work started (epoch seconds), once it has.
    pub started_at: Option<f64>,
    /// When the work finished (epoch seconds), once it has.
    pub finished_at: Option<f64>,
    /// A command's exit code, once it has one.
    pub exit_code: Option<i64>,
    /// Why the work failed; empty when it did not.
    pub error: String,
    /// After how many seconds the work is stopped; `None` is no limit.
    pub timeout_seconds: Option<f64>,
    /// How long the work was expected to take, in seconds.
    pub expected_seconds: Option<f64>,
    /// Whether the session is notified when the work finishes.
    pub notify_on_finish: bool,
    /// The tool call that started the work.
    pub tool_call_id: String,
    /// The agent and child run, for work of kind `agent`.
    pub agent: Option<AgentRef>,
}

impl TaskRecord {
    /// A record with every field but the ids at its default.
    pub fn new(id: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            session_id: session_id.into(),
            kind: TaskKind::Command,
            owner_scope: String::new(),
            status: MINTED_STATUS.to_string(),
            label: String::new(),
            started_at: None,
            finished_at: None,
            exit_code: None,
            error: String::new(),
            timeout_seconds: None,
            expected_seconds: None,
            notify_on_finish: false,
            tool_call_id: String::new(),
            agent: None,
        }
    }

    /// Whether this record will never report anything again.
    pub fn terminal(&self) -> bool {
        is_terminal_status(&self.status)
    }

    /// Wall time between start and finish (never negative), or `None` while
    /// either is unknown.
    pub fn duration_seconds(&self) -> Option<f64> {
        match (self.started_at, self.finished_at) {
            (Some(started), Some(finished)) => Some(python_max(0.0, finished - started)),
            _ => None,
        }
    }

    /// The record a pool hands back from `launch` (`TaskRecord.minted`).
    pub fn minted(task_id: impl Into<String>, spec: &WorkSpec) -> Self {
        Self {
            kind: spec.kind,
            owner_scope: spec.owner_scope.clone(),
            label: spec.label.clone(),
            timeout_seconds: spec.timeout_seconds,
            expected_seconds: spec.expected_seconds,
            notify_on_finish: spec.notify_on_finish,
            tool_call_id: spec.tool_call_id.clone(),
            agent: spec.agent.clone(),
            ..Self::new(task_id, spec.session_id.clone())
        }
    }
}

/// `max(a, b)` as Python computes it: `a` unless `b` is strictly greater, so
/// a `NaN` difference yields `a` and the first argument wins a tie.
fn python_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

impl BackgroundTaskView for TaskRecord {
    fn id(&self) -> &str {
        &self.id
    }
    fn status(&self) -> &str {
        &self.status
    }
    fn kind(&self) -> &str {
        self.kind.as_str()
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit_code
    }
    fn error(&self) -> &str {
        &self.error
    }
    fn duration_seconds(&self) -> Option<f64> {
        TaskRecord::duration_seconds(self)
    }
    fn agent(&self) -> Option<&AgentRef> {
        self.agent.as_ref()
    }
}

/// One line naming what a finished task did, for the agent that reads it:
/// `id [status]`, then the label, the agent, the error or else the exit code,
/// and how long it ran - each only when there is one.
pub fn describe_finished_task(task: &dyn BackgroundTaskView) -> String {
    let mut parts = vec![format!("{} [{}]", task.id(), task.status())];
    if !task.label().is_empty() {
        parts.push(task.label().to_string());
    }
    if task.kind() == TaskKind::Agent.as_str()
        && let Some(agent) = task.agent()
        && !agent.name.is_empty()
    {
        parts.push(format!("agent {}", agent.name));
    }
    if !task.error().is_empty() {
        parts.push(format!("error: {}", task.error()));
    } else if let Some(code) = task.exit_code() {
        parts.push(format!("exit {code}"));
    }
    if let Some(duration) = task.duration_seconds() {
        parts.push(format!("ran {}s", python_fixed_1(duration)));
    }
    parts.join(", ")
}

/// `f"{x:.1f}"`: correctly rounded, and `inf`/`nan` spelled as Python does.
fn python_fixed_1(x: f64) -> String {
    if x.is_nan() {
        "nan".to_string()
    } else if x.is_infinite() {
        if x > 0.0 {
            "inf".to_string()
        } else {
            "-inf".to_string()
        }
    } else {
        format!("{x:.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minted_record_carries_the_spec() {
        let spec = WorkSpec {
            kind: TaskKind::Agent,
            label: "docs".into(),
            agent: Some(AgentRef::new("coder")),
            notify_on_finish: true,
            ..WorkSpec::new("s-1")
        };
        let record = TaskRecord::minted("t-1", &spec);
        assert_eq!(record.status, "pending");
        assert!(!record.terminal());
        assert_eq!(
            record.agent.as_ref().map(|a| a.name.as_str()),
            Some("coder")
        );
        assert_eq!(record.duration_seconds(), None);
    }

    #[test]
    fn finished_line_names_what_happened() {
        let mut record = TaskRecord::minted("t-1", &WorkSpec::new("s"));
        record.status = "failed".into();
        record.label = "build".into();
        record.error = "boom".into();
        record.exit_code = Some(2);
        record.started_at = Some(10.0);
        record.finished_at = Some(12.25);
        assert_eq!(
            describe_finished_task(&record),
            "t-1 [failed], build, error: boom, ran 2.2s"
        );
        record.error.clear();
        record.finished_at = Some(5.0);
        assert_eq!(
            describe_finished_task(&record),
            "t-1 [failed], build, exit 2, ran 0.0s"
        );
    }
}
