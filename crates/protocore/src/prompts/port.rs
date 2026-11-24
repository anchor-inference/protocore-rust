// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The provider as the turn's `PromptTemplateProvider` port.
//!
//! The turn hands a JSON context; it becomes the provider's context with
//! objects as dicts in their order, arrays as lists, integers as ints and
//! other numbers as floats. An error leaves as the exception the reference
//! raises, by its class chain.

use serde_json::{Map, Value as Json};

use super::jinja_provider::{JinjaPromptTemplateProvider, PromptTemplateError};
use super::value::OrderedMap;
use super::{Value, bundled_prompt_provider};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::prompts::PromptTemplateProvider;

const BASE: [&str; 2] = ["builtins.Exception", "builtins.BaseException"];

/// The class chain (`type(exc).__mro__` without `object`) of what `render`
/// raised.
pub fn class_chain(err: &PromptTemplateError) -> Vec<&'static str> {
    let own: &[&'static str] = match err {
        PromptTemplateError::NotFound(_) => &[
            "protocore.contracts.prompts.PromptTemplateNotFoundError",
            "protocore.contracts.prompts.PromptTemplateError",
        ],
        PromptTemplateError::Render(_) => &[
            "protocore.contracts.prompts.PromptTemplateRenderError",
            "protocore.contracts.prompts.PromptTemplateError",
        ],
        PromptTemplateError::Unwrapped { class, .. } => match *class {
            "TypeError" => &["builtins.TypeError"],
            "ValueError" => &["builtins.ValueError"],
            "ZeroDivisionError" => &["builtins.ZeroDivisionError", "builtins.ArithmeticError"],
            "OverflowError" => &["builtins.OverflowError", "builtins.ArithmeticError"],
            "IndexError" => &["builtins.IndexError", "builtins.LookupError"],
            "KeyError" => &["builtins.KeyError", "builtins.LookupError"],
            "UnicodeDecodeError" => &[
                "builtins.UnicodeDecodeError",
                "builtins.UnicodeError",
                "builtins.ValueError",
            ],
            "jinja2.exceptions.TemplateSyntaxError" => &[
                "jinja2.exceptions.TemplateSyntaxError",
                "jinja2.exceptions.TemplateError",
            ],
            "jinja2.exceptions.TemplateAssertionError" => &[
                "jinja2.exceptions.TemplateAssertionError",
                "jinja2.exceptions.TemplateSyntaxError",
                "jinja2.exceptions.TemplateError",
            ],
            "jinja2.exceptions.FilterArgumentError" => &[
                "jinja2.exceptions.FilterArgumentError",
                "jinja2.exceptions.TemplateRuntimeError",
                "jinja2.exceptions.TemplateError",
            ],
            _ => &["builtins.RuntimeError"],
        },
    };
    own.iter().copied().chain(BASE).collect()
}

/// A JSON value as a context value.
pub fn from_json(value: &Json) -> Value {
    crate::exec::stack::deep(|| match value {
        Json::Null => Value::from(()),
        Json::Bool(b) => Value::from(*b),
        Json::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => Value::from(i),
            (None, Some(u)) => Value::from(u),
            _ => Value::from(n.as_f64().unwrap_or(f64::NAN)),
        },
        Json::String(s) => Value::from(s.as_str()),
        Json::Array(items) => Value::from(items.iter().map(from_json).collect::<Vec<_>>()),
        // An integer past 64 bits stands in a document as a marker
        // (`json_utils::marker`): the template sees the integer, as the
        // reference's sees a Python int. One past 128 bits is its digits,
        // as a string (a context value holds no wider integer).
        Json::Object(map) => match crate::json_utils::marker::seen()
            .then(|| marker_int(map))
            .flatten()
        {
            Some(int) => int,
            None => context_from_json(map).into_value(),
        },
    })
}

fn marker_int(map: &Map<String, Json>) -> Option<Value> {
    let int = crate::json_utils::marker::int_of(map)?;
    let sign = if int.is_negative() { "-" } else { "" };
    let digits = format!("{sign}{}", int.decimal_digits());
    Some(if let Ok(int) = digits.parse::<i128>() {
        Value::from(int)
    } else if let Ok(int) = digits.parse::<u128>() {
        Value::from(int)
    } else {
        Value::from(digits)
    })
}

/// A JSON object as a render context, in its order.
pub fn context_from_json(map: &Map<String, Json>) -> OrderedMap {
    map.iter()
        .map(|(k, v)| (Value::from(k.as_str()), from_json(v)))
        .collect()
}

impl JinjaPromptTemplateProvider {
    /// `render` over a JSON context, with the error as a port error.
    pub fn render_json(
        &self,
        name: &str,
        context: Option<&Map<String, Json>>,
    ) -> Result<String, PortError> {
        self.render(name, context.map(context_from_json))
            .map_err(|err| {
                let message = match &err {
                    PromptTemplateError::NotFound(m) | PromptTemplateError::Render(m) => m.clone(),
                    PromptTemplateError::Unwrapped { message, .. } => message.clone(),
                };
                PortError::exception(class_chain(&err), message)
            })
    }
}

impl PromptTemplateProvider for JinjaPromptTemplateProvider {
    fn render(
        &self,
        _cx: &CallCx,
        name: &str,
        context: Option<&Map<String, Json>>,
    ) -> Result<String, PortError> {
        self.render_json(name, context)
    }
}

/// The process-wide bundled provider as a port value.
#[derive(Debug, Clone, Copy, Default)]
pub struct BundledPromptProvider;

impl PromptTemplateProvider for BundledPromptProvider {
    fn render(
        &self,
        _cx: &CallCx,
        name: &str,
        context: Option<&Map<String, Json>>,
    ) -> Result<String, PortError> {
        bundled_prompt_provider().render_json(name, context)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;

    #[test]
    fn json_context_renders_in_order_with_python_values() {
        let Json::Object(ctx) = json!({
            "tool_name": "Write", "partial_length": 4096, "chunk_bytes": 1.5,
            "chunk_bytes_lines": null, "chunk_count_estimate": 10
        }) else {
            unreachable!()
        };
        let out = bundled_prompt_provider()
            .render_json("tool_call_truncation_recovery_en", Some(&ctx))
            .unwrap();
        assert!(out.starts_with("Your `Write` call was TRUNCATED after 4096 bytes"));
        assert!(out.contains("at most 1.5 chars (about None lines)"));
        let Json::Object(ctx) = json!({"d": {"z": 1, "a": [true, null]}}) else {
            unreachable!()
        };
        assert_eq!(
            py_str_of(&context_from_json(&ctx)),
            "{'d': {'z': 1, 'a': [True, None]}}"
        );
    }

    #[test]
    fn an_integer_past_64_bits_renders_as_the_integer() {
        use crate::json_utils::marker;
        let mut ctx = Map::new();
        ctx.insert("tool_name".into(), json!("Write"));
        ctx.insert(
            "partial_length".into(),
            marker::stand_in("400000000000000000").unwrap(),
        );
        ctx.insert("chunk_bytes".into(), json!(1));
        ctx.insert("chunk_bytes_lines".into(), json!(null));
        ctx.insert("chunk_count_estimate".into(), json!(1));
        let out = bundled_prompt_provider()
            .render_json("tool_call_truncation_recovery_en", Some(&ctx))
            .unwrap();
        assert!(out.contains("after 1180591620717411303424 bytes"), "{out}");
        assert!(!out.contains(marker::key()));
        let mut wide = Map::new();
        wide.insert("d".into(), json!([marker::stand_in("-1").unwrap()]));
        let digits = "f".repeat(40);
        wide.insert("e".into(), marker::stand_in(&digits).unwrap());
        assert_eq!(
            py_str_of(&context_from_json(&wide)),
            "{'d': [-1], 'e': '1461501637330902918203684832716283019655932542975'}"
        );
    }

    fn py_str_of(map: &OrderedMap) -> String {
        super::super::py_str(&map.clone().into_value()).unwrap()
    }

    #[test]
    fn errors_carry_the_reference_class_chain() {
        let err = bundled_prompt_provider()
            .render_json("nope", None)
            .unwrap_err();
        assert!(
            err.raised()
                .is_instance("protocore.contracts.prompts.PromptTemplateNotFoundError")
        );
        assert!(
            err.raised()
                .is_instance("protocore.contracts.prompts.PromptTemplateError")
        );
        assert!(err.raised().is_instance("builtins.Exception"));
        let err = bundled_prompt_provider()
            .render_json("result_eviction", None)
            .unwrap_err();
        assert_eq!(
            err.raised().class(),
            "protocore.contracts.prompts.PromptTemplateRenderError"
        );
        assert_eq!(
            err.raised().message(),
            "template 'result_eviction' referenced undefined variable: 'tool_call_id' is undefined"
        );
        assert!(matches!(err, PortError::Exception(_)));
    }

    #[test]
    fn the_provider_is_a_port() {
        let ports: Vec<Arc<dyn PromptTemplateProvider>> = vec![
            Arc::new(JinjaPromptTemplateProvider::new(Default::default())),
            Arc::new(BundledPromptProvider),
        ];
        assert_eq!(ports.len(), 2);
    }
}
