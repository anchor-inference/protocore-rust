// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Timing of the retrieval hot path, beside the reference's own numbers.
//!
//! Ignored by default; run it in release:
//!
//!     cargo test -p protocore --release --test tools_bench_retrieval -- --ignored --nocapture
//!
//! It times, on a synthetic catalogue built from the golden catalogues, the
//! analysis of a catalogue never seen (the per-document and stem caches cleared), its
//! index under the default settings, a rebuild over documents already
//! analysed, and a query, English and Russian. `export/gate/golden_cases/`
//! has no timing; the reference's numbers come from the same measurement in
//! Python (see the area's page).

use std::sync::Arc;
use std::time::Instant;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_retrieval::ToolDocument;
use protocore::runtime::tool_retrieval::{
    AnalyzedCatalogue, Lexicon, ToolIndex, analyze_document_cache_clear, settings_from_constants,
    stem_cache_clear,
};
use serde_json::Value;

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/tool_retrieval.jsonl"
));

/// The merged golden catalogue, copied with a numbered suffix until it holds `size` tools.
fn catalogue(size: usize) -> Vec<ToolDocument> {
    let merged: Vec<ToolDocument> = GOLDEN
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a JSON line"))
        .find(|case| case["kind"] == "catalogue" && case["name"] == "merged")
        .expect("the merged catalogue")["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .map(|value| ToolDocument {
            name: value["name"].as_str().unwrap_or_default().to_owned(),
            description: value["description"].as_str().unwrap_or_default().to_owned(),
            search_hint: value["search_hint"].as_str().unwrap_or_default().to_owned(),
            parameters: value["parameters"].as_str().unwrap_or_default().to_owned(),
        })
        .collect();
    (0..size)
        .map(|index| {
            let base = &merged[index % merged.len()];
            let copy = index / merged.len();
            ToolDocument {
                name: format!("{}{copy}", base.name),
                description: format!("{} Variant {copy}.", base.description),
                search_hint: base.search_hint.clone(),
                parameters: base.parameters.clone(),
            }
        })
        .collect()
}

fn time<R>(repeats: u32, mut f: impl FnMut() -> R) -> f64 {
    let start = Instant::now();
    for _ in 0..repeats {
        std::hint::black_box(f());
    }
    start.elapsed().as_secs_f64() / f64::from(repeats) * 1e3
}

#[test]
#[ignore = "a timing, run by hand in release"]
fn retrieval_timings() {
    let settings = settings_from_constants(&LoopConstants::default());
    let lexicon = Lexicon::bundled();
    let lexicon_ms = time(1, || {
        Lexicon::from_json(protocore::runtime::tool_retrieval::BUNDLED_LEXICON_JSON)
    });
    println!("bench lexicon_build_ms={lexicon_ms:.3}");
    for size in [60usize, 500, 2000] {
        let documents = catalogue(size);
        let cold = time(5, || {
            analyze_document_cache_clear();
            stem_cache_clear();
            AnalyzedCatalogue::new(documents.clone())
        });
        let warm = time(20, || AnalyzedCatalogue::new(documents.clone()));
        let analysed = Arc::new(AnalyzedCatalogue::new(documents.clone()));
        let index_ms = time(20, || {
            ToolIndex::new(analysed.clone(), settings, Some(lexicon.clone()))
        });
        let index = ToolIndex::new(analysed.clone(), settings, Some(lexicon.clone()));
        let english = time(2000, || {
            index.rank("search the web for the latest release notes", 10, None)
        });
        let russian = time(2000, || {
            index.rank("сделай скриншот страницы в браузере", 10, None)
        });
        let fallback = time(200, || index.fallback("памяти memo", 5, None));
        println!(
            "bench tools={size} analyse_cold_ms={cold:.3} analyse_warm_ms={warm:.3} index_ms={index_ms:.3} \
             query_en_us={:.1} query_ru_us={:.1} fallback_us={:.1}",
            english * 1e3,
            russian * 1e3,
            fallback * 1e3
        );
    }
}
