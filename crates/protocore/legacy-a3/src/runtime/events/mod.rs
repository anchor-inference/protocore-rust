// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-turn streaming event taxonomy plus its envelope.
//!
//! The taxonomy and the envelope live in the core; a Redis Stream adapter
//! lives in the host. Distinct from [`crate::contracts::types::Event`], the
//! durable record a host persists — a [`TurnEvent`] becomes one of those on
//! its way out.

pub mod envelope;
pub mod memory;
pub mod types;

pub use envelope::TurnEvent;
pub use memory::InMemoryTurnEventBuffer;
pub use types::{BlockVisibility, EventType};
