// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! In-memory adapters that stand in for the host's real ones.
//!
//! They exist to wire up tests against the same contracts the real adapters
//! target, not to be fast. Each one is deliberately simple, and the
//! programmable surfaces let a test script the behaviour it needs.

pub mod adapters;
