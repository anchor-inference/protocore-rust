// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ITodoStorage trait.
#[derive(Debug, thiserror::Error)]
pub enum TodoStorageError { #[error("{0}")] Message(String) }
#[async_trait::async_trait]
pub trait ITodoStorage: Send + Sync {}
