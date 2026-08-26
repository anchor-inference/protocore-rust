// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Search index types and trait.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("{0}")]
    Message(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexDoc {
    pub doc_id: String,
    pub tenant_id: String,
    #[serde(default)]
    pub fields: HashMap<String, Value>,
    #[serde(default)]
    pub embeddings: Option<Vec<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    pub doc_id: String,
    pub score: f64,
    #[serde(default)]
    pub fields: HashMap<String, Value>,
}

#[async_trait::async_trait]
pub trait ISearchIndex: Send + Sync {
    async fn index(&self, doc: IndexDoc) -> Result<(), SearchError>;
    async fn search(
        &self,
        query: &str,
        tenant_id: &str,
        filters: Option<Value>,
        limit: i64,
    ) -> Result<Vec<Hit>, SearchError>;
    async fn delete(&self, doc_id: &str, tenant_id: &str) -> Result<bool, SearchError>;
}
