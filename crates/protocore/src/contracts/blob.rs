// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IBlobStore trait.

use std::collections::HashMap;

use crate::contracts::types::BlobMetadata;

#[derive(Debug, thiserror::Error)]
pub enum BlobStoreError {
    #[error("{0}")]
    Message(String),
}
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BlobNotFoundError(pub String);
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BlobStoreUnavailableError(pub String);

#[async_trait::async_trait]
pub trait IBlobStore: Send + Sync {
    async fn put(
        &self,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<HashMap<String, serde_json::Value>>,
    ) -> Result<BlobMetadata, BlobStoreError>;
    async fn get(&self, tenant_id: &str, r#ref: &str) -> Result<Vec<u8>, BlobNotFoundError>;
    async fn head(&self, tenant_id: &str, r#ref: &str) -> Result<BlobMetadata, BlobNotFoundError>;
    async fn exists(&self, tenant_id: &str, r#ref: &str) -> Result<bool, BlobStoreError>;
    async fn delete(&self, tenant_id: &str, r#ref: &str) -> Result<bool, BlobStoreError>;
    async fn list_prefix(
        &self,
        tenant_id: &str,
        prefix: &str,
        limit: i64,
    ) -> Result<Vec<BlobMetadata>, BlobStoreError>;
}
