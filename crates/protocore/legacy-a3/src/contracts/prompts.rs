// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Prompt template provider trait.

use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum PromptTemplateError {
    #[error("{0}")]
    Message(String),
}
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PromptTemplateNotFoundError(pub String);
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PromptTemplateRenderError(pub String);
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PromptTemplateValidationError(pub String);

pub trait IPromptTemplateProvider: Send + Sync {
    fn render(&self, name: &str, context: Option<&Value>) -> Result<String, PromptTemplateError>;
}
