// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Memory contract types and IMemory trait.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
pub const MEMORY_KINDS: &[&str] = &["note", "preference", "fact", "episode"];
pub const DEFAULT_RECALL_SCOPES: &[&str] = &["session", "user", "project"];
#[derive(Debug, thiserror::Error)]
pub enum MemoryError { #[error("{0}")] Message(String) }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ScopeRef { pub kind: String, pub id: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MemoryRecord { pub id: String, #[serde(default)] pub body: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MemoryHit { pub id: String, #[serde(default)] pub score: f64 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MemoryWriteDecision { pub action: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MemoryWriteResult { pub id: String }
pub type MemoryScope = String;
#[async_trait::async_trait]
pub trait IMemory: Send + Sync {}
#[allow(dead_code)] fn _unused(_: HashMap<String, Value>) {}
