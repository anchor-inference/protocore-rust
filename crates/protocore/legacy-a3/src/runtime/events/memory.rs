// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! In-memory buffer for [`TurnEvent`] — a fixture, not a transport.
//!
//! Lets a test iterate a turn's events and assert their order without a host
//! transport behind them.

use crate::runtime::events::envelope::TurnEvent;

/// Capture every yielded [`TurnEvent`] for later assertions.
#[derive(Debug, Clone, Default)]
pub struct InMemoryTurnEventBuffer {
    events: Vec<TurnEvent>,
}

impl InMemoryTurnEventBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn append(&mut self, event: TurnEvent) {
        self.events.push(event);
    }

    pub fn events(&self) -> &[TurnEvent] {
        &self.events
    }

    /// The ordered event values, for an ergonomic assertion.
    pub fn types(&self) -> Vec<String> {
        self.events
            .iter()
            .map(|e| e.kind.as_str().to_string())
            .collect()
    }

    pub fn clear(&mut self) {
        self.events.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::events::types::EventType;
    use serde_json::Map;

    #[test]
    fn types_report_the_capture_order() {
        let mut buffer = InMemoryTurnEventBuffer::new();
        buffer.append(TurnEvent::new(EventType::RunStarted, "r", Map::new()));
        buffer.append(TurnEvent::new(EventType::RunSettled, "r", Map::new()));
        assert_eq!(buffer.types(), vec!["run_started", "run_settled"]);
        buffer.clear();
        assert!(buffer.events().is_empty());
    }
}
