// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The stem cache counts and evicts as the reference's
//! `functools.lru_cache(maxsize=65536)(stem)` does.
//!
//! One test in its own binary: the cache is process-wide, and a second test
//! running beside it would move its counts. The expected numbers are what the
//! pin's `_stem.cache_info()` reports after the same calls.

use protocore::runtime::tool_retrieval::{
    CacheInfo, STEM_CACHE_SIZE, analyze_field, cached_stem, stem_cache_clear, stem_cache_info,
};

fn info(hits: u64, misses: u64, currsize: usize) -> CacheInfo {
    CacheInfo {
        hits,
        misses,
        maxsize: STEM_CACHE_SIZE,
        currsize,
    }
}

#[test]
fn the_stem_cache_counts_and_evicts_like_lru_cache() {
    stem_cache_clear();
    assert_eq!(stem_cache_info(), info(0, 0, 0));
    analyze_field("files files file Запомни память");
    assert_eq!(stem_cache_info(), info(1, 4, 4));
    // `files` becomes the newest; `file` is now the oldest.
    assert_eq!(cached_stem("files"), "file");
    for index in 0..65_533 {
        cached_stem(&format!("w{index}x"));
    }
    assert_eq!(stem_cache_info(), info(2, 65_537, STEM_CACHE_SIZE));
    assert_eq!(cached_stem("files"), "file");
    assert_eq!(stem_cache_info(), info(3, 65_537, STEM_CACHE_SIZE));
    // `file` was the one evicted; storing it again evicts `запомни`.
    assert_eq!(cached_stem("file"), "file");
    assert_eq!(stem_cache_info(), info(3, 65_538, STEM_CACHE_SIZE));
    assert_eq!(cached_stem("память"), "памя");
    assert_eq!(stem_cache_info(), info(4, 65_538, STEM_CACHE_SIZE));
    assert_eq!(cached_stem("запомни"), "запомн");
    assert_eq!(stem_cache_info(), info(4, 65_539, STEM_CACHE_SIZE));
    stem_cache_clear();
    assert_eq!(stem_cache_info(), info(0, 0, 0));
}
