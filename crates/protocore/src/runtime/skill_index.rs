// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/skill_index.py @ 5e0f073.
//!
//! The skill catalogue: a compact `<system-reminder>` block listing every
//! enabled skill (name and one-line description), built once per run and
//! placed in the static prefix of the system prompt so it stays byte-stable
//! across turns.
//!
//! The token counter is the caller's (`async def count(text) -> int`), so
//! the render is split where the reference awaits it: [`CatalogRender`] says
//! whether the full block is already the answer or has to be counted first,
//! and [`CatalogRender::settle`] takes the count.

use crate::contracts::skills::SkillIndexEntry;

/// `SYSTEM_REMINDER_HEADER`: what the block says before it lists anything.
pub const SYSTEM_REMINDER_HEADER: &str = "Skills are tools, not files. There is no \
/workspace/.skills/ and Read/Glob/Bash cannot open a skill. To use one, call exactly \
Skill(skill=\"<name>\").";

/// `_wrap(lines)` (`skill_index.py:32-40`).
pub fn wrap(lines: &[String]) -> String {
    let body = lines.join("\n");
    format!("<system-reminder>\n{SYSTEM_REMINDER_HEADER}\n\n{body}\n</system-reminder>")
}

/// `str.strip()` with no argument: Python's whitespace, which is what
/// `char::is_whitespace` means for every code point but the four ASCII
/// separators Python also strips (`\x1c`-`\x1f`).
pub fn py_strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

/// `sorted(entries, key=lambda e: e.name)`: a stable sort by code point.
pub fn ordered(entries: &[SkillIndexEntry]) -> Vec<&SkillIndexEntry> {
    let mut ordered: Vec<&SkillIndexEntry> = entries.iter().collect();
    ordered.sort_by(|a, b| a.name.cmp(&b.name));
    ordered
}

/// The full lines (`skill_index.py:64-71`).
fn full_lines(ordered: &[&SkillIndexEntry]) -> Vec<String> {
    ordered
        .iter()
        .map(|entry| {
            let description = py_strip(&entry.description);
            if description.is_empty() {
                format!("Skill(skill=\"{}\")", entry.name)
            } else {
                format!("Skill(skill=\"{}\") — {description}", entry.name)
            }
        })
        .collect()
}

/// The degraded lines: call shapes only, still alphabetical
/// (`skill_index.py:80-82`).
fn names_only(ordered: &[&SkillIndexEntry]) -> Vec<String> {
    ordered
        .iter()
        .map(|entry| format!("Skill(skill=\"{}\")", entry.name))
        .collect()
}

/// Where `render_skills_catalog` stands before the counter is awaited.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CatalogRender {
    /// The answer, with no count needed: `""` for no entries, the full block
    /// for an unbounded budget (`budget_tokens <= 0`).
    Done(String),
    /// The full block has to be counted: `token_counter(full)` is awaited and
    /// handed to [`CatalogRender::settle`].
    Count {
        /// The full catalogue block.
        full: String,
        /// The block of skill names only, used when the full one does not fit.
        names_only: String,
        /// The budget the block must fit, in tokens.
        budget_tokens: i64,
    },
}

impl CatalogRender {
    /// The first part of `render_skills_catalog` (`skill_index.py:43-75`).
    pub fn start(entries: &[SkillIndexEntry], budget_tokens: i64) -> Self {
        let ordered = ordered(entries);
        if ordered.is_empty() {
            return Self::Done(String::new());
        }
        let full = wrap(&full_lines(&ordered));
        if budget_tokens <= 0 {
            return Self::Done(full);
        }
        Self::Count {
            full,
            names_only: wrap(&names_only(&ordered)),
            budget_tokens,
        }
    }

    /// The text the counter is handed, when one is needed.
    pub fn to_count(&self) -> Option<&str> {
        match self {
            Self::Done(_) => None,
            Self::Count { full, .. } => Some(full),
        }
    }

    /// The budget the count is compared with (`None` when no count is needed).
    pub fn budget_tokens(&self) -> Option<i64> {
        match self {
            Self::Done(_) => None,
            Self::Count { budget_tokens, .. } => Some(*budget_tokens),
        }
    }

    /// The block, given whether the counter's answer for the full one is
    /// within the budget (`await token_counter(full_block) <= budget_tokens`,
    /// `skill_index.py:77-83`); ignored for [`CatalogRender::Done`]. The
    /// comparison is the caller's because the counter's answer is the
    /// caller's object.
    pub fn settle(self, fits_budget: bool) -> String {
        match self {
            Self::Done(block) => block,
            Self::Count {
                full, names_only, ..
            } => {
                if fits_budget {
                    full
                } else {
                    names_only
                }
            }
        }
    }

    /// `count <= budget_tokens` for an integer count.
    pub fn fits(&self, count: i64) -> bool {
        self.budget_tokens().is_none_or(|budget| count <= budget)
    }
}

/// `derive_skill_index_budget_tokens` (`skill_index.py:88-99`):
/// `max(0, int(model_context_window * skill_index_budget_ratio))`.
///
/// `int()` truncates toward zero and refuses a non-finite product
/// (`OverflowError` for infinity, `ValueError` for NaN); the refusal is the
/// error this returns, with the reference's message.
pub fn derive_skill_index_budget_tokens(
    model_context_window: i64,
    skill_index_budget_ratio: f64,
) -> Result<i64, NonFiniteBudget> {
    let product = model_context_window as f64 * skill_index_budget_ratio;
    if product.is_nan() {
        return Err(NonFiniteBudget::Nan);
    }
    if product.is_infinite() {
        return Err(NonFiniteBudget::Infinite);
    }
    // A finite product beyond i64 saturates; the reference's int is unbounded,
    // and every such value is far past any window.
    Ok((product.trunc() as i64).max(0))
}

/// Why `int(product)` refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonFiniteBudget {
    /// `ValueError: cannot convert float NaN to integer`.
    Nan,
    /// `OverflowError: cannot convert float infinity to integer`.
    Infinite,
}

impl NonFiniteBudget {
    /// The reference's message.
    pub fn message(self) -> &'static str {
        match self {
            Self::Nan => "cannot convert float NaN to integer",
            Self::Infinite => "cannot convert float infinity to integer",
        }
    }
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
    fn no_entries_render_as_nothing_whatever_the_budget() {
        assert_eq!(
            CatalogRender::start(&[], 10),
            CatalogRender::Done(String::new())
        );
        assert_eq!(
            CatalogRender::start(&[], 0),
            CatalogRender::Done(String::new())
        );
    }

    #[test]
    fn the_block_is_alphabetical_and_states_the_call_shape() {
        let render =
            CatalogRender::start(&[entry("beta", " second\n"), entry("alpha", "first")], 0);
        let CatalogRender::Done(block) = render else {
            panic!("an unbounded budget needs no count");
        };
        assert_eq!(
            block,
            format!(
                "<system-reminder>\n{SYSTEM_REMINDER_HEADER}\n\nSkill(skill=\"alpha\") — first\n\
                 Skill(skill=\"beta\") — second\n</system-reminder>"
            )
        );
    }

    #[test]
    fn a_blank_description_leaves_the_call_shape_alone() {
        let CatalogRender::Done(block) = CatalogRender::start(&[entry("alpha", " \u{1f}\t ")], -1)
        else {
            panic!("a negative budget is unbounded");
        };
        assert!(block.contains("\n\nSkill(skill=\"alpha\")\n</system-reminder>"));
    }

    #[test]
    fn a_count_over_the_budget_degrades_to_names_and_at_the_budget_does_not() {
        let start = CatalogRender::start(&[entry("alpha", "first")], 5);
        assert!(start.to_count().is_some_and(|t| t.contains("first")));
        assert!(start.fits(5) && !start.fits(6));
        assert!(start.clone().settle(true).contains("first"));
        let degraded = start.settle(false);
        assert!(degraded.contains("Skill(skill=\"alpha\")"));
        assert!(!degraded.contains("first"));
    }

    #[test]
    fn the_budget_is_a_truncated_share_of_the_window_floored_at_zero() {
        assert_eq!(derive_skill_index_budget_tokens(200_000, 0.01), Ok(2_000));
        assert_eq!(derive_skill_index_budget_tokens(999, 0.01), Ok(9));
        assert_eq!(derive_skill_index_budget_tokens(200_000, -1.0), Ok(0));
        assert_eq!(
            derive_skill_index_budget_tokens(1, f64::NAN),
            Err(NonFiniteBudget::Nan)
        );
        assert_eq!(
            derive_skill_index_budget_tokens(1, f64::INFINITY),
            Err(NonFiniteBudget::Infinite)
        );
    }
}
