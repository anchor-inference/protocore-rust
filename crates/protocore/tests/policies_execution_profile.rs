// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `runtime/execution_profile.py` at the pin: the plan profile as a mask over
//! a tool-visibility policy.

#[path = "policies/log_capture.rs"]
pub mod log_capture;

use std::collections::BTreeSet;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::tool_roles::{ToolRole, ToolRoleMap};
use protocore::runtime::execution_profile::{
    apply_execution_profile, parse_csv_names, plan_forbids, write_class,
};

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

fn rc(enabled: bool, tools: &str) -> LoopConstants {
    LoopConstants {
        execution_profile_plan_enabled: enabled,
        execution_profile_plan_tools: tools.to_owned(),
        ..LoopConstants::default()
    }
}

fn roles() -> ToolRoleMap {
    ToolRoleMap::declare(
        [
            ("Read".to_owned(), vec![ToolRole::ReadsPath]),
            ("Write".to_owned(), vec![ToolRole::WritesPath]),
            ("Bash".to_owned(), vec![ToolRole::RunsShell]),
            ("Plan".to_owned(), vec![ToolRole::RecordsPlan]),
        ],
        Vec::<(
            protocore::contracts::tool_roles::ToolArgumentSlot,
            Vec<String>,
        )>::new(),
    )
}

fn policy(
    visible: &[&str],
    blocked: &[&str],
    pinned: &[&str],
    forced: &[&str],
) -> ToolVisibilityPolicy {
    ToolVisibilityPolicy {
        visible: set(visible),
        blocked: set(blocked),
        run_disabled: Default::default(),
        pinned: set(pinned),
        forced_pinned: set(forced),
    }
}

#[test]
fn parse_csv_names_strips_and_drops_empty_parts() {
    assert_eq!(parse_csv_names(" a, b ,,c ,"), set(&["a", "b", "c"]));
    assert_eq!(parse_csv_names(""), set(&[]));
    assert_eq!(parse_csv_names(" , "), set(&[]));
}

#[test]
fn write_class_is_the_names_with_a_state_changing_role() {
    assert_eq!(write_class(&roles()), set(&["Write", "Bash", "Plan"]));
    assert_eq!(write_class(&ToolRoleMap::default()), set(&[]));
}

#[test]
fn the_policy_is_unchanged_while_the_flag_is_off() {
    let p = policy(&["x"], &["y"], &["z"], &["w"]);
    assert_eq!(
        apply_execution_profile(&p, "plan", &rc(false, "Read"), &roles()),
        p
    );
}

#[test]
fn the_policy_is_unchanged_for_a_profile_other_than_plan() {
    let p = policy(&["x"], &[], &[], &[]);
    assert_eq!(
        apply_execution_profile(&p, "deep", &rc(true, "Read"), &roles()),
        p
    );
    assert_eq!(
        apply_execution_profile(&p, "", &rc(true, "Read"), &roles()),
        p
    );
}

#[test]
fn an_empty_visible_set_becomes_the_allowlist() {
    let got = apply_execution_profile(
        &ToolVisibilityPolicy::default(),
        "plan",
        &rc(true, "Read, Grep"),
        &roles(),
    );
    assert_eq!(got.visible, set(&["Read", "Grep"]));
}

#[test]
fn a_non_empty_visible_set_is_intersected_with_the_allowlist() {
    let got = apply_execution_profile(
        &policy(&["Read", "Write", "Other"], &[], &[], &[]),
        "plan",
        &rc(true, "Read,Grep"),
        &roles(),
    );
    assert_eq!(got.visible, set(&["Read"]));
}

#[test]
fn a_visible_set_with_no_allowed_name_is_left_empty() {
    let got = apply_execution_profile(
        &policy(&["Write"], &[], &[], &[]),
        "plan",
        &rc(true, "Read"),
        &roles(),
    );
    assert!(got.visible.is_empty());
}

#[test]
fn blocked_gains_the_writing_tools_the_allowlist_does_not_name() {
    let got = apply_execution_profile(
        &policy(&[], &["Old"], &[], &[]),
        "plan",
        &rc(true, "Read,Plan"),
        &roles(),
    );
    assert_eq!(got.blocked, set(&["Old", "Write", "Bash"]));
}

#[test]
fn pinned_keeps_a_visible_name_and_drops_a_writing_one_outside_it() {
    // visible = {Read}; pinned names Read (visible), Write (writing, not
    // visible) and Misc (not writing: it stays reachable).
    let got = apply_execution_profile(
        &policy(&[], &[], &["Read", "Write", "Misc"], &[]),
        "plan",
        &rc(true, "Read"),
        &roles(),
    );
    assert_eq!(got.pinned, set(&["Read", "Misc"]));
}

#[test]
fn a_pinned_writing_tool_that_is_allowed_is_kept() {
    let got = apply_execution_profile(
        &policy(&[], &[], &["Plan"], &[]),
        "plan",
        &rc(true, "Read,Plan"),
        &roles(),
    );
    assert_eq!(got.pinned, set(&["Plan"]));
}

#[test]
fn forced_pinned_loses_a_writing_name_outside_the_allowlist_only() {
    let got = apply_execution_profile(
        &policy(&[], &[], &[], &["Write", "Plan", "Misc", "Read"]),
        "plan",
        &rc(true, "Read,Plan"),
        &roles(),
    );
    assert_eq!(got.forced_pinned, set(&["Plan", "Misc", "Read"]));
}

#[test]
fn an_undeclared_role_map_masks_nothing_by_role_and_says_so() {
    let (got, records) = log_capture::capture(|| {
        apply_execution_profile(
            &policy(&[], &["B"], &["P"], &["F"]),
            "plan",
            &rc(true, "Read"),
            &ToolRoleMap::default(),
        )
    });
    assert_eq!(got.blocked, set(&["B"]));
    assert_eq!(got.visible, set(&["Read"]));
    assert_eq!(got.pinned, set(&["P"]));
    assert_eq!(got.forced_pinned, set(&["F"]));
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].target, "protocore.runtime.execution_profile");
    assert_eq!(records[0].level, "WARN");
    assert_eq!(
        records[0].message,
        "execution profile 'plan' is masking a surface whose role map declares no \
         state-changing tool; nothing is withheld by role"
    );
}

#[test]
fn a_declared_role_map_logs_nothing() {
    let (_, records) = log_capture::capture(|| {
        apply_execution_profile(
            &ToolVisibilityPolicy::default(),
            "plan",
            &rc(true, "Read"),
            &roles(),
        )
    });
    assert!(records.is_empty());
}

#[test]
fn the_defaults_of_the_flag_and_the_allowlist_are_the_pins() {
    let rc = LoopConstants::default();
    assert!(!rc.execution_profile_plan_enabled);
    assert_eq!(
        rc.execution_profile_plan_tools,
        "Read,Glob,Grep,WebFetch,AskUser"
    );
}

#[test]
fn plan_forbids_names_outside_the_allowlist_under_the_plan_profile() {
    let on = rc(true, "Read, Grep");
    assert!(plan_forbids("Write", "plan", &on));
    assert!(!plan_forbids("Read", "plan", &on));
    assert!(!plan_forbids("Grep", "plan", &on));
    assert!(!plan_forbids("Write", "deep", &on));
    assert!(!plan_forbids("Write", "plan", &rc(false, "Read")));
}
