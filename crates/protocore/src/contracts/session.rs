// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ISessionStore trait.

use chrono::{DateTime, Utc};

use crate::contracts::types::{Message, Session};

#[derive(Debug, thiserror::Error)]
pub enum SessionStoreError {
    #[error("{0}")]
    Message(String),
}
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SessionNotFoundError(pub String);

#[async_trait::async_trait]
pub trait ISessionStore: Send + Sync {
    async fn create(&self, session: Session) -> Result<(), SessionStoreError>;
    async fn get(
        &self,
        session_id: &str,
        tenant_id: &str,
    ) -> Result<Session, SessionNotFoundError>;
    async fn append_message(
        &self,
        session_id: &str,
        tenant_id: &str,
        message: Message,
    ) -> Result<(), SessionStoreError>;
    async fn list_messages(
        &self,
        session_id: &str,
        tenant_id: &str,
        since: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<Vec<Message>, SessionStoreError>;
}
