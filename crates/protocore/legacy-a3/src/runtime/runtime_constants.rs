// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The default constants provider for tests and the smoke runtime.
//!
//! A host pod supplies a production provider backed by its own store; this is
//! the in-process static-default one the core fixtures and the in-memory
//! runtime helper use.

use crate::contracts::runtime_constants::RuntimeConstants;

/// Build a default constants snapshot.
pub fn default_runtime_constants() -> RuntimeConstants {
    RuntimeConstants::default()
}

/// An in-memory provider that answers with one fixed snapshot.
#[derive(Debug, Clone, Default)]
pub struct StaticRuntimeConstantsProvider {
    snapshot: RuntimeConstants,
}

impl StaticRuntimeConstantsProvider {
    pub fn new(snapshot: Option<RuntimeConstants>) -> Self {
        Self {
            snapshot: snapshot.unwrap_or_else(default_runtime_constants),
        }
    }

    /// The snapshot every scope reads back.
    pub fn get(&self, _tenant_id: &str) -> RuntimeConstants {
        self.snapshot.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_answers_every_scope_with_its_one_snapshot() {
        let mut snapshot = RuntimeConstants::default();
        snapshot.model_context_window = 4_096;
        let provider = StaticRuntimeConstantsProvider::new(Some(snapshot));
        assert_eq!(provider.get("a").model_context_window, 4_096);
        assert_eq!(provider.get("b").model_context_window, 4_096);
        assert_eq!(
            StaticRuntimeConstantsProvider::new(None).get("a"),
            default_runtime_constants()
        );
    }
}
