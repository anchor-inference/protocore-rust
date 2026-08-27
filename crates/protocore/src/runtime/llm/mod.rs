// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! In-core provider helpers.
//!
//! The translation between the event shape a provider adapter emits and the
//! delta shape the turn loop is wired against, so the loop works against
//! either pathway without knowing which one it got.

pub mod delta_bridge;
