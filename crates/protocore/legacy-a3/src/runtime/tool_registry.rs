// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The in-core tool catalogue: visibility policy, clipping and discovery.
//!
//! Three layers decide what a turn advertises. The visibility policy admits or
//! denies a name outright; the clip keeps the advertised list within the
//! caller's budget; BM25 retrieval decides which tools survive the clip. The
//! floor cuts across all three: a forced pin, a session pin and a tool that
//! declares itself always loaded are re-admitted past the whitelist and past
//! the clip, so a tool the model can call never vanishes from the schema it is
//! offered.
//!
//! Every list this module returns is sorted by name. That is not cosmetic: two
//! replicas that registered the same tools in different orders must advertise
//! the same bytes, or a prompt cache stops matching between them.

use std::collections::HashSet;

use crate::contracts::tool_registry::{ToolVisibilityPolicy, policy_admits};
use crate::runtime::tool_dispatch::slice_end;
use crate::runtime::tool_retrieval::{
    DEFAULT_MAX_QUERY_TERMS, build_candidate, normalized_fallback_match, retrieve_tools,
};

/// What the catalogue needs to know about one registered tool.
///
/// The description is the wire text a model sees; the hint joins the discovery
/// corpus only, so a Russian query can find an English tool without changing
/// what the tool advertises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolView {
    pub name: String,
    pub description: String,
    pub search_hint: String,
    pub always_load: bool,
}

impl ToolView {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            search_hint: String::new(),
            always_load: false,
        }
    }
}

/// Order a selection by tool name.
fn sorted_by_name(tools: &[ToolView], selection: Vec<usize>) -> Vec<usize> {
    let mut selection = selection;
    selection.sort_by(|a, b| tools[*a].name.cmp(&tools[*b].name));
    selection
}

/// Every registered tool, by name.
pub fn list_all(tools: &[ToolView]) -> Vec<usize> {
    sorted_by_name(tools, (0..tools.len()).collect())
}

/// The tools a tenant sees once the visibility policy has run.
///
/// A non-empty `visible` set is a whitelist; `blocked` denies afterwards, so it
/// wins over the whitelist. The tenant id is part of the contract and unused
/// here: this catalogue is a single namespace, and a host that scopes per
/// tenant supplies its own.
pub fn list_for_tenant(tools: &[ToolView], policy: &ToolVisibilityPolicy) -> Vec<usize> {
    let selection: Vec<usize> = (0..tools.len())
        .filter(|index| {
            let name = &tools[*index].name;
            if !policy.visible.is_empty() && !policy.visible.contains(name) {
                return false;
            }
            !policy.blocked.contains(name)
        })
        .collect();
    sorted_by_name(tools, selection)
}

/// Resolve a flat name list against the catalogue, dropping what is unknown.
pub fn filter_by_whitelist(tools: &[ToolView], names: &[String]) -> Vec<usize> {
    let mut selection = Vec::new();
    for name in names {
        if let Some(index) = tools.iter().position(|tool| &tool.name == name) {
            selection.push(index);
        }
    }
    sorted_by_name(tools, selection)
}

/// BM25 search across the policy-filtered pool.
///
/// The pool is ordered by name before scoring, because the scorer breaks an
/// equal-score tie by candidate order and the promise is that ties break by
/// name. An empty query returns the first `top_k` by name; a query that scores
/// nothing anywhere falls back to a normalised substring match over the same
/// pool, so an inflected or partial query still discovers something.
pub fn search(
    tools: &[ToolView],
    query: &str,
    top_k: i64,
    whitelist: Option<&[String]>,
    policy: Option<&ToolVisibilityPolicy>,
) -> Vec<usize> {
    let mut pool: Vec<usize> = (0..tools.len()).collect();
    if let Some(whitelist) = whitelist {
        let allow: HashSet<&String> = whitelist.iter().collect();
        pool.retain(|index| allow.contains(&tools[*index].name));
    }
    if let Some(policy) = policy {
        pool.retain(|index| policy_admits(Some(policy), &tools[*index].name));
    }
    let pool = sorted_by_name(tools, pool);

    let candidates: Vec<_> = pool
        .iter()
        .map(|index| {
            let tool = &tools[*index];
            build_candidate(&tool.name, &tool.description, &tool.search_hint)
        })
        .collect();

    let mut pool = pool;
    let mut retrieved = retrieve_tools(
        query,
        &candidates,
        top_k,
        &HashSet::new(),
        DEFAULT_MAX_QUERY_TERMS,
    );
    if retrieved.is_empty() && query.trim().is_empty() {
        let end = slice_end(pool.len(), top_k);
        pool.truncate(end);
        return pool;
    }
    if retrieved.is_empty() {
        retrieved = normalized_fallback_match(query, &candidates, top_k);
    }
    let chosen: Vec<usize> = retrieved
        .iter()
        .filter_map(|candidate| {
            pool.iter()
                .copied()
                .find(|index| tools[*index].name == candidate.name)
        })
        .collect();
    sorted_by_name(tools, chosen)
}

/// The policy-visible tools with the pinned floor re-admitted.
///
/// `list_for_tenant` applies the whitelist, but a forced pin is the core tool
/// surface's floor and a session pin is what the model just discovered — both
/// are advertised unconditionally and both are dispatch-callable, so the
/// advertised surface has to agree or the model is handed a schema that
/// deterministically fails. `blocked` still wins: an operator can hard-deny a
/// tool even against the floor.
pub fn floored_visible_tools(tools: &[ToolView], policy: &ToolVisibilityPolicy) -> Vec<usize> {
    let visible = list_for_tenant(tools, policy);
    let readmittable: HashSet<&String> = policy
        .pinned
        .iter()
        .chain(policy.forced_pinned.iter())
        .collect();
    if readmittable.is_empty() {
        return visible;
    }
    let present: HashSet<&String> = visible.iter().map(|index| &tools[*index].name).collect();
    let missing: Vec<&String> = readmittable
        .into_iter()
        .filter(|name| !present.contains(*name) && !policy.blocked.contains(*name))
        .collect();
    if missing.is_empty() {
        return visible;
    }
    let readmit: Vec<usize> = (0..tools.len())
        .filter(|index| missing.iter().any(|name| **name == tools[*index].name))
        .collect();
    if readmit.is_empty() {
        return visible;
    }
    let mut merged = visible;
    merged.extend(readmit);
    sorted_by_name(tools, merged)
}

/// The advertised surface for one turn: policy, then clip, then discovery.
///
/// Below the clip nothing is scored and the floored set is advertised whole.
/// Above it, the pins and every always-loaded tool are handed to retrieval so
/// they survive the cut — a Russian prompt scores zero against English tool
/// names and would otherwise drop the floor at the top-K boundary.
pub fn compute_effective_surface(
    tools: &[ToolView],
    policy: &ToolVisibilityPolicy,
    query: &str,
    top_k: Option<i64>,
) -> Vec<usize> {
    let visible = floored_visible_tools(tools, policy);
    let Some(top_k) = top_k else {
        return visible;
    };
    if visible.len() as i64 <= top_k {
        return visible;
    }
    let candidates: Vec<_> = visible
        .iter()
        .map(|index| {
            let tool = &tools[*index];
            build_candidate(&tool.name, &tool.description, &tool.search_hint)
        })
        .collect();
    let mut pinned: HashSet<String> = policy.pinned.iter().cloned().collect();
    pinned.extend(policy.forced_pinned.iter().cloned());
    pinned.extend(
        visible
            .iter()
            .filter(|index| tools[**index].always_load)
            .map(|index| tools[*index].name.clone()),
    );
    let retrieved = retrieve_tools(query, &candidates, top_k, &pinned, DEFAULT_MAX_QUERY_TERMS);
    let chosen: Vec<usize> = retrieved
        .iter()
        .filter_map(|candidate| {
            visible
                .iter()
                .copied()
                .find(|index| tools[*index].name == candidate.name)
        })
        .collect();
    sorted_by_name(tools, chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalogue() -> Vec<ToolView> {
        vec![
            ToolView::new("Write", "write a file to the workspace"),
            ToolView::new("Read", "read a file from the workspace"),
            ToolView::new("Bash", "run a shell command"),
        ]
    }

    fn names(tools: &[ToolView], selection: Vec<usize>) -> Vec<String> {
        selection
            .into_iter()
            .map(|index| tools[index].name.clone())
            .collect()
    }

    fn policy(
        visible: &[&str],
        blocked: &[&str],
        pinned: &[&str],
        forced: &[&str],
    ) -> ToolVisibilityPolicy {
        ToolVisibilityPolicy {
            visible: visible.iter().map(|n| n.to_string()).collect(),
            blocked: blocked.iter().map(|n| n.to_string()).collect(),
            pinned: pinned.iter().map(|n| n.to_string()).collect(),
            forced_pinned: forced.iter().map(|n| n.to_string()).collect(),
        }
    }

    #[test]
    fn every_listing_is_ordered_by_name() {
        let tools = catalogue();
        assert_eq!(names(&tools, list_all(&tools)), ["Bash", "Read", "Write"]);
    }

    #[test]
    fn a_whitelist_admits_only_what_it_names() {
        let tools = catalogue();
        let selection = list_for_tenant(&tools, &policy(&["Read"], &[], &[], &[]));
        assert_eq!(names(&tools, selection), ["Read"]);
    }

    #[test]
    fn a_block_wins_over_the_whitelist() {
        let tools = catalogue();
        let selection = list_for_tenant(&tools, &policy(&["Read", "Bash"], &["Bash"], &[], &[]));
        assert_eq!(names(&tools, selection), ["Read"]);
    }

    #[test]
    fn an_unknown_name_drops_out_of_a_whitelist_resolution() {
        let tools = catalogue();
        let selection = filter_by_whitelist(&tools, &["Read".into(), "Nope".into()]);
        assert_eq!(names(&tools, selection), ["Read"]);
    }

    #[test]
    fn an_empty_query_returns_the_first_by_name() {
        let tools = catalogue();
        let selection = search(&tools, "", 2, None, None);
        assert_eq!(names(&tools, selection), ["Bash", "Read"]);
    }

    #[test]
    fn a_search_stays_inside_the_policy() {
        let tools = catalogue();
        let selection = search(
            &tools,
            "file",
            5,
            None,
            Some(&policy(&[], &["Write"], &[], &[])),
        );
        assert!(!names(&tools, selection).contains(&"Write".to_string()));
    }

    #[test]
    fn a_search_stays_inside_the_whitelist() {
        let tools = catalogue();
        let selection = search(&tools, "file", 5, Some(&["Read".to_string()]), None);
        assert_eq!(names(&tools, selection), ["Read"]);
    }

    #[test]
    fn the_hint_reaches_discovery_but_not_the_description() {
        let mut tools = catalogue();
        tools[1].search_hint = "прочитать файл".to_string();
        let selection = search(&tools, "прочитать", 3, None, None);
        assert_eq!(names(&tools, selection), ["Read"]);
        assert_eq!(tools[1].description, "read a file from the workspace");
    }

    #[test]
    fn a_forced_pin_survives_a_whitelist_that_omits_it() {
        let tools = catalogue();
        let selection = floored_visible_tools(&tools, &policy(&["Read"], &[], &[], &["Bash"]));
        assert_eq!(names(&tools, selection), ["Bash", "Read"]);
    }

    #[test]
    fn a_session_pin_survives_a_whitelist_that_omits_it() {
        let tools = catalogue();
        let selection = floored_visible_tools(&tools, &policy(&["Read"], &[], &["Write"], &[]));
        assert_eq!(names(&tools, selection), ["Read", "Write"]);
    }

    #[test]
    fn a_block_denies_a_forced_pin() {
        let tools = catalogue();
        let selection =
            floored_visible_tools(&tools, &policy(&["Read"], &["Bash"], &[], &["Bash"]));
        assert_eq!(names(&tools, selection), ["Read"]);
    }

    #[test]
    fn under_the_clip_nothing_is_scored() {
        let tools = catalogue();
        let selection =
            compute_effective_surface(&tools, &ToolVisibilityPolicy::default(), "", Some(3));
        assert_eq!(names(&tools, selection), ["Bash", "Read", "Write"]);
    }

    #[test]
    fn an_always_loaded_tool_survives_the_clip() {
        let mut tools = catalogue();
        tools.push(ToolView {
            name: "ToolSearch".to_string(),
            description: "discover more tools".to_string(),
            search_hint: String::new(),
            always_load: true,
        });
        let selection = compute_effective_surface(
            &tools,
            &ToolVisibilityPolicy::default(),
            "read a file",
            Some(1),
        );
        assert!(names(&tools, selection).contains(&"ToolSearch".to_string()));
    }

    #[test]
    fn a_forced_pin_survives_the_clip() {
        let tools = catalogue();
        let selection = compute_effective_surface(
            &tools,
            &policy(&[], &[], &[], &["Bash"]),
            "read a file",
            Some(1),
        );
        assert!(names(&tools, selection).contains(&"Bash".to_string()));
    }

    #[test]
    fn no_clip_advertises_the_whole_floored_set() {
        let tools = catalogue();
        let selection =
            compute_effective_surface(&tools, &ToolVisibilityPolicy::default(), "read", None);
        assert_eq!(names(&tools, selection), ["Bash", "Read", "Write"]);
    }
}
