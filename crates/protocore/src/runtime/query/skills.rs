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

/// `await _populate_discovered_rules(engine)` (`query.py:1387`).
///
/// Once per run: nothing when discovery is off or the engine already holds
/// discovered rules. The rule files are the host's (`engine.rule_files`,
/// else `engine.list_rule_files()`, awaited when it is a coroutine), with
/// `engine.rule_project_roots`; with none, nothing is discovered.
pub async fn populate_discovered_rules(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    let rc = engine.rc();
    if !rc.rules_discovery_enabled {
        return Ok(());
    }
    if engine.with_state_host(|s| !s.discovered_rules.is_empty()) {
        return Ok(());
    }
    let Some(host) = engine
        .host()
        .filter(|host| host.has_attr("rule_files") || host.has_attr("list_rule_files"))
    else {
        return Ok(());
    };
    let (files, roots) = host.host_rule_files(cx).await?;
    if files.is_empty() {
        return Ok(());
    }
    let discovered = crate::runtime::rules_activation::discover_agents_md(&files, &rc, &roots);
    engine.with_state_host(|s| s.discovered_rules = discovered);
    Ok(())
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
pub async fn merge_pinned_skills(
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
pub fn report_skill_catalog_drift(engine: &QueryEngine, cx: &mut CallCx, block: &str) {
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

/// `_activate_rules_from_tool(engine, tool_call)` (`query.py:1410`) and the
/// `_pending_rules_activated` it leaves (`:12449-12457`): the rule paths a
/// workspace tool's touch newly activated, in order (empty for any other
/// tool or a call naming no path). Rules not yet discovered are discovered
/// first from the host's `rule_files` (`EngineHost::host_rule_file_tuples`).
pub fn activate_rules_from_tool(
    engine: &QueryEngine,
    cx: &CallCx,
    tool_call: &crate::contracts::types::ToolCall,
) -> Result<Vec<String>, TurnError> {
    use crate::contracts::tool_roles::ToolArgumentSlot;
    use crate::contracts::tool_roles::{WORKSPACE_INSPECTION_ROLES, WORKSPACE_MUTATION_ROLES};
    let config = engine.config();
    let roles = &config.tool_roles;
    let workspace: Vec<_> = WORKSPACE_INSPECTION_ROLES
        .iter()
        .chain(WORKSPACE_MUTATION_ROLES.iter())
        .copied()
        .collect();
    if !roles.has_any_role(Some(&tool_call.name), &workspace) {
        return Ok(Vec::new());
    }
    // `string_argument(args, ToolArgumentSlot.path, roles=roles) or
    // str(args.get("pattern") or "")`.
    let path = crate::runtime::pending_reads::map_string_argument(
        &tool_call.arguments,
        ToolArgumentSlot::Path,
        roles,
    )
    .filter(|path| !path.is_empty())
    .map(str::to_owned)
    .unwrap_or_else(|| match tool_call.arguments.get("pattern") {
        Some(value) if !crate::runtime::live_control::py_falsy(value) => {
            crate::runtime::live_control::py_str(value)
        }
        _ => String::new(),
    });
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let rc = engine.rc();
    if rc.rules_discovery_enabled
        && engine.with_state_host(|s| s.discovered_rules.is_empty())
        && let Some(host) = engine.host().filter(|host| host.has_attr("rule_files"))
    {
        let (files, roots) = host.host_rule_file_tuples(cx)?;
        if !files.is_empty() {
            let discovered =
                crate::runtime::rules_activation::discover_agents_md(&files, &rc, &roots);
            engine.with_state_host(|s| s.discovered_rules = discovered);
        }
    }
    Ok(engine.with_state_host(|s| {
        let before = s.active_rule_paths.clone();
        s.active_rule_paths = crate::runtime::rules_activation::activate_on_filesystem_touch(
            &path,
            &tool_call.name,
            &s.discovered_rules,
            &before,
            &rc,
            roles,
        );
        s.active_rule_paths
            .iter()
            .filter(|p| !before.contains(p))
            .cloned()
            .collect()
    }))
}

/// The fallback of `_count` (`query.py:13348`): `max(1, len(text) // 4)`.
const CHARS_PER_TOKEN_FALLBACK: i64 = 4;

/// The active rule bodies of the prompt (`query.py:2609-2618`): none while
/// rules discovery is off or the run has activated none, else
/// `bodies_for_prompt(discovered_rules, active_rule_paths, rc)`.
pub fn rule_bodies_for_prompt(engine: &QueryEngine) -> Result<Vec<String>, TurnError> {
    let rc = engine.rc();
    if !rc.rules_discovery_enabled {
        return Ok(Vec::new());
    }
    Ok(engine.with_state_host(|s| {
        if s.active_rule_paths.is_empty() {
            return Vec::new();
        }
        crate::runtime::rules_activation::bodies_for_prompt(
            &s.discovered_rules,
            &s.active_rule_paths,
            &rc,
        )
    }))
}

/// `_skill_loaded_bundles` (`query_engine.py:1824`): the skill bodies this
/// turn's user message triggered, rebuilt every turn. An engine slot (a
/// re-arm empties it, as the reference's `__init__` does).
#[derive(Debug, Default, Clone)]
#[non_exhaustive]
pub struct SkillLoadedBundles(pub Vec<crate::contracts::skills::SkillBundle>);

/// The source of `_COMMAND_NAME_PATTERN` (`query.py:13271`), compiled
/// case-insensitively (`re.IGNORECASE`).
pub const COMMAND_NAME_PATTERN_SOURCE: &str = r"<command-name>([^<\s][^<]*?)</command-name>";

/// `_COMMAND_NAME_PATTERN`.
static COMMAND_NAME_PATTERN: std::sync::LazyLock<crate::runtime::text_analysis::pyre::Regex> =
    std::sync::LazyLock::new(|| {
        crate::runtime::text_analysis::pyre::compile(COMMAND_NAME_PATTERN_SOURCE, true)
            .expect("the command-name pattern compiles")
    });

/// The opening tag every match of [`COMMAND_NAME_PATTERN`] starts with.
const COMMAND_NAME_OPEN: &[u8] = b"<command-name>";

/// Whether `user_text` can hold a match of [`COMMAND_NAME_PATTERN`]: it
/// carries the opening tag, in any case. The pattern's case folding maps no
/// character outside ASCII onto a letter of the tag (Unicode's only such
/// folds land on `k`, `s` and `å`), so an ASCII case-insensitive search for
/// it misses no match. Most turns carry no tag, and on them the pattern is
/// never compiled.
fn may_name_a_command(user_text: &str) -> bool {
    user_text
        .as_bytes()
        .windows(COMMAND_NAME_OPEN.len())
        .any(|window| window.eq_ignore_ascii_case(COMMAND_NAME_OPEN))
}

/// Every `<command-name>NAME</command-name>` of `user_text`, stripped, first
/// occurrence of each, in order (`query.py:13465-13475`).
fn command_names(user_text: &str) -> Vec<String> {
    if !may_name_a_command(user_text) {
        return Vec::new();
    }
    names_matched(user_text)
}

/// [`command_names`] without the tag check: the pattern over the whole text.
fn names_matched(user_text: &str) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for found in COMMAND_NAME_PATTERN.captures_iter(user_text) {
        // `name.strip()`: Python's whitespace.
        let normalised = found[1].trim_matches(char::is_whitespace).to_owned();
        if normalised.is_empty() || unique.contains(&normalised) {
            continue;
        }
        unique.push(normalised);
    }
    unique
}

/// `engine._skill_loaded_bundles = await _load_triggered_skill_bodies(engine,
/// engine.skills, engine.latest_user_message.text)` (`query.py:2619-2627`):
/// rebuilt every turn from this turn's user message.
pub async fn load_triggered_skill_bodies(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    let bundles = match engine.latest_user_message() {
        Some(latest) => {
            let store = cx.ports().skills.clone();
            triggered_skill_bodies(engine, cx, store, &latest.text()).await?
        }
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
pub async fn triggered_skill_bodies(
    engine: &QueryEngine,
    cx: &mut CallCx,
    store: std::sync::Arc<dyn crate::ports::stores::SkillStore>,
    user_text: &str,
) -> Result<Vec<crate::contracts::skills::SkillBundle>, TurnError> {
    let unique = command_names(user_text);
    if unique.is_empty() {
        return Ok(Vec::new());
    }
    let cap = usize::try_from(engine.rc().max_skills_per_run.max(0)).unwrap_or(usize::MAX);
    let mut out = Vec::new();
    for name in unique.into_iter().take(cap) {
        if let Some(bundle) = resolve_skill_bundle(engine, cx, &*store, &name).await? {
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
pub async fn resolve_skill_bundle(
    engine: &QueryEngine,
    cx: &mut CallCx,
    store: &dyn crate::ports::stores::SkillStore,
    skill_name: &str,
) -> Result<Option<crate::contracts::skills::SkillBundle>, TurnError> {
    use crate::ports::PortError;
    const LOG: &str = "protocore.runtime.query";
    let account_id = engine.config().account_id.clone();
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

#[cfg(test)]
mod tests {
    use super::{COMMAND_NAME_PATTERN, command_names, may_name_a_command, names_matched};

    /// The user messages of the pin's tests of the trigger loader.
    const PIN_MESSAGES: &[&str] = &[
        "run <command-name>release-prep</command-name>",
        "run <command-name>frontend-design</command-name> and \
         <command-name>scope-decoy</command-name>",
        "run <command-name>trigger-skill</command-name>",
    ];

    #[test]
    fn the_tag_check_changes_no_result_on_the_pin_messages() {
        for text in PIN_MESSAGES {
            assert!(!names_matched(text).is_empty(), "{text}");
            assert_eq!(command_names(text), names_matched(text), "{text}");
        }
    }

    #[test]
    fn the_tag_check_changes_no_result_on_random_messages() {
        // Pieces of the tag, its case and characters Unicode folds onto
        // ASCII letters, joined at random; each character's case flipped at
        // random.
        const PIECES: &[&str] = &[
            "<command-name>",
            "</command-name>",
            "<command-name",
            "command-name>",
            "</command",
            "<command",
            "-name>",
            "<",
            ">",
            "/",
            "-",
            " ",
            "\t",
            "\n",
            "\u{a0}",
            "a",
            "skill",
            "K",
            "\u{212a}",
            "\u{17f}",
            "\u{130}",
            "\u{131}",
            "\u{e9}",
            "<commandname>",
            "<command_name>",
        ];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % u64::try_from(bound).expect("small")).expect("small")
        };
        let mut matched = 0;
        for _ in 0..50_000 {
            let mut text = String::new();
            for _ in 0..next(14) {
                for c in PIECES[next(PIECES.len())].chars() {
                    if next(3) == 0 {
                        text.extend(c.to_uppercase());
                    } else {
                        text.push(c);
                    }
                }
            }
            let names = names_matched(&text);
            matched += usize::from(!names.is_empty());
            assert_eq!(command_names(&text), names, "{text:?}");
        }
        // The draw reaches the pattern's matches, not only its misses.
        assert!(matched > 200, "{matched} matching messages");
    }

    #[test]
    fn the_tag_check_misses_no_match_of_the_pattern() {
        for text in [
            "<command-name>deploy</command-name>",
            "run <COMMAND-NAME>a b </Command-Name> now",
            "<CoMmAnD-nAmE>x</command-name>",
            "<command-name><command-name>x</command-name>",
        ] {
            assert!(COMMAND_NAME_PATTERN.is_match(text), "{text}");
            assert!(may_name_a_command(text), "{text}");
        }
        for text in ["", "go", "<command-name", "command-name>x</command-name>"] {
            assert!(!may_name_a_command(text), "{text}");
            assert!(!COMMAND_NAME_PATTERN.is_match(text), "{text}");
        }
    }

    #[test]
    fn no_character_outside_ascii_folds_onto_the_tag() {
        // The pattern's `(?i)` matches a letter of the tag by its Unicode
        // case folds; were one outside ASCII, the ASCII tag check would miss
        // a match.
        let letters = regex::Regex::new(r"(?i)^[<>/\-acdemno]$").expect("compiles");
        for c in (0x80..=0x10_FFFF_u32).filter_map(char::from_u32) {
            assert!(!letters.is_match(c.encode_utf8(&mut [0; 4])), "{c:?}");
        }
    }
}
