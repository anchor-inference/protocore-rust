// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IRunStore trait.
use crate::contracts::types::{Run, RunStatus};

#[derive(Debug, thiserror::Error)]
pub enum RunStoreError {
    #[error("{0}")]
    Message(String),
}
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RunNotFoundError(pub String);

#[async_trait::async_trait]
pub trait IRunStore: Send + Sync {
    async fn create(&self, run: Run) -> Result<(), RunStoreError>;
    async fn get(&self, run_id: &str, tenant_id: &str) -> Result<Run, RunNotFoundError>;
    async fn update_status(
        &self,
        run_id: &str,
        tenant_id: &str,
        status: RunStatus,
    ) -> Result<(), RunStoreError>;
    async fn list(&self, tenant_id: &str, limit: i64) -> Result<Vec<Run>, RunStoreError>;
    async fn flush_terminal(
        &self,
        run_id: &str,
        tenant_id: &str,
        detail_blob_ref: &str,
    ) -> Result<(), RunStoreError>;
}

#[async_trait::async_trait]
pub trait IRunToolErrorCounter: Send + Sync {
    async fn increment_tool_errors_count(&self, run_id: &str, by: i64)
    -> Result<(), RunStoreError>;
}
