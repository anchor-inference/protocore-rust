// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_surface.py @ 0e80b0c.
//!
//! One reading of the advertised tool surface, kept while the surface holds
//! still. [`read_tool_surface`] serialises the definitions and digests them;
//! an advertisement carries the digest always and the descriptions only for
//! a reader that has not been sent them under that digest
//! ([`surface_needs_describing`], [`note_surface_described`]), and
//! [`tool_surface_tokens`] costs the definitions once per digest.
//!
//! The three caches are process-wide, bounded, and hold nothing a run
//! depends on; the worst a race between two threads does is a redundant
//! description payload or a recomputed estimate. Each is behind one native
//! lock at the innermost level, under which nothing else is called.
//!
//! A definition serialises as Pydantic's `model_dump_json()` of the
//! reference's `ToolDefinition` does: compact, fields in declaration order,
//! `None` as `null`, non-ASCII text as is, a float in the shortest form
//! with a `+` on a positive exponent ([`definition_json`]).

use std::fmt::Write as _;
use std::sync::OnceLock;

use indexmap::{IndexMap, IndexSet};
use sha2::{Digest, Sha256};

use crate::constants::{MAX_TOOL_SURFACE_AUDIENCES, MAX_TOOL_SURFACE_CACHE_ENTRIES};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::ToolDefinition;
use crate::exec::lock::{Level, LevelLock};
use crate::runtime::token_counting::estimate_tokens;

/// The tool surface of one request, named rather than quoted (`ToolSurface`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ToolSurface {
    /// Identity of the definitions.
    pub digest: String,
    /// The tool names, in the order they are advertised.
    pub names: Vec<String>,
    /// Each definition as it serialises, parallel to `names`.
    pub definitions: Vec<String>,
}

/// One tool of a surface as [`read_tool_surface_parts`] reads it: its name,
/// its description and its serialised definition.
#[derive(Clone, Debug)]
pub struct SurfaceItem {
    /// The tool's name.
    pub name: String,
    /// Its description.
    pub description: String,
    /// Its definition, serialised as it goes on the wire.
    pub serialised: String,
}

type EstimateKey = (String, [u64; 5]);

#[derive(Default)]
struct Caches {
    /// Token estimates by digest and the ratios they were computed under (`_estimates`).
    estimates: IndexMap<EstimateKey, i64>,
    /// What each tool of a digested surface does (`_descriptions`).
    descriptions: IndexMap<String, IndexMap<String, String>>,
    /// Which readers have been sent the descriptions of which digest (`_described`).
    described: IndexSet<(String, String)>,
}

fn caches() -> &'static LevelLock<Caches> {
    static CACHES: OnceLock<LevelLock<Caches>> = OnceLock::new();
    CACHES.get_or_init(|| LevelLock::with_default(Level::Cell))
}

fn move_to_end<K: std::hash::Hash + Eq, V>(map: &mut IndexMap<K, V>, key: &K) {
    if let Some(index) = map.get_index_of(key) {
        let last = map.len() - 1;
        map.move_index(index, last);
    }
}

/// `definition.model_dump_json()`.
///
/// serde_json writes what Pydantic writes for every value a definition can
/// hold: the same escapes, non-ASCII as is, floats in the same shortest form
/// (`1e+20`, `1e-7`, `0.00001`); the replay of the reference's digests in
/// the golden test holds it to that.
pub fn definition_json(definition: &ToolDefinition) -> String {
    crate::json_utils::marker::to_string(definition).unwrap_or_default()
}

/// The digest of serialised definitions: sha256 of them joined by newlines.
pub fn surface_digest<'a>(definitions: impl IntoIterator<Item = &'a str>) -> String {
    let mut hasher = Sha256::new();
    for (index, definition) in definitions.into_iter().enumerate() {
        if index > 0 {
            hasher.update(b"\n");
        }
        hasher.update(definition.as_bytes());
    }
    let digest = hasher.finalize();
    let mut text = String::with_capacity(64);
    for byte in digest {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Name the surface `items` describe (`read_tool_surface`), from tools
/// already read: the binding reads a host's objects with their own
/// `model_dump_json`, `name` and `description`.
pub fn read_tool_surface_parts(items: Vec<SurfaceItem>) -> ToolSurface {
    let digest = surface_digest(items.iter().map(|item| item.serialised.as_str()));
    caches().with(|caches| {
        if caches.descriptions.contains_key(&digest) {
            move_to_end(&mut caches.descriptions, &digest);
            return;
        }
        let mut described: IndexMap<String, String> = IndexMap::with_capacity(items.len());
        for item in &items {
            described.insert(item.name.clone(), item.description.clone());
        }
        caches.descriptions.insert(digest.clone(), described);
        while caches.descriptions.len() > MAX_TOOL_SURFACE_CACHE_ENTRIES {
            if let Some((evicted, _)) = caches.descriptions.shift_remove_index(0) {
                caches.described.retain(|(claimed, _)| *claimed != evicted);
            }
        }
    });
    let (names, definitions) = items
        .into_iter()
        .map(|item| (item.name, item.serialised))
        .unzip();
    ToolSurface {
        digest,
        names,
        definitions,
    }
}

/// Name the surface `definitions` describe (`read_tool_surface`).
pub fn read_tool_surface(definitions: &[ToolDefinition]) -> ToolSurface {
    read_tool_surface_parts(
        definitions
            .iter()
            .map(|definition| SurfaceItem {
                name: definition.name.clone(),
                description: definition.description.clone(),
                serialised: definition_json(definition),
            })
            .collect(),
    )
}

fn ratio_signature(rc: &LoopConstants) -> [u64; 5] {
    let bits = |value: f64| if value == 0.0 { 0 } else { value.to_bits() };
    [
        bits(rc.token_count_chars_per_token_latin),
        bits(rc.token_count_chars_per_token_cyrillic),
        bits(rc.token_count_chars_per_token_cyrillic_json_escape),
        bits(rc.token_count_chars_per_token_cjk),
        bits(rc.token_count_chars_per_token_json_struct),
    ]
}

/// The token weight of the definitions, costed once per digest and ratios
/// (`tool_surface_tokens`), with `estimate` as the estimator.
pub fn tool_surface_tokens_with<E>(
    surface: &ToolSurface,
    rc: &LoopConstants,
    estimate: impl Fn(&str) -> Result<i64, E>,
) -> Result<i64, E> {
    let key: EstimateKey = (surface.digest.clone(), ratio_signature(rc));
    let remembered = caches().with(|caches| {
        let found = caches.estimates.get(&key).copied();
        if found.is_some() {
            move_to_end(&mut caches.estimates, &key);
        }
        found
    });
    if let Some(remembered) = remembered {
        return Ok(remembered);
    }
    let mut total: i64 = 0;
    for definition in &surface.definitions {
        total = total.saturating_add(estimate(definition)?);
    }
    caches().with(|caches| {
        caches.estimates.insert(key.clone(), total);
        move_to_end(&mut caches.estimates, &key);
        while caches.estimates.len() > MAX_TOOL_SURFACE_CACHE_ENTRIES {
            caches.estimates.shift_remove_index(0);
        }
    });
    Ok(total)
}

/// [`tool_surface_tokens_with`] under the crate's estimator.
pub fn tool_surface_tokens(surface: &ToolSurface, rc: &LoopConstants) -> i64 {
    match tool_surface_tokens_with(surface, rc, |text| {
        Ok::<_, std::convert::Infallible>(estimate_tokens(text, rc))
    }) {
        Ok(total) => total,
        Err(never) => match never {},
    }
}

/// Whether `audience` still has to be told what the tools of `digest` do
/// (`surface_needs_describing`). Asking does not claim.
pub fn surface_needs_describing(digest: &str, audience: &str) -> bool {
    let key = (digest.to_owned(), audience.to_owned());
    caches().with(|caches| !caches.described.contains(&key))
}

/// Record that `audience` has been sent the descriptions of `digest`
/// (`note_surface_described`).
pub fn note_surface_described(digest: &str, audience: &str) {
    let key = (digest.to_owned(), audience.to_owned());
    caches().with(|caches| {
        caches.described.shift_remove(&key);
        caches.described.insert(key);
        while caches.described.len() > MAX_TOOL_SURFACE_AUDIENCES {
            caches.described.shift_remove_index(0);
        }
    });
}

/// What each tool of a digested surface does, or `None` if unknown here
/// (`surface_descriptions`).
pub fn surface_descriptions(digest: &str) -> Option<IndexMap<String, String>> {
    caches().with(|caches| {
        let known = caches.descriptions.get(digest).cloned();
        if known.is_some() {
            move_to_end(&mut caches.descriptions, &digest.to_owned());
        }
        known
    })
}

/// Drop every remembered estimate, description and claim (`forget_tool_surfaces`).
pub fn forget_tool_surfaces() {
    caches().with(|caches| *caches = Caches::default());
}

/// Drop every reader's claim on `digest` (`_forget_claims_for`).
pub fn forget_claims_for(digest: &str) {
    caches().with(|caches| caches.described.retain(|(claimed, _)| claimed != digest));
}

/// The keys of the three caches, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CacheKeys {
    /// The digest of each remembered estimate (one per ratios it was costed under).
    pub estimates: Vec<String>,
    /// The digests whose descriptions are remembered.
    pub descriptions: Vec<String>,
    /// Each (digest, audience) claim.
    pub described: Vec<(String, String)>,
}

/// What the three caches hold, by key.
pub fn cache_keys() -> CacheKeys {
    caches().with(|caches| CacheKeys {
        estimates: caches
            .estimates
            .keys()
            .map(|(digest, _)| digest.clone())
            .collect(),
        descriptions: caches.descriptions.keys().cloned().collect(),
        described: caches.described.iter().cloned().collect(),
    })
}

/// How many entries each cache holds: estimates, descriptions, claims.
pub fn cache_sizes() -> (usize, usize, usize) {
    caches().with(|caches| {
        (
            caches.estimates.len(),
            caches.descriptions.len(),
            caches.described.len(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::ToolParameterSchema;
    use serde_json::{Value, json};

    fn definition(name: &str, properties: Value) -> ToolDefinition {
        let parameters: ToolParameterSchema =
            serde_json::from_value(json!({"properties": properties})).expect("a schema");
        ToolDefinition::new(name, "é \"q\" <", parameters)
    }

    #[test]
    fn definitions_serialise_as_pydantic_writes_them() {
        let text = definition_json(&definition(
            "x",
            json!({"a": {"type": "string", "x": 1.0, "y": 1e20, "z": 1e-7, "w": 1e-5, "v": 1e15}}),
        ));
        assert_eq!(
            text,
            r#"{"name":"x","description":"é \"q\" <","parameters":{"type":"object","properties":{"a":{"type":"string","x":1.0,"y":1e+20,"z":1e-7,"w":0.00001,"v":1000000000000000.0}},"required":[],"additional_properties":null,"chunkable_content_mutation":null},"preconditions":null,"path_fields":null}"#
        );
    }
}
