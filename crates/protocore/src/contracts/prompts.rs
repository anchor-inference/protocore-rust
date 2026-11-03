// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/prompts.py @ 5e0f073: the prompt-template
//! errors. `IPromptTemplateProvider` is a port trait.

/// A prompt-template domain error (`PromptTemplateError` and its subclasses).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PromptTemplateError {
    /// `PromptTemplateError` itself.
    #[error("{0}")]
    Other(String),
    /// `PromptTemplateNotFoundError`: the name is not in the registry.
    #[error("{0}")]
    NotFound(String),
    /// `PromptTemplateRenderError`: the template parsed, rendering failed.
    #[error("{0}")]
    Render(String),
    /// `PromptTemplateValidationError`: the source failed validation.
    #[error("{0}")]
    Validation(String),
}

impl PromptTemplateError {
    /// The reference's class name.
    pub const fn class_name(&self) -> &'static str {
        match self {
            Self::Other(_) => "PromptTemplateError",
            Self::NotFound(_) => "PromptTemplateNotFoundError",
            Self::Render(_) => "PromptTemplateRenderError",
            Self::Validation(_) => "PromptTemplateValidationError",
        }
    }
}
