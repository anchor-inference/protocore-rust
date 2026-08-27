// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-agent workspace read deduplication.
//!
//! The same coder loop re-reads the same 14 KB file, and every read adds some
//! three thousand tokens to the transcript. After five to nine of them the
//! prompt has outgrown the window.
//!
//! The cache fingerprints a multi-dimensional key — tenant, session, agent,
//! workspace, path, read range, content hash, capability fingerprint — and on
//! a repeat read with an identical hash the workspace tool answers "unchanged"
//! with no content, while the system prompt tells the model to reuse what it
//! already read. History then grows by a constant per re-read rather than by a
//! constant times the payload.
//!
//! The capability fingerprint carries the permission scope and the capability
//! set; the agent stays a dimension of its own. Permissions alone do not prove
//! that another conversation has SEEN the earlier full read, and without the
//! actor dimension a fresh subagent is handed an empty stub for content only a
//! different actor ever saw.
//!
//! Edit detection is key divergence, not a post-lookup guard. The content hash
//! is part of the key, so an in-place edit produces a different key and a fresh
//! miss; a hit already requires presenting the matching hash, which is why
//! there is no hash comparison after the lookup — it could never fail. A write
//! invalidates the path explicitly.
//!
//! Lifetime is process-local: time evicts stale entries from finished runs and
//! a bound evicts by age to hold memory. Both indexes are kept bounded by the
//! live store, so neither the index nor the per-eviction cost grows with how
//! long the process has been up.

use sha2::{Digest, Sha256};

pub const DEFAULT_TTL_SECONDS: i64 = 300;
pub const DEFAULT_MAX_ENTRIES: i64 = 256;

/// The fingerprint used when a caller supplies no capability context.
///
/// A stated empty scope rather than an absent one, so a call site that never
/// learned about capabilities does not alias with one whose scope happens to
/// serialise to the same empty segment.
pub const NO_CAPABILITY_SCOPE: &str = "";

fn hex(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Compose the dedup key as a single digest.
///
/// Every dimension is an isolation boundary somebody has to be able to point
/// at: the tenant so nothing crosses tenants; the session so two runs on one
/// process do not collide; the agent because a different actor has not
/// necessarily seen the earlier read; the workspace, the path and the read
/// window because they name what was read; the content hash because it is what
/// makes an edit a different key; and the capability fingerprint because a
/// permission change is a different reader.
#[allow(clippy::too_many_arguments)]
pub fn make_dedup_key(
    tenant_id: &str,
    session_id: &str,
    agent_id: &str,
    workspace_id: &str,
    path: &str,
    range_signature: &str,
    content_hash: &str,
    capability_scope: &str,
    capability_set: &[String],
) -> String {
    let mut caps: Vec<&str> = capability_set.iter().map(String::as_str).collect();
    caps.sort_unstable();
    let raw = [
        tenant_id,
        session_id,
        agent_id,
        workspace_id,
        path,
        range_signature,
        content_hash,
        capability_scope,
        &caps.join("+"),
    ]
    .join("|");
    hex(Sha256::digest(raw.as_bytes()))
}

/// A stable signature for a read range, independent of how the absent bounds
/// were spelled.
pub fn range_signature(
    start_line: Option<i64>,
    end_line: Option<i64>,
    offset: Option<i64>,
    limit: Option<i64>,
    encoding: &str,
) -> String {
    fn show(value: Option<i64>) -> String {
        match value {
            Some(number) => number.to_string(),
            None => "None".to_string(),
        }
    }
    format!(
        "sl={}|el={}|off={}|lim={}|enc={}",
        show(start_line),
        show(end_line),
        show(offset),
        show(limit),
        encoding
    )
}

/// A stable hash over the content AND the size of the whole file.
///
/// Hashing the chunk alone aliases a truncated read. Read the first 8 KB of a
/// 10 KB file, let the file grow to 50 KB, read the same window again: the
/// bytes are identical and the cache would answer "unchanged", hiding the new
/// tail. Folding the total in makes any size change a different hash even when
/// the chunk matches.
pub fn content_hash(content: &[u8], total_bytes: Option<i64>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content);
    if let Some(total) = total_bytes {
        hasher.update(b"||total_bytes=");
        hasher.update(total.to_string().as_bytes());
    }
    hex(hasher.finalize())
}

/// The cache's path dimension for a tool that is not a workspace read.
///
/// The dimension is an opaque string, so any read-shaped tool can share one
/// cache by naming itself here. The caller pairs it with an empty range for an
/// unranged read, and invalidates the same name on anything that mutates, so a
/// stale read cannot outlive a state change.
pub fn tool_key(tool_name: &str, canonical_arguments: &str) -> String {
    format!("{tool_name}:{canonical_arguments}")
}

/// True when the three dimensions a read must name are all named.
///
/// A read that cannot say which session, which actor and which path it belongs
/// to is not cacheable: it would either alias with somebody else's read or
/// never be invalidated.
pub fn cacheable(session_id: &str, agent_id: &str, path: &str) -> bool {
    !session_id.is_empty() && !agent_id.is_empty() && !path.is_empty()
}

/// True when an entry recorded then is too old to answer now.
pub fn expired(now: f64, recorded_at: f64, ttl_seconds: i64) -> bool {
    now - recorded_at > ttl_seconds as f64
}

/// How many of the oldest entries one over-cap insert drops.
///
/// About a tenth, so the cost of eviction is amortised across the inserts that
/// follow rather than paid on every single one past the bound — and never less
/// than one, or an over-cap store would stay over cap.
pub fn evict_count(live_entries: usize) -> usize {
    (live_entries / 10).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(tenant: &str, session: &str, agent: &str, scope: &str) -> String {
        make_dedup_key(
            tenant,
            session,
            agent,
            "w1",
            "a.md",
            "0:1000",
            "h1",
            scope,
            &["workspace_read".to_string()],
        )
    }

    #[test]
    fn the_same_coordinates_always_produce_the_same_key() {
        assert_eq!(key("t", "s", "", "scope"), key("t", "s", "", "scope"));
        assert_eq!(key("t", "s", "", "scope").len(), 64);
    }

    #[test]
    fn every_dimension_is_an_isolation_boundary() {
        let base = key("t", "s", "a", "scope");
        assert_ne!(base, key("other", "s", "a", "scope"));
        assert_ne!(base, key("t", "other", "a", "scope"));
        assert_ne!(base, key("t", "s", "other", "scope"));
        assert_ne!(base, key("t", "s", "a", "other"));
    }

    #[test]
    fn the_capability_set_is_read_in_a_fixed_order() {
        let one = make_dedup_key(
            "t",
            "s",
            "a",
            "w",
            "p",
            "r",
            "h",
            "scope",
            &["b".to_string(), "a".to_string()],
        );
        let other = make_dedup_key(
            "t",
            "s",
            "a",
            "w",
            "p",
            "r",
            "h",
            "scope",
            &["a".to_string(), "b".to_string()],
        );
        assert_eq!(one, other);
    }

    #[test]
    fn a_read_window_reads_the_same_whichever_bound_was_left_out() {
        assert_eq!(
            range_signature(None, None, Some(0), Some(8192), "utf-8"),
            "sl=None|el=None|off=0|lim=8192|enc=utf-8"
        );
        assert_eq!(
            range_signature(Some(1), Some(9), None, None, ""),
            "sl=1|el=9|off=None|lim=None|enc="
        );
    }

    #[test]
    fn the_size_of_the_whole_file_is_part_of_the_hash() {
        let eight_k = content_hash(b"first 8 KB", Some(8192));
        let fifty_k = content_hash(b"first 8 KB", Some(50000));
        let again = content_hash(b"first 8 KB", Some(8192));
        assert_ne!(eight_k, fifty_k);
        assert_eq!(eight_k, again);
        assert_ne!(eight_k, content_hash(b"first 8 KB", None));
        assert_eq!(
            content_hash(b"", None),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn a_read_that_cannot_name_itself_is_not_cacheable() {
        assert!(cacheable("s", "a", "p"));
        assert!(!cacheable("", "a", "p"));
        assert!(!cacheable("s", "", "p"));
        assert!(!cacheable("s", "a", ""));
    }

    #[test]
    fn an_entry_is_stale_only_once_it_is_past_the_window() {
        assert!(!expired(100.0, 100.0, 10));
        assert!(!expired(110.0, 100.0, 10));
        assert!(expired(110.001, 100.0, 10));
    }

    #[test]
    fn one_over_cap_insert_drops_about_a_tenth_and_never_nothing() {
        assert_eq!(evict_count(201), 20);
        assert_eq!(evict_count(9), 1);
        assert_eq!(evict_count(0), 1);
        assert_eq!(evict_count(3), 1);
    }

    #[test]
    fn a_tool_names_itself_by_its_arguments() {
        assert_eq!(tool_key("Read", "{}"), "Read:{}");
        assert_eq!(
            tool_key("Fetch", r#"{"url": "x"}"#),
            r#"Fetch:{"url": "x"}"#
        );
    }
}
