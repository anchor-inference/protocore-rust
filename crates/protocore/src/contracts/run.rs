// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/run.py @ 0e80b0c: the run store's
//! errors. `IRunStore` and `IRunToolErrorCounter` are port traits.

/// A run-store domain error.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RunStoreError {
    /// `RunStoreError` itself.
    #[error("{0}")]
    Other(String),
    /// `RunNotFoundError`: the requested run does not exist.
    #[error("{0}")]
    NotFound(String),
}
