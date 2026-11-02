// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The traits a turn calls its collaborators through. No upstream module: each
//! method names the Protocol of the pinned revision it mirrors.

pub mod background;
pub mod drive;
pub mod engine_view;
pub mod hooks;
pub mod llm;
pub mod mcp;
pub mod policy;
pub mod prompts;
pub mod stores;
pub mod tools;
