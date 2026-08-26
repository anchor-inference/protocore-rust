// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Workspace contract types and IWorkspace trait.
use serde::{Deserialize, Serialize};
pub const DEFAULT_WORKSPACE_LIFECYCLE: &str = "session";
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError { #[error("{0}")] Message(String) }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WorkspaceScopeRef { pub kind: String, pub id: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WorkspaceUnit { pub path: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WorkspaceHit { pub path: String }
#[async_trait::async_trait]
pub trait IWorkspace: Send + Sync {}
