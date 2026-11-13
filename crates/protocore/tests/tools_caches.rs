// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the retrieval and surface caches build, and how often.
//!
//! The reference's tests count builds by patching a class or a function of
//! the module. The wheel's registry reads the catalogue, index and bundled
//! lexicon constructors off the module when it builds, so those tests run
//! there; the surface's token estimator is called directly, so its property is
//! asserted here. The same properties of the registry are asserted here too,
//! on the crate's own counters and on the builders a host hands in.

use std::cell::Cell;
use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_retrieval::ToolDocument;
use protocore::runtime::tool_registry::{
    Builders, LexiconChoice, MAX_CACHED_INDEXES, RegistryCore,
};
use protocore::runtime::tool_retrieval::{
    AnalyzedCatalogue, Lexicon, ToolIndex, settings_from_constants,
};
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

/// What the builders were asked for, to compare with the registry's own counters.
#[derive(Default)]
struct Counted {
    catalogues: Cell<u64>,
    indexes: Cell<u64>,
    lexicons: Cell<u64>,
}

impl Counted {
    fn search(
        &self,
        core: &RegistryCore<&'static str>,
        query: &str,
        settings: Option<&protocore::contracts::tool_retrieval::RetrievalSettings>,
    ) -> Vec<(String, &'static str)> {
        let catalogue = |documents: Vec<ToolDocument>| -> Result<Arc<AnalyzedCatalogue>, ()> {
            self.catalogues.set(self.catalogues.get() + 1);
            Ok(Arc::new(AnalyzedCatalogue::new(documents)))
        };
        let index = |catalogue: Arc<AnalyzedCatalogue>,
                     settings,
                     lexicon: Option<Arc<Lexicon>>|
         -> Result<Arc<ToolIndex>, ()> {
            self.indexes.set(self.indexes.get() + 1);
            Ok(Arc::new(ToolIndex::new(catalogue, settings, lexicon)))
        };
        let lexicon = || -> Result<Arc<Lexicon>, ()> {
            self.lexicons.set(self.lexicons.get() + 1);
            Ok(Lexicon::bundled())
        };
        core.search_with(
            query,
            1,
            None,
            None,
            settings,
            &document_of,
            None,
            &Builders {
                catalogue: Some(&catalogue),
                index: Some(&index),
                lexicon: Some(&lexicon),
            },
        )
        .unwrap()
    }

    fn built(&self) -> (u64, u64) {
        (self.catalogues.get(), self.indexes.get())
    }
}

#[test]
fn builders_are_asked_once_per_build_and_agree_with_the_registrys_counters() {
    let core = registry();
    let counted = Counted::default();
    counted.search(&core, "alpha", None);
    counted.search(&core, "alpha", None);
    assert_eq!(counted.built(), (1, 1));
    core.register("Bravo".into(), "bravo");
    counted.search(&core, "bravo", None);
    assert_eq!(counted.built(), (2, 2));
    core.unregister("Bravo");
    core.unregister("Bravo");
    counted.search(&core, "alpha", None);
    assert_eq!(counted.built(), (3, 3));
    assert_eq!(core.builds(), counted.built());
}

#[test]
fn builders_see_other_settings_reuse_the_analysis_and_the_cache_stay_bounded() {
    let core = registry();
    let counted = Counted::default();
    let defaults = settings_from_constants(&LoopConstants::default());
    let mut tuned = defaults;
    tuned.bm25_b = 0.75;
    counted.search(&core, "alpha", None);
    counted.search(&core, "alpha", Some(&tuned));
    counted.search(&core, "alpha", Some(&tuned));
    assert_eq!(counted.built(), (1, 2));

    let fresh = registry();
    let counted = Counted::default();
    let variants: Vec<_> = (0..10)
        .map(|step| {
            let mut settings = defaults;
            settings.bm25_k1 = 1.0 + f64::from(step) / 10.0;
            settings
        })
        .collect();
    for settings in &variants {
        counted.search(&fresh, "alpha", Some(settings));
    }
    assert!(fresh.cached_indexes().len() <= MAX_CACHED_INDEXES);
    counted.search(&fresh, "alpha", Some(&variants[0]));
    assert_eq!(counted.indexes.get(), variants.len() as u64 + 1);
}

#[test]
fn the_bundled_lexicon_is_asked_for_once_per_registry_and_only_when_used() {
    let counted = Counted::default();
    for round in 1..=3 {
        let core = registry();
        counted.search(&core, "alpha", None);
        counted.search(&core, "alpha", None);
        assert_eq!(counted.lexicons.get(), round);
    }
    let off: RegistryCore<&'static str> = RegistryCore::new(LexiconChoice::Off);
    off.register("Alpha".into(), "alpha tool");
    counted.search(&off, "alpha", None);
    assert_eq!(counted.lexicons.get(), 3);
}

#[test]
fn a_builder_that_fails_leaves_nothing_cached_and_the_error_comes_out() {
    let core = registry();
    let fails =
        |_: Vec<ToolDocument>| -> Result<Arc<AnalyzedCatalogue>, &'static str> { Err("catalogue") };
    let error = core
        .search_with(
            "alpha",
            1,
            None,
            None,
            None,
            &|_: &str, _: &&str| Ok(ToolDocument::default()),
            None,
            &Builders {
                catalogue: Some(&fails),
                index: None,
                lexicon: None,
            },
        )
        .unwrap_err();
    assert_eq!(error, "catalogue");
    assert_eq!(core.builds(), (0, 0));
    assert!(core.cached_catalogue().is_none());
    assert!(core.cached_indexes().is_empty());
    let found = core
        .search("alpha", 1, None, None, None, &document_of, None)
        .unwrap();
    assert_eq!(found[0].0, "Alpha");
}
