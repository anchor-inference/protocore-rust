// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of what the context window keeps of results and history: cache
//! breakpoints, the stale-result trim, the result split and entry cap, the
//! untrusted fence, the manifest diff, history persistence and the
//! compaction checkpoint.
//!
//! Every decision is the crate's (`protocore::runtime::<module>`); this side
//! reads the Python objects it is handed and builds the Python objects the
//! reference returns. Messages, blocks, manifests and dispatch outcomes are
//! the Python objects of other areas: a message is read through its own
//! `model_dump_json` into the crate's `Message` ([`convert`]), and what the
//! reference hands back unchanged is handed back as the very object it was
//! given. A rewritten message or outcome is built the way the reference
//! builds it (`model_copy(update=...)`, `dataclasses.replace`), so the
//! host's own values inside it survive.

use pyo3::prelude::*;

mod caching;
pub(crate) mod checkpoint;
mod convert;
mod dataclass;
mod entry_cap;
mod fence;
mod manifest;
pub(crate) mod persist;
mod split;
mod trim;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    caching::register(m)?;
    split::register(m)?;
    trim::register(m)?;
    checkpoint::register(m)?;
    fence::register(m)?;
    entry_cap::register(m)?;
    manifest::register(m)?;
    persist::register(m)?;
    Ok(())
}
