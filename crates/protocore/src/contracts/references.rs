// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reference normalisation helpers live with the Python facade for now.
pub fn normalize_ref(value: &str) -> String { value.trim().to_string() }
