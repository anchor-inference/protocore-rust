// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the retrieval and surface caches build, and how often.
//!
//! The reference's tests count builds by patching a class or a function of
//! the module; the native registry and surface do not look either up there,
//! so the same properties are asserted here, on the crate's own counters.

use std::cell::Cell;
use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_retrieval::ToolDocument;
use protocore::runtime::tool_registry::{LexiconChoice, MAX_CACHED_INDEXES, RegistryCore};
use protocore::runtime::tool_retrieval::{Lexicon, settings_from_constants};
use protocore::runtime::tool_surface::{
    SurfaceItem, read_tool_surface_parts, tool_surface_tokens_with,
};

fn document_of(name: &str, description: &&str) -> Result<ToolDocument, ()> {
    Ok(ToolDocument {
        name: name.to_owned(),
        description: (*description).to_owned(),
        ..ToolDocument::default()
    })
}

fn registry() -> RegistryCore<&'static str> {
    let core = RegistryCore::new(LexiconChoice::Bundled);
    core.register("Alpha".into(), "alpha tool");
    core
}

#[test]
fn other_settings_reuse_the_analysis() {
    let core = registry();
    let defaults = settings_from_constants(&LoopConstants::default());
    let mut tuned = defaults;
    tuned.bm25_b = 0.75;
    core.search("alpha", 1, None, None, None, &document_of, None)
        .unwrap();
    core.search("alpha", 1, None, None, Some(&tuned), &document_of, None)
        .unwrap();
    core.search("alpha", 1, None, None, Some(&tuned), &document_of, None)
        .unwrap();
    assert_eq!(core.builds(), (1, 2));
}

#[test]
fn the_index_cache_is_bounded() {
    let core = registry();
    let defaults = settings_from_constants(&LoopConstants::default());
    let variants: Vec<_> = (0..10)
        .map(|step| {
            let mut settings = defaults;
            settings.bm25_k1 = 1.0 + f64::from(step) / 10.0;
            settings
        })
        .collect();
    for settings in &variants {
        core.search("alpha", 1, None, None, Some(settings), &document_of, None)
            .unwrap();
    }
    assert!(core.cached_indexes().len() <= MAX_CACHED_INDEXES);
    core.search(
        "alpha",
        1,
        None,
        None,
        Some(&variants[0]),
        &document_of,
        None,
    )
    .unwrap();
    assert_eq!(core.builds().1, variants.len() as u64 + 1);
}

#[test]
fn an_index_for_an_older_generation_is_not_cached() {
    let core = registry();
    core.search("alpha", 1, None, None, None, &document_of, None)
        .unwrap();
    let older = core.snapshot();
    core.register("Bravo".into(), "bravo");
    core.search("bravo", 1, None, None, None, &document_of, None)
        .unwrap();
    let newer = core.cached_catalogue().unwrap();
    let defaults = settings_from_constants(&LoopConstants::default());
    let stale = core
        .index_for(older.generation, &older.tools, &defaults, &document_of)
        .unwrap();
    assert_eq!(stale.names(), ["Alpha"]);
    assert!(Arc::ptr_eq(&core.cached_catalogue().unwrap().1, &newer.1));
}

#[test]
fn the_bundled_lexicon_is_built_once_for_every_registry() {
    let first = Lexicon::bundled();
    for _ in 0..3 {
        let core: RegistryCore<&'static str> = RegistryCore::new(LexiconChoice::Bundled);
        core.register(
            "LexiconEdit".into(),
            "Replace an exact string in an existing file.",
        );
        core.register("LexiconRead".into(), "Read a text file from the workspace.");
        let found = core
            .search("отредактируй файл", 1, None, None, None, &document_of, None)
            .unwrap();
        assert_eq!(found[0].0, "LexiconEdit");
        assert!(Arc::ptr_eq(&core.lexicon().unwrap(), &first));
    }
}

#[test]
fn the_definitions_are_costed_once_per_digest() {
    let rc = LoopConstants::default();
    let item = |name: &str| SurfaceItem {
        name: name.to_owned(),
        description: "costed once".to_owned(),
        serialised: format!("{{\"name\":\"{name}-costed-once\"}}"),
    };
    let surface = read_tool_surface_parts(vec![item("a"), item("b")]);
    let calls = Cell::new(0);
    let count = |text: &str| {
        calls.set(calls.get() + 1);
        Ok::<_, ()>(text.len() as i64)
    };
    let first = tool_surface_tokens_with(&surface, &rc, count).unwrap();
    let again = tool_surface_tokens_with(&surface, &rc, count).unwrap();
    assert_eq!(first, again);
    assert_eq!(
        calls.get(),
        2,
        "each definition costed once, the second call answered from the cache"
    );
    let mut tuned = LoopConstants::default();
    tuned.token_count_chars_per_token_latin += 1.0;
    tool_surface_tokens_with(&surface, &tuned, count).unwrap();
    assert_eq!(calls.get(), 4, "other ratios cost the definitions again");
}
