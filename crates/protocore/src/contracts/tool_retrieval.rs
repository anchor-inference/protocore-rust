// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/tool_retrieval.py @ 0e80b0c: the
//! searchable form of a tool and the tunable part of lexical retrieval.
//! `IToolRetriever` is a port trait. `RetrievalSettings::from_constants`
//! reads `LoopConstants`; it is added beside the constants' port.

use std::collections::{HashMap, HashSet};

/// Everything retrieval may read about one tool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ToolDocument {
    /// The tool's name.
    pub name: String,
    /// The tool's description.
    pub description: String,
    /// Words that find the tool without being shown to the model.
    pub search_hint: String,
    /// Parameter names and parameter descriptions, flattened to one text.
    pub parameters: String,
}

/// The tunable part of lexical tool retrieval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetrievalSettings {
    /// The weight of a match in the tool's name.
    pub name_weight: f64,
    /// The weight of a match in its search hint.
    pub search_hint_weight: f64,
    /// The weight of a match in the first sentence of its description.
    pub summary_weight: f64,
    /// The weight of a match in the rest of its description.
    pub description_weight: f64,
    /// The weight of a match in its parameters.
    pub parameters_weight: f64,
    /// BM25's term-frequency saturation `k1`.
    pub bm25_k1: f64,
    /// BM25's length normalisation `b`.
    pub bm25_b: f64,
    /// The weight of a match found through the lexicon of synonyms.
    pub lexicon_weight: f64,
    /// The `k` of reciprocal-rank fusion of the lexical and the semantic ranking.
    pub fusion_rank_constant: i64,
}

/// Fuse several best-first rankings into one: each name scores
/// `1 / (rank_constant + position)` per ranking it is in (its first place in
/// that ranking), the best `limit` by score then name.
pub fn reciprocal_rank_fusion(
    rankings: &[Vec<String>],
    limit: i64,
    rank_constant: i64,
) -> Vec<String> {
    if limit <= 0 {
        return Vec::new();
    }
    let mut scores: HashMap<&str, f64> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for ranking in rankings {
        let mut seen: HashSet<&str> = HashSet::new();
        for (index, name) in ranking.iter().enumerate() {
            if !seen.insert(name.as_str()) {
                continue;
            }
            let position = index as f64 + 1.0;
            let score = scores.entry(name.as_str()).or_insert_with(|| {
                order.push(name.as_str());
                0.0
            });
            *score += 1.0 / (rank_constant as f64 + position);
        }
    }
    order.sort_by(|left, right| {
        scores[right]
            .partial_cmp(&scores[left])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.cmp(right))
    });
    order
        .into_iter()
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .map(str::to_owned)
        .collect()
}
