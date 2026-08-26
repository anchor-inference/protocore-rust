#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Generate RuntimeConstants from export/generated/runtime_constants_catalog.json.

Emits:
  * crates/protocore/src/contracts/runtime_constants.rs
  * python/protocore/contracts/runtime_constants.py

Do not hand-edit those outputs. Re-run after re-extracting the catalog.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
CATALOG = REPO_ROOT / "export" / "generated" / "runtime_constants_catalog.json"
RUST_OUT = REPO_ROOT / "crates" / "protocore" / "src" / "contracts" / "runtime_constants.rs"
PY_OUT = REPO_ROOT / "python" / "protocore" / "contracts" / "runtime_constants.py"

MPL = """\
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""

MPL_RS = """\
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Generated from export/generated/runtime_constants_catalog.json. Do not edit.
"""


def rust_string(value: str) -> str:
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )
    return f'"{escaped}".to_string()'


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
            f'            return Err(format!("{name} must be > {cons["gt"]}"));\n'
            f"        }}"
        )
    if "ge" in cons:
        lit = rust_num(ann, cons["ge"])
        out.append(
            f"        if self.{name} < {lit} {{\n"
            f'            return Err(format!("{name} must be >= {cons["ge"]}"));\n'
            f"        }}"
        )
    if "le" in cons:
        lit = rust_num(ann, cons["le"])
        out.append(
            f"        if self.{name} > {lit} {{\n"
            f'            return Err(format!("{name} must be <= {cons["le"]}"));\n'
            f"        }}"
        )
    if "min_length" in cons:
        out.append(
            f'        if (self.{name}.chars().count() as i64) < {cons["min_length"]} {{\n'
            f'            return Err(format!("{name} min_length {cons["min_length"]}"));\n'
            f"        }}"
        )
    if field["annotation"].startswith("Literal["):
        inner = field["annotation"][len("Literal[") : -1]
        allowed = [p.strip().strip("'\"") for p in inner.split(",")]
        rust_list = ", ".join(json.dumps(a, ensure_ascii=False) for a in allowed)
        out.append(
            f"        if ![{rust_list}].contains(&self.{name}.as_str()) {{\n"
            f'            return Err(format!("{name} is not an allowed literal"));\n'
            f"        }}"
        )
    return out


def py_field(field: dict) -> str:
    name = field["name"]
    ann = field["annotation"]
    default = field["default"]
    cons = field["constraints"]
    kwargs: list[str] = []
    if cons.get("default_factory"):
        kwargs.append("default_factory=list")
    elif isinstance(default, dict) and "ref" in default:
        kwargs.append("default=MAX_DATA_NESTING_DEPTH")
    else:
        if ann.startswith("tuple[") and isinstance(default, list):
            kwargs.append(f"default={repr(tuple(default))}")
        else:
            kwargs.append(f"default={repr(default)}")
    for key in ("gt", "ge", "le", "min_length"):
        if key in cons and not isinstance(cons[key], dict):
            kwargs.append(f"{key}={cons[key]}")
    desc = field.get("description") or ""
    kwargs.append(f"description={json.dumps(desc)}")
    return f"    {name}: {ann} = Field(\n        {',\n        '.join(kwargs)},\n    )"


RELATIONSHIP_VALIDATOR = '''
    @model_validator(mode="after")
    def _validate_relationships(self) -> Self:
        if self.resume_stream_heartbeat_ms * 3 > self.resume_stream_reclaim_idle_ms:
            raise ValueError(
                "resume_stream_heartbeat_ms * 3 must be <= "
                "resume_stream_reclaim_idle_ms"
            )
        if self.cli_audit_default_lookback_days > self.cli_audit_max_lookback_days:
            raise ValueError(
                "cli_audit_default_lookback_days must be <= cli_audit_max_lookback_days"
            )
        if self.cli_audit_default_page_size > self.cli_audit_max_page_size:
            raise ValueError(
                "cli_audit_default_page_size must be <= cli_audit_max_page_size"
            )
        if self.background_default_timeout_seconds > self.background_max_timeout_seconds:
            raise ValueError(
                "background_default_timeout_seconds must be <= "
                "background_max_timeout_seconds"
            )
        if (
            self.cli_audit_export_retry_base_seconds
            > self.cli_audit_export_retry_max_seconds
        ):
            raise ValueError(
                "cli_audit_export_retry_base_seconds must be <= "
                "cli_audit_export_retry_max_seconds"
            )
        if self.compaction_trigger_ratio >= self.compaction_emergency_ratio:
            raise ValueError(
                "compaction_trigger_ratio must be < compaction_emergency_ratio"
            )
        fixed_overhead = (
            self.system_prompt_max_ratio
            + self.skill_index_budget_ratio
            + self.loaded_skills_ratio
            + self.tool_definitions_ratio
            + self.user_context_ratio
        )
        if fixed_overhead >= 1.0:
            raise ValueError(
                "system + skill + tool + user budgets must sum to < 1.0"
            )
        if (
            self.llm_stream_stall_threshold_seconds
            >= self.llm_stream_idle_timeout_seconds
        ):
            raise ValueError(
                "llm_stream_stall_threshold_seconds must be < "
                "llm_stream_idle_timeout_seconds"
            )
        if (
            self.llm_stream_reasoning_idle_timeout_seconds
            < self.llm_stream_idle_timeout_seconds
        ):
            raise ValueError(
                "llm_stream_reasoning_idle_timeout_seconds must be >= "
                "llm_stream_idle_timeout_seconds"
            )
        if (
            self.llm_provider_stream_idle_timeout_seconds
            < self.llm_stream_idle_timeout_seconds
        ):
            raise ValueError(
                "llm_provider_stream_idle_timeout_seconds must be >= "
                "llm_stream_idle_timeout_seconds"
            )
        if (
            self.llm_provider_inflight_acquire_timeout_seconds > 0
            and self.llm_provider_inflight_acquire_poll_seconds
            > self.llm_provider_inflight_acquire_timeout_seconds
        ):
            raise ValueError(
                "llm_provider_inflight_acquire_poll_seconds must be <= "
                "llm_provider_inflight_acquire_timeout_seconds when inflight "
                "acquire waiting is enabled"
            )
        if (
            self.sse_stream_outer_timeout_seconds
            <= self.llm_stream_reasoning_idle_timeout_seconds
        ):
            raise ValueError(
                "sse_stream_outer_timeout_seconds must be > "
                "llm_stream_reasoning_idle_timeout_seconds"
            )
        if (
            self.resilience_backoff_base_seconds > 0.0
            and self.resilience_backoff_max_seconds > 0.0
            and self.resilience_backoff_max_seconds
            < self.resilience_backoff_base_seconds
        ):
            raise ValueError(
                "resilience_backoff_max_seconds must be >= "
                "resilience_backoff_base_seconds when backoff is enabled"
            )
        if self.adaptive_safety_band_max < self.adaptive_safety_band_min:
            raise ValueError(
                "adaptive_safety_band_max must be >= adaptive_safety_band_min"
            )
        if not (
            self.adaptive_safety_band_min
            <= self.adaptive_safety_band_initial
            <= self.adaptive_safety_band_max
        ):
            raise ValueError(
                "adaptive_safety_band_initial must satisfy "
                "min <= initial <= max"
            )
        if (
            self.dynamic_tools_federation_per_server_rate_limit_per_minute > 0
            and self.dynamic_tools_federation_per_account_rate_limit_per_minute > 0
            and self.dynamic_tools_federation_per_account_rate_limit_per_minute
            < self.dynamic_tools_federation_per_server_rate_limit_per_minute
        ):
            raise ValueError(
                "dynamic_tools_federation_per_account_rate_limit_per_minute must "
                "be >= dynamic_tools_federation_per_server_rate_limit_per_minute "
                "when both are enabled"
            )
        return self
'''

RUST_RELATIONSHIPS = r'''
        if self.resume_stream_heartbeat_ms * 3 > self.resume_stream_reclaim_idle_ms {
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


def emit_rust(catalog: dict) -> str:
    fields = catalog["fields"]
    struct_fields = []
    defaults = []
    checks: list[str] = []
    for field in fields:
        name = field["name"]
        ty = rust_ty(field["annotation"])
        struct_fields.append(f"    pub {name}: {ty},")
        defaults.append(f"            {name}: {rust_default(field)},")
        checks.extend(rust_checks(field))
    return f"""{MPL_RS}
//! Generated RuntimeConstants snapshot.

use serde::{{Deserialize, Serialize}};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConstants {{
{chr(10).join(struct_fields)}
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

    pub fn model_validate_json(text: &str) -> Result<Self, String> {{
        let value: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        value.validate()?;
        Ok(value)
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
}}
"""


def emit_python(catalog: dict) -> str:
    fields = "\n\n".join(py_field(f) for f in catalog["fields"])
    return f'''{MPL}"""RuntimeConstants — generated from the field catalog. Do not edit."""
from __future__ import annotations

from typing import Literal, Protocol, Self, runtime_checkable

from pydantic import BaseModel, ConfigDict, Field, model_validator

from protocore.constants import MAX_DATA_NESTING_DEPTH
from protocore.contracts.terminal_answer_validation import (
    TerminalAnswerValidationSpec,
)
from protocore.contracts.tool_action_preconditions import (
    ToolActionPreconditionSpec,
)


class RuntimeConstants(BaseModel):
    """Frozen snapshot of every runtime-tunable threshold."""

    model_config = ConfigDict(frozen=True, extra="forbid")

{fields}
{RELATIONSHIP_VALIDATOR}

@runtime_checkable
class RuntimeConstantsProvider(Protocol):
    """Provider Protocol — the host reads PG, watches Redis, builds snapshots."""

    async def get(self, tenant_id: str) -> RuntimeConstants:
        """Return the latest snapshot for ``tenant_id``."""
        ...


__all__ = ["RuntimeConstants", "RuntimeConstantsProvider"]
'''


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--catalog", type=Path, default=CATALOG)
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args()
    catalog = json.loads(args.catalog.read_text())
    if catalog.get("field_count") != len(catalog["fields"]):
        print("catalog field_count mismatch", file=sys.stderr)
        return 1
    rust = emit_rust(catalog)
    python = emit_python(catalog)
    print(f"fields={catalog['field_count']} rust={len(rust)} python={len(python)}")
    if args.write:
        RUST_OUT.parent.mkdir(parents=True, exist_ok=True)
        PY_OUT.parent.mkdir(parents=True, exist_ok=True)
        RUST_OUT.write_text(rust)
        PY_OUT.write_text(python)
        print(f"wrote {RUST_OUT}")
        print(f"wrote {PY_OUT}")
    else:
        sys.stdout.write(rust[:200] + "\\n...\\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
