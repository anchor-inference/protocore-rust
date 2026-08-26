// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ITodoStorage trait.

use crate::contracts::types::Todo;

#[derive(Debug, thiserror::Error)]
pub enum TodoStorageError {
    #[error("{0}")]
    Message(String),
}

#[async_trait::async_trait]
pub trait ITodoStorage: Send + Sync {
    async fn read(
        &self,
        session_id: &str,
        tenant_id: &str,
    ) -> Result<Vec<Todo>, TodoStorageError>;
    async fn write(
        &self,
        session_id: &str,
        tenant_id: &str,
        todos: Vec<Todo>,
    ) -> Result<(), TodoStorageError>;
}
