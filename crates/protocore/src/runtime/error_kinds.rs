// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The names a run's terminal failure is reported under.
//!
//! Translation of protocore/runtime/error_kinds.py @ 5e0f073.

/// Terminal `kind` for a failure that is this process, not the upstream: a
/// parser bug, an exhausted stack, a missing attribute in the loop. Kept
/// apart from `llm_provider_error` because the two demand opposite answers,
/// and never recovered from.
pub const INTERNAL_ERROR_KIND: &str = "internal_error";
