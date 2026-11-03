// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/tests_support/adapters.py @ 5e0f073.
//!
//! In-memory doubles of the ports the core's own tests run against; each one
//! implements the port trait of `crate::ports` its reference class implements.

pub mod llm;
pub mod stores;

pub use llm::{DefaultToolCall, InMemoryLLMProvider, RecordedCall};
pub use stores::{InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager};
