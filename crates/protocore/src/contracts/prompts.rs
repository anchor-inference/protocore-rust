// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Prompt template provider trait.
#[derive(Debug, thiserror::Error)]
pub enum PromptTemplateError { #[error("{0}")] Message(String) }
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PromptTemplateNotFoundError(pub String);
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PromptTemplateRenderError(pub String);
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PromptTemplateValidationError(pub String);
#[async_trait::async_trait]
pub trait IPromptTemplateProvider: Send + Sync {}
