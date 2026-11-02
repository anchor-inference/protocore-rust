// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multilingual tool retrieval over Okapi BM25.
//!
//! Self-contained: the scorer, the English and Russian stopword lists and the
//! IDF-based query reduction all live here, so a small model's tool surface
//! can be kept focused without reaching for a search engine.
//!
//! Per call only. Nothing here caches and nothing here holds module state, so
//! two replicas scoring the same corpus agree.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};

/// English stopwords. Kept as a list rather than a stemmer: retrieval here is
/// over short tool descriptions, where dropping function words is the whole
/// win and anything heavier is noise.
pub const STOPWORDS_EN: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "of", "for", "in", "on", "at", "to", "from", "with",
    "without", "as", "is", "are", "was", "were", "be", "been", "being", "this", "that", "these",
    "those", "it", "its", "by", "if", "then", "else", "do", "does", "did", "have", "has", "had",
    "i", "you", "he", "she", "we", "they", "them", "us", "our", "your", "my", "me", "his", "her",
    "their",
];

/// Russian stopwords, so a Russian query is reduced the same way an English
/// one is.
pub const STOPWORDS_RU: &[&str] = &[
    "и",
    "в",
    "не",
    "на",
    "что",
    "я",
    "с",
    "со",
    "как",
    "а",
    "то",
    "все",
    "она",
    "так",
    "его",
    "но",
    "да",
    "ты",
    "к",
    "у",
    "же",
    "вы",
    "за",
    "бы",
    "по",
    "только",
    "ее",
    "мне",
    "было",
    "вот",
    "от",
    "меня",
    "еще",
    "нет",
    "о",
    "из",
    "ему",
    "теперь",
    "когда",
    "даже",
    "ну",
    "вдруг",
    "ли",
    "если",
    "уже",
    "или",
    "ни",
    "быть",
    "был",
    "него",
    "до",
    "вас",
    "нибудь",
    "опять",
    "уж",
    "вам",
    "ведь",
    "там",
    "потом",
    "себя",
    "ничего",
    "ей",
    "может",
    "они",
    "тут",
    "где",
    "есть",
    "надо",
    "ней",
    "для",
    "мы",
    "тебя",
    "их",
    "чем",
    "была",
    "сам",
];

pub static STOPWORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    STOPWORDS_EN
        .iter()
        .chain(STOPWORDS_RU.iter())
        .copied()
        .collect()
});

/// Word splitter: keeps letters and digits, drops punctuation.
pub static WORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\w+").expect("word split compiles"));

/// BM25 term-frequency saturation. Frozen here rather than made tunable:
/// retrieval that changes shape per tenant is worse than retrieval that is
/// merely imperfect.
pub const BM25_K1: f64 = 1.5;
/// BM25 length normalisation, frozen for the same reason.
pub const BM25_B: f64 = 0.75;

/// A candidate tool with its searchable text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRetrievalCandidate {
    pub name: String,
    pub description: String,
    /// Full searchable corpus: name, description and hint, lowercased.
    pub text: String,
}

/// Lowercase, split on word boundaries, drop stopwords.
pub fn tokenize(text: &str) -> Vec<String> {
    let lowered = text.to_lowercase();
    WORD_RE
        .find_iter(&lowered)
        .map(|m| m.as_str().to_string())
        .filter(|w| !w.is_empty() && !STOPWORDS.contains(w.as_str()))
        .collect()
}

/// Build a retrieval candidate from a tool name and description.
///
/// `hint` is an optional multilingual retrieval hint joined into the
/// searchable text only. It never reaches `description`, which is what the
/// model sees on the wire, so discovery can be multilingual without paying for
/// it in every tool schema.
pub fn build_candidate(name: &str, description: &str, hint: &str) -> ToolRetrievalCandidate {
    let text = if hint.is_empty() {
        format!("{name} {description}")
    } else {
        format!("{name} {description} {hint}")
    };
    ToolRetrievalCandidate {
        name: name.to_string(),
        description: description.to_string(),
        text: text.to_lowercase(),
    }
}

/// BM25 score for one candidate against `query`.
///
/// The caller supplies the corpus aggregates so a whole catalog is scored from
/// one pass over it: `avgdl` is the average document length in tokens and
/// `idf` maps a term to its inverse document frequency.
pub fn bm25_score(
    query: &str,
    candidate: &ToolRetrievalCandidate,
    avgdl: f64,
    idf: &HashMap<String, f64>,
) -> f64 {
    let q_terms = tokenize(query);
    let doc_terms = tokenize(&candidate.text);
    if q_terms.is_empty() || doc_terms.is_empty() {
        return 0.0;
    }
    let mut tf: HashMap<&str, f64> = HashMap::new();
    for term in &doc_terms {
        *tf.entry(term.as_str()).or_insert(0.0) += 1.0;
    }
    let dl = doc_terms.len() as f64;
    let mut score = 0.0;
    for term in &q_terms {
        let Some(freq) = tf.get(term.as_str()).copied() else {
            continue;
        };
        let term_idf = idf.get(term.as_str()).copied().unwrap_or(0.0);
        if term_idf == 0.0 {
            continue;
        }
        let numerator = freq * (BM25_K1 + 1.0);
        let denominator = freq + BM25_K1 * (1.0 - BM25_B + BM25_B * dl / avgdl);
        score += term_idf * numerator / denominator;
    }
    score
}

/// Inverse document frequency over the candidate corpus.
pub fn compute_idf(candidates: &[ToolRetrievalCandidate]) -> HashMap<String, f64> {
    if candidates.is_empty() {
        return HashMap::new();
    }
    let n = candidates.len() as f64;
    let mut df: HashMap<String, f64> = HashMap::new();
    for cand in candidates {
        let unique: HashSet<String> = tokenize(&cand.text).into_iter().collect();
        for term in unique {
            *df.entry(term).or_insert(0.0) += 1.0;
        }
    }
    df.into_iter()
        .map(|(term, count)| (term, (1.0 + (n - count + 0.5) / (count + 0.5)).ln()))
        .collect()
}

/// Average document length, in tokens, over the corpus.
pub fn compute_avgdl(candidates: &[ToolRetrievalCandidate]) -> f64 {
    if candidates.is_empty() {
        return 1.0;
    }
    let total: usize = candidates.iter().map(|c| tokenize(&c.text).len()).sum();
    (total as f64 / candidates.len() as f64).max(1.0)
}

/// Query terms kept before IDF-based reduction takes over.
pub const DEFAULT_MAX_QUERY_TERMS: usize = 25;

/// Reduce a long query to its most distinctive `max_terms` tokens by IDF.
///
/// Tokenise, drop stopwords and single characters, then rank what survives by
/// IDF — rarer means more distinctive — and keep the top of that ranking.
/// Duplicates collapse to their first occurrence. Without this a long user
/// message drowns the retrieval signal in common words.
pub fn reduce_query(text: &str, idf: &HashMap<String, f64>, max_terms: usize) -> Vec<String> {
    let tokens: Vec<String> = tokenize(text)
        .into_iter()
        .filter(|t| t.chars().count() > 1)
        .collect();
    if tokens.len() <= max_terms {
        return tokens;
    }

    let mut seen: IndexMap<String, f64> = IndexMap::new();
    for t in tokens {
        if !seen.contains_key(&t) {
            let weight = idf.get(&t).copied().unwrap_or(0.0);
            seen.insert(t, weight);
        }
    }

    let mut ranked: Vec<(String, f64)> = seen.into_iter().collect();
    // A stable sort by weight alone, so terms of equal weight keep the order
    // they were first seen in.
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
    ranked
        .into_iter()
        .take(max_terms)
        .map(|(term, _)| term)
        .collect()
}

/// Top-`top_k` candidates by BM25 score, with pinned tools always included.
///
/// An empty or whitespace-only query carries no retrieval signal, so it falls
/// back to the first `top_k - pinned` other candidates by name order rather
/// than returning nothing: a zero-tool surface leaves the model unable to act,
/// which is worse than an unfocused one. Sorting by name rather than by input
/// order makes that fallback independent of how the caller ordered its
/// catalog.
///
/// A query longer than `query_max_terms` tokens is reduced through
/// [`reduce_query`] first, so rare terms dominate the scoring.
pub fn retrieve_tools(
    query: &str,
    candidates: &[ToolRetrievalCandidate],
    top_k: i64,
    pinned: &HashSet<String>,
    query_max_terms: usize,
) -> Vec<ToolRetrievalCandidate> {
    if candidates.is_empty() || top_k <= 0 {
        return Vec::new();
    }

    let pinned_candidates: Vec<&ToolRetrievalCandidate> = candidates
        .iter()
        .filter(|c| pinned.contains(&c.name))
        .collect();
    let other_candidates: Vec<&ToolRetrievalCandidate> = candidates
        .iter()
        .filter(|c| !pinned.contains(&c.name))
        .collect();

    let retrieved: Vec<&ToolRetrievalCandidate> = if other_candidates.is_empty() {
        Vec::new()
    } else if query.trim().is_empty() {
        let mut by_name = other_candidates.clone();
        by_name.sort_by(|a, b| a.name.cmp(&b.name));
        by_name
    } else {
        let owned: Vec<ToolRetrievalCandidate> =
            other_candidates.iter().map(|c| (*c).clone()).collect();
        let avgdl = compute_avgdl(&owned);
        let idf = compute_idf(&owned);

        // The scorer re-tokenises the query itself, so a reduced token list is
        // projected back to a space-joined string rather than threaded through
        // as tokens.
        let query_tokens = tokenize(query);
        let scoring_query = if query_tokens.len() > query_max_terms {
            reduce_query(query, &idf, query_max_terms).join(" ")
        } else {
            query.to_string()
        };

        let mut scored: Vec<(f64, &ToolRetrievalCandidate)> = other_candidates
            .iter()
            .map(|c| (bm25_score(&scoring_query, c, avgdl, &idf), *c))
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
        scored
            .into_iter()
            .filter(|(score, _)| *score > 0.0)
            .map(|(_, c)| c)
            .collect()
    };

    let remaining = (top_k - pinned_candidates.len() as i64).max(0) as usize;
    pinned_candidates
        .into_iter()
        .chain(retrieved.into_iter().take(remaining))
        .cloned()
        .collect()
}

/// Shortest query token the zero-score fallback will act on; anything shorter
/// over-matches.
pub const FALLBACK_MIN_TOKEN_LEN: usize = 3;
/// Shortest shared prefix the fallback accepts, long enough to absorb an
/// inflectional ending.
pub const FALLBACK_MIN_PREFIX_LEN: usize = 4;

/// Loose normalised match between one query token and one document token.
///
/// Containment either way, or a shared prefix long enough to absorb an
/// inflectional ending. The prefix floor scales down for short tokens but
/// never below [`FALLBACK_MIN_PREFIX_LEN`].
pub fn tokens_match(query_token: &str, doc_token: &str) -> bool {
    if query_token.contains(doc_token) || doc_token.contains(query_token) {
        return true;
    }
    let q_len = query_token.chars().count();
    let d_len = doc_token.chars().count();
    let required = FALLBACK_MIN_PREFIX_LEN.max(q_len.min(d_len).saturating_sub(2));
    if q_len < required || d_len < required {
        return false;
    }
    query_token
        .chars()
        .take(required)
        .eq(doc_token.chars().take(required))
}

/// Zero-score fallback for queries BM25 cannot match exactly.
///
/// BM25 keeps only candidates that score above zero, so a query whose tokens
/// do not overlap the corpus exactly — an inflected Russian form against an
/// English corpus, or a partial tool name — retrieves nothing at all. This
/// re-ranks the same candidates with case-folded substring and prefix
/// matching: one point per matched query token, candidates with none dropped,
/// ordered by score descending then name ascending so the result is
/// deterministic.
///
/// This is the discovery path only. The per-turn surface clip keeps strict
/// BM25 and pin semantics.
pub fn normalized_fallback_match(
    query: &str,
    candidates: &[ToolRetrievalCandidate],
    top_k: i64,
) -> Vec<ToolRetrievalCandidate> {
    if candidates.is_empty() || top_k <= 0 {
        return Vec::new();
    }
    let q_tokens: Vec<String> = tokenize(query)
        .into_iter()
        .filter(|t| t.chars().count() >= FALLBACK_MIN_TOKEN_LEN)
        .collect();
    if q_tokens.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(i64, &ToolRetrievalCandidate)> = Vec::new();
    for cand in candidates {
        let doc_tokens: Vec<&str> = WORD_RE.find_iter(&cand.text).map(|m| m.as_str()).collect();
        let mut hits = 0i64;
        for qt in &q_tokens {
            if cand.text.contains(qt.as_str()) {
                hits += 1;
                continue;
            }
            if doc_tokens.iter().any(|dt| tokens_match(qt, dt)) {
                hits += 1;
            }
        }
        if hits > 0 {
            scored.push((hits, cand));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored
        .into_iter()
        .take(top_k as usize)
        .map(|(_, c)| c.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus(pairs: &[(&str, &str)]) -> Vec<ToolRetrievalCandidate> {
        pairs
            .iter()
            .map(|(n, d)| build_candidate(n, d, ""))
            .collect()
    }

    fn names(found: &[ToolRetrievalCandidate]) -> Vec<&str> {
        found.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn a_query_finds_the_tool_that_describes_it() {
        let cands = corpus(&[
            ("Bash", "Run shell commands."),
            ("Read", "Read a file from workspace."),
            ("Write", "Write text to a file."),
            ("Grep", "Search files via grep."),
        ]);
        let found = retrieve_tools(
            "read a file",
            &cands,
            2,
            &HashSet::new(),
            DEFAULT_MAX_QUERY_TERMS,
        );
        assert!(found.len() <= 2);
        assert!(names(&found).contains(&"Read"));
    }

    #[test]
    fn a_pinned_tool_is_always_returned() {
        let cands = corpus(&[
            ("Bash", "Run shell commands."),
            ("Read", "Read a file from workspace."),
            ("Write", "Write text to a file."),
        ]);
        let pinned: HashSet<String> = ["Bash".to_string()].into_iter().collect();
        let found = retrieve_tools(
            "search the web",
            &cands,
            2,
            &pinned,
            DEFAULT_MAX_QUERY_TERMS,
        );
        assert!(names(&found).contains(&"Bash"));
    }

    #[test]
    fn a_blank_query_still_advertises_a_surface() {
        let cands: Vec<ToolRetrievalCandidate> = (0..10)
            .map(|i| build_candidate(&format!("tool_{i:02}"), &format!("desc {i}"), ""))
            .collect();
        let found = retrieve_tools("", &cands, 3, &HashSet::new(), DEFAULT_MAX_QUERY_TERMS);
        assert_eq!(names(&found), vec!["tool_00", "tool_01", "tool_02"]);

        let found = retrieve_tools(
            "   \t\n  ",
            &cands,
            3,
            &HashSet::new(),
            DEFAULT_MAX_QUERY_TERMS,
        );
        assert_eq!(names(&found), vec!["tool_00", "tool_01", "tool_02"]);

        let pinned: HashSet<String> = ["tool_07".to_string()].into_iter().collect();
        let found = retrieve_tools("", &cands, 3, &pinned, DEFAULT_MAX_QUERY_TERMS);
        assert_eq!(names(&found), vec!["tool_07", "tool_00", "tool_01"]);
    }

    #[test]
    fn an_empty_catalog_or_budget_retrieves_nothing() {
        assert!(
            retrieve_tools("anything", &[], 5, &HashSet::new(), DEFAULT_MAX_QUERY_TERMS).is_empty()
        );
        let cands = corpus(&[("A", "alpha")]);
        assert!(
            retrieve_tools("alpha", &cands, 0, &HashSet::new(), DEFAULT_MAX_QUERY_TERMS).is_empty()
        );
    }

    #[test]
    fn a_russian_query_matches_a_russian_description() {
        let cands = corpus(&[
            ("ReadRu", "Прочитать файл из рабочей области."),
            ("Bash", "Run shell commands."),
        ]);
        let found = retrieve_tools(
            "прочитать файл",
            &cands,
            1,
            &HashSet::new(),
            DEFAULT_MAX_QUERY_TERMS,
        );
        assert_eq!(names(&found), vec!["ReadRu"]);
    }

    #[test]
    fn stopwords_do_not_dominate_scoring() {
        let cands = corpus(&[
            ("Read", "the file to be read"),
            ("Write", "to write a text payload"),
        ]);
        let found = retrieve_tools("read", &cands, 1, &HashSet::new(), DEFAULT_MAX_QUERY_TERMS);
        assert_eq!(names(&found), vec!["Read"]);
    }

    #[test]
    fn a_short_query_passes_through_reduction() {
        let cands = corpus(&[
            ("Read", "Read a file from workspace."),
            ("Write", "Write text to a file."),
        ]);
        let idf = compute_idf(&cands);
        let reduced = reduce_query("read file", &idf, 10);
        assert!(reduced.contains(&"read".to_string()));
        assert!(reduced.contains(&"file".to_string()));
    }

    #[test]
    fn a_long_query_keeps_its_rarest_terms() {
        let cands = corpus(&[
            ("Search", "search find filter index"),
            ("Filter", "filter list reduce"),
        ]);
        let idf = compute_idf(&cands);
        let long = format!("{}{}index", "search ".repeat(10), "filter ".repeat(10));
        let reduced = reduce_query(&long, &idf, 2);
        assert_eq!(reduced.len(), 2);
        assert!(reduced.contains(&"index".to_string()));
    }

    #[test]
    fn reduction_drops_single_character_tokens() {
        let cands = corpus(&[("A", "alpha bravo")]);
        let idf = compute_idf(&cands);
        let reduced = reduce_query("a b alpha", &idf, 5);
        assert_eq!(reduced, vec!["alpha".to_string()]);
    }

    #[test]
    fn retrieval_reduces_a_long_query_itself() {
        let cands = corpus(&[
            ("Read", "read file"),
            ("Write", "write file"),
            ("Search", "search index find"),
        ]);
        let long = format!("{}search", "common ".repeat(25));
        let found = retrieve_tools(&long, &cands, 1, &HashSet::new(), DEFAULT_MAX_QUERY_TERMS);
        assert_eq!(names(&found), vec!["Search"]);
    }

    #[test]
    fn corpus_aggregates_guard_an_empty_corpus() {
        assert_eq!(compute_avgdl(&[]), 1.0);
        assert!(compute_idf(&[]).is_empty());
    }

    #[test]
    fn the_fallback_matches_an_inflected_form() {
        let cands = corpus(&[
            ("Memory", "работа с памятью и записями"),
            ("Bash", "run shell"),
        ]);
        let found = normalized_fallback_match("память", &cands, 5);
        assert_eq!(names(&found), vec!["Memory"]);
        assert!(normalized_fallback_match("память", &cands, 0).is_empty());
        assert!(normalized_fallback_match("a", &cands, 5).is_empty());
    }

    #[test]
    fn the_fallback_orders_by_score_then_name() {
        let cands = corpus(&[
            ("Zeta", "workspace write"),
            ("Alpha", "workspace write"),
            ("Beta", "workspace"),
        ]);
        let found = normalized_fallback_match("workspace write", &cands, 3);
        assert_eq!(names(&found), vec!["Alpha", "Zeta", "Beta"]);
    }

    #[test]
    fn a_hint_reaches_the_searchable_text_only() {
        let cand = build_candidate("Read", "Read a file", "прочитать файл");
        assert_eq!(cand.description, "Read a file");
        assert!(cand.text.contains("прочитать"));
    }
}
