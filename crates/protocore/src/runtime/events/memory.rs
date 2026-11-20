// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! In-memory buffer of `TurnEvent`s — a test fixture.
//!
//! Translation of protocore/runtime/events/memory.py @ 0e80b0c. Generic over
//! the event so a binding can keep its own objects in it; the crate keeps
//! [`TurnEvent`]s.

use super::envelope::TurnEvent;

/// Every appended event, in order.
#[derive(Debug, Clone)]
pub struct InMemoryTurnEventBuffer<E = TurnEvent> {
    events: Vec<E>,
}

impl<E> Default for InMemoryTurnEventBuffer<E> {
    fn default() -> Self {
        Self { events: Vec::new() }
    }
}

impl<E> InMemoryTurnEventBuffer<E> {
    /// An empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append `event`.
    pub fn append(&mut self, event: E) {
        self.events.push(event);
    }

    /// The events, in order.
    pub fn events(&self) -> &[E] {
        &self.events
    }

    /// Forget every event.
    pub fn clear(&mut self) {
        self.events.clear();
    }
}

impl InMemoryTurnEventBuffer<TurnEvent> {
    /// The wire values of the events' types, in order.
    pub fn types(&self) -> Vec<&'static str> {
        self.events.iter().map(|e| e.kind.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::events::types::EventType;

    #[test]
    fn keeps_order_and_clears() {
        let mut buffer = InMemoryTurnEventBuffer::new();
        buffer.append(TurnEvent::new(
            EventType::MessageStart,
            "r",
            Default::default(),
        ));
        buffer.append(TurnEvent::new(
            EventType::MessageStop,
            "r",
            Default::default(),
        ));
        assert_eq!(buffer.types(), ["message_start", "message_stop"]);
        assert_eq!(buffer.events().len(), 2);
        buffer.clear();
        assert!(buffer.types().is_empty());
    }
}
