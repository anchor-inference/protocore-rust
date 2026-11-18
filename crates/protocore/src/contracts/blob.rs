// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/blob.py @ 5e0f073.
//!
//! The error hierarchy of the content-addressed blob store. The store itself
//! (`IBlobStore`) is a port (`crate::ports`); its `BlobMetadata` is a
//! contract of `contracts::types`.

/// The blob store's errors (`BlobStoreError` and its subclasses).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BlobStoreError {
    /// `BlobStoreError` itself.
    #[error("{0}")]
    Other(String),
    /// `BlobNotFoundError`: the ref is unknown.
    #[error("{0}")]
    NotFound(String),
    /// `BlobStoreUnavailableError`: the backing store cannot be reached.
    #[error("{0}")]
    Unavailable(String),
}

impl BlobStoreError {
    /// The reference's class names, from this error's class up to the base.
    pub fn lineage(&self) -> &'static [&'static str] {
        match self {
            BlobStoreError::Other(_) => &["BlobStoreError"],
            BlobStoreError::NotFound(_) => &["BlobNotFoundError", "BlobStoreError"],
            BlobStoreError::Unavailable(_) => &["BlobStoreUnavailableError", "BlobStoreError"],
        }
    }

    /// The reference's class name of this error.
    pub fn class_name(&self) -> &'static str {
        self.lineage()[0]
    }
}
