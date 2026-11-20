// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-turn streaming event taxonomy and envelope.
//!
//! Translation of protocore/runtime/events/__init__.py @ 0e80b0c.

pub mod envelope;
pub mod memory;
pub mod types;

pub use envelope::TurnEvent;
pub use memory::InMemoryTurnEventBuffer;
pub use types::EventType;
