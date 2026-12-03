// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tool retrieval, the tool surface and the registry against the reference's answers.
//!
//! `export/gate/golden/tool_retrieval.jsonl` is recorded on the pinned
//! package by `export/gate/golden_cases/tool_retrieval.py`: stems, the
//! analysis of texts, summaries and tool lines, the bundled lexicon and its
//! expansions, BM25F scores and rankings of queries against catalogues under
//! several settings, the fallback, serialised surfaces with their digests and
//! token weights, and a registry's search and clipped surface. Every answer
//! is compared exactly; a float is compared to the bit.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::tool_retrieval::{RetrievalSettings, ToolDocument};
use protocore::contracts::types::ToolDefinition;
use protocore::runtime::stemmers::{stem, stem_english, stem_russian};
use protocore::runtime::text_analysis::{
    analyze, content_words, fold, raw_tokens, split_identifier,
};
use protocore::runtime::tool_registry::{LexiconChoice, RegistryCore};
use protocore::runtime::tool_retrieval::{
    AnalyzedCatalogue, Lexicon, ToolIndex, parameter_text, split_summary, tool_line,
};
use protocore::runtime::tool_surface::{definition_json, read_tool_surface, tool_surface_tokens};
use serde_json::{Map, Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/tool_retrieval.jsonl"
));

fn cases() -> Vec<Value> {
    GOLDEN
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

fn text(value: &Value) -> &str {
    value.as_str().expect("a string")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("a list")
        .iter()
        .map(|item| text(item).to_owned())
        .collect()
}

fn float(value: &Value) -> f64 {
    let repr = text(value);
    match repr {
        "inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        "nan" => f64::NAN,
        _ => repr.parse().expect("a float repr"),
    }
}

fn document(value: &Value) -> ToolDocument {
    ToolDocument {
        name: text(&value["name"]).to_owned(),
        description: text(&value["description"]).to_owned(),
        search_hint: text(&value["search_hint"]).to_owned(),
        parameters: text(&value["parameters"]).to_owned(),
    }
}

fn settings(value: &Value) -> RetrievalSettings {
    RetrievalSettings {
        name_weight: float(&value["name_weight"]),
        search_hint_weight: float(&value["search_hint_weight"]),
        summary_weight: float(&value["summary_weight"]),
        description_weight: float(&value["description_weight"]),
        parameters_weight: float(&value["parameters_weight"]),
        bm25_k1: float(&value["bm25_k1"]),
        bm25_b: float(&value["bm25_b"]),
        lexicon_weight: float(&value["lexicon_weight"]),
        fusion_rank_constant: value["fusion_rank_constant"].as_i64().expect("an int"),
    }
}

fn definition(value: &Value) -> ToolDefinition {
    serde_json::from_value(value.clone()).expect("a definition")
}

/// Mismatches are collected, so one run names every case that differs.
struct Failures(Vec<String>);

impl Failures {
    fn check<T: PartialEq + std::fmt::Debug>(&mut self, what: &str, got: T, want: T) {
        if got != want && self.0.len() < 40 {
            self.0.push(format!("{what}: got {got:?}, want {want:?}"));
        }
    }

    fn finish(self, kind: &str, count: usize) {
        assert!(count > 0, "no {kind} cases in the golden file");
        assert!(
            self.0.is_empty(),
            "{} {kind} mismatches:\n{}",
            self.0.len(),
            self.0.join("\n")
        );
    }
}

#[test]
fn stems_are_the_references() {
    let mut failures = Failures(Vec::new());
    let mut count = 0;
    for case in cases().iter().filter(|case| case["kind"] == "stem") {
        count += 1;
        let word = text(&case["word"]);
        failures.check(
            &format!("stem({word:?})"),
            stem(word),
            text(&case["stem"]).to_owned(),
        );
        failures.check(
            &format!("stem_english({word:?})"),
            stem_english(word),
            text(&case["en"]).to_owned(),
        );
        failures.check(
            &format!("stem_russian({word:?})"),
            stem_russian(word),
            text(&case["ru"]).to_owned(),
        );
    }
    failures.finish("stem", count);
}

#[test]
fn texts_analyse_as_the_reference() {
    let mut failures = Failures(Vec::new());
    let mut count = 0;
    for case in cases().iter().filter(|case| case["kind"] == "text") {
        count += 1;
        let source = text(&case["text"]);
        failures.check(
            &format!("fold({source:?})"),
            fold(source),
            text(&case["fold"]).to_owned(),
        );
        failures.check(
            &format!("split_identifier({source:?})"),
            split_identifier(source),
            strings(&case["split"]),
        );
        failures.check(
            &format!("raw_tokens({source:?})"),
            raw_tokens(source),
            strings(&case["raw"]),
        );
        failures.check(
            &format!("content_words({source:?})"),
            content_words(source),
            strings(&case["content"]),
        );
        failures.check(
            &format!("analyze({source:?})"),
            analyze(source),
            strings(&case["analyze"]),
        );
        let summary = strings(&case["summary"]);
        failures.check(
            &format!("split_summary({source:?})"),
            split_summary(source),
            (summary[0].clone(), summary[1].clone()),
        );
        let mut properties = Map::new();
        properties.insert(source.to_owned(), json!({"description": source}));
        properties.insert("x".into(), json!({"description": ""}));
        properties.insert("y".into(), json!(1));
        failures.check(
            &format!("parameter_text({source:?})"),
            parameter_text(&properties),
            text(&case["params"]).to_owned(),
        );
    }
    failures.finish("text", count);
}

#[test]
fn tool_lines_are_the_references() {
    let mut failures = Failures(Vec::new());
    let mut count = 0;
    for case in cases().iter().filter(|case| case["kind"] == "tool_line") {
        count += 1;
        let made = definition(&case["definition"]);
        failures.check(
            &format!("tool_line({})", made.name),
            tool_line(&made),
            text(&case["line"]).to_owned(),
        );
    }
    failures.finish("tool_line", count);
}

#[test]
fn the_bundled_lexicon_is_the_references() {
    let all = cases();
    let lexicon = Lexicon::bundled();
    let whole = all
        .iter()
        .find(|case| case["kind"] == "lexicon")
        .expect("the lexicon");
    assert_eq!(
        lexicon.len() as u64,
        whole["size"].as_u64().expect("a size")
    );
    let mut failures = Failures(Vec::new());
    let expansions = whole["expansions"].as_object().expect("the expansions");
    for (source, targets) in expansions {
        failures.check(
            &format!("expansions[{source:?}]"),
            lexicon.expansions().get(source).cloned(),
            Some(strings(targets)),
        );
    }
    let mut count = 0;
    for case in all.iter().filter(|case| case["kind"] == "expand") {
        count += 1;
        let term = text(&case["term"]);
        failures.check(
            &format!("expand({term:?})"),
            lexicon.expand(term).to_vec(),
            strings(&case["expansion"]),
        );
    }
    failures.finish("expand", count);
}

#[test]
fn rankings_and_scores_are_the_references_to_the_bit() {
    let all = cases();
    let mut catalogues: HashMap<String, Arc<AnalyzedCatalogue>> = HashMap::new();
    let mut failures = Failures(Vec::new());
    for case in all.iter().filter(|case| case["kind"] == "catalogue") {
        let documents: Vec<ToolDocument> = case["documents"]
            .as_array()
            .expect("documents")
            .iter()
            .map(document)
            .collect();
        let catalogue = Arc::new(AnalyzedCatalogue::new(documents));
        let name = text(&case["name"]).to_owned();
        failures.check(
            &format!("{name}.names"),
            catalogue.names().to_vec(),
            strings(&case["names"]),
        );
        let lengths: Vec<Vec<u32>> = catalogue
            .field_lengths()
            .iter()
            .map(|lengths| lengths.to_vec())
            .collect();
        let want: Vec<Vec<u32>> =
            serde_json::from_value(case["field_lengths"].clone()).expect("lengths");
        failures.check(&format!("{name}.field_lengths"), lengths, want);
        let averages: Vec<u64> = catalogue
            .average_lengths()
            .iter()
            .map(|value| value.to_bits())
            .collect();
        let want: Vec<u64> = case["average_lengths"]
            .as_array()
            .expect("averages")
            .iter()
            .map(|value| float(value).to_bits())
            .collect();
        failures.check(&format!("{name}.average_lengths"), averages, want);
        catalogues.insert(name, catalogue);
    }
    let lexicon = Lexicon::bundled();
    let mut indexes: HashMap<(String, String), ToolIndex> = HashMap::new();
    let mut count = 0;
    for case in all.iter().filter(|case| case["kind"] == "rank") {
        count += 1;
        let catalogue = text(&case["catalogue"]).to_owned();
        let variant = text(&case["variant"]).to_owned();
        let index = indexes
            .entry((catalogue.clone(), variant.clone()))
            .or_insert_with(|| {
                ToolIndex::new(
                    catalogues[&catalogue].clone(),
                    settings(&case["settings"]),
                    case["lexicon"]
                        .as_bool()
                        .expect("a flag")
                        .then(|| lexicon.clone()),
                )
            });
        let query = text(&case["query"]);
        let at = format!("{catalogue}/{variant} {query:?}");
        let weighted: Vec<(String, u64)> = index
            .weighted_query(query)
            .into_iter()
            .map(|(term, weight)| (term, weight.to_bits()))
            .collect();
        let want: Vec<(String, u64)> = case["weighted"]
            .as_array()
            .expect("weights")
            .iter()
            .map(|pair| (text(&pair[0]).to_owned(), float(&pair[1]).to_bits()))
            .collect();
        failures.check(&format!("weighted_query {at}"), weighted, want);
        let mut scores: Vec<(u64, u64)> = index
            .scores(query)
            .into_iter()
            .map(|(position, score)| (u64::from(position), score.to_bits()))
            .collect();
        scores.sort_unstable();
        let want: Vec<(u64, u64)> = case["scores"]
            .as_array()
            .expect("scores")
            .iter()
            .map(|pair| {
                (
                    pair[0].as_u64().expect("a position"),
                    float(&pair[1]).to_bits(),
                )
            })
            .collect();
        failures.check(&format!("scores {at}"), scores, want);
        failures.check(
            &format!("rank {at}"),
            index.rank(query, 10, None),
            strings(&case["rank"]),
        );
        failures.check(
            &format!("fallback {at}"),
            index.fallback(query, 5, None),
            strings(&case["fallback"]),
        );
    }
    failures.finish("rank", count);
}

#[test]
fn surfaces_serialise_digest_and_cost_as_the_reference() {
    let rc = LoopConstants::default();
    let mut failures = Failures(Vec::new());
    let mut count = 0;
    for case in cases().iter().filter(|case| case["kind"] == "surface") {
        count += 1;
        let definitions: Vec<ToolDefinition> = case["definitions"]
            .as_array()
            .expect("definitions")
            .iter()
            .map(definition)
            .collect();
        let serialised: Vec<String> = definitions.iter().map(definition_json).collect();
        failures.check("serialised", serialised, strings(&case["serialised"]));
        let surface = read_tool_surface(&definitions);
        failures.check(
            "digest",
            surface.digest.clone(),
            text(&case["digest"]).to_owned(),
        );
        failures.check(
            "tokens",
            tool_surface_tokens(&surface, &rc),
            case["tokens"].as_i64().expect("tokens"),
        );
    }
    failures.finish("surface", count);
}

fn policy(value: &Value) -> ToolVisibilityPolicy {
    let set = |key: &str| -> BTreeSet<String> { strings(&value[key]).into_iter().collect() };
    ToolVisibilityPolicy {
        visible: set("visible"),
        blocked: set("blocked"),
        run_disabled: Default::default(),
        pinned: set("pinned"),
        forced_pinned: set("forced_pinned"),
    }
}

#[test]
fn the_registry_searches_and_clips_as_the_reference() {
    let all = cases();
    let catalogue = all
        .iter()
        .find(|case| case["kind"] == "registry_catalogue")
        .expect("the registry's catalogue");
    let documents: HashMap<String, ToolDocument> = catalogue["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .map(|value| {
            let document = document(value);
            (document.name.clone(), document)
        })
        .collect();
    let always_load: HashSet<String> = strings(&catalogue["always_load"]).into_iter().collect();
    let policies: HashMap<String, ToolVisibilityPolicy> = catalogue["policies"]
        .as_object()
        .expect("policies")
        .iter()
        .map(|(name, value)| (name.clone(), policy(value)))
        .collect();
    let core: RegistryCore<String> = RegistryCore::new(LexiconChoice::Bundled);
    let mut names: Vec<&String> = documents.keys().collect();
    names.sort();
    for name in names {
        core.register(name.clone(), name.clone());
    }
    let document_of = |_: &str, name: &String| Ok::<_, ()>(documents[name].clone());
    let always = |name: &String| Ok::<_, ()>(always_load.contains(name));
    let mut failures = Failures(Vec::new());
    let mut count = 0;
    for case in all.iter().filter(|case| case["kind"] == "registry") {
        count += 1;
        let query = text(&case["query"]);
        let policy = &policies[text(&case["policy"])];
        let top_k = case["top_k"].as_i64().expect("top_k");
        let at = format!("{} top_k={top_k} {query:?}", text(&case["policy"]));
        let found: Vec<String> = core
            .search(query, top_k, None, Some(policy), None, &document_of, None)
            .expect("search")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        failures.check(&format!("search {at}"), found, strings(&case["search"]));
        let surface: Vec<String> = core
            .compute_effective_surface(
                policy,
                query,
                Some(top_k),
                None,
                &document_of,
                &always,
                None,
            )
            .expect("surface")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        failures.check(&format!("surface {at}"), surface, strings(&case["surface"]));
    }
    failures.finish("registry", count);
}
