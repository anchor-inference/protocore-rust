// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native OpenAI-compatible provider: the crate's LLM port over HTTP and
//! server-sent events, the counterpart of the Python adapter in
//! `protocore.providers.openai_compat`, which the facade keeps as is.

// `LlmError` is the contract's error value, large by its fields; it is
// returned by value as the reference raises it.
#![allow(clippy::result_large_err)]

pub mod failures;
pub mod host;
pub mod http;
pub mod provider;
pub mod proxy;
pub mod spec;
pub mod stream;
pub mod tokenize;
pub mod transport;
pub mod util;
pub mod wire;

pub use bytes::Bytes;
pub use host::Host;
pub use provider::{CallPurpose, OpenAiCompatProvider, ProviderError, ProviderOptions};
pub use spec::{EndpointSpec, HttpOptions, ProviderCapabilities};
