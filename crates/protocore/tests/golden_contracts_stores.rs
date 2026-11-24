// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The store contracts against the reference's answers.
//!
//! `export/gate/golden/contracts_stores.jsonl` is written by
//! `export/gate/golden_cases/contracts_stores.py` from the pinned checkout:
//! each line is a question with the reference's answer. Every line is asked
//! here of the translation, and every disagreement is reported at once.
//! Dumps and error lists are compared as JSON text, so key order and the
//! difference between `1` and `1.0` count.

use protocore::contracts::agent_dispatch::{AgentDispatchError, SubagentNotFoundError};
use protocore::contracts::background::{
    AgentRef, BACKGROUND_TERMINAL_STATUSES, TaskKind, TaskRecord, WorkSpec, describe_finished_task,
};
use protocore::contracts::blob::BlobStoreError;
use protocore::contracts::memory::{self, MemoryError, MemoryWriteVerdict, ScopeRef, StoreModel};
use protocore::contracts::search::{self, SearchError};
use protocore::contracts::session::SessionStoreError;
use protocore::contracts::skills::{self, SkillStoreError};
use protocore::contracts::todo::TodoStorageError;
use protocore::contracts::types::lax::document::{ValidationError, WireEnum};
use protocore::contracts::workspace::{self, WorkspaceError, WorkspaceScopeRef};
use serde_json::{Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/contracts_stores.jsonl"
));

fn text(value: &Value) -> String {
    protocore::json_utils::marker::to_string(value).unwrap()
}

/// What `model_validate_json` answers, as the golden line spells it.
fn outcome<T: StoreModel>(result: Result<T, ValidationError>) -> Value {
    match result {
        Ok(found) => json!({"ok": true, "dump": found.to_value()}),
        Err(error) => json!({"ok": false, "title": error.title, "errors": error.errors_value()}),
    }
}

fn validate(model: &str, input: &str) -> Value {
    match model {
        "ScopeRef" => outcome(memory::ScopeRef::from_json(input)),
        "MemoryProvenance" => outcome(memory::MemoryProvenance::from_json(input)),
        "MemoryRecord" => outcome(memory::MemoryRecord::from_json(input)),
        "MemoryWriteResult" => outcome(memory::MemoryWriteResult::from_json(input)),
        "MemoryHit" => outcome(memory::MemoryHit::from_json(input)),
        "MemoryWriteRequest" => outcome(memory::MemoryWriteRequest::from_json(input)),
        "MemoryWriteVerdict" => outcome(memory::MemoryWriteVerdict::from_json(input)),
        "WorkspaceScopeRef" => outcome(workspace::WorkspaceScopeRef::from_json(input)),
        "WorkspaceUnit" => outcome(workspace::WorkspaceUnit::from_json(input)),
        "WorkspaceWriteOutcome" => outcome(workspace::WorkspaceWriteOutcome::from_json(input)),
        "WorkspaceHit" => outcome(workspace::WorkspaceHit::from_json(input)),
        "IndexDoc" => outcome(search::IndexDoc::from_json(input)),
        "Hit" => outcome(search::Hit::from_json(input)),
        "SkillIndexEntry" => outcome(skills::SkillIndexEntry::from_json(input)),
        "SkillUpsertInput" => outcome(skills::SkillUpsertInput::from_json(input)),
        "SkillFileRef" => outcome(skills::SkillFileRef::from_json(input)),
        "SkillBundle" => outcome(skills::SkillBundle::from_json(input)),
        other => panic!("no model {other} in the translation"),
    }
}

fn constant(name: &str) -> Value {
    match name {
        "memory.DEFAULT_RECALL_SCOPES" => json!(memory::DEFAULT_RECALL_SCOPES.map(|s| s.value())),
        "memory.MEMORY_KINDS" => json!(memory::MEMORY_KINDS),
        "memory.MEMORY_SOURCE_KINDS" => json!(memory::MEMORY_SOURCE_KINDS),
        "memory.MEMORY_BLOCKED_PLACEHOLDER" => json!(memory::MEMORY_BLOCKED_PLACEHOLDER),
        "workspace.DEFAULT_WORKSPACE_LIFECYCLE" => {
            json!(workspace::DEFAULT_WORKSPACE_LIFECYCLE.value())
        }
        "workspace._WORKSPACE_CONTENT_B64_PREFIX" => json!(workspace::WORKSPACE_CONTENT_B64_PREFIX),
        "background.BACKGROUND_TERMINAL_STATUSES" => {
            let mut statuses = BACKGROUND_TERMINAL_STATUSES.to_vec();
            statuses.sort_unstable();
            json!(statuses)
        }
        "background.TaskKind" => json!(TaskKind::ALL.map(TaskKind::as_str)),
        "skills.SKILL_ENTRY_PATH" => json!(skills::SKILL_ENTRY_PATH),
        "skills.SKILL_ENTRY_MIME_TYPE" => json!(skills::SKILL_ENTRY_MIME_TYPE),
        other => panic!("no constant {other} in the translation"),
    }
}

fn enum_members(name: &str) -> Value {
    fn pairs<E: WireEnum>(name_of: impl Fn(E) -> String) -> Value {
        json!(
            E::MEMBERS
                .iter()
                .map(|m| json!([name_of(*m), m.value()]))
                .collect::<Vec<_>>()
        )
    }
    match name {
        "MemoryScope" => pairs::<memory::MemoryScope>(|m| m.member_name().to_string()),
        "MemoryWriteDecision" => pairs::<memory::MemoryWriteDecision>(|m| m.value().to_string()),
        "WorkspaceScope" => pairs::<workspace::WorkspaceScope>(|m| m.value().to_string()),
        "WorkspaceLifecycle" => pairs::<workspace::WorkspaceLifecycle>(|m| m.value().to_string()),
        "WorkspaceWriteDecision" => {
            pairs::<workspace::WorkspaceWriteDecision>(|m| m.value().to_string())
        }
        other => panic!("no enumeration {other} in the translation"),
    }
}

fn lineage(name: &str) -> &'static [&'static str] {
    let m = String::new;
    match name {
        "MemoryError" => MemoryError::Other(m()).lineage(),
        "MemoryNotFoundError" => MemoryError::NotFound(m()).lineage(),
        "MemoryStoreUnavailableError" => MemoryError::StoreUnavailable(m()).lineage(),
        "MemoryConflictError" => MemoryError::Conflict(m()).lineage(),
        "WorkspaceError" => WorkspaceError::Other(m()).lineage(),
        "WorkspaceNotFoundError" => WorkspaceError::NotFound(m()).lineage(),
        "WorkspacePathError" => WorkspaceError::Path(m()).lineage(),
        "WorkspaceQuotaExceededError" => WorkspaceError::QuotaExceeded(m()).lineage(),
        "WorkspaceStoreUnavailableError" => WorkspaceError::StoreUnavailable(m()).lineage(),
        "WorkspaceConflictError" => WorkspaceError::Conflict(m()).lineage(),
        "BlobStoreError" => BlobStoreError::Other(m()).lineage(),
        "BlobNotFoundError" => BlobStoreError::NotFound(m()).lineage(),
        "BlobStoreUnavailableError" => BlobStoreError::Unavailable(m()).lineage(),
        "SearchError" => SearchError(m()).lineage(),
        "SessionStoreError" => SessionStoreError::Other(m()).lineage(),
        "SessionNotFoundError" => SessionStoreError::NotFound(m()).lineage(),
        "SkillStoreError" => SkillStoreError::Other(m()).lineage(),
        "SkillNotFoundError" => SkillStoreError::NotFound(m()).lineage(),
        "SkillConflictError" => SkillStoreError::Conflict(m()).lineage(),
        "TodoStorageError" => TodoStorageError(m()).lineage(),
        "AgentDispatchError" => AgentDispatchError::Other(m()).lineage(),
        "SubagentNotFoundError" => {
            AgentDispatchError::from(SubagentNotFoundError::new(m())).lineage()
        }
        other => panic!("no error class {other} in the translation"),
    }
}

fn opt_string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

fn opt_object(value: &Value) -> Option<serde_json::Map<String, Value>> {
    value.as_object().cloned()
}

fn verdict(how: &str, kwargs: &Value) -> Value {
    match how {
        "allow" => outcome(MemoryWriteVerdict::allow(
            opt_string(&kwargs["kind"]),
            opt_object(&kwargs["metadata"]),
            kwargs["source_refs"].as_array().map(|refs| {
                refs.iter()
                    .filter_map(|r| r.as_str().map(str::to_string))
                    .collect()
            }),
            kwargs["salience"].as_f64(),
            opt_object(&kwargs["result_metadata"]),
        )),
        "refuse" => outcome(MemoryWriteVerdict::refuse(
            kwargs["message"].as_str().unwrap(),
            opt_object(&kwargs["result_metadata"]),
        )),
        other => panic!("no verdict constructor {other}"),
    }
}

fn agent(value: &Value) -> Option<AgentRef> {
    value.as_object().map(|a| AgentRef {
        name: a["name"].as_str().unwrap().to_string(),
        child_run_id: a["child_run_id"].as_str().unwrap().to_string(),
    })
}

fn work_spec(kwargs: &Value) -> WorkSpec {
    let s = |key: &str| kwargs[key].as_str().unwrap_or_default().to_string();
    WorkSpec {
        session_id: s("session_id"),
        kind: kwargs["kind"]
            .as_str()
            .map_or(TaskKind::Command, |k| TaskKind::from_value(k).unwrap()),
        label: s("label"),
        tool_call_id: s("tool_call_id"),
        notify_on_finish: kwargs["notify_on_finish"].as_bool().unwrap_or(false),
        expected_seconds: kwargs["expected_seconds"].as_f64(),
        timeout_seconds: kwargs["timeout_seconds"].as_f64(),
        agent: agent(&kwargs["agent"]),
        owner_scope: s("owner_scope"),
    }
}

fn record_line(record: &TaskRecord) -> Value {
    json!({
        "asdict": record,
        "terminal": record.terminal(),
        "duration_seconds": record.duration_seconds(),
        "describe": describe_finished_task(record),
    })
}

/// The fields of the golden line that hold the reference's answer.
fn answer(line: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| line.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    )
}

/// The translation's answer to one golden line, and the reference's.
fn ask(line: &Value) -> (Value, Value) {
    let op = line["op"].as_str().unwrap();
    match op {
        "validate" => {
            let ours = validate(
                line["model"].as_str().unwrap(),
                line["input"].as_str().unwrap(),
            );
            (ours, answer(line, &["ok", "dump", "title", "errors"]))
        }
        "constant" => (
            constant(line["name"].as_str().unwrap()),
            line["value"].clone(),
        ),
        "enum" => (
            enum_members(line["name"].as_str().unwrap()),
            line["members"].clone(),
        ),
        "error_class" => (
            json!(lineage(line["name"].as_str().unwrap())),
            line["lineage"].clone(),
        ),
        "as_tuple" => {
            let input = &line["input"];
            let ours = match line["model"].as_str().unwrap() {
                "ScopeRef" => json!(ScopeRef::from_value(input).unwrap().as_tuple()),
                _ => json!(WorkspaceScopeRef::from_value(input).unwrap().as_tuple()),
            };
            (ours, line["result"].clone())
        }
        "verdict" => (
            verdict(line["how"].as_str().unwrap(), &line["kwargs"]),
            answer(line, &["ok", "dump", "title", "errors"]),
        ),
        "placeholder" => (
            json!(memory::blocked_memory_placeholder(
                line["text"].as_str().unwrap(),
                line["reason"].as_str()
            )),
            line["result"].clone(),
        ),
        "work_spec" => (json!(work_spec(&line["kwargs"])), line["asdict"].clone()),
        "minted" => {
            let record = TaskRecord::minted(
                line["task_id"].as_str().unwrap(),
                &work_spec(&line["kwargs"]),
            );
            (
                record_line(&record),
                answer(
                    line,
                    &["asdict", "terminal", "duration_seconds", "describe"],
                ),
            )
        }
        "task_record" => {
            let k = &line["kwargs"];
            let n = line["id"]
                .as_str()
                .unwrap()
                .trim_start_matches("task_record-");
            let s = |key: &str, default: &str| k[key].as_str().unwrap_or(default).to_string();
            let record = TaskRecord {
                kind: k["kind"]
                    .as_str()
                    .map_or(TaskKind::Command, |v| TaskKind::from_value(v).unwrap()),
                status: s("status", "pending"),
                label: s("label", ""),
                error: s("error", ""),
                started_at: k["started_at"].as_f64(),
                finished_at: k["finished_at"].as_f64(),
                exit_code: k["exit_code"].as_i64(),
                agent: agent(&k["agent"]),
                ..TaskRecord::new(format!("t-{n}"), "s")
            };
            (
                record_line(&record),
                answer(
                    line,
                    &["asdict", "terminal", "duration_seconds", "describe"],
                ),
            )
        }
        "subagent_not_found" => {
            let k = &line["kwargs"];
            let error = SubagentNotFoundError {
                message: k["message"].as_str().unwrap().to_string(),
                requested: opt_string(&k["requested"]),
                available: k["available"]
                    .as_array()
                    .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect())
                    .unwrap_or_default(),
                suggestion: opt_string(&k["suggestion"]),
            };
            let ours = json!({"str": error.to_string(), "requested": error.requested,
                              "available": error.available, "suggestion": error.suggestion});
            (
                ours,
                answer(line, &["str", "requested", "available", "suggestion"]),
            )
        }
        other => panic!("no golden operation {other}"),
    }
}

#[test]
fn store_contracts_answer_as_the_reference() {
    let mut asked = 0;
    let mut differ = Vec::new();
    for raw in GOLDEN.lines().filter(|l| !l.trim().is_empty()) {
        let line: Value = serde_json::from_str(raw).unwrap();
        let (ours, theirs) = ask(&line);
        asked += 1;
        // A dump reads back to itself exactly when the reference's does (a
        // non-finite float is written as null, which is no float).
        if line["op"] == "validate" && line["ok"] == true {
            let dump = text(&line["dump"]);
            let again = validate(line["model"].as_str().unwrap(), &dump);
            let reads_back = text(&again["dump"]) == dump;
            if Some(reads_back) != line["reads_back"].as_bool() {
                differ.push(format!(
                    "{}: the dump reads back to itself: reference {}, ours {reads_back}: {}",
                    line["id"],
                    line["reads_back"],
                    text(&again)
                ));
            }
        }
        if text(&ours) != text(&theirs) {
            differ.push(format!(
                "{} ({}):\n  reference: {}\n  ours:      {}",
                line["id"].as_str().unwrap(),
                line.get("input").map(text).unwrap_or_default(),
                text(&theirs),
                text(&ours)
            ));
        }
    }
    assert!(
        asked > 200,
        "the golden file has {asked} cases; expected the whole corpus"
    );
    assert!(
        differ.is_empty(),
        "{} of {asked} cases differ:\n{}",
        differ.len(),
        differ.join("\n")
    );
}
