// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/hooks/__init__.py @ 0e80b0c: the in-process
//! lifecycle registry. The contract is `contracts::middleware` (with the
//! port `ports::hooks::LifecycleRegistry`); [`HookManager`] is the core's
//! implementation of it.

pub mod manager;

pub use manager::{HookManager, refuse_lifecycle_when_disabled};
