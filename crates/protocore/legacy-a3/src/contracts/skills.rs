// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Skill store types and trait.

use serde::{Deserialize, Serialize};

use crate::contracts::types::SkillManifest;

pub const SKILL_ENTRY_PATH: &str = "SKILL.md";
pub const SKILL_ENTRY_MIME_TYPE: &str = "text/markdown";

fn default_true() -> bool {
    true
}

#[derive(Debug, thiserror::Error)]
pub enum SkillStoreError {
    #[error("{0}")]
    Message(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillIndexEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillBundle {
    pub manifest: SkillManifest,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillUpsertInput {
    pub name: String,
    pub description: String,
    pub body_md: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillFileRef {
    pub path: String,
    pub size_bytes: i64,
    pub mime_type: String,
    pub content_hash: String,
}

impl SkillFileRef {
    pub fn validate(&self) -> Result<(), String> {
        if self.size_bytes < 0 {
            return Err("size_bytes must be >= 0".into());
        }
        Ok(())
    }
}

#[async_trait::async_trait]
pub trait ISkillStore: Send + Sync {
    async fn list(&self, tenant_id: &str) -> Result<Vec<SkillIndexEntry>, SkillStoreError>;
    async fn load(&self, tenant_id: &str, skill_id: &str) -> Result<SkillBundle, SkillStoreError>;
    async fn upsert(
        &self,
        tenant_id: &str,
        manifest: SkillManifest,
        body: String,
    ) -> Result<(), SkillStoreError>;
    async fn create(
        &self,
        tenant_id: &str,
        payload: SkillUpsertInput,
    ) -> Result<SkillIndexEntry, SkillStoreError>;
    async fn update(
        &self,
        tenant_id: &str,
        skill_id: &str,
        payload: SkillUpsertInput,
    ) -> Result<SkillIndexEntry, SkillStoreError>;
    async fn delete(&self, tenant_id: &str, skill_id: &str) -> Result<(), SkillStoreError>;
    async fn set_enabled(
        &self,
        tenant_id: &str,
        skill_id: &str,
        enabled: bool,
    ) -> Result<(), SkillStoreError>;
    async fn list_subset(
        &self,
        tenant_id: &str,
        names: &[String],
    ) -> Result<Vec<SkillIndexEntry>, SkillStoreError>;
    async fn list_enabled_subset(
        &self,
        tenant_id: &str,
        names: &[String],
    ) -> Result<Vec<SkillIndexEntry>, SkillStoreError>;
    async fn list_files(
        &self,
        tenant_id: &str,
        skill_id: &str,
    ) -> Result<Vec<SkillFileRef>, SkillStoreError>;
    async fn load_file(
        &self,
        tenant_id: &str,
        skill_id: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, SkillStoreError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_path_and_mime_are_canonical() {
        assert_eq!(SKILL_ENTRY_PATH, "SKILL.md");
        assert_eq!(SKILL_ENTRY_MIME_TYPE, "text/markdown");
    }

    #[test]
    fn skill_file_ref_rejects_negative_size() {
        let ref_ = SkillFileRef {
            path: "SKILL.md".into(),
            size_bytes: -1,
            mime_type: SKILL_ENTRY_MIME_TYPE.into(),
            content_hash: "deadbeef".into(),
        };
        assert!(ref_.validate().is_err());
        let ok = SkillFileRef {
            path: "helpers/util.py".into(),
            size_bytes: 42,
            mime_type: "text/x-python".into(),
            content_hash: "cafebabe".into(),
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn upsert_input_defaults_enabled() {
        let raw = serde_json::json!({
            "name": "legacy",
            "description": "d",
            "body_md": "body",
        });
        let input: SkillUpsertInput = serde_json::from_value(raw).unwrap();
        assert!(input.enabled);
    }
}
