// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hook contracts.
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookActionKind { Allow, Deny, Transform }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HookResult { #[serde(default)] pub action: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HookSpec { pub event: String, pub handler: String }
#[async_trait::async_trait]
pub trait IHookManager: Send + Sync {}
