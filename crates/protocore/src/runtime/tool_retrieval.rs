// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_retrieval.py @ 0e80b0c.
//!
//! Lexical tool retrieval: BM25F over five fields of a tool (name,
//! `search_hint`, first sentence of the description, the rest of it,
//! parameter names and descriptions), with Russian-to-English expansion
//! through a [`Lexicon`], and a loose substring/prefix fallback for a query
//! that scores nothing.
//!
//! What is expensive and does not depend on the settings — analysing every
//! tool — is an [`AnalyzedCatalogue`], built once per catalogue version; a
//! [`ToolIndex`] folds the settings into one number per posting, so a query
//! does one multiply-add per matching document and term. The analysis of a
//! document is cached for the process ([`analyze_document`]), and the
//! bundled lexicon is built once ([`Lexicon::bundled`]).
//!
//! Every float is computed in the reference's order (the query's terms in
//! the order they first appear, then their expansions), so the scores are
//! the reference's to the bit and ties break the same way.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_retrieval::{RetrievalSettings, ToolDocument};
use crate::contracts::types::ToolDefinition;
use crate::exec::lock::{Level, LevelLock};
use crate::runtime::stemmers::stem;
use crate::runtime::text_analysis::{content_words, fold, is_stopword, pystr};

/// Package data: English word -> the Russian words and phrases for it.
pub const BUNDLED_LEXICON_RESOURCE: &str = "tool_retrieval_lexicon.json";

/// The bundled lexicon's text, the pin's file byte for byte.
pub const BUNDLED_LEXICON_JSON: &str = include_str!("tool_retrieval_lexicon.json");

/// Bound of the process-wide cache of analysed documents.
pub const ANALYZED_DOCUMENT_CACHE_SIZE: usize = 8192;
/// Bound of the process-wide stem cache (`_STEM_CACHE_SIZE`).
pub const STEM_CACHE_SIZE: usize = 65536;
/// Past this many distinct query terms only the rarest are kept.
pub const MAX_QUERY_TERMS: usize = 25;
/// Russian words this short are not mapped to English.
pub const MIN_LEXICON_WORD_LENGTH: usize = 3;
/// What is left after a verb prefix must be at least this long.
pub const MIN_UNPREFIXED_STEM_LENGTH: usize = 4;
/// The fallback ignores tokens shorter than this on both sides.
pub const FALLBACK_MIN_TOKEN_LENGTH: usize = 3;
/// The fallback's shortest shared prefix.
pub const FALLBACK_MIN_PREFIX_LENGTH: usize = 4;
/// name, search_hint, first sentence of the description, the rest of it, parameters.
pub const FIELD_COUNT: usize = 5;

/// Perfective prefixes of Russian verbs, longest first, then by spelling (`_VERB_PREFIXES`).
pub const VERB_PREFIXES: &[&str] = &[
    "пере", "пред", "обо", "над", "под", "при", "про", "раз", "рас", "вз", "вс", "вы", "до", "за",
    "из", "ис", "на", "об", "от", "по", "со", "с", "у",
];

/// Imperatives of a Russian infinitive, by its ending (`_IMPERATIVE_RULES`).
pub const IMPERATIVE_RULES: &[(&str, &[&str])] = &[
    ("овать", &["уй"]),
    ("евать", &["юй", "уй"]),
    ("скать", &["щи", "скай"]),
    ("зать", &["жи", "зай"]),
    ("сать", &["ши", "сай"]),
    ("ать", &["ай"]),
    ("ять", &["яй"]),
    ("нуть", &["ни", "нь"]),
    ("ить", &["и", "ь"]),
    ("еть", &["и", "ь"]),
    ("ыть", &["ой"]),
    ("йти", &["йди"]),
];

/// Abbreviations whose full stop never ends a sentence (`_NEVER_FINAL`).
pub const NEVER_FINAL: &[&str] = &[
    "e.g.",
    "i.e.",
    "vs.",
    "cf.",
    "approx.",
    "incl.",
    "т.е.",
    "напр.",
    "т.к.",
    "т.н.",
    "см.",
    "ср.",
];
/// Abbreviations that end a sentence only before a capital (`_FINAL_BEFORE_CAPITAL`).
pub const FINAL_BEFORE_CAPITAL: &[&str] = &["etc.", "т.д.", "т.п.", "др."];

/// The reference's patterns, as it spells them.
pub mod patterns {
    /// `_SENTENCE_END`.
    pub const SENTENCE_END: &str = r"(?<=[.!?])\s+";
    /// `_LAST_WORD`.
    pub const LAST_WORD: &str = r"(?:\w+\.)+$";
    /// `_WORD`.
    pub const WORD: &str = r"\w+";
}

/// The settings a run's constants ask for (`RetrievalSettings.from_constants`).
pub fn settings_from_constants(rc: &LoopConstants) -> RetrievalSettings {
    RetrievalSettings {
        name_weight: rc.tool_retrieval_name_weight,
        search_hint_weight: rc.tool_retrieval_search_hint_weight,
        summary_weight: rc.tool_retrieval_summary_weight,
        description_weight: rc.tool_retrieval_description_weight,
        parameters_weight: rc.tool_retrieval_parameters_weight,
        bm25_k1: rc.tool_retrieval_bm25_k1,
        bm25_b: rc.tool_retrieval_bm25_b,
        lexicon_weight: rc.tool_retrieval_lexicon_weight,
        fusion_rank_constant: rc.tool_retrieval_fusion_rank_constant,
    }
}

/// A [`RetrievalSettings`] as a hash key: equal settings, equal key (the
/// reference keys a dict on the frozen dataclass; `0.0 == -0.0` there too).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SettingsKey([u64; 9]);

impl SettingsKey {
    /// The key of `settings`.
    pub fn of(settings: &RetrievalSettings) -> Self {
        let bits = |value: f64| if value == 0.0 { 0 } else { value.to_bits() };
        Self([
            bits(settings.name_weight),
            bits(settings.search_hint_weight),
            bits(settings.summary_weight),
            bits(settings.description_weight),
            bits(settings.parameters_weight),
            bits(settings.bm25_k1),
            bits(settings.bm25_b),
            bits(settings.lexicon_weight),
            settings.fusion_rank_constant as u64,
        ])
    }
}

// ---------------------------------------------------------------------------
// Summaries, tool lines, parameter text
// ---------------------------------------------------------------------------

/// The start of `_LAST_WORD`'s match in `head`, if any: the leftmost start
/// of a run `(?:\w+\.)+` that reaches the end.
fn last_word_start(head: &[char]) -> Option<usize> {
    if head.last() != Some(&'.') {
        return None;
    }
    let mut start = head.len();
    while start > 0 && (pystr::is_word(head[start - 1]) || head[start - 1] == '.') {
        start -= 1;
    }
    // A run may not hold "..": the match starts after the last one.
    let mut from = start;
    for index in start + 1..head.len() {
        if head[index] == '.' && head[index - 1] == '.' {
            from = index + 1;
        }
    }
    while from < head.len() && head[from] == '.' {
        from += 1;
    }
    (from < head.len()).then_some(from)
}

/// The first sentence of `description`, and everything after it (`split_summary`).
///
/// A full stop inside brackets, or one that closes an abbreviation such as
/// "e.g.", does not end the sentence.
pub fn split_summary(description: &str) -> (String, String) {
    let text: Vec<char> = pystr::strip(description).chars().collect();
    let mut bracketed: Option<(usize, usize)> = None;
    let (mut opened_round, mut closed_round, mut opened_square, mut closed_square) = (0, 0, 0, 0);
    let mut counted = 0;
    let mut index = 0;
    while index < text.len() {
        if !(index > 0
            && matches!(text[index - 1], '.' | '!' | '?')
            && pystr::is_space(text[index]))
        {
            index += 1;
            continue;
        }
        let start = index;
        let mut end = index;
        while end < text.len() && pystr::is_space(text[end]) {
            end += 1;
        }
        index = end;
        let head = &text[..start];
        let word = last_word_start(head)
            .map(|from| pystr::casefold(&head[from..].iter().collect::<String>()))
            .unwrap_or_default();
        if NEVER_FINAL.contains(&word.as_str()) {
            continue;
        }
        if FINAL_BEFORE_CAPITAL.contains(&word.as_str())
            && !text.get(end).is_some_and(|&next| pystr::is_upper(next))
        {
            continue;
        }
        for &c in &text[counted..start] {
            match c {
                '(' => opened_round += 1,
                ')' => closed_round += 1,
                '[' => opened_square += 1,
                ']' => closed_square += 1,
                _ => {}
            }
        }
        counted = start;
        if opened_round > closed_round || opened_square > closed_square {
            bracketed = bracketed.or(Some((start, end)));
            continue;
        }
        return (head.iter().collect(), text[end..].iter().collect());
    }
    if let Some((start, end)) = bracketed {
        return (text[..start].iter().collect(), text[end..].iter().collect());
    }
    (text.into_iter().collect(), String::new())
}

/// `Name(param1, param2*) — first sentence`: a tool in one line (`tool_line`).
pub fn tool_line(definition: &ToolDefinition) -> String {
    let required: HashSet<&str> = definition
        .parameters
        .required
        .iter()
        .map(String::as_str)
        .collect();
    let params: Vec<String> = definition
        .parameters
        .properties
        .keys()
        .map(|name| {
            if required.contains(name.as_str()) {
                format!("{name}*")
            } else {
                name.clone()
            }
        })
        .collect();
    let signature = format!("{}({})", definition.name, params.join(", "));
    let (summary, _) = split_summary(&definition.description);
    if summary.is_empty() {
        signature
    } else {
        format!("{signature} — {summary}")
    }
}

/// Parameter names and their descriptions from a JSON-Schema `properties`
/// map (`parameter_text`).
pub fn parameter_text(properties: &Map<String, Value>) -> String {
    let mut words: Vec<&str> = Vec::with_capacity(properties.len() * 2);
    for (name, spec) in properties {
        words.push(name);
        if let Some(Value::String(description)) = spec.get("description")
            && !description.is_empty()
        {
            words.push(description);
        }
    }
    words.join(" ")
}

// ---------------------------------------------------------------------------
// Lexicon
// ---------------------------------------------------------------------------

/// Russian stem -> the English stems a Russian query word expands to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lexicon {
    expansions: HashMap<String, Vec<String>>,
}

impl Lexicon {
    /// `Lexicon(expansions)`: each target list deduplicated and sorted, empty
    /// ones left out.
    pub fn new<I, S, T>(expansions: I) -> Self
    where
        I: IntoIterator<Item = (S, T)>,
        S: Into<String>,
        T: IntoIterator<Item = String>,
    {
        let mut built: HashMap<String, Vec<String>> = HashMap::new();
        for (source, targets) in expansions {
            let mut targets: Vec<String> = targets.into_iter().collect();
            targets.sort_unstable();
            targets.dedup();
            // A later duplicate key replaces an earlier one, as a dict does.
            let source = source.into();
            if targets.is_empty() {
                built.remove(&source);
            } else {
                built.insert(source, targets);
            }
        }
        Self { expansions: built }
    }

    /// Build from `{english word: [russian word or phrase, ...]}`
    /// (`Lexicon.from_translations`). Each Russian infinitive is also
    /// registered under the stems of its imperatives.
    pub fn from_translations<'a, I, P>(translations: I) -> Self
    where
        I: IntoIterator<Item = (&'a str, P)>,
        P: IntoIterator<Item = &'a str>,
    {
        let mut expansions: HashMap<String, HashSet<String>> = HashMap::new();
        for (english, russian_phrases) in translations {
            let english_stems: HashSet<String> = content_words(english)
                .iter()
                .map(|word| stem(word))
                .collect();
            for phrase in russian_phrases {
                for word in content_words(phrase) {
                    if word.chars().count() < MIN_LEXICON_WORD_LENGTH {
                        continue;
                    }
                    let mut sources: HashSet<String> = HashSet::new();
                    sources.insert(stem(&word));
                    for form in imperatives(&word) {
                        if form.chars().count() >= MIN_LEXICON_WORD_LENGTH {
                            sources.insert(stem(&form));
                        }
                    }
                    for source in sources {
                        let entry = expansions.entry(source.clone()).or_default();
                        entry.extend(
                            english_stems
                                .iter()
                                .filter(|target| **target != source)
                                .cloned(),
                        );
                    }
                }
            }
        }
        Self::new(expansions)
    }

    /// Parse the JSON object of translations a lexicon file holds.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let Value::Object(object) = value else {
            return Err(format!(
                "{BUNDLED_LEXICON_RESOURCE} must hold a JSON object"
            ));
        };
        let mut pairs: Vec<(&str, Vec<&str>)> = Vec::with_capacity(object.len());
        for (english, phrases) in &object {
            let Value::Array(phrases) = phrases else {
                return Err(format!("the translations of {english:?} are not a list"));
            };
            let phrases = phrases
                .iter()
                .map(|phrase| {
                    phrase
                        .as_str()
                        .ok_or_else(|| format!("a translation of {english:?} is not a string"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            pairs.push((english, phrases));
        }
        Ok(Self::from_translations(pairs))
    }

    /// The lexicon shipped with the package, built once per process.
    pub fn bundled() -> Arc<Lexicon> {
        static BUNDLED: OnceLock<Arc<Lexicon>> = OnceLock::new();
        BUNDLED
            .get_or_init(|| {
                Arc::new(
                    Lexicon::from_json(BUNDLED_LEXICON_JSON).expect("the bundled lexicon is valid"),
                )
            })
            .clone()
    }

    /// English stems `term` expands to; empty when it has none (`expand`).
    /// A verb stem the lexicon does not list is looked up once more without
    /// its aspect prefix.
    pub fn expand(&self, term: &str) -> &[String] {
        if let Some(expansion) = self.expansions.get(term) {
            return expansion;
        }
        let length = term.chars().count();
        for prefix in VERB_PREFIXES {
            if let Some(rest) = term.strip_prefix(prefix)
                && length - prefix.chars().count() >= MIN_UNPREFIXED_STEM_LENGTH
                && let Some(expansion) = self.expansions.get(rest)
            {
                return expansion;
            }
        }
        &[]
    }

    /// `len(lexicon)`.
    pub fn len(&self) -> usize {
        self.expansions.len()
    }

    /// Whether it has no entry.
    pub fn is_empty(&self) -> bool {
        self.expansions.is_empty()
    }

    /// The expansions themselves (`_expansions`).
    pub fn expansions(&self) -> &HashMap<String, Vec<String>> {
        &self.expansions
    }
}

/// Imperative forms of `word` if it looks like a Russian infinitive (`_imperatives`).
pub fn imperatives(word: &str) -> Vec<String> {
    for (ending, replacements) in IMPERATIVE_RULES {
        if let Some(base) = word.strip_suffix(ending) {
            if base.is_empty() {
                return Vec::new();
            }
            return replacements
                .iter()
                .map(|replacement| format!("{base}{replacement}"))
                .collect();
        }
    }
    Vec::new()
}

// ---------------------------------------------------------------------------
// Analysis
// ---------------------------------------------------------------------------

/// One term's occurrences in name, hint, summary, rest of description, parameters.
pub type Frequencies = [u32; FIELD_COUNT];

/// What analysis makes of one tool, independent of any catalogue (`_AnalyzedDocument`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AnalyzedDocument {
    /// Terms in each field.
    pub lengths: [u32; FIELD_COUNT],
    /// Each distinct term with its occurrences per field, sorted by term.
    pub terms: Vec<(String, Frequencies)>,
}

/// Stem -> occurrences in `text`, added into `field` of `counts` (`_analyze_field`).
fn analyze_field_into(text: &str, field: usize, counts: &mut HashMap<String, Frequencies>) -> u32 {
    let mut total = 0;
    for term in cached_stems(&content_words(text)) {
        counts.entry(term).or_default()[field] += 1;
        total += 1;
    }
    total
}

/// Stem -> occurrences in `text` (`_analyze_field`), in the order first seen.
pub fn analyze_field(text: &str) -> IndexMap<String, u32> {
    let mut counts: IndexMap<String, u32> = IndexMap::new();
    for term in cached_stems(&content_words(text)) {
        *counts.entry(term).or_default() += 1;
    }
    counts
}

// ---------------------------------------------------------------------------
// The stem cache (`_stem = functools.lru_cache(maxsize=_STEM_CACHE_SIZE)(stem)`)
// ---------------------------------------------------------------------------

const NO_SLOT: usize = usize::MAX;

/// One entry of the stem cache, linked into its recency list.
struct StemEntry {
    word: Arc<str>,
    stem: Arc<str>,
    newer: usize,
    older: usize,
}

/// A least-recently-used map of word to stem, bounded at
/// [`STEM_CACHE_SIZE`], counting hits and misses as `functools.lru_cache`
/// does: a lookup that finds the word is a hit and makes it the newest, one
/// that does not is a miss, and the stem is then stored as the newest, the
/// oldest leaving when the cache is full.
struct StemCache {
    slots: Vec<StemEntry>,
    index: HashMap<Arc<str>, usize>,
    newest: usize,
    oldest: usize,
    hits: u64,
    misses: u64,
}

impl Default for StemCache {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            index: HashMap::new(),
            newest: NO_SLOT,
            oldest: NO_SLOT,
            hits: 0,
            misses: 0,
        }
    }
}

impl StemCache {
    fn unlink(&mut self, slot: usize) {
        let (newer, older) = (self.slots[slot].newer, self.slots[slot].older);
        match newer {
            NO_SLOT => self.newest = older,
            _ => self.slots[newer].older = older,
        }
        match older {
            NO_SLOT => self.oldest = newer,
            _ => self.slots[older].newer = newer,
        }
    }

    fn push_newest(&mut self, slot: usize) {
        self.slots[slot].newer = NO_SLOT;
        self.slots[slot].older = self.newest;
        if self.newest != NO_SLOT {
            self.slots[self.newest].newer = slot;
        }
        self.newest = slot;
        if self.oldest == NO_SLOT {
            self.oldest = slot;
        }
    }

    /// The stem of `word`, from the cache or computed and stored.
    fn get(&mut self, word: &str) -> Arc<str> {
        if let Some(&slot) = self.index.get(word) {
            self.hits += 1;
            if slot != self.newest {
                self.unlink(slot);
                self.push_newest(slot);
            }
            return self.slots[slot].stem.clone();
        }
        self.misses += 1;
        let stemmed: Arc<str> = Arc::from(stem(word));
        let word: Arc<str> = Arc::from(word);
        let slot = if self.slots.len() < STEM_CACHE_SIZE {
            self.slots.push(StemEntry {
                word: word.clone(),
                stem: stemmed.clone(),
                newer: NO_SLOT,
                older: NO_SLOT,
            });
            self.slots.len() - 1
        } else {
            // Full: the oldest entry's slot takes the new word.
            let slot = self.oldest;
            self.unlink(slot);
            let gone = std::mem::replace(&mut self.slots[slot].word, word.clone());
            self.index.remove(&gone);
            self.slots[slot].stem = stemmed.clone();
            slot
        };
        self.index.insert(word, slot);
        self.push_newest(slot);
        stemmed
    }
}

fn stem_cache() -> &'static LevelLock<StemCache> {
    static CACHE: OnceLock<LevelLock<StemCache>> = OnceLock::new();
    CACHE.get_or_init(|| LevelLock::with_default(Level::Cell))
}

/// The stem of `word`, through the process-wide stem cache (`_stem(word)`).
pub fn cached_stem(word: &str) -> String {
    stem_cache().with(|cache| cache.get(word)).to_string()
}

/// The stems of `words` in order, through the stem cache, under one taking
/// of its lock: each word is looked up, and stemmed on a miss, in turn, so
/// the counts and the recency order are what one `_stem` call per word gives.
/// Stemming is native work on the words alone, held under the cache's
/// cell-level lock for the few microseconds it takes.
pub fn cached_stems(words: &[String]) -> Vec<String> {
    if words.is_empty() {
        return Vec::new();
    }
    stem_cache().with(|cache| {
        words
            .iter()
            .map(|word| cache.get(word).to_string())
            .collect()
    })
}

/// `_stem.cache_info()`.
pub fn stem_cache_info() -> CacheInfo {
    stem_cache().with(|cache| CacheInfo {
        hits: cache.hits,
        misses: cache.misses,
        maxsize: STEM_CACHE_SIZE,
        currsize: cache.index.len(),
    })
}

/// `_stem.cache_clear()`.
pub fn stem_cache_clear() {
    // The old entries are dropped outside the lock.
    let dropped = stem_cache().with(std::mem::take);
    drop(dropped);
}

fn analyze_uncached(document: &ToolDocument) -> AnalyzedDocument {
    let (summary, rest) = split_summary(&document.description);
    let mut counts: HashMap<String, Frequencies> = HashMap::new();
    let mut lengths = [0u32; FIELD_COUNT];
    for (field, text) in [
        document.name.as_str(),
        document.search_hint.as_str(),
        summary.as_str(),
        rest.as_str(),
        document.parameters.as_str(),
    ]
    .into_iter()
    .enumerate()
    {
        lengths[field] = analyze_field_into(text, field, &mut counts);
    }
    let mut terms: Vec<(String, Frequencies)> = counts.into_iter().collect();
    terms.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    AnalyzedDocument { lengths, terms }
}

/// The hits and misses of the analysed-document cache (`cache_info()`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheInfo {
    /// Lookups the cache answered.
    pub hits: u64,
    /// Lookups it did not.
    pub misses: u64,
    /// The most documents it keeps.
    pub maxsize: usize,
    /// How many it keeps now.
    pub currsize: usize,
}

#[derive(Default)]
struct DocumentCache {
    entries: HashMap<ToolDocument, (Arc<AnalyzedDocument>, u64)>,
    tick: u64,
    hits: u64,
    misses: u64,
}

fn document_cache() -> &'static LevelLock<DocumentCache> {
    static CACHE: OnceLock<LevelLock<DocumentCache>> = OnceLock::new();
    CACHE.get_or_init(|| LevelLock::with_default(Level::Cell))
}

/// The analysed fields of `document`, cached for the process (`_analyze_document`).
///
/// Past [`ANALYZED_DOCUMENT_CACHE_SIZE`] the least recently used entry goes.
/// The analysis itself runs outside the cache's lock.
pub fn analyze_document(document: &ToolDocument) -> Arc<AnalyzedDocument> {
    let found = document_cache().with(|cache| {
        cache.tick += 1;
        let tick = cache.tick;
        match cache.entries.get_mut(document) {
            Some(entry) => {
                entry.1 = tick;
                cache.hits += 1;
                Some(entry.0.clone())
            }
            None => {
                cache.misses += 1;
                None
            }
        }
    });
    if let Some(found) = found {
        return found;
    }
    let analysed = Arc::new(analyze_uncached(document));
    document_cache().with(|cache| {
        cache.tick += 1;
        let tick = cache.tick;
        cache
            .entries
            .insert(document.clone(), (analysed.clone(), tick));
        if cache.entries.len() > ANALYZED_DOCUMENT_CACHE_SIZE
            && let Some(oldest) = cache
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone())
        {
            cache.entries.remove(&oldest);
        }
    });
    analysed
}

/// `_analyze_document.cache_info()`.
pub fn analyze_document_cache_info() -> CacheInfo {
    document_cache().with(|cache| CacheInfo {
        hits: cache.hits,
        misses: cache.misses,
        maxsize: ANALYZED_DOCUMENT_CACHE_SIZE,
        currsize: cache.entries.len(),
    })
}

/// `_analyze_document.cache_clear()`.
pub fn analyze_document_cache_clear() {
    document_cache().with(|cache| *cache = DocumentCache::default());
}

/// The analysed text of a catalogue: what is expensive and settings-independent.
///
/// Documents are held in name order, so a document's position doubles as the
/// name-ascending tie-break.
#[derive(Debug)]
pub struct AnalyzedCatalogue {
    documents: Vec<ToolDocument>,
    names: Vec<String>,
    field_lengths: Vec<[u32; FIELD_COUNT]>,
    average_lengths: [f64; FIELD_COUNT],
    /// Term -> (document position, occurrences per field), in position order.
    postings: HashMap<String, Vec<(u32, Frequencies)>>,
    fallback: OnceLock<FallbackMatcher>,
}

impl AnalyzedCatalogue {
    /// The analysed catalogue of `documents`.
    pub fn new(documents: impl IntoIterator<Item = ToolDocument>) -> Self {
        let mut documents: Vec<ToolDocument> = documents.into_iter().collect();
        // sorted() is stable: equal names keep their order.
        documents.sort_by(|left, right| left.name.cmp(&right.name));
        let names = documents
            .iter()
            .map(|document| document.name.clone())
            .collect();
        let analysed: Vec<Arc<AnalyzedDocument>> = documents.iter().map(analyze_document).collect();
        let field_lengths: Vec<[u32; FIELD_COUNT]> =
            analysed.iter().map(|document| document.lengths).collect();
        let document_count = documents.len().max(1) as f64;
        let mut average_lengths = [0.0; FIELD_COUNT];
        for (index, average) in average_lengths.iter_mut().enumerate() {
            let sum: u64 = field_lengths
                .iter()
                .map(|lengths| u64::from(lengths[index]))
                .sum();
            *average = (sum as f64 / document_count).max(1e-9);
        }
        let mut postings: HashMap<String, Vec<(u32, Frequencies)>> = HashMap::new();
        for (position, document) in analysed.iter().enumerate() {
            for (term, frequencies) in &document.terms {
                postings
                    .entry(term.clone())
                    .or_default()
                    .push((position as u32, *frequencies));
            }
        }
        Self {
            documents,
            names,
            field_lengths,
            average_lengths,
            postings,
            fallback: OnceLock::new(),
        }
    }

    /// The documents, in name order.
    pub fn documents(&self) -> &[ToolDocument] {
        &self.documents
    }

    /// Their names, in the same order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The length of each field of each document, in terms.
    pub fn field_lengths(&self) -> &[[u32; FIELD_COUNT]] {
        &self.field_lengths
    }

    /// The average length of each field.
    pub fn average_lengths(&self) -> &[f64; FIELD_COUNT] {
        &self.average_lengths
    }

    /// Each term's postings: the documents it occurs in and how often in each field.
    pub fn postings(&self) -> &HashMap<String, Vec<(u32, Frequencies)>> {
        &self.postings
    }

    /// Stems of `query`'s content words, repeats kept, in query order (`query_terms`).
    pub fn query_terms(&self, query: &str) -> Vec<String> {
        cached_stems(&content_words(query))
    }

    /// The fallback matcher, if one was built (`_fallback`).
    pub fn fallback_matcher(&self) -> Option<&FallbackMatcher> {
        self.fallback.get()
    }

    /// [`normalized_fallback_match`] over this catalogue, its vocabulary
    /// gathered on first use and kept.
    pub fn fallback(
        &self,
        query: &str,
        limit: i64,
        allowed: Option<&HashSet<String>>,
    ) -> Vec<String> {
        self.fallback
            .get_or_init(|| FallbackMatcher::new(&self.documents))
            .match_query(query, limit, allowed)
    }
}

/// A catalogue scored under one [`RetrievalSettings`], ready to query (`ToolIndex`).
#[derive(Debug)]
pub struct ToolIndex {
    catalogue: Arc<AnalyzedCatalogue>,
    settings: RetrievalSettings,
    lexicon: Option<Arc<Lexicon>>,
    idf: HashMap<String, f64>,
    contributions: HashMap<String, Vec<(u32, f64)>>,
}

impl ToolIndex {
    /// The index of `catalogue` under `settings`, with the lexicon when given.
    pub fn new(
        catalogue: Arc<AnalyzedCatalogue>,
        settings: RetrievalSettings,
        lexicon: Option<Arc<Lexicon>>,
    ) -> Self {
        let lexicon = if settings.lexicon_weight > 0.0 {
            lexicon
        } else {
            None
        };
        let weights = [
            settings.name_weight,
            settings.search_hint_weight,
            settings.summary_weight,
            settings.description_weight,
            settings.parameters_weight,
        ];
        let (k1, b) = (settings.bm25_k1, settings.bm25_b);
        let count = catalogue.documents.len() as f64;
        let averages = catalogue.average_lengths;
        let scales: Vec<[f64; FIELD_COUNT]> = catalogue
            .field_lengths
            .iter()
            .map(|lengths| {
                let mut scale = [0.0; FIELD_COUNT];
                for index in 0..FIELD_COUNT {
                    if weights[index] != 0.0 {
                        scale[index] = weights[index]
                            / (1.0 - b + b * f64::from(lengths[index]) / averages[index]);
                    }
                }
                scale
            })
            .collect();
        let mut idf_of: HashMap<String, f64> = HashMap::with_capacity(catalogue.postings.len());
        let mut contributions: HashMap<String, Vec<(u32, f64)>> =
            HashMap::with_capacity(catalogue.postings.len());
        for (term, postings) in &catalogue.postings {
            let n = postings.len() as f64;
            let idf = (1.0 + (count - n + 0.5) / (n + 0.5)).ln();
            idf_of.insert(term.clone(), idf);
            let mut scored: Vec<(u32, f64)> = Vec::with_capacity(postings.len());
            for &(position, [name, hint, summary, rest, parameters]) in postings {
                let scale = &scales[position as usize];
                let frequency = f64::from(name) * scale[0]
                    + f64::from(hint) * scale[1]
                    + f64::from(summary) * scale[2]
                    + f64::from(rest) * scale[3]
                    + f64::from(parameters) * scale[4];
                if frequency != 0.0 {
                    scored.push((position, idf * frequency / (k1 + frequency)));
                }
            }
            if !scored.is_empty() {
                contributions.insert(term.clone(), scored);
            }
        }
        Self {
            catalogue,
            settings,
            lexicon,
            idf: idf_of,
            contributions,
        }
    }

    /// The catalogue it scores.
    pub fn catalogue(&self) -> &Arc<AnalyzedCatalogue> {
        &self.catalogue
    }

    /// The settings it scores under.
    pub fn settings(&self) -> &RetrievalSettings {
        &self.settings
    }

    /// The lexicon of query expansion, when one is used.
    pub fn lexicon(&self) -> Option<&Arc<Lexicon>> {
        self.lexicon.as_ref()
    }

    /// Each term's inverse document frequency.
    pub fn idf(&self) -> &HashMap<String, f64> {
        &self.idf
    }

    /// Each term's weighted contribution to each document's score.
    pub fn contributions(&self) -> &HashMap<String, Vec<(u32, f64)>> {
        &self.contributions
    }

    /// The documents' names, in name order.
    pub fn names(&self) -> &[String] {
        &self.catalogue.names
    }

    /// The documents, in name order.
    pub fn documents(&self) -> &[ToolDocument] {
        &self.catalogue.documents
    }

    /// The query as term -> weight, expansion included (`weighted_query`).
    pub fn weighted_query(&self, query: &str) -> IndexMap<String, f64> {
        let mut terms = self.catalogue.query_terms(query);
        let distinct: HashSet<&String> = terms.iter().collect();
        if distinct.len() > MAX_QUERY_TERMS {
            let mut ranked: Vec<(&String, f64)> = distinct
                .into_iter()
                .map(|term| (term, self.effective_idf(term)))
                .filter(|(_, worth)| *worth > 0.0)
                .collect();
            ranked.sort_by(|left, right| {
                right
                    .1
                    .partial_cmp(&left.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| left.0.cmp(right.0))
            });
            let keep: HashSet<String> = ranked
                .into_iter()
                .take(MAX_QUERY_TERMS)
                .map(|(term, _)| term.clone())
                .collect();
            terms.retain(|term| keep.contains(term));
        }
        let mut weights: IndexMap<String, f64> = IndexMap::with_capacity(terms.len() * 2);
        for term in &terms {
            *weights.entry(term.clone()).or_insert(0.0) += 1.0;
        }
        if let Some(lexicon) = &self.lexicon {
            let expansion_weight = self.settings.lexicon_weight;
            for term in &terms {
                for target in lexicon.expand(term) {
                    *weights.entry(target.clone()).or_insert(0.0) += expansion_weight;
                }
            }
        }
        weights
    }

    /// The largest idf `term` brings into a score, directly or through the
    /// lexicon (`_effective_idf`).
    pub fn effective_idf(&self, term: &str) -> f64 {
        let mut worth = self.idf.get(term).copied().unwrap_or(0.0);
        if let Some(lexicon) = &self.lexicon {
            let weight = self.settings.lexicon_weight;
            for target in lexicon.expand(term) {
                let candidate = weight * self.idf.get(target).copied().unwrap_or(0.0);
                // max() keeps the first of two equal values; a NaN never wins.
                if candidate > worth {
                    worth = candidate;
                }
            }
        }
        worth
    }

    /// Document position -> BM25F score, for documents that score at all,
    /// in the order they first scored (`scores`).
    pub fn scores(&self, query: &str) -> IndexMap<u32, f64> {
        let mut totals: IndexMap<u32, f64> = IndexMap::new();
        for (term, weight) in self.weighted_query(query) {
            if let Some(postings) = self.contributions.get(&term) {
                for &(document, contribution) in postings {
                    *totals.entry(document).or_insert(0.0) += weight * contribution;
                }
            }
        }
        totals
    }

    /// The scores as a dense vector (`None` for a document that does not
    /// score), the form [`ToolIndex::rank`] reads.
    fn dense_scores(&self, query: &str) -> Vec<Option<f64>> {
        let mut totals: Vec<Option<f64>> = vec![None; self.catalogue.documents.len()];
        for (term, weight) in self.weighted_query(query) {
            if let Some(postings) = self.contributions.get(&term) {
                for &(document, contribution) in postings {
                    let slot = &mut totals[document as usize];
                    *slot = Some(slot.unwrap_or(0.0) + weight * contribution);
                }
            }
        }
        totals
    }

    /// Names of the best `limit` scoring tools, best first; ties by name (`rank`).
    /// `allowed` restricts the result; idf still comes from the whole catalogue.
    pub fn rank(&self, query: &str, limit: i64, allowed: Option<&HashSet<String>>) -> Vec<String> {
        if limit <= 0 {
            return Vec::new();
        }
        let totals = self.dense_scores(query);
        let names = &self.catalogue.names;
        let mut order: Vec<(u32, f64)> = totals
            .iter()
            .enumerate()
            .filter_map(|(position, total)| total.map(|total| (position as u32, total)))
            .filter(|(position, _)| {
                allowed.is_none_or(|allowed| allowed.contains(&names[*position as usize]))
            })
            .collect();
        order.sort_by(|left, right| {
            right
                .1
                .partial_cmp(&left.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.0.cmp(&right.0))
        });
        order
            .into_iter()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .map(|(position, _)| names[position as usize].clone())
            .collect()
    }

    /// [`normalized_fallback_match`] over this index's documents (`fallback`).
    pub fn fallback(
        &self,
        query: &str,
        limit: i64,
        allowed: Option<&HashSet<String>>,
    ) -> Vec<String> {
        self.catalogue.fallback(query, limit, allowed)
    }
}

// ---------------------------------------------------------------------------
// Fallback
// ---------------------------------------------------------------------------

/// Loose token overlap, for queries the main ranking scores nothing for
/// (`_FallbackMatcher`).
#[derive(Debug)]
pub struct FallbackMatcher {
    names: Vec<String>,
    /// Each word of the vocabulary with its length in characters and the
    /// documents it occurs in.
    words: Vec<(String, usize, Vec<u32>)>,
}

impl FallbackMatcher {
    /// A matcher over `documents`.
    pub fn new(documents: &[ToolDocument]) -> Self {
        let names = documents
            .iter()
            .map(|document| document.name.clone())
            .collect();
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut words: Vec<(String, usize, Vec<u32>)> = Vec::new();
        for (position, document) in documents.iter().enumerate() {
            let text = fold(&format!(
                "{} {} {}",
                document.name, document.description, document.search_hint
            ));
            for word in pystr::words(&text) {
                let length = word.chars().count();
                if length >= FALLBACK_MIN_TOKEN_LENGTH && !is_stopword(word) {
                    let slot = *index.entry(word.to_owned()).or_insert_with(|| {
                        words.push((word.to_owned(), length, Vec::new()));
                        words.len() - 1
                    });
                    let positions = &mut words[slot].2;
                    if positions.last() != Some(&(position as u32)) {
                        positions.push(position as u32);
                    }
                }
            }
        }
        Self { names, words }
    }

    /// The vocabulary: word -> the documents it occurs in (`_word_documents`).
    pub fn word_documents(&self) -> impl Iterator<Item = (&str, &[u32])> {
        self.words
            .iter()
            .map(|(word, _, positions)| (word.as_str(), positions.as_slice()))
    }

    /// The documents' names.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// `match(query, limit, allowed)`.
    pub fn match_query(
        &self,
        query: &str,
        limit: i64,
        allowed: Option<&HashSet<String>>,
    ) -> Vec<String> {
        if limit <= 0 {
            return Vec::new();
        }
        let folded = fold(query);
        let mut counts: IndexMap<&str, usize> = IndexMap::new();
        for token in pystr::words(&folded) {
            if token.chars().count() >= FALLBACK_MIN_TOKEN_LENGTH && !is_stopword(token) {
                *counts.entry(token).or_insert(0) += 1;
            }
        }
        if counts.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<usize> = vec![0; self.names.len()];
        let mut matched: Vec<bool> = vec![false; self.names.len()];
        for (token, repeats) in counts {
            matched.fill(false);
            let token_length = token.chars().count();
            let prefix_end = token
                .char_indices()
                .nth(FALLBACK_MIN_PREFIX_LENGTH)
                .map_or(token.len(), |(at, _)| at);
            let prefix = &token[..prefix_end];
            for (word, word_length, positions) in &self.words {
                if token.contains(word.as_str())
                    || word.contains(token)
                    || (word.starts_with(prefix)
                        && shares_long_prefix(token, token_length, word, *word_length))
                {
                    for &position in positions {
                        matched[position as usize] = true;
                    }
                }
            }
            for (position, &hit) in matched.iter().enumerate() {
                if hit {
                    hits[position] += repeats;
                }
            }
        }
        let names = &self.names;
        let mut order: Vec<usize> = (0..names.len())
            .filter(|&position| hits[position] > 0)
            .filter(|&position| allowed.is_none_or(|allowed| allowed.contains(&names[position])))
            .collect();
        order.sort_by(|&left, &right| {
            hits[right]
                .cmp(&hits[left])
                .then_with(|| names[left].cmp(&names[right]))
        });
        order
            .into_iter()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .map(|position| names[position].clone())
            .collect()
    }
}

/// Whether the two share a prefix long enough to absorb an inflectional
/// ending (`_shares_long_prefix`).
fn shares_long_prefix(
    query_token: &str,
    query_length: usize,
    word: &str,
    word_length: usize,
) -> bool {
    let required = FALLBACK_MIN_PREFIX_LENGTH.max(query_length.min(word_length).saturating_sub(2));
    if query_length < required || word_length < required {
        return false;
    }
    query_token
        .chars()
        .take(required)
        .eq(word.chars().take(required))
}

/// `_shares_long_prefix(query_token, word)`.
pub fn shares_long_prefix_of(query_token: &str, word: &str) -> bool {
    shares_long_prefix(
        query_token,
        query_token.chars().count(),
        word,
        word.chars().count(),
    )
}

/// Names of `documents` by loose token overlap with `query`; best first
/// (`normalized_fallback_match`).
pub fn normalized_fallback_match(
    query: &str,
    documents: &[ToolDocument],
    limit: i64,
) -> Vec<String> {
    let mut ordered: Vec<ToolDocument> = documents.to_vec();
    ordered.sort_by(|left, right| left.name.cmp(&right.name));
    FallbackMatcher::new(&ordered).match_query(query, limit, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(name: &str, description: &str) -> ToolDocument {
        ToolDocument {
            name: name.into(),
            description: description.into(),
            ..ToolDocument::default()
        }
    }

    #[test]
    fn summaries_skip_abbreviations_and_brackets() {
        assert_eq!(
            split_summary("Transition an issue (e.g. to done). Then more."),
            (
                "Transition an issue (e.g. to done).".into(),
                "Then more.".into()
            )
        );
        assert_eq!(
            split_summary("CSV, etc. and more"),
            ("CSV, etc. and more".into(), String::new())
        );
        assert_eq!(split_summary("A (b. c"), ("A (b.".into(), "c".into()));
    }

    #[test]
    fn russian_queries_reach_english_tools() {
        let catalogue = Arc::new(AnalyzedCatalogue::new([
            document("Edit", "Replace an exact string in an existing file."),
            document("Read", "Read a text file from the workspace."),
        ]));
        let index = ToolIndex::new(
            catalogue,
            settings_from_constants(&LoopConstants::default()),
            Some(Lexicon::bundled()),
        );
        assert_eq!(index.rank("отредактируй файл", 1, None), ["Edit"]);
    }

    #[test]
    fn fallback_finds_inflections() {
        let documents = [document("Remember", "Save a fact to long-term memory.")];
        assert_eq!(
            normalized_fallback_match("memor", &documents, 5),
            ["Remember"]
        );
    }
}
