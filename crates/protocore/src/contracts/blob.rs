// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IBlobStore trait.
#[derive(Debug, thiserror::Error)]
pub enum BlobStoreError { #[error("{0}")] Message(String) }
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BlobNotFoundError(pub String);
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BlobStoreUnavailableError(pub String);
#[async_trait::async_trait]
pub trait IBlobStore: Send + Sync {
    async fn put(&self, tenant_id: &str, content: Vec<u8>) -> Result<(), BlobStoreError>;
    async fn get(&self, tenant_id: &str, r#ref: &str) -> Result<Vec<u8>, BlobNotFoundError>;
    async fn delete(&self, tenant_id: &str, r#ref: &str) -> Result<bool, BlobStoreError>;
}
