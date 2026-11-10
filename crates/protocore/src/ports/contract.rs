// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The data types the port traits name, in one place.
//!
//! Each name here is the type of the pinned revision a port method takes or
//! returns, brought in from the module of the crate that ports it. A type
//! whose module is not ported yet is a stand-in - a JSON value under the
//! type's own name, so two different types cannot be mixed up - and the line
//! says where the real type comes from. Bringing a type in is replacing its
//! `stand_in!` line with a `pub use`; the traits do not change.

use std::sync::Arc;

pub use crate::contracts::background::{AgentRef, BackgroundTaskView, TaskRecord, WorkSpec};
pub use crate::contracts::evidence::EvidenceProducerBinding;
pub use crate::contracts::hooks::{HookResult, HookSpec};
pub use crate::contracts::interrupt::PendingInterrupt;
pub use crate::contracts::llm::{
    LLMRequest, LLMResponse, LLMStreamEvent, ProviderDelta, VisionSupport,
};
pub use crate::contracts::memory::{
    MemoryHit, MemoryProvenance, MemoryRecord, MemoryScope, MemoryWriteRequest, MemoryWriteResult,
    MemoryWriteVerdict,
};
pub use crate::contracts::middleware::{
    LifecycleContext, LifecycleFailure, LifecycleOutcome, LifecycleRegistration, LifecycleScope,
    RegistrationKind,
};
pub use crate::contracts::observability::RequestManifest;
pub use crate::contracts::reasoning_effort::EffortRequest;
pub use crate::contracts::resilience::{ResilienceErrorClass, TransportCallSpec};
pub use crate::contracts::run_state::RunScopedState;
pub use crate::contracts::runtime_constants::{LoopConstants, SharedLoopConstants};
pub use crate::contracts::search::{Hit, IndexDoc};
pub use crate::contracts::skills::{SkillBundle, SkillFileRef, SkillIndexEntry, SkillUpsertInput};
pub use crate::contracts::tool_outcome::ToolInvocationRecord;
pub use crate::contracts::tool_registry::{ToolGroup, ToolVisibilityPolicy};
pub use crate::contracts::tool_retrieval::{RetrievalSettings, ToolDocument};
pub use crate::contracts::tools::ToolContext;
pub use crate::contracts::turn_context::TurnContextRequest;
pub use crate::contracts::turn_policy::{TurnContext, TurnCoordinate};
pub use crate::contracts::types::{
    BlobMetadata, Event, HookEvent, Message, Run, RunStatus, Session, SkillManifest, SubagentDef,
    SubagentTask, Todo, ToolDefinition, ToolResult,
};
pub use crate::contracts::workspace::{
    WorkspaceHit, WorkspaceLifecycle, WorkspaceScope, WorkspaceUnit, WorkspaceWriteOutcome,
};
pub use crate::runtime::events::envelope::TurnEvent;
pub use crate::runtime::loop_state::LoopState;

/// `type SubagentHandle = WorkHandle[SubagentResult]`
/// (`contracts/agent_dispatch.py:27`): an alias of the work pool's handle,
/// not a type of its own; the result the handle waits for is the host's
/// value.
pub type SubagentHandle = Arc<dyn super::background::WorkHandle>;

/// One task as `IBackgroundTaskPool.list` / `get` hand it out: anything that
/// answers the `BackgroundTaskView` protocol (`contracts/background.py:72`).
pub type TaskView = Arc<dyn BackgroundTaskView + Send + Sync>;

/// The permission gate's verdict (`runtime/tool_permission.py:136`).
pub use crate::runtime::tool_permission::ToolPermissionDecision;

/// The engine's token accounting (`runtime/usage.py`).
pub use crate::runtime::usage::TokenUsage;

/// The engine's configuration dataclass (`runtime/query_engine.py:410`).
pub use crate::runtime::query_engine::config::QueryEngineConfig;

macro_rules! stand_in {
    ($($(#[$doc:meta])* $name:ident => $from:literal;)*) => {
        $(
            $(#[$doc])*
            #[doc = concat!("\n\nStand-in for `", $from, "` until that module is ported.")]
            #[derive(Clone, Debug, Default, PartialEq)]
            pub struct $name(pub serde_json::Value);
        )*

        /// Every stand-in of this module and the type it stands for.
        pub const STAND_INS: &[(&str, &str)] = &[$((stringify!($name), $from)),*];
    };
}

stand_in! {
    ContextBundle => "protocore.runtime.context.manager.ContextBundle";
}
