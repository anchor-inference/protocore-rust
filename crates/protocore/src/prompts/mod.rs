// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/prompts/__init__.py @ 0e80b0c.
//!
//! The prompt template provider and the bundled templates. A host that needs
//! per-tenant templates wraps the provider in an override layer of its own;
//! the core ships only the bundled-defaults path.

use std::sync::OnceLock;

pub mod env;
mod filters;
#[rustfmt::skip]
mod html_entities;
pub mod jinja_provider;
mod no_context;
pub mod port;
mod text;
pub mod value;

pub use env::{dict, tuple};
pub use jinja_provider::{
    BUNDLED_INCLUDE_ALLOWLIST, BUNDLED_SOURCES, BUNDLED_TEMPLATES, JinjaPromptTemplateProvider,
    PromptTemplateError, ProviderOptions, TemplateRoot,
};
pub use minijinja::value::{Tuple, ValueKind};
pub use minijinja::{Error as TemplateError, ErrorKind as TemplateErrorKind, Value};
pub use port::{BundledPromptProvider, class_chain, context_from_json, from_json};
pub use value::{HostObject, HostValue, OrderedMap, float_repr, py_repr, py_str, str_repr};

static BUNDLED: OnceLock<JinjaPromptTemplateProvider> = OnceLock::new();

/// The process-wide provider over the templates compiled into the crate.
///
/// One instance, because a provider is a compiled-template cache and nothing
/// else: it holds no run state.
pub fn bundled_prompt_provider() -> &'static JinjaPromptTemplateProvider {
    BUNDLED.get_or_init(|| JinjaPromptTemplateProvider::new(ProviderOptions::default()))
}

/// Whether this process has built [`bundled_prompt_provider`] (its template
/// environment) yet.
pub fn bundled_prompt_provider_built() -> bool {
    BUNDLED.get().is_some()
}
