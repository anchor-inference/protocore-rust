// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Optional host observability hooks.

pub trait CacheObserver: Send + Sync {
    fn record_run_cache_hit_rate(
        &self,
        tenant_id: &str,
        cache_read_tokens: i64,
        prompt_tokens: i64,
        cache_breakpoint_count: i64,
    );
}
