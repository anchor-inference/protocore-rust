// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IEventStream trait.

use crate::contracts::types::Event;

#[derive(Debug, thiserror::Error)]
pub enum EventStreamError {
    #[error("{0}")]
    Message(String),
}

#[async_trait::async_trait]
pub trait IEventStream: Send + Sync {
    async fn emit(&self, event: Event) -> Result<(), EventStreamError>;
    async fn subscribe(
        &self,
        run_id: &str,
        tenant_id: &str,
        from_event_id: Option<&str>,
    ) -> Result<Vec<Event>, EventStreamError>;
    async fn trim(
        &self,
        run_id: &str,
        tenant_id: &str,
        max_len: i64,
    ) -> Result<(), EventStreamError>;
}
