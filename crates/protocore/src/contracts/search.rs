// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/search.py @ 5e0f073.
//!
//! The data of a pluggable, tenant-scoped search index: the document that is
//! indexed and the hit a search answers with. The index itself
//! (`ISearchIndex`) is a port (`crate::ports`).

use serde::Serialize;

use crate::contracts::types::lax::document::{
    Document, Fields, JsonObject, float, list_of, nullable, object, string,
};

/// The search index's errors (`SearchError`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SearchError(pub String);

impl SearchError {
    /// The reference's class names, from this error's class up to the base.
    pub fn lineage(&self) -> &'static [&'static str] {
        &["SearchError"]
    }
}

/// A document indexed for retrieval (`IndexDoc`, frozen).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct IndexDoc {
    /// The document's id.
    pub doc_id: String,
    /// The tenant it belongs to.
    pub tenant_id: String,
    /// Its fields, as indexed.
    pub fields: JsonObject,
    /// Its embedding vector, when it has one.
    pub embeddings: Option<Vec<f64>>,
}

impl Document for IndexDoc {
    const CLASS: &'static str = "IndexDoc";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let doc_id = f.required("doc_id", string);
        let tenant_id = f.required("tenant_id", string);
        let fields = f.optional("fields", JsonObject::new, object);
        let embeddings = f.optional("embeddings", || None, nullable(list_of(float)));
        Some(Self {
            doc_id: doc_id?,
            tenant_id: tenant_id?,
            fields: fields?,
            embeddings: embeddings?,
        })
    }
}

/// A single search hit (`Hit`, frozen).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Hit {
    /// The id of the document found.
    pub doc_id: String,
    /// Its relevance; it orders hits of one search only.
    pub score: f64,
    /// Its fields.
    pub fields: JsonObject,
}

impl Document for Hit {
    const CLASS: &'static str = "Hit";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let doc_id = f.required("doc_id", string);
        let score = f.required("score", float);
        let fields = f.optional("fields", JsonObject::new, object);
        Some(Self {
            doc_id: doc_id?,
            score: score?,
            fields: fields?,
        })
    }
}

crate::store_document_serde!(IndexDoc, Hit);
