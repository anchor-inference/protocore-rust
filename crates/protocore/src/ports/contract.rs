// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The data types the port traits name, in one place.
//!
//! Each name here is the type of the pinned revision a port method takes or
//! returns. Until the contracts module that ports that type exists in the
//! crate, the name is a stand-in — a JSON value under the type's own name,
//! so two different types cannot be mixed up — and the line says where the
//! real type comes from. Bringing a type in is replacing its `stand_in!`
//! line with `pub use <path>::<Name>;`; the traits do not change.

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
    /// A message of the history.
    Message => "protocore.contracts.types.Message";
    /// The durable event record of the event stream.
    Event => "protocore.contracts.types.Event";
    /// A hook point.
    HookEvent => "protocore.contracts.types.HookEvent";
    ToolDefinition => "protocore.contracts.types.ToolDefinition";
    ToolResult => "protocore.contracts.types.ToolResult";
    SkillManifest => "protocore.contracts.types.SkillManifest";
    BlobMetadata => "protocore.contracts.types.BlobMetadata";
    Run => "protocore.contracts.types.Run";
    RunStatus => "protocore.contracts.types.RunStatus";
    Session => "protocore.contracts.types.Session";
    Todo => "protocore.contracts.types.Todo";
    SubagentDef => "protocore.contracts.types.SubagentDef";
    SubagentTask => "protocore.contracts.types.SubagentTask";
    /// What `IAgentDispatch.dispatch` returns (unannotated class in the pin).
    SubagentHandle => "protocore.contracts.agent_dispatch.SubagentHandle";
    HookResult => "protocore.contracts.hooks.HookResult";
    HookSpec => "protocore.contracts.hooks.HookSpec";
    LLMRequest => "protocore.contracts.llm.LLMRequest";
    LLMResponse => "protocore.contracts.llm.LLMResponse";
    LLMStreamEvent => "protocore.contracts.llm.LLMStreamEvent";
    ProviderDelta => "protocore.contracts.llm.ProviderDelta";
    VisionSupport => "protocore.contracts.llm.VisionSupport";
    ToolContext => "protocore.contracts.tools.ToolContext";
    ToolVisibilityPolicy => "protocore.contracts.tool_registry.ToolVisibilityPolicy";
    ToolGroup => "protocore.contracts.tool_registry.ToolGroup";
    RetrievalSettings => "protocore.contracts.tool_retrieval.RetrievalSettings";
    ToolDocument => "protocore.contracts.tool_retrieval.ToolDocument";
    EvidenceProducerBinding => "protocore.contracts.evidence.EvidenceProducerBinding";
    ToolPermissionDecision => "protocore.runtime.tool_permission.ToolPermissionDecision";
    ToolInvocationRecord => "protocore.contracts.tool_outcome.ToolInvocationRecord";
    LifecycleContext => "protocore.contracts.middleware.LifecycleContext";
    LifecycleOutcome => "protocore.contracts.middleware.LifecycleOutcome";
    LifecycleFailure => "protocore.contracts.middleware.LifecycleFailure";
    LifecycleScope => "protocore.contracts.middleware.LifecycleScope";
    RegistrationKind => "protocore.contracts.middleware.RegistrationKind";
    LifecycleRegistration => "protocore.contracts.middleware.LifecycleRegistration";
    TurnCoordinate => "protocore.contracts.turn_policy.TurnCoordinate";
    TurnContext => "protocore.contracts.turn_policy.TurnContext";
    ResilienceErrorClass => "protocore.contracts.resilience.ResilienceErrorClass";
    TransportCallSpec => "protocore.contracts.resilience.TransportCallSpec";
    RequestManifest => "protocore.contracts.observability.RequestManifest";
    EffortRequest => "protocore.contracts.reasoning_effort.EffortRequest";
    TurnContextRequest => "protocore.contracts.turn_context.TurnContextRequest";
    SkillIndexEntry => "protocore.contracts.skills.SkillIndexEntry";
    SkillBundle => "protocore.contracts.skills.SkillBundle";
    SkillUpsertInput => "protocore.contracts.skills.SkillUpsertInput";
    SkillFileRef => "protocore.contracts.skills.SkillFileRef";
    IndexDoc => "protocore.contracts.search.IndexDoc";
    Hit => "protocore.contracts.search.Hit";
    MemoryScope => "protocore.contracts.memory.MemoryScope";
    MemoryWriteResult => "protocore.contracts.memory.MemoryWriteResult";
    MemoryHit => "protocore.contracts.memory.MemoryHit";
    MemoryRecord => "protocore.contracts.memory.MemoryRecord";
    MemoryProvenance => "protocore.contracts.memory.MemoryProvenance";
    MemoryWriteRequest => "protocore.contracts.memory.MemoryWriteRequest";
    MemoryWriteVerdict => "protocore.contracts.memory.MemoryWriteVerdict";
    WorkspaceScope => "protocore.contracts.workspace.WorkspaceScope";
    WorkspaceLifecycle => "protocore.contracts.workspace.WorkspaceLifecycle";
    WorkspaceWriteOutcome => "protocore.contracts.workspace.WorkspaceWriteOutcome";
    WorkspaceUnit => "protocore.contracts.workspace.WorkspaceUnit";
    WorkspaceHit => "protocore.contracts.workspace.WorkspaceHit";
    TaskRecord => "protocore.contracts.background.TaskRecord";
    WorkSpec => "protocore.contracts.background.WorkSpec";
    AgentRef => "protocore.contracts.background.AgentRef";
    /// A view of one background task; the pin's `BackgroundTaskView`
    /// Protocol is a trait of `contracts::background`, taken from there once
    /// it exists.
    BackgroundTaskView => "protocore.contracts.background.BackgroundTaskView";
    LoopConstants => "protocore.contracts.runtime_constants.LoopConstants";
    QueryEngineConfig => "protocore.contracts.config.QueryEngineConfig";
    RunScopedState => "protocore.contracts.run_state.RunScopedState";
    PendingInterrupt => "protocore.contracts.interrupt.PendingInterrupt";
    TokenUsage => "protocore.runtime.usage.TokenUsage";
    LoopState => "protocore.runtime.loop_state.LoopState";
    ContextBundle => "protocore.runtime.context.manager.ContextBundle";
    /// The per-turn event envelope a turn emits to its consumer.
    TurnEvent => "protocore.runtime.events.envelope.TurnEvent";
}
