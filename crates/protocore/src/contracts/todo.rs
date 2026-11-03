// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/todo.py @ 5e0f073.
//!
//! The error of the per-session todo storage. The storage itself
//! (`ITodoStorage`) is a port (`crate::ports`); its `Todo` is a contract
//! of `contracts::types`.

/// The todo storage's errors (`TodoStorageError`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TodoStorageError(pub String);

impl TodoStorageError {
    /// The reference's class names, from this error's class up to the base.
    pub fn lineage(&self) -> &'static [&'static str] {
        &["TodoStorageError"]
    }
}
