// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The gated half of `_project_public_turn_event`
//! (`query_engine.py:2193-2262`): a reader envelope of a gated run is held
//! until its shape is known. Once a content block appears the whole
//! envelope is dropped; a tool-only envelope is released in its original
//! order at `message_stop`. Independent state progress passes when the
//! candidate gate permits it.
//!
//! The held frames are `_pending_public_message_start`,
//! `_pending_public_reader_turn_events` and `_holding_reader_message`;
//! none is in `_REARM_PRESERVED_ATTRS`, so they are an engine slot a
//! re-arm clears.

use crate::runtime::candidate_delivery::CandidateDeliveryGate;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::query_engine::QueryEngine;

/// `_READER_TURN_INTERIOR_EVENT_TYPES` (`query_engine.py:166`).
pub const READER_TURN_INTERIOR_EVENT_TYPES: [EventType; 9] = [
    EventType::ToolSurfaceAdvertised,
    EventType::ToolDiscovered,
    EventType::ToolUnadvertisedCall,
    EventType::ToolGroupLoaded,
    EventType::ToolUseStart,
    EventType::ToolUseInputDelta,
    EventType::ToolUseStop,
    EventType::ToolResult,
    EventType::ToolCallPending,
];

/// The reader envelope a gated run holds back.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct PublicDeliveryState {
    /// `_pending_public_message_start`.
    pub pending_message_start: Option<TurnEvent>,
    /// `_pending_public_reader_turn_events`.
    pub pending_reader_turn_events: Vec<TurnEvent>,
    /// `_holding_reader_message`.
    pub holding_reader_message: bool,
}

impl PublicDeliveryState {
    /// One event through the gated boundary: what is released now, in order.
    /// `event` is already stamped when it is a `message_stop`.
    pub fn project(&mut self, gate: &CandidateDeliveryGate, event: TurnEvent) -> Vec<TurnEvent> {
        match event.kind {
            EventType::MessageStart => {
                // A malformed producer may send consecutive starts; neither
                // envelope is proven tool-only, so the unfinished one is
                // dropped rather than exposed.
                if self.pending_message_start.is_some() {
                    self.holding_reader_message = false;
                }
                self.pending_message_start = Some(event);
                self.pending_reader_turn_events.clear();
                Vec::new()
            }
            EventType::ContentBlockStart
            | EventType::ContentBlockDelta
            | EventType::ContentBlockStop => {
                self.pending_message_start = None;
                self.pending_reader_turn_events.clear();
                self.holding_reader_message = true;
                Vec::new()
            }
            EventType::MessageStop => {
                if self.holding_reader_message {
                    self.holding_reader_message = false;
                    self.pending_message_start = None;
                    self.pending_reader_turn_events.clear();
                    return Vec::new();
                }
                if let Some(pending) = self.pending_message_start.take() {
                    let mut released =
                        Vec::with_capacity(self.pending_reader_turn_events.len() + 2);
                    released.push(pending);
                    released.append(&mut self.pending_reader_turn_events);
                    released.push(event);
                    return released;
                }
                if gate.permits(&event) {
                    vec![event]
                } else {
                    Vec::new()
                }
            }
            kind => {
                if READER_TURN_INTERIOR_EVENT_TYPES.contains(&kind) {
                    if self.pending_message_start.is_some() {
                        self.pending_reader_turn_events.push(event);
                        return Vec::new();
                    }
                    if self.holding_reader_message {
                        return Vec::new();
                    }
                }
                if gate.permits(&event) {
                    vec![event]
                } else {
                    Vec::new()
                }
            }
        }
    }
}

/// The gated projection of one event over the engine's slot.
pub fn project_gated(engine: &QueryEngine, event: TurnEvent) -> Vec<TurnEvent> {
    let gate = CandidateDeliveryGate {
        delivery: engine.config().verification_delivery,
        expected_run_id: None,
        expected_root_run_id: None,
    };
    engine
        .slots()
        .with_unwitnessed(|state: &mut PublicDeliveryState| state.project(&gate, event))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::evidence::VerificationDelivery;
    use serde_json::Map;

    fn evt(kind: EventType) -> TurnEvent {
        TurnEvent::new(kind, "run", Map::new())
    }

    fn gated() -> CandidateDeliveryGate {
        CandidateDeliveryGate {
            delivery: Some(VerificationDelivery::Gated),
            expected_run_id: None,
            expected_root_run_id: None,
        }
    }

    fn kinds(events: &[TurnEvent]) -> Vec<EventType> {
        events.iter().map(|e| e.kind).collect()
    }

    #[test]
    fn a_tool_only_envelope_is_released_whole_at_its_stop() {
        let gate = gated();
        let mut state = PublicDeliveryState::default();
        assert!(
            state
                .project(&gate, evt(EventType::MessageStart))
                .is_empty()
        );
        assert!(
            state
                .project(&gate, evt(EventType::ToolUseStart))
                .is_empty()
        );
        assert!(state.project(&gate, evt(EventType::ToolUseStop)).is_empty());
        let released = state.project(&gate, evt(EventType::MessageStop));
        assert_eq!(
            kinds(&released),
            vec![
                EventType::MessageStart,
                EventType::ToolUseStart,
                EventType::ToolUseStop,
                EventType::MessageStop
            ]
        );
    }

    #[test]
    fn a_content_block_drops_the_whole_envelope_even_after_a_tool_start() {
        let gate = gated();
        let mut state = PublicDeliveryState::default();
        state.project(&gate, evt(EventType::MessageStart));
        state.project(&gate, evt(EventType::ToolUseStart));
        assert!(
            state
                .project(&gate, evt(EventType::ContentBlockStart))
                .is_empty()
        );
        assert!(state.project(&gate, evt(EventType::ToolResult)).is_empty());
        assert!(state.project(&gate, evt(EventType::MessageStop)).is_empty());
        assert!(!state.holding_reader_message);
        assert!(state.pending_message_start.is_none());
    }

    #[test]
    fn a_second_start_replaces_the_unfinished_envelope() {
        let gate = gated();
        let mut state = PublicDeliveryState::default();
        state.project(&gate, evt(EventType::MessageStart));
        state.project(&gate, evt(EventType::ToolUseStart));
        state.project(&gate, evt(EventType::MessageStart));
        let released = state.project(&gate, evt(EventType::MessageStop));
        assert_eq!(
            kinds(&released),
            vec![EventType::MessageStart, EventType::MessageStop]
        );
    }
}
