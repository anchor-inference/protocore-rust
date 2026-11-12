// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The output cap's salvage primitives of a truncated write
//! (`TruncationSalvage` of `_CORE_TURN_POLICIES`, `query.py:13820-13831`).

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::{ToolCall, ToolDefinition};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::Tool;
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use protocore::runtime::longfile_convergence::LongfileState;
use protocore::runtime::query::dispatch::RoundState;
use protocore::runtime::query::terminal::{
    build_truncation_chunk_recovery_text, lowered_header_budget, truncated_call_paths,
    truncation_salvage,
};
use protocore::runtime::query_engine::QueryEngine;
use serde_json::{Map, Value, json};

struct WriteTool;

impl Tool for WriteTool {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Write".into())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Write",
            "description": "Write a file",
            "parameters": {"type": "object", "properties": {}, "required": ["path", "content"]},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        _: protocore::ports::contract::ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, protocore::ports::contract::ToolResult> {
        ready(Err(PortError::exception(
            ["builtins.NotImplementedError"],
            "unused",
        )))
    }
}

fn configured(rc: LoopConstants) -> (QueryEngine, CallCx) {
    let rig = harness::rig();
    let mut config = (*rig.engine.config()).clone();
    config.tool_roles = ToolRoleMap::declare(
        [("Write".to_owned(), vec![ToolRole::WritesPath])],
        [(ToolArgumentSlot::Path, vec!["path".to_owned()])],
    );
    config.rc = Arc::new(rc);
    rig.engine.set_config(config);
    let (drive, _pull) = NativeDrive::open();
    let cx = rig.engine.call_cx(drive, DriveId::next());
    cx.ports().tools.register(&cx, Arc::new(WriteTool)).unwrap();
    (rig.engine, cx)
}

fn call(name: &str, arguments: Value) -> ToolCall {
    serde_json::from_value(json!({"id": "c1", "name": name, "arguments": arguments})).unwrap()
}

#[test]
fn the_header_budget_falls_per_prompt_to_its_floor() {
    let rc = LoopConstants {
        write_chunk_token_budget: 4000,
        truncation_chunk_recovery_repeat_budget_divisor: 2,
        truncation_chunk_recovery_min_chunk_token_budget: 900,
        ..LoopConstants::default()
    };
    assert_eq!(lowered_header_budget(&rc, 0), 4000);
    assert_eq!(lowered_header_budget(&rc, 1), 2000);
    assert_eq!(lowered_header_budget(&rc, 2), 1000);
    assert_eq!(lowered_header_budget(&rc, 3), 900);
}

#[test]
fn a_cut_write_gets_the_chunk_protocol_and_a_smaller_header_each_time() {
    let rc = LoopConstants {
        write_chunk_token_budget: 4000,
        truncation_chunk_recovery_repeat_budget_divisor: 2,
        truncation_chunk_recovery_min_chunk_token_budget: 100,
        ..LoopConstants::default()
    };
    let (engine, cx) = configured(rc);
    let cut = call("Write", json!({"path": "big.md"}));
    let first =
        build_truncation_chunk_recovery_text(&engine, &cx, std::slice::from_ref(&cut)).unwrap();
    assert!(first.contains("big.md"), "{first}");
    assert!(first.contains("4000"), "{first}");
    let second =
        build_truncation_chunk_recovery_text(&engine, &cx, std::slice::from_ref(&cut)).unwrap();
    assert!(second.contains("2000"), "{second}");
    let counts = engine
        .slots()
        .with_unwitnessed(|r: &mut RoundState| r.truncation_recovery_prompt_counts.clone());
    assert_eq!(counts.get("big.md"), Some(&2));
    // Once a chunk landed: the full budget, and the counter is left alone.
    engine
        .slots()
        .with_unwitnessed(|r: &mut RoundState| r.mid_chunked_write_paths.insert("big.md".into()));
    let third = build_truncation_chunk_recovery_text(&engine, &cx, &[cut]).unwrap();
    assert!(third.contains("4000"), "{third}");
    let counts = engine
        .slots()
        .with_unwitnessed(|r: &mut RoundState| r.truncation_recovery_prompt_counts.clone());
    assert_eq!(counts.get("big.md"), Some(&2));
}

#[test]
fn an_unknown_placeholder_of_a_tenant_template_is_a_key_error() {
    let rc = LoopConstants {
        truncation_chunk_recovery_message_en: "{path} {nope}".into(),
        ..LoopConstants::default()
    };
    let (engine, cx) = configured(rc);
    let error =
        build_truncation_chunk_recovery_text(&engine, &cx, &[call("Write", json!({"path": "a"}))])
            .unwrap_err();
    assert!(error.raised().is_instance("builtins.KeyError"), "{error:?}");
}

#[test]
fn the_salvage_reads_the_driver_and_the_paths() {
    let (engine, cx) = configured(LoopConstants::default());
    let salvage = truncation_salvage(&engine);
    let turn = engine.turn_state();
    let calls = [
        call("Write", json!({"path": "a.md", "content": "partial"})),
        call("Write", json!({})),
        call("Write", json!({"path": "a.md"})),
    ];
    assert_eq!(
        truncated_call_paths(&engine, &calls),
        ["a.md", "the target file"]
    );
    assert_eq!(
        (salvage.state_path)(&cx, &*turn, &calls[1]).unwrap(),
        None,
        "never the placeholder"
    );
    assert_eq!((salvage.partial_content)(&calls[0]), "partial");
    assert!(!(salvage.is_content_mutation)(&cx, &*turn, &calls[0]).unwrap());
    assert!((salvage.is_content_mutation)(&cx, &*turn, &calls[2]).unwrap());
    assert_eq!(
        (salvage.driver_enabled)(&cx, &*turn).unwrap(),
        engine.rc().longfile_convergence_enabled
    );
    assert!(
        (salvage.chunkable_names)(&cx, &*turn)
            .unwrap()
            .contains("Write")
    );
    (salvage.note_truncated)(&cx, &*turn, Some("a.md")).unwrap();
    let noted = engine
        .slots()
        .with_unwitnessed(|s: &mut LongfileState| s.truncated_paths.contains("a.md"));
    assert_eq!(noted, engine.rc().longfile_convergence_enabled);
}
