// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An adapter per port: a Python object of the host behind the crate's
//! trait, every method a [`Shape`](super::host::Shape) of the pin.

pub(crate) mod background;
pub(crate) mod events;
pub(crate) mod hooks;
pub(crate) mod llm;
pub(crate) mod policy;
pub(crate) mod stores;
pub(crate) mod tools;
pub(crate) mod turn_context;

use super::host::Shape;

/// Every call the adapters make.
pub(crate) fn all_shapes() -> impl Iterator<Item = &'static Shape> {
    [
        llm::SHAPES,
        tools::SHAPES,
        hooks::SHAPES,
        policy::SHAPES,
        background::SHAPES,
        events::SHAPES,
        stores::SHAPES,
    ]
    .into_iter()
    .flatten()
}
