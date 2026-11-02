#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Generate RuntimeConstants from export/generated/runtime_constants_catalog.json.

Emits crates/protocore/src/contracts/runtime_constants.rs: the struct, its
defaults, its validation and the declared metadata of every field.

Do not hand-edit that output. Re-run after re-extracting the catalog. The
Python facade re-exports the native class and carries no field list, so it is
not written from here.

This script is the a3 generator and does not run against the pin yet (the
gate lists it as deferred). When it is brought to ``LoopConstants``, it
writes the Rust value only - the struct, its defaults and its checks. What
the class declares to Python (annotations, descriptions, defaults as text,
constraints, ``exclude``) has one source, the model catalog that
``gen_model_meta.py`` reads off the pin (``model_catalog.rs``); the model
base answers ``model_fields`` and ``model_json_schema`` from there, and no
second list of field declarations is generated into the crate.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
CATALOG = REPO_ROOT / "export" / "generated" / "runtime_constants_catalog.json"
RUST_OUT = REPO_ROOT / "crates" / "protocore" / "src" / "contracts" / "runtime_constants.rs"

MPL_RS = """\
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Generated from export/generated/runtime_constants_catalog.json. Do not edit.
"""


def rust_str_lit(value: str) -> str:
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )
    return f'"{escaped}"'


def rust_string(value: str) -> str:
    return f"{rust_str_lit(value)}.to_string()"


def rust_ty(annotation: str) -> str:
    if annotation == "int":
        return "i64"
    if annotation == "float":
        return "f64"
    if annotation == "bool":
        return "bool"
    if annotation == "str":
        return "String"
    if annotation.startswith("tuple[str") or annotation.startswith("list[str"):
        return "Vec<String>"
    if annotation.startswith("list[TerminalAnswerValidationSpec]"):
        return "Vec<crate::contracts::terminal_answer_validation::TerminalAnswerValidationSpec>"
    if annotation.startswith("list[ToolActionPreconditionSpec]"):
        return "Vec<crate::contracts::tool_action_preconditions::ToolActionPreconditionSpec>"
    if annotation.startswith("Literal["):
        return "String"
    raise SystemExit(f"unsupported annotation: {annotation}")


def rust_default(field: dict) -> str:
    ann = field["annotation"]
    default = field["default"]
    if isinstance(default, dict) and "ref" in default:
        if default["ref"] == "MAX_DATA_NESTING_DEPTH":
            return "crate::constants::MAX_DATA_NESTING_DEPTH as i64"
        raise SystemExit(f"unknown ref default {default}")
    if field["constraints"].get("default_factory"):
        return "Vec::new()"
    if default is None:
        return "Vec::new()"
    if ann == "int":
        return str(int(default))
    if ann == "float":
        return f"{float(default):.10g}_f64"
    if ann == "bool":
        return "true" if default else "false"
    if ann == "str" or ann.startswith("Literal["):
        return rust_string(str(default))
    if isinstance(default, list):
        items = ", ".join(rust_string(str(x)) for x in default)
        return f"vec![{items}]"
    raise SystemExit(f"cannot rust-default {field['name']}: {default!r}")


def rust_num(annotation: str, value: object) -> str:
    if annotation == "float":
        return f"{float(value):.10g}_f64"
    return str(value)


def rust_checks(field: dict) -> list[str]:
    name = field["name"]
    ann = field["annotation"]
    cons = field["constraints"]
    out: list[str] = []
    if "gt" in cons:
        lit = rust_num(ann, cons["gt"])
        out.append(
            f"        if self.{name} <= {lit} {{\n"
            f'            return Err("{name} must be > {cons["gt"]}".into());\n'
            f"        }}"
        )
    if "ge" in cons:
        lit = rust_num(ann, cons["ge"])
        out.append(
            f"        if self.{name} < {lit} {{\n"
            f'            return Err("{name} must be >= {cons["ge"]}".into());\n'
            f"        }}"
        )
    if "le" in cons:
        lit = rust_num(ann, cons["le"])
        out.append(
            f"        if self.{name} > {lit} {{\n"
            f'            return Err("{name} must be <= {cons["le"]}".into());\n'
            f"        }}"
        )
    if "min_length" in cons:
        out.append(
            f'        if (self.{name}.chars().count() as i64) < {cons["min_length"]} {{\n'
            f'            return Err("{name} min_length {cons["min_length"]}".into());\n'
            f"        }}"
        )
    if field["annotation"].startswith("Literal["):
        inner = field["annotation"][len("Literal[") : -1]
        allowed = [p.strip().strip("'\"") for p in inner.split(",")]
        rust_list = ", ".join(json.dumps(a, ensure_ascii=False) for a in allowed)
        out.append(
            f"        if ![{rust_list}].contains(&self.{name}.as_str()) {{\n"
            f'            return Err("{name} is not an allowed literal".into());\n'
            f"        }}"
        )
    return out


# Integer arithmetic is done in i128: the reference compares Python ints, which
# do not overflow, and an operator may set any value the field bounds allow.
RUST_RELATIONSHIPS = r'''
        if i128::from(self.resume_stream_heartbeat_ms) * 3
            > i128::from(self.resume_stream_reclaim_idle_ms)
        {
            return Err("resume_stream_heartbeat_ms * 3 must be <= resume_stream_reclaim_idle_ms".into());
        }
        if self.cli_audit_default_lookback_days > self.cli_audit_max_lookback_days {
            return Err("cli_audit_default_lookback_days must be <= cli_audit_max_lookback_days".into());
        }
        if self.cli_audit_default_page_size > self.cli_audit_max_page_size {
            return Err("cli_audit_default_page_size must be <= cli_audit_max_page_size".into());
        }
        if self.background_default_timeout_seconds > self.background_max_timeout_seconds {
            return Err("background_default_timeout_seconds must be <= background_max_timeout_seconds".into());
        }
        if self.cli_audit_export_retry_base_seconds > self.cli_audit_export_retry_max_seconds {
            return Err("cli_audit_export_retry_base_seconds must be <= cli_audit_export_retry_max_seconds".into());
        }
        if self.compaction_trigger_ratio >= self.compaction_emergency_ratio {
            return Err("compaction_trigger_ratio must be < compaction_emergency_ratio".into());
        }
        let fixed_overhead = self.system_prompt_max_ratio
            + self.skill_index_budget_ratio
            + self.loaded_skills_ratio
            + self.tool_definitions_ratio
            + self.user_context_ratio;
        if fixed_overhead >= 1.0 {
            return Err("system + skill + tool + user budgets must sum to < 1.0".into());
        }
        if self.llm_stream_stall_threshold_seconds >= self.llm_stream_idle_timeout_seconds {
            return Err("llm_stream_stall_threshold_seconds must be < llm_stream_idle_timeout_seconds".into());
        }
        if self.llm_stream_reasoning_idle_timeout_seconds < self.llm_stream_idle_timeout_seconds {
            return Err("llm_stream_reasoning_idle_timeout_seconds must be >= llm_stream_idle_timeout_seconds".into());
        }
        if self.llm_provider_stream_idle_timeout_seconds < self.llm_stream_idle_timeout_seconds {
            return Err("llm_provider_stream_idle_timeout_seconds must be >= llm_stream_idle_timeout_seconds".into());
        }
        if self.llm_provider_inflight_acquire_timeout_seconds > 0.0
            && self.llm_provider_inflight_acquire_poll_seconds
                > self.llm_provider_inflight_acquire_timeout_seconds
        {
            return Err("llm_provider_inflight_acquire_poll_seconds must be <= llm_provider_inflight_acquire_timeout_seconds when inflight acquire waiting is enabled".into());
        }
        if self.sse_stream_outer_timeout_seconds <= self.llm_stream_reasoning_idle_timeout_seconds {
            return Err("sse_stream_outer_timeout_seconds must be > llm_stream_reasoning_idle_timeout_seconds".into());
        }
        if self.resilience_backoff_base_seconds > 0.0_f64
            && self.resilience_backoff_max_seconds > 0.0
            && self.resilience_backoff_max_seconds < self.resilience_backoff_base_seconds
        {
            return Err("resilience_backoff_max_seconds must be >= resilience_backoff_base_seconds when backoff is enabled".into());
        }
        if self.adaptive_safety_band_max < self.adaptive_safety_band_min {
            return Err("adaptive_safety_band_max must be >= adaptive_safety_band_min".into());
        }
        if !(self.adaptive_safety_band_min <= self.adaptive_safety_band_initial
            && self.adaptive_safety_band_initial <= self.adaptive_safety_band_max)
        {
            return Err("adaptive_safety_band_initial must satisfy min <= initial <= max".into());
        }
        if self.dynamic_tools_federation_per_server_rate_limit_per_minute > 0
            && self.dynamic_tools_federation_per_account_rate_limit_per_minute > 0
            && self.dynamic_tools_federation_per_account_rate_limit_per_minute
                < self.dynamic_tools_federation_per_server_rate_limit_per_minute
        {
            return Err("dynamic_tools_federation_per_account_rate_limit_per_minute must be >= dynamic_tools_federation_per_server_rate_limit_per_minute when both are enabled".into());
        }
'''


def json_shape(annotation: str) -> tuple[str, str | None]:
    """Return the JSON Schema type of an annotation and, for arrays, its items."""
    if annotation == "int":
        return ("integer", None)
    if annotation == "float":
        return ("number", None)
    if annotation == "bool":
        return ("boolean", None)
    if annotation == "str" or annotation.startswith("Literal["):
        return ("string", None)
    if annotation.startswith("tuple[str") or annotation.startswith("list[str"):
        return ("array", "string")
    if annotation.startswith("list["):
        return ("array", "object")
    raise SystemExit(f"unsupported annotation: {annotation}")


def literal_values(annotation: str) -> list[str]:
    if not annotation.startswith("Literal["):
        return []
    inner = annotation[len("Literal[") : -1]
    return [part.strip().strip("'\"") for part in inner.split(",")]


def rust_field_spec(field: dict) -> str:
    cons = field["constraints"]
    json_type, item_type = json_shape(field["annotation"])

    def bound(key: str) -> str:
        value = cons.get(key)
        if value is None or isinstance(value, dict):
            return "None"
        return f"Some({float(value):.10g}_f64)"

    bounds = []
    for key, keyword in (("gt", "exclusiveMinimum"), ("ge", "minimum"), ("le", "maximum")):
        value = cons.get(key)
        if value is None or isinstance(value, dict):
            continue
        # Written out the way the field wrote it: an integer limit stays an
        # integer, so a bound reads as the kind of limit it was stated as.
        bounds.append(f"({rust_str_lit(keyword)}, {rust_str_lit(repr(value))})")
    bounds_lit = "&[" + ", ".join(bounds) + "]"

    min_length = cons.get("min_length")
    min_length_lit = (
        f"Some({int(min_length)})"
        if min_length is not None and not isinstance(min_length, dict)
        else "None"
    )
    allowed = literal_values(field["annotation"])
    allowed_lit = (
        "&[" + ", ".join(rust_str_lit(value) for value in allowed) + "]"
        if allowed
        else "&[]"
    )
    item_lit = "None" if item_type is None else f"Some({rust_str_lit(item_type)})"
    return "\n".join(
        [
            "    FieldSpec {",
            f"        name: {rust_str_lit(field['name'])},",
            f"        annotation: {rust_str_lit(field['annotation'])},",
            f"        description: {rust_str_lit(field.get('description') or '')},",
            f"        states_default: {'true' if field.get('states_default') else 'false'},",
            f"        json_type: {rust_str_lit(json_type)},",
            f"        item_type: {item_lit},",
            f"        exclusive_minimum: {bound('gt')},",
            f"        minimum: {bound('ge')},",
            f"        maximum: {bound('le')},",
            f"        bounds: {bounds_lit},",
            f"        min_length: {min_length_lit},",
            f"        allowed_values: {allowed_lit},",
            "    },",
        ]
    )


def emit_rust(catalog: dict) -> str:
    fields = catalog["fields"]
    description = rust_str_lit(catalog.get("description") or "")
    struct_fields = []
    raw_fields = []
    moves = []
    defaults = []
    checks: list[str] = []
    specs = []
    for field in fields:
        name = field["name"]
        ty = rust_ty(field["annotation"])
        struct_fields.append(f"    pub {name}: {ty},")
        raw_fields.append(f"    {name}: {ty},")
        moves.append(f"            {name}: from.{name},")
        defaults.append(f"            {name}: {rust_default(field)},")
        checks.extend(rust_checks(field))
        specs.append(rust_field_spec(field))
    return f"""{MPL_RS}
//! Generated RuntimeConstants snapshot.

use serde::{{Deserialize, Serialize}};

/// What the snapshot as a whole is, in the words of the module that declares it.
pub const DESCRIPTION: &str = {description};

/// What one field of the snapshot declares: the annotation it was written
/// with, the operator-facing description a dashboard row shows, and the
/// bounds `RuntimeConstants::validate` enforces on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldSpec {{
    pub name: &'static str,
    pub annotation: &'static str,
    pub description: &'static str,
    /// Whether the field names a default of its own. A field that does not
    /// builds one per snapshot, and has none to report on its own.
    pub states_default: bool,
    /// JSON Schema type: `integer`, `number`, `boolean`, `string` or `array`.
    pub json_type: &'static str,
    /// Element type of an array field, absent for every other field.
    pub item_type: Option<&'static str>,
    pub exclusive_minimum: Option<f64>,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    /// Each bound as the JSON Schema keyword and the number the field wrote it
    /// with, so a whole-number limit stays whole where the field stated it so.
    pub bounds: &'static [(&'static str, &'static str)],
    pub min_length: Option<u64>,
    /// The values a string field is restricted to, empty when it is free-form.
    pub allowed_values: &'static [&'static str],
}}

/// Every declared field, in declaration order.
pub const FIELDS: &[FieldSpec] = &[
{chr(10).join(specs)}
];

/// One operator snapshot of every runtime constant.
///
/// Read the way the reference model reads one: a field the input leaves out
/// takes its default, a field the model does not declare is refused, and the
/// result is validated before it is handed back. Deserialising never yields a
/// snapshot `validate` would refuse; it yields the validation error instead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RuntimeConstantsFields")]
pub struct RuntimeConstants {{
{chr(10).join(struct_fields)}
}}

/// The fields as they are read, before the snapshot is validated.
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RuntimeConstantsFields {{
{chr(10).join(raw_fields)}
}}

impl Default for RuntimeConstantsFields {{
    fn default() -> Self {{
        let from = RuntimeConstants::default();
        Self {{
{chr(10).join(moves)}
        }}
    }}
}}

impl TryFrom<RuntimeConstantsFields> for RuntimeConstants {{
    type Error = String;

    fn try_from(from: RuntimeConstantsFields) -> Result<Self, String> {{
        let snapshot = Self {{
{chr(10).join(moves)}
        }};
        snapshot.validate()?;
        Ok(snapshot)
    }}
}}

impl Default for RuntimeConstants {{
    fn default() -> Self {{
        Self {{
{chr(10).join(defaults)}
        }}
    }}
}}

impl RuntimeConstants {{
    pub fn validate(&self) -> Result<(), String> {{
{chr(10).join(checks)}
{RUST_RELATIONSHIPS}
        Ok(())
    }}

    pub fn model_dump_json(&self) -> Result<String, serde_json::Error> {{
        serde_json::to_string(self)
    }}

    /// Read a snapshot from JSON; deserialising validates it.
    pub fn model_validate_json(text: &str) -> Result<Self, String> {{
        serde_json::from_str(text).map_err(|e| e.to_string())
    }}
}}

#[cfg(test)]
mod tests {{
    use super::*;

    #[test]
    fn default_is_valid_and_has_catalog_width() {{
        let rc = RuntimeConstants::default();
        rc.validate().expect("default snapshot must validate");
        let dump = serde_json::to_value(&rc).unwrap();
        assert_eq!(dump.as_object().unwrap().len(), {catalog["field_count"]});
    }}

    #[test]
    fn a_partial_snapshot_takes_the_defaults_for_what_it_leaves_out() {{
        let empty: RuntimeConstants = serde_json::from_str("{{}}").unwrap();
        assert_eq!(empty, RuntimeConstants::default());
        let first = FIELDS[0].name;
        let dump = serde_json::to_value(RuntimeConstants::default()).unwrap();
        let mut one = serde_json::Map::new();
        one.insert(first.to_string(), dump[first].clone());
        let partial: RuntimeConstants = serde_json::from_value(serde_json::Value::Object(one)).unwrap();
        assert_eq!(partial, RuntimeConstants::default());
    }}

    #[test]
    fn an_undeclared_field_is_refused() {{
        let err = RuntimeConstants::model_validate_json(r#"{{"no_such_constant": 1}}"#).unwrap_err();
        assert!(err.contains("no_such_constant"), "{{err}}");
    }}

    #[test]
    fn deserialising_an_invalid_snapshot_is_a_validation_error() {{
        let mut dump = serde_json::to_value(RuntimeConstants::default()).unwrap();
        let ratio = dump["compaction_emergency_ratio"].clone();
        dump["compaction_trigger_ratio"] = ratio;
        let err = serde_json::from_value::<RuntimeConstants>(dump).unwrap_err().to_string();
        assert!(err.contains("compaction_trigger_ratio must be < compaction_emergency_ratio"), "{{err}}");
        for field in FIELDS.iter().filter(|f| f.json_type == "integer") {{
            let Some(bound) = field.exclusive_minimum.or(field.minimum) else {{
                continue;
            }};
            let below = if field.exclusive_minimum.is_some() {{ bound as i64 }} else {{ bound as i64 - 1 }};
            let mut one = serde_json::Map::new();
            one.insert(field.name.to_string(), below.into());
            let text = serde_json::Value::Object(one).to_string();
            let err = RuntimeConstants::model_validate_json(&text).unwrap_err();
            assert!(err.contains(field.name), "{{}}: {{err}}", field.name);
        }}
    }}

    #[test]
    fn relationships_hold_at_the_edges_of_the_integer_range() {{
        let check = |heartbeat: i64, reclaim: i64| {{
            let mut one = serde_json::Map::new();
            one.insert("resume_stream_heartbeat_ms".to_string(), heartbeat.into());
            one.insert("resume_stream_reclaim_idle_ms".to_string(), reclaim.into());
            RuntimeConstants::model_validate_json(&serde_json::Value::Object(one).to_string())
        }};
        let refused = "resume_stream_heartbeat_ms * 3 must be <= resume_stream_reclaim_idle_ms";
        let default_reclaim = RuntimeConstants::default().resume_stream_reclaim_idle_ms;
        assert!(check(1 << 62, default_reclaim).unwrap_err().contains(refused));
        assert!(check(i64::MAX, i64::MAX).unwrap_err().contains(refused));
        assert!(check(i64::MAX / 3 + 1, i64::MAX).unwrap_err().contains(refused));
        check(i64::MAX / 3, i64::MAX).expect("heartbeat * 3 fits under reclaim");
        check(1 << 61, i64::MAX).expect("heartbeat * 3 fits under reclaim");
    }}

    #[test]
    fn field_specs_describe_exactly_the_declared_fields() {{
        let dump = serde_json::to_value(RuntimeConstants::default()).unwrap();
        let mut declared: Vec<&str> = dump
            .as_object()
            .unwrap()
            .keys()
            .map(|k| k.as_str())
            .collect();
        declared.sort_unstable();
        let mut described: Vec<&str> = FIELDS.iter().map(|f| f.name).collect();
        described.sort_unstable();
        assert_eq!(described, declared);
        assert!(FIELDS.iter().all(|f| !f.description.is_empty()));
    }}
}}
"""


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--catalog", type=Path, default=CATALOG)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--write", action="store_true")
    mode.add_argument(
        "--check", action="store_true",
        help="fail when the crate's file is not what the catalog renders",
    )
    args = parser.parse_args()
    catalog = json.loads(args.catalog.read_text())
    if catalog.get("field_count") != len(catalog["fields"]):
        print("catalog field_count mismatch", file=sys.stderr)
        return 1
    rust = emit_rust(catalog)
    if args.check:
        from _generated import check_generated

        return check_generated(
            RUST_OUT, rust, "python3 export/scripts/gen_runtime_constants.py --write"
        )
    print(f"fields={catalog['field_count']} rust={len(rust)}")
    if args.write:
        RUST_OUT.parent.mkdir(parents=True, exist_ok=True)
        RUST_OUT.write_text(rust)
        print(f"wrote {RUST_OUT}")
    else:
        sys.stdout.write(rust[:200] + "\\n...\\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
