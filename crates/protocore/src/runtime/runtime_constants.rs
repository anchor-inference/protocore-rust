// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/runtime_constants.py @ 5e0f073.
//!
//! The in-process provider of a fixed snapshot, for tests and the in-memory
//! runtime; a host substitutes its own (store-backed) provider.

use serde_json::{Map, Value};

use crate::contracts::runtime_constants::{
    LoopConstants, LoopConstantsError, RuntimeConstantsProvider, SharedLoopConstants,
};

/// The defaults with `overrides` over them, validated.
pub fn default_runtime_constants(
    overrides: Map<String, Value>,
) -> Result<LoopConstants, LoopConstantsError> {
    LoopConstants::from_document(overrides)
}

/// A provider that answers every tenant with one snapshot.
#[derive(Debug, Clone)]
pub struct StaticRuntimeConstantsProvider {
    snapshot: SharedLoopConstants,
}

impl StaticRuntimeConstantsProvider {
    /// A provider of `snapshot`, or of the defaults when there is none.
    pub fn new(snapshot: Option<SharedLoopConstants>) -> Self {
        Self {
            snapshot: snapshot.unwrap_or_else(|| LoopConstants::default().shared()),
        }
    }

    /// The snapshot this provider answers with.
    pub fn snapshot(&self) -> &SharedLoopConstants {
        &self.snapshot
    }
}

#[async_trait::async_trait]
impl RuntimeConstantsProvider for StaticRuntimeConstantsProvider {
    async fn get(&self, _tenant_id: &str) -> SharedLoopConstants {
        self.snapshot.clone()
    }
}
