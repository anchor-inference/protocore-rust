// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ 5e0f073.

/// `_session_state_dirty` (`query_engine.py:1219`, `:4700-4715`): the
/// session changed in a way the message sequence does not carry (a
/// checkpoint), and the store has not been told yet.
///
/// An engine slot: the name is not in `_REARM_PRESERVED_ATTRS`, so a re-arm
/// lowers it, as the reference's `__init__` does.
#[derive(Debug, Default, Clone, Copy)]
#[non_exhaustive]
pub struct SessionStateNotice {
    /// Whether the session changed since the host last persisted it.
    pub dirty: bool,
}
