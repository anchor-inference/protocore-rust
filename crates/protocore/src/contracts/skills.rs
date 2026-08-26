// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Skill store types and trait.
use serde::{Deserialize, Serialize};
#[derive(Debug, thiserror::Error)]
pub enum SkillStoreError { #[error("{0}")] Message(String) }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillIndexEntry { pub id: String, pub name: String, #[serde(default)] pub description: String, #[serde(default)] pub enabled: bool }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillBundle { pub name: String, #[serde(default)] pub files: Vec<String> }
#[async_trait::async_trait]
pub trait ISkillStore: Send + Sync {}
