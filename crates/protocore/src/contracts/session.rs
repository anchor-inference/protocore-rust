// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/session.py @ 5e0f073.
//!
//! The error hierarchy of the session store. The store itself
//! (`ISessionStore`) is a port (`crate::ports`); its `Session` and
//! `Message` are contracts of `contracts::types`. Sessions are never
//! deleted, and `list_messages` returns messages strictly newer than its
//! cursor.

/// The session store's errors (`SessionStoreError` and its subclasses).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SessionStoreError {
    /// `SessionStoreError` itself.
    #[error("{0}")]
    Other(String),
    /// `SessionNotFoundError`: no session by that id.
    #[error("{0}")]
    NotFound(String),
}

impl SessionStoreError {
    /// The reference's class names, from this error's class up to the base.
    pub fn lineage(&self) -> &'static [&'static str] {
        match self {
            SessionStoreError::Other(_) => &["SessionStoreError"],
            SessionStoreError::NotFound(_) => &["SessionNotFoundError", "SessionStoreError"],
        }
    }

    /// The reference's class name of this error.
    pub fn class_name(&self) -> &'static str {
        self.lineage()[0]
    }
}
