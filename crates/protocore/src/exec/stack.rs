// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stack room for walks whose depth the data chooses. No upstream module.
//!
//! A recursive walk over a document a model wrote or a caller handed over
//! (a tool call's arguments, metadata, a template variable, a snapshot)
//! nests as deep as the document does. The reference's walks run on the
//! interpreter's frame stack, which is on the heap and ends in a
//! `RecursionError`; a native walk runs on the thread's own stack, which
//! ends in `SIGSEGV`. How deep a thread gets depends on the build (a debug
//! frame is several times the size of an optimised one) and on the thread
//! (the main thread has the `RLIMIT_STACK` of the process, a tokio worker
//! 2 MiB, a host thread whatever `threading.stack_size()` asked for), so no
//! depth bound alone keeps every one of them alive.
//!
//! Every recursive walk over data therefore takes one of two guards, chosen
//! by what the walk calls:
//!
//! - [`deep`], for a walk that calls nothing but Rust (a JSON value, a
//!   parsed literal, a snapshot document): while the thread has at least
//!   [`RED_ZONE`] bytes of stack left the body runs where it is, and below
//!   that it runs on a fresh segment of [`SEGMENT`] bytes taken from the
//!   heap and released when the body returns, so the walk reaches any depth
//!   the document has.
//! - [`room`], for a walk that may enter the host (a Python object, a
//!   template value backed by one, a port): the walk stops with the error
//!   the reference raises when its interpreter runs out of stack
//!   ([`TOO_DEEP`], a `RecursionError` in the binding) when fewer than
//!   [`ROOM`] bytes are left. Such a walk never switches stacks: an
//!   interpreter that measures its own stack (CPython 3.14 does) takes a
//!   frame on a heap segment for an overflow it cannot recover from.
//!
//! The explicit depth limits the reference states (its
//! `MAX_DATA_NESTING_DEPTH`, the decoder's `RecursionError`) stay where
//! they are and keep their errors; the guards only make sure a walk reaches
//! them, or fails by name where the reference has none. The source scan of
//! `tests/ports_stack_depth.rs` holds every self-recursive function of the
//! crates to one of the guards.

/// Stack a walk may still use between two calls of [`deep`]: one level of
/// a walk, together with what it calls that is not guarded itself (a clone,
/// a comparison, a drop or a serialisation of a document the ingress limits
/// already bound), in a debug build.
pub const RED_ZONE: usize = 512 * 1024;

/// Stack a walk that may enter the host keeps in hand: below it the walk
/// stops with [`TOO_DEEP`]. Smaller than [`RED_ZONE`], because such a walk
/// cannot move to a segment, and a host thread may have been started with
/// little more than this (`threading.stack_size()` takes 32 KiB); enough
/// for one level and the host call it makes.
pub const ROOM: usize = 128 * 1024;

/// Size of a segment [`deep`] takes when the thread's stack runs low.
pub const SEGMENT: usize = 4 * 1024 * 1024;

/// What a walk that ran out of room says: the message of the reference's
/// `RecursionError`.
pub const TOO_DEEP: &str = "maximum recursion depth exceeded";

/// Run `body` with at least [`RED_ZONE`] bytes of stack, on a heap segment
/// when the thread's own stack has less left.
///
/// Under Miri the body runs in place: the interpreter keeps its own stack,
/// and a stack switch is inline assembly it cannot run.
#[inline]
pub fn deep<R>(body: impl FnOnce() -> R) -> R {
    #[cfg(miri)]
    {
        body()
    }
    #[cfg(not(miri))]
    {
        stacker::maybe_grow(RED_ZONE, SEGMENT, body)
    }
}

/// Whether the thread has [`ROOM`] bytes of stack left for one more
/// level of a walk that may enter the host. A thread whose stack cannot be
/// measured has room.
#[inline]
pub fn room() -> bool {
    remaining().is_none_or(|left| left >= ROOM)
}

/// Stack the current thread has left, when it can be told.
pub fn remaining() -> Option<usize> {
    #[cfg(miri)]
    {
        None
    }
    #[cfg(not(miri))]
    {
        stacker::remaining_stack()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depth_of(level: usize, until: usize) -> usize {
        deep(|| {
            if level == until {
                level
            } else {
                // A frame of some size, so the walk is not optimised into a loop.
                let pad = std::hint::black_box([0u8; 256]);
                depth_of(level + 1, until) + usize::from(pad[level % pad.len()])
            }
        })
    }

    #[test]
    #[cfg_attr(miri, ignore = "a stack switch is inline assembly")]
    fn a_walk_goes_deeper_than_its_thread_has_stack() {
        let reached = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(|| depth_of(0, 200_000))
            .expect("thread")
            .join()
            .expect("the walk did not overflow");
        assert_eq!(reached, 200_000);
    }

    fn room_runs_out(level: usize) -> usize {
        if !room() {
            return level;
        }
        let pad = std::hint::black_box([0u8; 1024]);
        room_runs_out(level + 1) + usize::from(pad[level % pad.len()])
    }

    #[test]
    #[cfg_attr(miri, ignore = "the stack is the interpreter's")]
    fn a_walk_that_may_not_switch_stacks_is_told_before_the_stack_ends() {
        for stack in [ROOM + 64 * 1024, 2 * 1024 * 1024, 8 * 1024 * 1024] {
            let stopped = std::thread::Builder::new()
                .stack_size(stack)
                .spawn(|| room_runs_out(0))
                .expect("thread")
                .join()
                .expect("the walk stopped before the stack ended");
            assert!(stopped < stack / 1024, "{stack}: stopped at {stopped}");
        }
    }
}
