// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The forced-tool slot of a request (`choose_forced_tool_slot`): who wins
//! it, and that it only ever names a tool the request advertises.

#[path = "integration/harness.rs"]
pub mod harness;

use harness::rig;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::forced_terminal;
use protocore::runtime::longfile_convergence::{self, LongfileState};
use protocore::runtime::query::terminal::{ForcedToolSlot, choose_forced_tool_slot};
use protocore::runtime::query_engine::QueryEngine;

fn declare_terminal(engine: &QueryEngine, tool: &str) {
    let mut config = (*engine.config()).clone();
    config.expected_terminal_tool = Some(tool.to_string());
    engine.set_config(config);
}

async fn slot(engine: &QueryEngine, advertised: &[&str]) -> ForcedToolSlot {
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    let names: Vec<String> = advertised.iter().map(|s| s.to_string()).collect();
    choose_forced_tool_slot(engine, &cx, &names).await.unwrap()
}

#[tokio::test]
async fn nothing_forced_leaves_the_slot_empty() {
    let rig = rig();
    assert_eq!(
        slot(&rig.engine, &["Read"]).await,
        ForcedToolSlot::default()
    );
}

#[tokio::test]
async fn a_forced_terminal_call_names_the_advertised_terminal_tool() {
    let rig = rig();
    declare_terminal(&rig.engine, "Finalize");
    forced_terminal::arm(&rig.engine);
    forced_terminal::set_request_mode(&rig.engine, Some(forced_terminal::MODE_TERMINAL)).unwrap();
    let got = slot(&rig.engine, &["Read", "tool:Finalize"]).await;
    assert_eq!(got.forced_tool_choice.as_deref(), Some("tool:Finalize"));
    assert!(!got.tool_choice_required);
    assert_eq!(
        got.forced_terminal_mode.as_deref(),
        Some(forced_terminal::MODE_TERMINAL)
    );
    assert_eq!(forced_terminal::attempts_spent(&rig.engine), 0);
}

#[tokio::test]
async fn the_any_tool_mode_requires_a_call_without_naming_one() {
    let rig = rig();
    declare_terminal(&rig.engine, "Finalize");
    forced_terminal::arm(&rig.engine);
    forced_terminal::set_request_mode(&rig.engine, Some(forced_terminal::MODE_ANY_TOOL)).unwrap();
    let got = slot(&rig.engine, &["Finalize"]).await;
    assert_eq!(got.forced_tool_choice, None);
    assert!(got.tool_choice_required);
}

#[tokio::test]
async fn an_unadvertised_terminal_tool_spends_the_bound() {
    let rig = rig();
    declare_terminal(&rig.engine, "Finalize");
    forced_terminal::arm(&rig.engine);
    forced_terminal::set_request_mode(&rig.engine, Some(forced_terminal::MODE_ANY_TOOL)).unwrap();
    let got = slot(&rig.engine, &["Read"]).await;
    assert_eq!(got.forced_tool_choice, None);
    assert!(!got.tool_choice_required);
    assert!(forced_terminal::exhausted(&rig.engine));
    assert_eq!(
        forced_terminal::request_mode(&rig.engine).as_deref(),
        Some(forced_terminal::MODE_TERMINAL)
    );
}

#[tokio::test]
async fn a_convergence_hint_is_taken_only_when_the_surface_offers_it() {
    let rig = rig();
    rig.engine
        .slots()
        .with_unwitnessed(|s: &mut LongfileState| s.set_force_next_tool("AppendFile"));
    let got = slot(&rig.engine, &["Read"]).await;
    assert_eq!(got.forced_tool_choice, None);
    let kept = longfile_convergence::with_state(&rig.engine, |s, _, _| {
        s.peek_force_next_tool().map(str::to_string)
    });
    assert_eq!(kept.as_deref(), Some("AppendFile"), "the hint waits");
    let got = slot(&rig.engine, &["Read", "AppendFile"]).await;
    assert_eq!(got.forced_tool_choice.as_deref(), Some("AppendFile"));
    let kept = longfile_convergence::with_state(&rig.engine, |s, _, _| {
        s.peek_force_next_tool().map(str::to_string)
    });
    assert_eq!(kept, None, "taken exactly once");
}
