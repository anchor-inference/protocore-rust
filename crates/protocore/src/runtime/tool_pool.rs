// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Context-time tool catalog assembly.
//!
//! Builds the filtered, retrieval-ranked tool list a context manager embeds in
//! the system prompt. The loop owns the timing — it asks once per turn, after
//! the user message has arrived — and this owns the shape of the answer.
//!
//! Two properties are load-bearing and neither is incidental:
//!
//! * **Pinned tools survive the clip.** A retrieval that can drop a pinned
//!   tool is a retrieval that can take away the terminal tool on the turn the
//!   run was about to answer.
//! * **The result is sorted by name.** Not by score, not by registration
//!   order: a stable order across turns is what lets a provider reuse the
//!   prefix of the prompt it has already read.

use std::collections::{HashMap, HashSet};

use crate::runtime::tool_retrieval::{
    DEFAULT_MAX_QUERY_TERMS, build_candidate, retrieve_tools,
};

/// One tool as the assembly reads it: the name it is called by, and the text
/// retrieval scores it on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolEntry {
    pub name: String,
    pub description: String,
}

/// Which of `visible` belong in this turn's pool, in the order they go in.
///
/// Answers with positions rather than entries so the caller can hand back the
/// very objects it was given — a pool is dispatched from, and a copy of a tool
/// is not the tool.
///
/// An absent whitelist and an empty one mean different things: absent is "no
/// narrowing asked for", empty is "asked for, and it narrows to nothing" —
/// which the reference reads as inclusive, because a subagent dispatched with
/// no list named is not a subagent with no tools.
pub fn selected_indexes(
    visible: &[PoolEntry],
    whitelist: Option<&[String]>,
    query: &str,
    max_tools_in_context: i64,
    pinned: &HashSet<String>,
) -> Vec<usize> {
    if max_tools_in_context <= 0 {
        return Vec::new();
    }
    let mut kept: Vec<usize> = (0..visible.len()).collect();
    if let Some(allowed) = whitelist {
        let allow: HashSet<&String> = allowed.iter().collect();
        if !allow.is_empty() {
            kept.retain(|idx| allow.contains(&visible[*idx].name));
        }
    }

    let cap = usize::try_from(max_tools_in_context).unwrap_or(usize::MAX);
    if kept.len() <= cap {
        // The catalog fits: nothing is scored, and the only work is the order.
        kept.sort_by(|a, b| visible[*a].name.cmp(&visible[*b].name));
        return kept;
    }

    // The catalog does not fit. Re-rank over the policy-filtered set rather
    // than asking the registry for its own effective surface, because that
    // answers with definitions and the caller needs the tools themselves.
    let candidates: Vec<_> = kept
        .iter()
        .map(|idx| build_candidate(&visible[*idx].name, &visible[*idx].description, ""))
        .collect();
    // A name registered twice resolves to the last one registered, the way a
    // mapping built by walking the catalog in order does.
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    for idx in &kept {
        by_name.insert(visible[*idx].name.as_str(), *idx);
    }
    let retrieved = retrieve_tools(
        query,
        &candidates,
        max_tools_in_context,
        pinned,
        DEFAULT_MAX_QUERY_TERMS,
    );
    let mut chosen: Vec<usize> = retrieved
        .iter()
        .filter_map(|candidate| by_name.get(candidate.name.as_str()).copied())
        .collect();
    chosen.sort_by(|a, b| visible[*a].name.cmp(&visible[*b].name));
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(rows: &[(&str, &str)]) -> Vec<PoolEntry> {
        rows.iter()
            .map(|(name, description)| PoolEntry {
                name: (*name).to_string(),
                description: (*description).to_string(),
            })
            .collect()
    }

    fn names(visible: &[PoolEntry], picked: &[usize]) -> Vec<String> {
        picked.iter().map(|i| visible[*i].name.clone()).collect()
    }

    #[test]
    fn a_catalog_that_fits_comes_back_in_name_order() {
        let visible = entries(&[("Charlie", ""), ("Alpha", ""), ("Bravo", "")]);
        let picked = selected_indexes(&visible, None, "", 10, &HashSet::new());
        assert_eq!(names(&visible, &picked), vec!["Alpha", "Bravo", "Charlie"]);
    }

    #[test]
    fn no_room_at_all_means_no_tools() {
        let visible = entries(&[("Alpha", "")]);
        assert!(selected_indexes(&visible, None, "", 0, &HashSet::new()).is_empty());
        assert!(selected_indexes(&visible, None, "", -3, &HashSet::new()).is_empty());
    }

    #[test]
    fn a_named_whitelist_narrows_and_an_empty_one_does_not() {
        let visible = entries(&[("Alpha", ""), ("Bravo", ""), ("Gamma", "")]);
        let narrowed = selected_indexes(
            &visible,
            Some(&["Gamma".to_string(), "Alpha".to_string()]),
            "",
            10,
            &HashSet::new(),
        );
        assert_eq!(names(&visible, &narrowed), vec!["Alpha", "Gamma"]);
        let inclusive = selected_indexes(&visible, Some(&[]), "", 10, &HashSet::new());
        assert_eq!(
            names(&visible, &inclusive),
            vec!["Alpha", "Bravo", "Gamma"]
        );
    }

    #[test]
    fn the_clip_keeps_the_relevant_and_still_sorts_by_name() {
        let visible = entries(&[
            ("ReadFile", "Read a file"),
            ("WriteFile", "Write a file"),
            ("GitDiff", "Show git diff"),
            ("Bash", "Run shell"),
            ("Cat", "Echo cat picture"),
        ]);
        let picked = selected_indexes(&visible, None, "read a text file", 2, &HashSet::new());
        let picked_names = names(&visible, &picked);
        assert!(picked_names.len() <= 2);
        assert!(picked_names.contains(&"ReadFile".to_string()));
        let mut sorted = picked_names.clone();
        sorted.sort();
        assert_eq!(picked_names, sorted);
    }

    #[test]
    fn a_pinned_tool_survives_a_query_that_says_nothing_about_it() {
        let visible = entries(&[
            ("ReadFile", "Read a file"),
            ("WriteFile", "Write a file"),
            ("Bash", "Run shell"),
            ("Grep", "Search files"),
            ("Cat", "Picture of a cat"),
        ]);
        let pinned: HashSet<String> = ["Bash".to_string()].into_iter().collect();
        let picked = selected_indexes(&visible, None, "read text file", 2, &pinned);
        assert!(names(&visible, &picked).contains(&"Bash".to_string()));
    }

    #[test]
    fn an_empty_catalog_is_an_empty_pool() {
        assert!(selected_indexes(&[], None, "", 10, &HashSet::new()).is_empty());
    }

    #[test]
    fn a_name_registered_twice_resolves_to_the_last_of_them() {
        let visible = entries(&[
            ("Read", "first"),
            ("Write", "write a file"),
            ("Read", "second"),
            ("Bash", "run shell"),
        ]);
        let picked = selected_indexes(&visible, None, "read", 2, &HashSet::new());
        for idx in &picked {
            if visible[*idx].name == "Read" {
                assert_eq!(visible[*idx].description, "second");
            }
        }
    }
}
