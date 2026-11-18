// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The one way the crate holds a native lock.
//!
//! The rule every lock of the turn keeps: **while a thread holds a native
//! state lock it calls no port and does not take the GIL.** Under the lock it
//! only reads and writes native data — no `.await`, no call through a port
//! (any port may be an object of the host), no entry into the interpreter, no
//! synchronous delivery of a log record. A stretch of the reference between
//! two `await`s is done as *snapshot → release → call → apply*: take the
//! inputs under the lock, release it, call the ports, and write every change
//! of the stretch under one more hold.
//!
//! [`LevelLock`] is what keeps the rule checkable:
//!
//! * the value is reached only inside a synchronous closure, so a guard never
//!   leaves the call and an `.await` under the lock does not compile;
//! * every lock has a [`Level`], and a thread takes levels in increasing order
//!   only — a lock at or below a level it already holds is a lock-order
//!   inversion and panics instead of deadlocking;
//! * [`locks_held`] says how many native locks the current thread holds, which
//!   is what the binding asks before it takes the GIL.
//!
//! `clippy.toml` denies every locking method of `parking_lot`, `lock_api` and
//! `std::sync` across the workspace; the methods below are the only place they
//! are allowed.

use std::cell::Cell;

/// Where a lock sits in the order a thread may take locks in.
///
/// The GIL sits below all of them: it is taken only when the thread holds
/// none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
#[non_exhaustive]
pub enum Level {
    /// The engine's state.
    Engine = 1,
    /// The flags of one turn.
    Turn = 2,
    /// One message or the history as a cell.
    Cell = 3,
}

thread_local! {
    /// Bit `n` is set while the thread holds a lock of level `n`.
    static HELD: Cell<u8> = const { Cell::new(0) };
    /// Something waits for this thread to hold no native lock
    /// ([`after_last_unlock`]).
    static AWAITED: Cell<bool> = const { Cell::new(false) };
    /// [`without_unlock_hook`] runs: the hook waits for a later release.
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

/// Run `f` with the function of [`set_on_last_unlock`] held back: a lock
/// released inside does not run it (it runs at the next release after).
/// For code that may not call out at all, such as a garbage-collector
/// traversal of the binding.
pub fn without_unlock_hook<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            QUIET.with(|q| q.set(self.0));
        }
    }
    let _restore = Restore(QUIET.with(|q| q.replace(true)));
    f()
}

/// What runs on a thread when it lets go of its last native lock after
/// [`after_last_unlock`] asked for it (set once per process).
static ON_LAST_UNLOCK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Set what runs on a thread when it lets go of its last native lock, once
/// [`after_last_unlock`] asked for it on that thread. The first call wins.
pub fn set_on_last_unlock(f: fn()) {
    let _ = ON_LAST_UNLOCK.set(f);
}

/// Run the function of [`set_on_last_unlock`] when this thread next holds no
/// native lock: something was put aside because a lock was held (a log
/// record that may not be delivered under a lock). One thread-local flag; the
/// release that takes the thread to no lock reads it.
pub fn after_last_unlock() {
    AWAITED.with(|a| a.set(true));
}

/// How many native locks the current thread holds.
pub fn locks_held() -> u32 {
    HELD.with(|held| held.get().count_ones())
}

/// Marks a level held for as long as it lives, unwinding included.
struct Held(Level);

impl Held {
    fn enter(level: Level) -> Self {
        HELD.with(|held| {
            let mask = held.get();
            let at_or_above = !((1u8 << level as u8) - 1);
            assert!(
                mask & at_or_above == 0,
                "lock order: a {level:?} lock taken while the thread holds a lock at or above it (held mask {mask:#05b})"
            );
            held.set(mask | (1u8 << level as u8));
        });
        Held(level)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let now = HELD.with(|held| {
            let now = held.get() & !(1u8 << self.0 as u8);
            held.set(now);
            now
        });
        // The lock itself is released by now (its guard goes first).
        // Not while unwinding: what waits is run by the next release.
        if now == 0
            && !std::thread::panicking()
            && !QUIET.with(Cell::get)
            && AWAITED.with(|a| a.replace(false))
            && let Some(f) = ON_LAST_UNLOCK.get()
        {
            f();
        }
    }
}

/// A native lock with a place in the lock order.
pub struct LevelLock<T> {
    level: Level,
    inner: parking_lot::Mutex<T>,
}

// The one place the crate takes a lock. Everything else goes through these
// methods, so the order is checked and nothing under the lock can await or
// call a port: under a native lock hold neither a port call nor the GIL.
#[allow(clippy::disallowed_methods)]
impl<T> LevelLock<T> {
    /// A lock of `value` at `level` of the lock order.
    pub const fn new(level: Level, value: T) -> Self {
        Self {
            level,
            inner: parking_lot::Mutex::new(value),
        }
    }

    /// The lock's level in the lock order.
    pub fn level(&self) -> Level {
        self.level
    }

    /// Run `f` on the value with the lock held. `f` is synchronous and gets
    /// no guard to keep: it reads and writes native data and returns.
    ///
    /// Panics when the thread already holds a lock at or above this level.
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let _held = Held::enter(self.level);
        let mut guard = self.inner.lock();
        f(&mut guard)
    }

    /// [`Self::with`], or `None` at once when another thread holds the lock.
    /// The thread of the host's event loop takes the engine lock this way and,
    /// when it is busy, waits for it with the GIL released.
    pub fn try_with<R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        let held = Held::enter(self.level);
        match self.inner.try_lock() {
            Some(mut guard) => Some(f(&mut guard)),
            None => {
                drop(held);
                None
            }
        }
    }

    /// The value, taking the lock apart.
    pub fn into_inner(self) -> T {
        self.inner.into_inner()
    }
}

impl<T: Default> LevelLock<T> {
    /// A lock of the value's default at `level`.
    pub fn with_default(level: Level) -> Self {
        Self::new(level, T::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_the_locks_a_thread_holds() {
        let engine = LevelLock::new(Level::Engine, 1);
        let cell = LevelLock::new(Level::Cell, 2);
        assert_eq!(locks_held(), 0);
        let seen = engine.with(|a| {
            *a += 1;
            cell.with(|b| (*a, *b, locks_held()))
        });
        assert_eq!(seen, (2, 2, 2));
        assert_eq!(locks_held(), 0);
    }

    #[test]
    fn refuses_a_lock_below_one_held() {
        let engine = LevelLock::new(Level::Engine, ());
        let turn = LevelLock::new(Level::Turn, ());
        let inverted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            turn.with(|_| engine.with(|_| ()));
        }));
        assert!(inverted.is_err());
        assert_eq!(locks_held(), 0, "the level is released while unwinding");
    }

    #[test]
    fn refuses_the_same_level_twice() {
        let first = LevelLock::new(Level::Cell, ());
        let second = LevelLock::new(Level::Cell, ());
        let nested = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            first.with(|_| second.with(|_| ()));
        }));
        assert!(nested.is_err());
    }

    #[test]
    fn try_with_gives_up_on_a_busy_lock() {
        let lock = std::sync::Arc::new(LevelLock::new(Level::Engine, 0u8));
        let other = lock.clone();
        let (taken, release) = std::sync::mpsc::channel::<()>();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            other.with(|_| {
                taken.send(()).unwrap();
                wait.recv().unwrap();
            })
        });
        release.recv().unwrap();
        assert_eq!(lock.try_with(|v| *v), None);
        assert_eq!(locks_held(), 0);
        go.send(()).unwrap();
        holder.join().unwrap();
        assert_eq!(lock.try_with(|v| *v), Some(0));
    }
}
