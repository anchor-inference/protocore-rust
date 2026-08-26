// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IEventStream trait.
#[derive(Debug, thiserror::Error)]
pub enum EventStreamError { #[error("{0}")] Message(String) }
#[async_trait::async_trait]
pub trait IEventStream: Send + Sync {}
