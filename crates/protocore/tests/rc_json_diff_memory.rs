// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A diff of a deeply nested document holds memory linear in its depth.
//!
//! The walk keeps the JSON pointer of the level it is at; a pointer kept per
//! level (each a copy of its parent's and one more token) would hold memory
//! quadratic in the depth: at 100 000 levels, about 10 GB.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use protocore::json_utils::{self, Value};
use serde_json::{Map, json};

/// The system allocator, counting the bytes live and their peak.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is the system allocator's with the same arguments; the
// counters are only added to and read.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const DEPTH: usize = 30_000;

#[test]
fn a_diff_of_a_deep_document_does_not_keep_a_pointer_per_level() {
    let mut value = json!(1);
    for _ in 0..DEPTH {
        let mut map = Map::new();
        map.insert("key".into(), value);
        value = serde_json::Value::Object(map);
    }
    let changed = {
        let mut inner = json!(2);
        for _ in 0..DEPTH {
            let mut map = Map::new();
            map.insert("key".into(), inner);
            inner = serde_json::Value::Object(map);
        }
        inner
    };
    let (old, new) = (Value::from_serde(&value), Value::from_serde(&changed));
    // serde_json drops a value recursively; these never are.
    std::mem::forget((value, changed));
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let patches = json_utils::json_diff(&old, &new, "");
    let held = PEAK.load(Ordering::Relaxed) - before;
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0].path, "/key".repeat(DEPTH));
    // One pointer of DEPTH tokens and the patch: a few hundred kilobytes.
    // A pointer per level holds about DEPTH * DEPTH * 4 bytes (3.6 GB).
    assert!(
        held < 8 * 1024 * 1024,
        "the diff held {held} bytes at its peak"
    );
}
