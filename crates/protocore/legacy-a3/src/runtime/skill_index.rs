// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The skill catalogue block.
//!
//! A compact reminder listing every enabled skill for the account, built once
//! per run and placed in the static prefix of the system prompt so it stays
//! byte-stable across turns and the provider's prompt cache keeps its hit.
//!
//! The header is a format-level invariant. A bullet list reads to a model as a
//! directory index, and the next thing it does is try to open the files; the
//! block therefore states the call shape instead of listing names.

use crate::contracts::skills::SkillIndexEntry;

/// What the block says before it lists anything.
pub const SYSTEM_REMINDER_HEADER: &str = "Skills are tools, not files. There is no /workspace/.skills/ and Read/Glob/Bash cannot open a skill. To use one, call exactly Skill(skill=\"<name>\").";

pub fn wrap(lines: &[String]) -> String {
    let body = lines.join("\n");
    format!("<system-reminder>\n{SYSTEM_REMINDER_HEADER}\n\n{body}\n</system-reminder>")
}

/// The full block, one call shape and its description per skill.
pub fn full_lines(entries: &[SkillIndexEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| {
            let description = entry.description.trim();
            if description.is_empty() {
                format!("Skill(skill=\"{}\")", entry.name)
            } else {
                format!("Skill(skill=\"{}\") — {description}", entry.name)
            }
        })
        .collect()
}

/// The degraded block: call shapes only, still alphabetical.
pub fn name_only_lines(entries: &[SkillIndexEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| format!("Skill(skill=\"{}\")", entry.name))
        .collect()
}

/// Order the entries the way the block lists them.
pub fn ordered(entries: &[SkillIndexEntry]) -> Vec<SkillIndexEntry> {
    let mut ordered = entries.to_vec();
    ordered.sort_by(|a, b| a.name.cmp(&b.name));
    ordered
}

/// The block as it stands before the budget is consulted.
pub fn render_full(entries: &[SkillIndexEntry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    wrap(&full_lines(entries))
}

/// The block the run falls back to when the full one does not fit.
pub fn render_names_only(entries: &[SkillIndexEntry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    wrap(&name_only_lines(entries))
}

/// The room the catalogue is allowed, derived from the model's window.
///
/// Floored at zero, so a negative ratio reads as "no room" rather than as an
/// upside-down budget.
pub fn derive_skill_index_budget_tokens(
    model_context_window: i64,
    skill_index_budget_ratio: f64,
) -> i64 {
    std::cmp::max(
        0,
        (model_context_window as f64 * skill_index_budget_ratio) as i64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, description: &str) -> SkillIndexEntry {
        SkillIndexEntry {
            id: format!("id-{name}"),
            name: name.to_string(),
            description: description.to_string(),
            enabled: true,
        }
    }

    #[test]
    fn no_entries_render_as_nothing() {
        assert_eq!(render_full(&[]), "");
        assert_eq!(render_names_only(&[]), "");
    }

    #[test]
    fn the_block_is_alphabetical_and_states_the_call_shape() {
        let entries = ordered(&[entry("beta", "second"), entry("alpha", "first")]);
        let block = render_full(&entries);
        let alpha = block.find("alpha").expect("alpha listed");
        let beta = block.find("beta").expect("beta listed");
        assert!(alpha < beta);
        assert!(block.contains("Skill(skill=\"alpha\") — first"));
        assert!(block.starts_with("<system-reminder>"));
        assert!(block.ends_with("</system-reminder>"));
    }

    #[test]
    fn an_empty_description_leaves_the_call_shape_alone() {
        let entries = ordered(&[entry("alpha", "   ")]);
        assert!(render_full(&entries).contains("Skill(skill=\"alpha\")\n"));
    }

    #[test]
    fn the_degraded_block_keeps_only_the_call_shapes() {
        let entries = ordered(&[entry("alpha", "first")]);
        let block = render_names_only(&entries);
        assert!(block.contains("Skill(skill=\"alpha\")"));
        assert!(!block.contains("first"));
    }

    #[test]
    fn the_budget_is_a_share_of_the_window_floored_at_zero() {
        assert_eq!(derive_skill_index_budget_tokens(200_000, 0.01), 2_000);
        assert_eq!(derive_skill_index_budget_tokens(200_000, -1.0), 0);
        assert_eq!(derive_skill_index_budget_tokens(0, 0.01), 0);
    }
}
