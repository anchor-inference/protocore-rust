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
async fn ensure_run_skill_catalog(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<String, TurnError> {
    let config = engine.config();
    if !config.pinned_skill_names.is_empty() {
        return Err(TurnError::unbuilt(
            AREA,
            "_run_catalogue_blocks with pinned skills",
        ));
    }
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

/// `engine._skill_loaded_bundles = await _load_triggered_skill_bodies(engine,
/// engine.skills, engine.latest_user_message.text)` (`query.py:2622-2627`):
/// none for a message that triggers no skill.
pub async fn load_triggered_skill_bodies(
    engine: &QueryEngine,
    _cx: &mut CallCx,
) -> Result<(), TurnError> {
    if let Some(latest) = engine.latest_user_message()
        && latest.text().contains("<command-name>")
    {
        return Err(TurnError::unbuilt(AREA, "_load_triggered_skill_bodies"));
    }
    Ok(())
}
