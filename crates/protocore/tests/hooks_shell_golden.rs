// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The default shell safety policy against the decisions of the pinned
//! reference (`export/gate/golden/shell_safety.jsonl`, written by
//! `export/gate/golden_cases/shell_safety.py`): the pin's own test commands,
//! dangerous commands taken apart by quoting, substitutions, variables,
//! `$IFS`, whitespace and look-alike letters, and random token sequences.
//! The reference interpreter and the three of its matrix answered the corpus
//! alike, so every table of the crate replays the one file. Every decision
//! must be the pin's: the verdict, the reason and the pattern.

use protocore::safety::shell::deny_patterns;
use protocore::safety::{DefaultShellSafetyPolicy, ShellPolicyVerdict};
use serde_json::Value;

const GOLDEN: &str = include_str!("../../../export/gate/golden/shell_safety.jsonl");

#[test]
fn every_decision_of_the_pin_is_the_crates_in_every_table() {
    let patterns = deny_patterns();
    let cases: Vec<(String, Option<usize>)> = GOLDEN
        .lines()
        .map(|line| {
            let case: Value = serde_json::from_str(line).expect("a golden line is JSON");
            let command = case["command"].as_str().expect("command").to_string();
            let rule = case["rule"]
                .as_u64()
                .map(|r| usize::try_from(r).expect("index"));
            (command, rule)
        })
        .collect();
    assert!(cases.len() > 15_000, "the corpus is there: {}", cases.len());
    let denied = cases.iter().filter(|(_, rule)| rule.is_some()).count();
    assert!(denied > 5_000 && denied < cases.len() - 5_000);

    let pythons: Vec<&str> = DefaultShellSafetyPolicy::pythons().collect();
    assert_eq!(pythons, ["3.14", "3.12", "3.13", "3.15"]);
    for python in pythons {
        let policy = DefaultShellSafetyPolicy::for_python(python).expect("a table");
        let mut wrong = Vec::new();
        for (command, rule) in &cases {
            let got = policy.evaluate(command);
            let want_ok = match rule {
                None => {
                    got.verdict == ShellPolicyVerdict::Allow
                        && got.reason.is_empty()
                        && got.matched_pattern.is_empty()
                }
                Some(rule) => {
                    let (pattern, reason) = patterns[*rule];
                    got.verdict == ShellPolicyVerdict::Deny
                        && got.reason == reason
                        && got.matched_pattern == pattern
                }
            };
            if !want_ok {
                wrong.push(format!("{command:?}: pin {rule:?}, crate {got:?}"));
            }
        }
        assert!(
            wrong.is_empty(),
            "python {python}: {} of {} decisions differ from the pin's, e.g.\n{}",
            wrong.len(),
            cases.len(),
            wrong
                .iter()
                .take(20)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
