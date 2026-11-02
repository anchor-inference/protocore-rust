// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_dispatch.py @ 5e0f073.

mod outcome;
// Empty until the dispatch outcome types land; the re-export is the module's shape.
#[allow(unused_imports)]
pub use outcome::*;
