// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IRunStore trait.
#[derive(Debug, thiserror::Error)]
pub enum RunStoreError { #[error("{0}")] Message(String) }
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RunNotFoundError(pub String);
#[async_trait::async_trait]
pub trait IRunStore: Send + Sync {}
#[async_trait::async_trait]
pub trait IRunToolErrorCounter: Send + Sync {}
