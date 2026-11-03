// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `IPromptTemplateProvider` (`contracts/prompts.py:61`).

use serde_json::{Map, Value};

use super::PortError;
use super::drive::CallCx;

/// `IPromptTemplateProvider` (`contracts/prompts.py:61`). The turn renders
/// between the snapshot of its inputs and the commit of the result, never
/// with the engine's state locked.
pub trait PromptTemplateProvider: Send + Sync {
    /// `render(name, context=None) -> str` (`:85`) — sync.
    fn render(
        &self,
        cx: &CallCx,
        name: &str,
        context: Option<&Map<String, Value>>,
    ) -> Result<String, PortError>;
}
