// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_registry.py @ 0e80b0c.
//!
//! The in-core tool registry: the three-layer surface (policy → clip →
//! progressive discovery) over the BM25F retrieval of
//! [`crate::runtime::tool_retrieval`].
//!
//! [`RegistryCore`] is the whole of the reference's logic over any handle of
//! a tool: the catalogue and its generation, the declared groups, the index
//! cache, `search`, `compute_effective_surface`. Whatever it needs to know
//! about a tool beyond its registered name — the searchable document, the
//! class-level `always_load` — it asks the caller for through a closure,
//! **outside** every lock it holds, because asking may be a call into the
//! host. [`ToolRegistry`] is the core over `Arc<dyn Tool>` behind the
//! registry port; the binding has its own over Python objects.
//!
//! Where the crate departs from the reference: a tool is filed and sorted
//! under the name it had when it was registered (the reference reads
//! `tool.name` again on every sort), since reading it again would be a host
//! call per tool per sort, under no lock but still on the hot path.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use indexmap::IndexMap;

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_registry::{
    ToolGroup, ToolVisibilityPolicy, make_tool_group, policy_admits,
};
use crate::contracts::tool_retrieval::{RetrievalSettings, ToolDocument, reciprocal_rank_fusion};
use crate::contracts::types::ToolDefinition;
use crate::exec::lock::{Level, LevelLock};
use crate::ports::tools::{GroupDeclaration, SurfaceArgs, Tool, ToolRetriever, ToolSearchArgs};
use crate::ports::{CallCx, PortError};
use crate::runtime::tool_retrieval::{
    AnalyzedCatalogue, Lexicon, SettingsKey, ToolIndex, parameter_text, settings_from_constants,
};

/// Indexes kept per catalogue generation, one per distinct settings.
pub const MAX_CACHED_INDEXES: usize = 4;

/// The searchable form of a tool: its wire text plus hint and parameters (`tool_document`).
pub fn tool_document(name: &str, definition: &ToolDefinition, search_hint: &str) -> ToolDocument {
    ToolDocument {
        name: name.to_owned(),
        description: definition.description.clone(),
        search_hint: search_hint.to_owned(),
        parameters: parameter_text(&definition.parameters.properties),
    }
}

/// Which query expansion a registry uses (`lexicon=`).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum LexiconChoice {
    /// `"bundled"`: the one shipped with the package, built once per process.
    Bundled,
    /// A host's own.
    Given(Arc<Lexicon>),
    /// `None`: no expansion.
    Off,
}

struct Catalogue<T> {
    /// In the order the tools were registered, as the reference's dict.
    tools: IndexMap<String, T>,
    groups: HashMap<String, ToolGroup>,
    /// Bumped by every register and every effective unregister.
    generation: u64,
}

#[derive(Default)]
struct IndexCache {
    catalogue: Option<(u64, Arc<AnalyzedCatalogue>)>,
    indexes: IndexMap<SettingsKey, Arc<ToolIndex>>,
    lexicon: Option<Arc<Lexicon>>,
}

/// A snapshot of the catalogue: its generation and its tools, by name, in
/// the order they were registered.
pub struct Snapshot<T> {
    /// The catalogue's generation; it grows with every change.
    pub generation: u64,
    /// The tools, by name, in the order they were registered.
    pub tools: IndexMap<String, T>,
}

/// What `search` and the clip ask of a host ranker: `rank(query, documents, limit)`.
pub type HostRank<'a, E> = &'a dyn Fn(&str, &[ToolDocument], i64) -> Result<Vec<String>, E>;

/// Builds the analysed catalogue of the documents a generation holds.
pub type BuildCatalogue<'a, E> = &'a dyn Fn(Vec<ToolDocument>) -> Result<Arc<AnalyzedCatalogue>, E>;

/// Builds the index of a catalogue under settings and a lexicon.
pub type BuildIndex<'a, E> = &'a dyn Fn(
    Arc<AnalyzedCatalogue>,
    RetrievalSettings,
    Option<Arc<Lexicon>>,
) -> Result<Arc<ToolIndex>, E>;

/// Hands out the bundled lexicon a registry without a lexicon of its own uses.
pub type BundledLexicon<'a, E> = &'a dyn Fn() -> Result<Arc<Lexicon>, E>;

/// Where a build is made: the reference's registry constructs
/// `AnalyzedCatalogue`, `ToolIndex` and the bundled `Lexicon` through names
/// a host can replace, and a host that does gets its own constructors called
/// once per build. A hook left out builds natively, as the registry always
/// did; a hook builds only what the cache missed, and runs outside every lock.
pub struct Builders<'a, E> {
    /// What builds the analysed catalogue, when a host replaces the crate's.
    pub catalogue: Option<BuildCatalogue<'a, E>>,
    /// What builds the index, when a host replaces the crate's.
    pub index: Option<BuildIndex<'a, E>>,
    /// What makes the bundled lexicon, when a host replaces the crate's.
    pub lexicon: Option<BundledLexicon<'a, E>>,
}

impl<E> Default for Builders<'_, E> {
    fn default() -> Self {
        Self {
            catalogue: None,
            index: None,
            lexicon: None,
        }
    }
}

/// The registry's logic over a tool handle `T` (cloned out of the lock).
pub struct RegistryCore<T> {
    state: LevelLock<Catalogue<T>>,
    index: LevelLock<IndexCache>,
    lexicon_choice: LexiconChoice,
    default_settings: RetrievalSettings,
    /// How many catalogues and indexes were built (diagnostics and tests).
    builds: LevelLock<(u64, u64)>,
}

fn sorted_by_name<T>(mut tools: Vec<(String, T)>) -> Vec<(String, T)> {
    tools.sort_by(|left, right| left.0.cmp(&right.0));
    tools
}

impl<T> RegistryCore<T> {
    /// `f` on every registered tool, for a caller that may not wait (a
    /// garbage-collector traversal of a binding): `None`, and nothing done,
    /// when the catalogue is held at the moment. The caller holds no native
    /// lock.
    pub fn try_each_tool<E>(
        &self,
        mut f: impl FnMut(&T) -> Result<(), E>,
    ) -> Option<Result<(), E>> {
        self.state
            .try_with(|state| state.tools.values().try_for_each(&mut f))
    }
}

impl<T: Clone> RegistryCore<T> {
    /// An empty registry with `lexicon`.
    pub fn new(lexicon: LexiconChoice) -> Self {
        let index = IndexCache {
            lexicon: match &lexicon {
                LexiconChoice::Given(lexicon) => Some(lexicon.clone()),
                _ => None,
            },
            ..IndexCache::default()
        };
        Self {
            state: LevelLock::new(
                Level::Cell,
                Catalogue {
                    tools: IndexMap::new(),
                    groups: HashMap::new(),
                    generation: 0,
                },
            ),
            index: LevelLock::new(Level::Cell, index),
            lexicon_choice: lexicon,
            default_settings: settings_from_constants(&LoopConstants::default()),
            builds: LevelLock::new(Level::Cell, (0, 0)),
        }
    }

    /// Which lexicon retrieval uses.
    pub fn lexicon_choice(&self) -> &LexiconChoice {
        &self.lexicon_choice
    }

    /// The settings used when a caller passes none.
    pub fn default_settings(&self) -> &RetrievalSettings {
        &self.default_settings
    }

    /// Register a tool under `name`; re-registering overwrites (`register`).
    pub fn register(&self, name: String, tool: T) {
        self.state.with(|state| {
            state.tools.insert(name, tool);
            state.generation += 1;
        });
    }

    /// Remove a tool by name; idempotent (`unregister`).
    pub fn unregister(&self, name: &str) {
        self.state.with(|state| {
            // `dict.pop`: the others keep their order.
            if state.tools.shift_remove(name).is_some() {
                state.generation += 1;
            }
        });
    }

    /// `get(name)`.
    pub fn get(&self, name: &str) -> Option<T> {
        self.state.with(|state| state.tools.get(name).cloned())
    }

    /// `len(registry)`.
    pub fn len(&self) -> usize {
        self.state.with(|state| state.tools.len())
    }

    /// Whether no tool is registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `name in registry`.
    pub fn contains(&self, name: &str) -> bool {
        self.state.with(|state| state.tools.contains_key(name))
    }

    /// The current generation of the catalogue.
    pub fn generation(&self) -> u64 {
        self.state.with(|state| state.generation)
    }

    /// Declare a tool group, replacing an earlier one of the name (`declare_group`).
    pub fn declare_group(&self, group: &GroupDeclaration) -> Result<(), String> {
        let made = make_tool_group(
            &group.name,
            &group.description,
            group.dynamic,
            group.prefix.as_deref(),
            &group.load,
            &group.instructions,
        )?;
        self.state.with(|state| {
            state.groups.insert(group.name.clone(), made);
        });
        Ok(())
    }

    /// Forget a group; idempotent (`undeclare_group`).
    pub fn undeclare_group(&self, name: &str) {
        self.state.with(|state| {
            state.groups.remove(name);
        });
    }

    /// Every declared group, sorted by name (`tool_groups`).
    pub fn tool_groups(&self) -> Vec<ToolGroup> {
        let mut groups: Vec<ToolGroup> = self
            .state
            .with(|state| state.groups.values().cloned().collect());
        groups.sort_by(|left, right| left.name.cmp(&right.name));
        groups
    }

    /// The catalogue and its generation, read together (`_snapshot`).
    pub fn snapshot(&self) -> Snapshot<T> {
        self.state.with(|state| Snapshot {
            generation: state.generation,
            tools: state.tools.clone(),
        })
    }

    /// All tools, sorted by name (`list_all`).
    pub fn list_all(&self) -> Vec<(String, T)> {
        sorted_by_name(self.state.with(|state| {
            state
                .tools
                .iter()
                .map(|(name, tool)| (name.clone(), tool.clone()))
                .collect()
        }))
    }

    /// Tools the policy's `visible` and `blocked` let through, by name (`list_for_tenant`).
    pub fn list_for_tenant(&self, policy: &ToolVisibilityPolicy) -> Vec<(String, T)> {
        sorted_by_name(self.state.with(|state| {
            state
                .tools
                .iter()
                .filter(|(name, _)| policy.visible.is_empty() || policy.visible.contains(*name))
                .filter(|(name, _)| !policy.blocked.contains(*name))
                .map(|(name, tool)| (name.clone(), tool.clone()))
                .collect()
        }))
    }

    /// The named tools that exist, by name (`filter_by_whitelist`).
    pub fn filter_by_whitelist(&self, names: &[String]) -> Vec<(String, T)> {
        sorted_by_name(self.state.with(|state| {
            names
                .iter()
                .filter_map(|name| {
                    state
                        .tools
                        .get(name)
                        .map(|tool| (name.clone(), tool.clone()))
                })
                .collect()
        }))
    }

    /// Policy-visible tools with `pinned` and `forced_pinned` re-admitted
    /// past `visible` unless `blocked` denies them (`_floored_visible_tools`).
    pub fn floored_visible_tools(&self, policy: &ToolVisibilityPolicy) -> Vec<(String, T)> {
        let visible = self.list_for_tenant(policy);
        let readmittable: BTreeSet<&String> = policy
            .pinned
            .iter()
            .chain(policy.forced_pinned.iter())
            .collect();
        if readmittable.is_empty() {
            return visible;
        }
        let present: HashSet<&str> = visible.iter().map(|(name, _)| name.as_str()).collect();
        let missing: Vec<&String> = readmittable
            .into_iter()
            .filter(|name| !present.contains(name.as_str()) && !policy.blocked.contains(*name))
            .collect();
        if missing.is_empty() {
            return visible;
        }
        let readmit: Vec<(String, T)> = self.state.with(|state| {
            missing
                .iter()
                .filter_map(|name| {
                    state
                        .tools
                        .get(*name)
                        .map(|tool| ((*name).clone(), tool.clone()))
                })
                .collect()
        });
        if readmit.is_empty() {
            return visible;
        }
        let mut merged = visible;
        merged.extend(readmit);
        sorted_by_name(merged)
    }

    /// How many catalogues and indexes this registry has built.
    pub fn builds(&self) -> (u64, u64) {
        self.builds.with(|builds| *builds)
    }

    /// The indexes cached for the current catalogue, oldest first (`_indexes`).
    pub fn cached_indexes(&self) -> Vec<Arc<ToolIndex>> {
        self.index
            .with(|cache| cache.indexes.values().cloned().collect())
    }

    /// The catalogue cached and its generation (`_catalogue`).
    pub fn cached_catalogue(&self) -> Option<(u64, Arc<AnalyzedCatalogue>)> {
        self.index.with(|cache| cache.catalogue.clone())
    }

    /// The lexicon in use, once one was chosen or built (`_lexicon`).
    pub fn lexicon(&self) -> Option<Arc<Lexicon>> {
        self.index.with(|cache| cache.lexicon.clone())
    }

    /// The index of this catalogue generation under `settings` (`_index_for`).
    ///
    /// Analysis once per generation, scoring constants once per generation
    /// and settings. Builds run outside the locks; `document_of` is asked
    /// for each tool's document outside them too.
    pub fn index_for<E>(
        &self,
        generation: u64,
        tools: &IndexMap<String, T>,
        settings: &RetrievalSettings,
        document_of: &dyn Fn(&str, &T) -> Result<ToolDocument, E>,
    ) -> Result<Arc<ToolIndex>, E> {
        self.index_for_with(
            generation,
            tools,
            settings,
            document_of,
            &Builders::default(),
        )
    }

    /// [`Self::index_for`] with the builds made through `builders`.
    pub fn index_for_with<E>(
        &self,
        generation: u64,
        tools: &IndexMap<String, T>,
        settings: &RetrievalSettings,
        document_of: &dyn Fn(&str, &T) -> Result<ToolDocument, E>,
        builders: &Builders<'_, E>,
    ) -> Result<Arc<ToolIndex>, E> {
        let key = SettingsKey::of(settings);
        let (catalogue, lexicon) = self.index.with(|cache| {
            let catalogue = match &cache.catalogue {
                Some((built, catalogue)) if *built == generation => {
                    if let Some(index) = cache.indexes.get(&key) {
                        return (Err(index.clone()), None);
                    }
                    Some(catalogue.clone())
                }
                _ => None,
            };
            (Ok(catalogue), cache.lexicon.clone())
        });
        let catalogue = match catalogue {
            Err(index) => return Ok(index),
            Ok(catalogue) => catalogue,
        };
        let lexicon = match lexicon {
            Some(lexicon) => Some(lexicon),
            None if matches!(self.lexicon_choice, LexiconChoice::Bundled)
                && settings.lexicon_weight > 0.0 =>
            {
                Some(match builders.lexicon {
                    Some(bundled) => bundled()?,
                    None => Lexicon::bundled(),
                })
            }
            None => None,
        };
        let catalogue = match catalogue {
            Some(catalogue) => catalogue,
            None => {
                let mut documents = Vec::with_capacity(tools.len());
                for (name, tool) in tools {
                    documents.push(document_of(name, tool)?);
                }
                let built = match builders.catalogue {
                    Some(build) => build(documents)?,
                    None => Arc::new(AnalyzedCatalogue::new(documents)),
                };
                self.builds.with(|builds| builds.0 += 1);
                built
            }
        };
        let index = match builders.index {
            Some(build) => build(catalogue.clone(), *settings, lexicon.clone())?,
            None => Arc::new(ToolIndex::new(
                catalogue.clone(),
                *settings,
                lexicon.clone(),
            )),
        };
        self.builds.with(|builds| builds.1 += 1);
        self.index.with(|cache| {
            if cache.lexicon.is_none() && lexicon.is_some() {
                cache.lexicon = lexicon;
            }
            match &cache.catalogue {
                // A newer catalogue was indexed while this one was built:
                // serve this query from its own snapshot, keep the newer.
                Some((current, _)) if *current > generation => return,
                Some((current, _)) if *current == generation => {}
                _ => {
                    cache.catalogue = Some((generation, catalogue));
                    cache.indexes.clear();
                }
            }
            if cache.indexes.len() >= MAX_CACHED_INDEXES {
                cache.indexes.shift_remove_index(0);
            }
            // A dict assignment keeps an existing key where it is.
            cache.indexes.insert(key, index.clone());
        });
        Ok(index)
    }

    /// Names from `allowed`, best first, at most `limit` (`_rank`): BM25F,
    /// else the fallback; with a host ranker, both fused by reciprocal rank.
    #[allow(clippy::too_many_arguments)]
    pub fn rank<E>(
        &self,
        query: &str,
        snapshot: &Snapshot<T>,
        allowed: &HashSet<String>,
        limit: i64,
        retrieval: Option<&RetrievalSettings>,
        document_of: &dyn Fn(&str, &T) -> Result<ToolDocument, E>,
        retriever: Option<HostRank<'_, E>>,
    ) -> Result<Vec<String>, E> {
        self.rank_with(
            query,
            snapshot,
            allowed,
            limit,
            retrieval,
            document_of,
            retriever,
            &Builders::default(),
        )
    }

    /// [`Self::rank`] with the builds made through `builders`.
    #[allow(clippy::too_many_arguments)]
    pub fn rank_with<E>(
        &self,
        query: &str,
        snapshot: &Snapshot<T>,
        allowed: &HashSet<String>,
        limit: i64,
        retrieval: Option<&RetrievalSettings>,
        document_of: &dyn Fn(&str, &T) -> Result<ToolDocument, E>,
        retriever: Option<HostRank<'_, E>>,
        builders: &Builders<'_, E>,
    ) -> Result<Vec<String>, E> {
        let settings = retrieval.unwrap_or(&self.default_settings);
        let index = self.index_for_with(
            snapshot.generation,
            &snapshot.tools,
            settings,
            document_of,
            builders,
        )?;
        let depth = if retriever.is_none() {
            limit
        } else {
            allowed.len() as i64
        };
        let mut ranked = index.rank(query, depth, Some(allowed));
        if ranked.is_empty() {
            ranked = index.fallback(query, depth, Some(allowed));
        }
        let Some(retriever) = retriever else {
            return Ok(ranked);
        };
        let documents: Vec<ToolDocument> = index
            .documents()
            .iter()
            .filter(|document| allowed.contains(&document.name))
            .cloned()
            .collect();
        let host_ranked: Vec<String> = retriever(query, &documents, documents.len() as i64)?
            .into_iter()
            .filter(|name| allowed.contains(name))
            .collect();
        Ok(reciprocal_rank_fusion(
            &[ranked, host_ranked],
            limit,
            settings.fusion_rank_constant,
        ))
    }

    /// The `top_k` tools that best match `query`, best first (`search`).
    #[allow(clippy::too_many_arguments)]
    pub fn search<E>(
        &self,
        query: &str,
        top_k: i64,
        whitelist: Option<&[String]>,
        policy: Option<&ToolVisibilityPolicy>,
        retrieval: Option<&RetrievalSettings>,
        document_of: &dyn Fn(&str, &T) -> Result<ToolDocument, E>,
        retriever: Option<HostRank<'_, E>>,
    ) -> Result<Vec<(String, T)>, E> {
        self.search_with(
            query,
            top_k,
            whitelist,
            policy,
            retrieval,
            document_of,
            retriever,
            &Builders::default(),
        )
    }

    /// [`Self::search`] with the builds made through `builders`.
    #[allow(clippy::too_many_arguments)]
    pub fn search_with<E>(
        &self,
        query: &str,
        top_k: i64,
        whitelist: Option<&[String]>,
        policy: Option<&ToolVisibilityPolicy>,
        retrieval: Option<&RetrievalSettings>,
        document_of: &dyn Fn(&str, &T) -> Result<ToolDocument, E>,
        retriever: Option<HostRank<'_, E>>,
        builders: &Builders<'_, E>,
    ) -> Result<Vec<(String, T)>, E> {
        if top_k <= 0 {
            return Ok(Vec::new());
        }
        let snapshot = self.snapshot();
        let allow: Option<HashSet<&String>> = whitelist.map(|names| names.iter().collect());
        let mut pool: Vec<(String, T)> = snapshot
            .tools
            .iter()
            .filter(|(name, _)| allow.as_ref().is_none_or(|allow| allow.contains(name)))
            .filter(|(name, _)| policy.is_none() || policy_admits(policy, name))
            .map(|(name, tool)| (name.clone(), tool.clone()))
            .collect();
        pool.sort_by(|left, right| left.0.cmp(&right.0));
        let limit = usize::try_from(top_k).unwrap_or(usize::MAX);
        if crate::runtime::text_analysis::pystr::strip(query).is_empty() {
            pool.truncate(limit);
            return Ok(pool);
        }
        let allowed: HashSet<String> = pool.iter().map(|(name, _)| name.clone()).collect();
        let ranked = self.rank_with(
            query,
            &snapshot,
            &allowed,
            top_k,
            retrieval,
            document_of,
            retriever,
            builders,
        )?;
        let mut by_name: HashMap<String, T> = pool.into_iter().collect();
        Ok(ranked
            .into_iter()
            .filter_map(|name| by_name.remove(&name).map(|tool| (name, tool)))
            .collect())
    }

    /// Policy → clip → progressive discovery (`compute_effective_surface`):
    /// the tools of the surface, sorted by name.
    #[allow(clippy::too_many_arguments)]
    pub fn compute_effective_surface<E>(
        &self,
        policy: &ToolVisibilityPolicy,
        query: &str,
        top_k: Option<i64>,
        retrieval: Option<&RetrievalSettings>,
        document_of: &dyn Fn(&str, &T) -> Result<ToolDocument, E>,
        always_load_of: &dyn Fn(&T) -> Result<bool, E>,
        retriever: Option<HostRank<'_, E>>,
    ) -> Result<Vec<(String, T)>, E> {
        self.compute_effective_surface_with(
            policy,
            query,
            top_k,
            retrieval,
            document_of,
            always_load_of,
            retriever,
            &Builders::default(),
        )
    }

    /// [`Self::compute_effective_surface`] with the builds made through `builders`.
    #[allow(clippy::too_many_arguments)]
    pub fn compute_effective_surface_with<E>(
        &self,
        policy: &ToolVisibilityPolicy,
        query: &str,
        top_k: Option<i64>,
        retrieval: Option<&RetrievalSettings>,
        document_of: &dyn Fn(&str, &T) -> Result<ToolDocument, E>,
        always_load_of: &dyn Fn(&T) -> Result<bool, E>,
        retriever: Option<HostRank<'_, E>>,
        builders: &Builders<'_, E>,
    ) -> Result<Vec<(String, T)>, E> {
        let visible = self.floored_visible_tools(policy);
        let top_k = match top_k {
            Some(top_k) if top_k > 0 => top_k,
            _ => return Ok(visible),
        };
        let mut pinned: HashSet<String> = policy
            .pinned
            .iter()
            .chain(policy.forced_pinned.iter())
            .cloned()
            .collect();
        for (name, tool) in &visible {
            if always_load_of(tool)? {
                pinned.insert(name.clone());
            }
        }
        let mut chosen: Vec<(String, T)> = Vec::new();
        let mut others: Vec<(String, T)> = Vec::new();
        for entry in &visible {
            if pinned.contains(&entry.0) {
                chosen.push(entry.clone());
            } else {
                others.push(entry.clone());
            }
        }
        if others.len() as i64 <= top_k {
            return Ok(visible);
        }
        if !crate::runtime::text_analysis::pystr::strip(query).is_empty() {
            let snapshot = self.snapshot();
            let allowed: HashSet<String> = others.iter().map(|(name, _)| name.clone()).collect();
            let ranked: HashSet<String> = self
                .rank_with(
                    query,
                    &snapshot,
                    &allowed,
                    top_k,
                    retrieval,
                    document_of,
                    retriever,
                    builders,
                )?
                .into_iter()
                .collect();
            chosen.extend(others.into_iter().filter(|(name, _)| ranked.contains(name)));
        } else {
            chosen.extend(
                others
                    .into_iter()
                    .take(usize::try_from(top_k).unwrap_or(usize::MAX)),
            );
        }
        Ok(sorted_by_name(chosen))
    }
}

/// The default registry behind the registry port (`ToolRegistry`).
pub struct ToolRegistry {
    core: RegistryCore<Arc<dyn Tool>>,
    retriever: Option<Arc<dyn ToolRetriever>>,
}

impl ToolRegistry {
    /// An empty registry with `lexicon` and, when given, the host's retriever.
    pub fn new(lexicon: LexiconChoice, retriever: Option<Arc<dyn ToolRetriever>>) -> Self {
        Self {
            core: RegistryCore::new(lexicon),
            retriever,
        }
    }

    /// The registry's logic over its tools.
    pub fn core(&self) -> &RegistryCore<Arc<dyn Tool>> {
        &self.core
    }

    fn document_of(
        cx: &CallCx,
    ) -> impl Fn(&str, &Arc<dyn Tool>) -> Result<ToolDocument, PortError> + '_ {
        // The hint is read when the document is made, as the reference
        // reads it off the tool each time it makes one.
        move |name, tool| {
            let definition = tool.definition(cx)?;
            Ok(tool_document(name, &definition, tool.search_hint()))
        }
    }

    fn tools(found: Vec<(String, Arc<dyn Tool>)>) -> Vec<Arc<dyn Tool>> {
        found.into_iter().map(|(_, tool)| tool).collect()
    }
}

impl crate::ports::tools::ToolRegistry for ToolRegistry {
    fn register(&self, cx: &CallCx, tool: Arc<dyn Tool>) -> Result<(), PortError> {
        let name = tool.name(cx)?;
        self.core.register(name, tool);
        Ok(())
    }

    fn unregister(&self, _cx: &CallCx, name: &str) -> Result<(), PortError> {
        self.core.unregister(name);
        Ok(())
    }

    fn get(&self, _cx: &CallCx, name: &str) -> Result<Option<Arc<dyn Tool>>, PortError> {
        Ok(self.core.get(name))
    }

    fn list_all(&self, _cx: &CallCx) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        Ok(Self::tools(self.core.list_all()))
    }

    fn list_for_tenant(
        &self,
        _cx: &CallCx,
        _tenant_id: &str,
        policy: &ToolVisibilityPolicy,
    ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        Ok(Self::tools(self.core.list_for_tenant(policy)))
    }

    fn filter_by_whitelist(
        &self,
        _cx: &CallCx,
        names: &[String],
    ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        Ok(Self::tools(self.core.filter_by_whitelist(names)))
    }

    fn search(
        &self,
        cx: &CallCx,
        query: &str,
        args: ToolSearchArgs<'_>,
    ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        let document_of = Self::document_of(cx);
        let host = self.retriever.as_ref().map(|retriever| {
            move |query: &str, documents: &[ToolDocument], limit: i64| {
                retriever.rank(cx, query, documents, limit)
            }
        });
        let host_ref: Option<HostRank<'_, PortError>> =
            host.as_ref().map(|f| f as HostRank<'_, PortError>);
        Ok(Self::tools(self.core.search(
            query,
            args.top_k,
            args.whitelist,
            args.policy,
            args.retrieval,
            &document_of,
            host_ref,
        )?))
    }

    fn compute_effective_surface(
        &self,
        cx: &CallCx,
        _tenant_id: &str,
        policy: &ToolVisibilityPolicy,
        args: SurfaceArgs<'_>,
    ) -> Result<Vec<ToolDefinition>, PortError> {
        let document_of = Self::document_of(cx);
        let host = self.retriever.as_ref().map(|retriever| {
            move |query: &str, documents: &[ToolDocument], limit: i64| {
                retriever.rank(cx, query, documents, limit)
            }
        });
        let host_ref: Option<HostRank<'_, PortError>> =
            host.as_ref().map(|f| f as HostRank<'_, PortError>);
        let chosen = self.core.compute_effective_surface(
            policy,
            args.query,
            args.top_k,
            args.retrieval,
            &document_of,
            &|tool: &Arc<dyn Tool>| Ok(tool.always_load()),
            host_ref,
        )?;
        chosen
            .into_iter()
            .map(|(_, tool)| tool.definition(cx))
            .collect()
    }

    fn declare_group(&self, _cx: &CallCx, group: GroupDeclaration) -> Result<(), PortError> {
        self.core.declare_group(&group).map_err(|message| {
            PortError::exception(["ValueError", "Exception", "BaseException"], message)
        })
    }

    fn undeclare_group(&self, _cx: &CallCx, name: &str) -> Result<(), PortError> {
        self.core.undeclare_group(name);
        Ok(())
    }

    fn tool_groups(&self, _cx: &CallCx) -> Result<Vec<ToolGroup>, PortError> {
        Ok(self.core.tool_groups())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document_of(name: &str, description: &&str) -> Result<ToolDocument, ()> {
        Ok(ToolDocument {
            name: name.to_owned(),
            description: (*description).to_owned(),
            ..ToolDocument::default()
        })
    }

    fn registry(tools: &[(&str, &'static str)]) -> RegistryCore<&'static str> {
        let core = RegistryCore::new(LexiconChoice::Bundled);
        for (name, description) in tools {
            core.register((*name).to_owned(), *description);
        }
        core
    }

    #[test]
    fn the_index_is_rebuilt_only_when_the_catalogue_changes() {
        let core = registry(&[("Alpha", "alpha tool"), ("Bravo", "bravo")]);
        let names = |found: Vec<(String, &str)>| {
            found.into_iter().map(|(name, _)| name).collect::<Vec<_>>()
        };
        assert_eq!(
            names(
                core.search("alpha", 1, None, None, None, &document_of, None)
                    .unwrap()
            ),
            ["Alpha"]
        );
        core.search("bravo", 1, None, None, None, &document_of, None)
            .unwrap();
        assert_eq!(core.builds(), (1, 1));
        core.register("Charlie".into(), "charlie");
        assert_eq!(
            names(
                core.search("charlie", 1, None, None, None, &document_of, None)
                    .unwrap()
            ),
            ["Charlie"]
        );
        assert_eq!(core.builds(), (2, 2));
        core.unregister("Charlie");
        core.unregister("Charlie");
        assert!(
            core.search("charlie", 1, None, None, None, &document_of, None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(core.builds(), (3, 3));
    }

    #[test]
    fn the_clip_keeps_pins_and_name_order() {
        let core = registry(&[
            ("Zulu", "Take a screenshot of the page."),
            ("Alpha", "A screenshot is mentioned here among other words."),
            ("Mike", "Unrelated."),
        ]);
        let policy = ToolVisibilityPolicy::default();
        let found = core
            .compute_effective_surface(
                &policy,
                "take a screenshot",
                Some(2),
                None,
                &document_of,
                &|_| Ok(false),
                None,
            )
            .unwrap();
        let names: Vec<String> = found.into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["Alpha", "Zulu"]);
    }
}
