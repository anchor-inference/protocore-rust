// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: what a turn puts in
//! its prompt from skills and rules.
//!
//! The turn's start discovers the rules once (`_populate_discovered_rules`,
//! `query.py:1387`); step 4 of `_drive_turn` builds the run's catalogue
//! blocks (`_run_catalogue_blocks`, `:13277`), the active rule bodies
//! (`:2609-2618`) and the skill bodies a `<command-name>` of the message
//! triggers (`_load_triggered_skill_bodies`, `:13451`).

use super::is_unbuilt;
use crate::exec::cancel::cancellable_task;
use crate::ports::drive::CallCx;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::skill_index::{CatalogRender, derive_skill_index_budget_tokens};

const AREA: &str = "resume";

/// `await _populate_discovered_rules(engine)` (`query.py:1387`).
pub async fn populate_discovered_rules(
    engine: &QueryEngine,
    _cx: &mut CallCx,
) -> Result<(), TurnError> {
    if !engine.rc().rules_discovery_enabled {
        return Ok(());
    }
    Err(TurnError::unbuilt(AREA, "_populate_discovered_rules"))
}

/// `_run_catalogue_blocks` (`query.py:13277`): the skill catalogue, built
/// once per run, then the held-back tools' catalogue (empty unless the run
/// holds tool groups back), joined by a newline when both are there.
pub async fn run_catalogue_blocks(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<String, TurnError> {
    let skills = ensure_run_skill_catalog(engine, cx).await?;
    let tools = crate::runtime::tool_deferral::tool_catalogue_block(engine);
    Ok(if tools.is_empty() {
        skills
    } else if skills.is_empty() {
        tools
    } else {
        format!("{skills}\n{tools}")
    })
}

/// `_ensure_run_skill_catalog(engine)` (`query.py:13287`): the skill catalogue,
/// built at most once per run.
pub async fn ensure_run_skill_catalog(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<String, TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    let built = engine.with_state(cx, |s| s.skill_catalog_block.clone());
    if let Some(block) = built
        && !rc.skills_hot_reload_enabled
    {
        return Ok(block);
    }
    let store = cx.ports().skills.clone();
    let entries = match cancellable_task(cx.cancel(), store.list(cx, &config.account_id)).await? {
        Ok(entries) => entries,
        Err(e @ crate::ports::PortError::Exception(_)) if !is_unbuilt(&e) => {
            tracing::warn!(
                target: "protocore.runtime.query",
                "DIAG skill_catalog.list_failed run_id={}",
                config.run_id
            );
            Vec::new()
        }
        Err(other) => return Err(other.into()),
    };
    // Force-include project pins even if the enabled-list dropped them.
    let entries = merge_pinned_skills(engine, cx, entries).await?;
    // `derive_skill_index_budget_tokens(...)` (`query.py:13337-13340`), outside
    // the render's `try`: a non-finite ratio raises out of the turn.
    let budget =
        derive_skill_index_budget_tokens(rc.model_context_window, rc.skill_index_budget_ratio)
            .map_err(|why| TurnError::Internal(why.message().to_string()))?;
    let render = CatalogRender::start(&entries, budget);
    let fits = match render.to_count() {
        // `_count(text)` (`query.py:13343-13348`): the provider's count, or
        // one token per four characters (at least one) when it raises.
        Some(text) => {
            let count = match cx.ports().llm.clone().count_tokens(cx, text, None) {
                Ok(count) => count,
                Err(e) if is_unbuilt(&e) => return Err(e.into()),
                Err(_) => (text.chars().count() as i64 / CHARS_PER_TOKEN_FALLBACK).max(1),
            };
            render.fits(count)
        }
        None => true,
    };
    let block = render.settle(fits);
    engine.with_state(cx, |s| s.skill_catalog_block = Some(block.clone()));
    report_skill_catalog_drift(engine, cx, &block);
    Ok(block)
}

/// `_merge_pinned_skills(engine, store, entries)` (`query.py:13396-13448`):
/// each pin missing from the enabled list is fetched with
/// `list_enabled_subset` (a disabled skill stays off however it is pinned)
/// and appended once; a store that fails the fetch leaves the list as it
/// was.
async fn merge_pinned_skills(
    engine: &QueryEngine,
    cx: &mut CallCx,
    entries: Vec<crate::contracts::skills::SkillIndexEntry>,
) -> Result<Vec<crate::contracts::skills::SkillIndexEntry>, TurnError> {
    let config = engine.config();
    let pinned = &config.pinned_skill_names;
    if pinned.is_empty() {
        return Ok(entries);
    }
    let present: std::collections::HashSet<&str> =
        entries.iter().map(|e| e.name.as_str()).collect();
    let missing: Vec<String> = pinned
        .iter()
        .filter(|name| !present.contains(name.as_str()))
        .cloned()
        .collect();
    if missing.is_empty() {
        return Ok(entries);
    }
    let store = cx.ports().skills.clone();
    let fetched = match cancellable_task(
        cx.cancel(),
        store.list_enabled_subset(cx, &config.account_id, missing),
    )
    .await?
    {
        Ok(fetched) => fetched,
        Err(e @ crate::ports::PortError::Exception(_)) if !is_unbuilt(&e) => {
            tracing::warn!(
                target: "protocore.runtime.query",
                "DIAG skill_catalog.pinned_subset_failed run_id={}",
                config.run_id
            );
            return Ok(entries);
        }
        Err(other) => return Err(other.into()),
    };
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out = entries;
    for entry in fetched {
        if !pinned.contains(&entry.name) || seen.contains(&entry.name) {
            continue;
        }
        seen.insert(entry.name.clone());
        out.push(entry);
    }
    Ok(out)
}

/// `_report_skill_catalog_drift(engine, block)` (`query.py:13367-13392`):
/// once, after a resume, say when the rebuilt block differs from the one the
/// previous process recorded.
fn report_skill_catalog_drift(engine: &QueryEngine, cx: &mut CallCx, block: &str) {
    let Some(expected) = engine.with_state(cx, |s| s.resumed_skill_catalog_sha256.take()) else {
        return;
    };
    use sha2::{Digest, Sha256};
    let rebuilt: String = Sha256::digest(block.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if rebuilt == expected {
        return;
    }
    tracing::warn!(
        target: "protocore.runtime.query",
        "DIAG skill_catalog.rebuilt_differently run_id={} expected={} rebuilt={}; the cached \
         prompt prefix is invalid for the rest of this run",
        engine.config().run_id,
        expected,
        rebuilt
    );
}

/// The fallback of `_count` (`query.py:13348`): `max(1, len(text) // 4)`.
const CHARS_PER_TOKEN_FALLBACK: i64 = 4;

/// The active rule bodies of the prompt (`query.py:2609-2618`): none while
/// rules discovery is off, and [`populate_discovered_rules`] refuses it on.
pub fn rule_bodies_for_prompt(engine: &QueryEngine) -> Result<Vec<String>, TurnError> {
    if !engine.rc().rules_discovery_enabled {
        return Ok(Vec::new());
    }
    Err(TurnError::unbuilt(
        AREA,
        "bodies_for_prompt of the active rules",
    ))
}

/// `_skill_loaded_bundles` (`query_engine.py:1824`): the skill bodies this
/// turn's user message triggered, rebuilt every turn. An engine slot (a
/// re-arm empties it, as the reference's `__init__` does).
#[derive(Debug, Default, Clone)]
pub struct SkillLoadedBundles(pub Vec<crate::contracts::skills::SkillBundle>);

/// `_COMMAND_NAME_PATTERN` (`query.py:13271`).
static COMMAND_NAME_PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?i)<command-name>([^<\s][^<]*?)</command-name>")
        .expect("the command-name pattern compiles")
});

/// `engine._skill_loaded_bundles = await _load_triggered_skill_bodies(engine,
/// engine.skills, engine.latest_user_message.text)` (`query.py:2619-2627`):
/// rebuilt every turn from this turn's user message.
pub async fn load_triggered_skill_bodies(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    let bundles = match engine.latest_user_message() {
        Some(latest) => triggered_skill_bodies(engine, cx, &latest.text()).await?,
        None => Vec::new(),
    };
    engine
        .slots()
        .with(cx, |loaded: &mut SkillLoadedBundles| loaded.0 = bundles);
    Ok(())
}

/// The bodies of this turn, as the context build reads them.
pub fn skill_loaded_bundles(engine: &QueryEngine) -> Vec<crate::contracts::skills::SkillBundle> {
    engine
        .slots()
        .with_unwitnessed(|loaded: &mut SkillLoadedBundles| loaded.0.clone())
}

/// `_load_triggered_skill_bodies(engine, store, user_text)`
/// (`query.py:13451-13492`): every `<command-name>NAME</command-name>`,
/// first occurrence of each, up to `max_skills_per_run`, resolved to its
/// bundle; a skill that cannot be resolved is skipped.
async fn triggered_skill_bodies(
    engine: &QueryEngine,
    cx: &mut CallCx,
    user_text: &str,
) -> Result<Vec<crate::contracts::skills::SkillBundle>, TurnError> {
    if user_text.is_empty() {
        return Ok(Vec::new());
    }
    let mut unique: Vec<String> = Vec::new();
    for found in COMMAND_NAME_PATTERN.captures_iter(user_text) {
        // `name.strip()`: Python's whitespace.
        let normalised = found[1].trim_matches(char::is_whitespace).to_owned();
        if normalised.is_empty() || unique.contains(&normalised) {
            continue;
        }
        unique.push(normalised);
    }
    let cap = usize::try_from(engine.rc().max_skills_per_run.max(0)).unwrap_or(usize::MAX);
    let mut out = Vec::new();
    for name in unique.into_iter().take(cap) {
        if let Some(bundle) = resolve_skill_bundle(engine, cx, &name).await? {
            out.push(bundle);
        }
    }
    Ok(out)
}

/// Whether a host error is the store's miss on a direct load
/// (`SkillNotFoundError`, or `KeyError` of the in-memory store).
fn is_load_miss(error: &crate::ports::PortError) -> bool {
    error.raised().classes().iter().any(|class| {
        let name = class.rsplit('.').next().unwrap_or(class);
        name == "SkillNotFoundError" || name == "KeyError"
    })
}

/// `_resolve_skill_bundle(engine, store, skill_name)`
/// (`query.py:13495-13561`): a direct load, else `list_subset` and a load
/// by id; every failure is a warning and no bundle.
async fn resolve_skill_bundle(
    engine: &QueryEngine,
    cx: &mut CallCx,
    skill_name: &str,
) -> Result<Option<crate::contracts::skills::SkillBundle>, TurnError> {
    use crate::ports::PortError;
    const LOG: &str = "protocore.runtime.query";
    let account_id = engine.config().account_id.clone();
    let store = cx.ports().skills.clone();
    match cancellable_task(cx.cancel(), store.load(cx, &account_id, skill_name)).await? {
        Ok(bundle) => return Ok(Some(bundle)),
        Err(e @ PortError::Exception(_)) if !is_unbuilt(&e) && is_load_miss(&e) => {}
        Err(e @ PortError::Exception(_)) if !is_unbuilt(&e) => {
            tracing::warn!(
                target: LOG,
                "DIAG skill_index.trigger_load_failed name={} account_id={}",
                skill_name,
                account_id
            );
            return Ok(None);
        }
        Err(other) => return Err(other.into()),
    }
    let entries = match cancellable_task(
        cx.cancel(),
        store.list_subset(cx, &account_id, vec![skill_name.to_owned()]),
    )
    .await?
    {
        Ok(entries) => entries,
        Err(e @ PortError::Exception(_)) if !is_unbuilt(&e) => {
            tracing::warn!(
                target: LOG,
                "DIAG skill_index.trigger_subset_failed name={} account_id={}",
                skill_name,
                account_id
            );
            return Ok(None);
        }
        Err(other) => return Err(other.into()),
    };
    let Some(first) = entries.first() else {
        tracing::warn!(
            target: LOG,
            "DIAG skill_index.trigger_not_found name={} account_id={}",
            skill_name,
            account_id
        );
        return Ok(None);
    };
    match cancellable_task(cx.cancel(), store.load(cx, &account_id, &first.id)).await? {
        Ok(bundle) => Ok(Some(bundle)),
        Err(e @ PortError::Exception(_)) if !is_unbuilt(&e) => {
            tracing::warn!(
                target: LOG,
                "DIAG skill_index.trigger_load_by_id_failed name={} account_id={}",
                skill_name,
                account_id
            );
            Ok(None)
        }
        Err(other) => Err(other.into()),
    }
}
