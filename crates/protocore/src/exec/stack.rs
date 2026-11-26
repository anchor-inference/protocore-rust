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
//! - [`grow`], for a walk that may enter the host (a Python object, a
//!   template value backed by one, a port): the same, with [`ROOM`] in
//!   place of [`RED_ZONE`] - enough for one level and the host call it
//!   makes. Such a walk stops by depth, never by the stack: at the limit
//!   the reference's interpreter has (the binding counts each level as the
//!   interpreter counts its C recursion) or at [`HOST_WALK_MAX_DEPTH`], with
//!   [`TOO_DEEP`]. A host thread started with a small
//!   `threading.stack_size()` (64 KiB, the default of a musl thread) walks as
//!   deep as the main thread does. Code of the host that runs on a segment
//!   finds its stack pointer outside the thread's stack: CPython up to 3.13
//!   does not look at it, and 3.14 leaves its own check alone when the
//!   pointer is outside the range it measured (`_Py_MakeRecCheck`), counting
//!   on the depth limit instead.
//!
//! The explicit depth limits the reference states (its
//! `MAX_DATA_NESTING_DEPTH`, the decoder's `RecursionError`) stay where
//! they are and keep their errors; the guards only make sure a walk reaches
//! them, or fails by name where the reference has none. The source scan of
//! `tests/ports_stack_depth.rs` holds every self-recursive function of the
//! crates to one of the guards.

/// Stack a walk may still use between two calls of [`deep`]: a walk over the
/// deepest document a model holds (256 levels), together with what it calls
/// that is not guarded itself (a clone, a comparison, a drop or a
/// serialisation of a document the ingress limits already bound, and
/// `pydantic_core`'s own serializer over a caller's object). The walk runs on
/// the stack it finds, in place, when that has this much left, and on a heap
/// segment below it, so this is the room of the whole walk, not of one level.
///
/// What the whole walk takes depends on the build, measured on the probe of
/// `test_types_nesting_stack.py` with the room kept at 64 KiB (the smallest
/// thread that lives is the room the walk needs):
///
/// - a debug build: about 830 KiB (a level of a typed read or of a Python
///   object's conversion is 3 KiB or more), so 1.5 MiB;
/// - a release build: between 320 and 384 KiB (the serializer of
///   `pydantic_core` over 255 levels is most of it), so 768 KiB.
///
/// Both are about twice what the walk takes. A larger room in a release
/// build would move the walks of a worker of the runtime (a stack of 2 MiB)
/// to a segment each time they start.
pub const RED_ZONE: usize = if cfg!(debug_assertions) {
    1536 * 1024
} else {
    768 * 1024
};

/// Stack a walk that may enter the host keeps in hand between two calls of
/// [`grow`]: enough for one level and the host call it makes. Smaller than
/// [`RED_ZONE`], so the walks a host thread makes on its own stack move to
/// a segment only when it runs short.
pub const ROOM: usize = 128 * 1024;

/// Size of a segment [`deep`] and [`grow`] take when the thread's stack
/// runs low.
pub const SEGMENT: usize = 4 * 1024 * 1024;

/// The deepest a walk of the crate that may enter the host goes and has no
/// interpreter to count its levels (a template value written out as JSON or
/// as `repr`): a value that holds itself ends there, with [`TOO_DEEP`], and
/// not in a segment taken for each level until memory runs out. Ten times
/// the reference interpreter's default recursion limit, so no value of a
/// depth the reference writes out is refused.
pub const HOST_WALK_MAX_DEPTH: usize = 10_000;

/// What a walk that went too deep says: the message of the reference's
/// `RecursionError`.
pub const TOO_DEEP: &str = "maximum recursion depth exceeded";

/// Run `body` with at least [`RED_ZONE`] bytes of stack, on a heap segment
/// when the thread's own stack has less.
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

/// Run `body`, one level of a walk that may enter the host, with at least
/// [`ROOM`] bytes of stack, on a heap segment when the thread's own stack
/// has less. On the hot path one comparison of the stack pointer.
#[inline]
pub fn grow<R>(body: impl FnOnce() -> R) -> R {
    #[cfg(miri)]
    {
        body()
    }
    #[cfg(not(miri))]
    {
        stacker::maybe_grow(ROOM, SEGMENT, body)
    }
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

    #[test]
    fn the_room_of_a_walk_is_that_of_the_build() {
        let expected = if cfg!(debug_assertions) {
            1536 * 1024
        } else {
            768 * 1024
        };
        assert_eq!(RED_ZONE, expected);
    }

    #[test]
    #[cfg_attr(miri, ignore = "a stack switch is inline assembly")]
    fn a_walk_starts_with_the_red_zone_left_on_a_thread_of_any_size() {
        for stack in [
            64 * 1024,
            RED_ZONE / 2,
            RED_ZONE,
            RED_ZONE + 256 * 1024,
            RED_ZONE * 4,
        ] {
            let left = std::thread::Builder::new()
                .stack_size(stack)
                .spawn(|| deep(|| remaining().expect("the stack can be measured")))
                .expect("thread")
                .join()
                .expect("the walk did not overflow");
            assert!(left >= RED_ZONE, "{stack}: {left} left in the walk");
        }
    }

    fn host_walk(level: usize, until: usize) -> usize {
        grow(|| {
            if level == until {
                level
            } else {
                let pad = std::hint::black_box([0u8; 1024]);
                host_walk(level + 1, until) + usize::from(pad[level % pad.len()])
            }
        })
    }

    #[test]
    #[cfg_attr(miri, ignore = "a stack switch is inline assembly")]
    fn a_walk_that_may_enter_the_host_goes_deeper_than_a_small_thread_has_stack() {
        for stack in [64 * 1024, ROOM, 2 * 1024 * 1024] {
            let reached = std::thread::Builder::new()
                .stack_size(stack)
                .spawn(|| host_walk(0, 20_000))
                .expect("thread")
                .join()
                .expect("the walk did not overflow");
            assert_eq!(reached, 20_000, "{stack}");
        }
    }
}
