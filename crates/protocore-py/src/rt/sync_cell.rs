// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A value reached only by `&mut`, and so shareable between threads.

/// Holds a `T: Send` and gives it out by `&mut` only. Nothing can read it
/// through a shared reference, so a shared reference carries no access and
/// the cell is `Sync` whatever `T` is - which lets a mutable pyclass, whose
/// state PyO3 hands out as `&mut` under its own borrow flag, keep values
/// that are `Send` but not `Sync` (one-shot callbacks).
pub(crate) struct SyncCell<T>(T);

// SAFETY: `&SyncCell<T>` gives no access to `T` (there is no `&self` method
// that reaches it), so sharing the reference between threads shares nothing;
// `&mut` access is exclusive by construction and needs only `T: Send`.
unsafe impl<T: Send> Sync for SyncCell<T> {}

impl<T> SyncCell<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(value)
    }

    pub(crate) fn get_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
