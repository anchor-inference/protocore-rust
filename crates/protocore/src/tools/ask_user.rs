// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/tools/ask_user.py @ 5e0f073.
//!
//! The `AskUser` tool's contract: the question panel the model sends
//! ([`AskUserInput`] of [`AskUserQuestion`]s of [`AskUserOption`]s) and the
//! answers the host feeds back ([`AskUserOutput`] of [`AskUserAnswer`]s),
//! with the bounds and the cross-field rules of the reference's Pydantic
//! models as check functions, and the schema inliner the tool definition
//! is published through. The tool itself (it validates and pauses) lives in
//! the binding, which raises the host's typed pause signal.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Canonical, stable name surfaced to the LLM.
pub const ASK_USER_TOOL_NAME: &str = "AskUser";
/// Max questions in one AskUser panel.
pub const ASK_USER_MAX_QUESTIONS: usize = 10;
/// Per-question text ceiling.
pub const ASK_USER_QUESTION_MAX_LENGTH: usize = 2000;
/// Short chip label shown above the question.
pub const ASK_USER_HEADER_MAX_LENGTH: usize = 24;
/// Max selectable options per question.
pub const ASK_USER_MAX_OPTIONS: usize = 20;
/// Per-option label ceiling.
pub const ASK_USER_OPTION_LABEL_MAX_LENGTH: usize = 200;
/// Per-option helper-text ceiling.
pub const ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH: usize = 1000;
/// Per-option ASCII/diagram preview ceiling.
pub const ASK_USER_PREVIEW_MAX_LENGTH: usize = 8000;

/// `AskUserTool.description_`.
pub const ASK_USER_DESCRIPTION: &str = "Pause the agent loop and ask the user one or more questions, then \
return the user's answers as the tool result. Each question may offer \
options (single- or multi-select, each with an optional description \
and an optional ASCII preview) and/or allow a free-text custom answer. \
Use sparingly: each call blocks the run until the user responds.";

/// `AskUserTool.search_hint`: joined to the discovery corpus, never sent.
pub const ASK_USER_SEARCH_HINT: &str = "ask user question options choose clarify confirm pause for answer \
ask me which one \
спросить спроси пользователя уточнить уточни выбрать выбери варианты \
вопрос спроси меня подтвердить";

/// `AskUserOption`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct AskUserOption {
    /// Option label shown to the user and returned verbatim if picked.
    pub label: String,
    /// Optional helper text shown under the option label.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional ASCII/diagram preview (block-scheme / flowchart) the UI renders in a split pane
    /// when this option is selected.
    #[serde(default)]
    pub preview: Option<String>,
}

/// `AskUserQuestion`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct AskUserQuestion {
    /// The question text. Plain text; markdown permitted, not required.
    pub question: String,
    /// Optional short chip label (≈12 chars) shown above the question.
    #[serde(default)]
    pub header: Option<String>,
    /// Selectable options. Omit (and set allow_custom=True) for a free-text question.
    #[serde(default)]
    pub options: Vec<AskUserOption>,
    /// Whether several options may be chosen.
    #[serde(default, rename = "multiSelect")]
    pub multi_select: bool,
    /// When true, the user may submit a free-text custom answer in addition to (or instead of) the
    /// options. Required for a pure free-text question.
    #[serde(default)]
    pub allow_custom: bool,
}

/// `AskUserInput`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct AskUserInput {
    /// One or more questions to ask the user, each independently single/multi-select with an
    /// optional free-text custom answer.
    pub questions: Vec<AskUserQuestion>,
}

/// `AskUserAnswer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct AskUserAnswer {
    /// The originating question text, echoed for unambiguous pairing.
    pub question: String,
    /// Picked option labels (verbatim). Empty for a free-text answer.
    #[serde(default)]
    pub selected: Vec<String>,
    /// Free-text custom answer when the question allowed one. Omit (null) when no custom answer is
    /// supplied — an empty string is not a valid custom answer.
    #[serde(default)]
    pub custom: Option<String>,
}

/// `AskUserOutput`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct AskUserOutput {
    /// One answer per posed question (at least one).
    pub answers: Vec<AskUserAnswer>,
}

/// Pydantic's `min_length` / `max_length` on a string, in characters.
fn text_bounds(field: &str, value: &str, min: usize, max: usize) -> Result<(), String> {
    let length = value.chars().count();
    if length < min {
        let unit = if min == 1 { "character" } else { "characters" };
        return Err(format!("{field}: String should have at least {min} {unit}"));
    }
    if length > max {
        return Err(format!(
            "{field}: String should have at most {max} characters"
        ));
    }
    Ok(())
}

/// Pydantic's `min_length` / `max_length` on a list.
fn list_bounds(field: &str, length: usize, min: usize, max: usize) -> Result<(), String> {
    if length < min {
        let unit = if min == 1 { "item" } else { "items" };
        return Err(format!(
            "{field}: List should have at least {min} {unit} after validation, not {length}"
        ));
    }
    if length > max {
        return Err(format!(
            "{field}: List should have at most {max} items after validation, not {length}"
        ));
    }
    Ok(())
}

/// The field checks of `AskUserOption`.
pub fn check_option(option: &AskUserOption) -> Result<(), String> {
    text_bounds("label", &option.label, 1, ASK_USER_OPTION_LABEL_MAX_LENGTH)?;
    if let Some(description) = &option.description {
        text_bounds(
            "description",
            description,
            0,
            ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH,
        )?;
    }
    if let Some(preview) = &option.preview {
        text_bounds("preview", preview, 0, ASK_USER_PREVIEW_MAX_LENGTH)?;
    }
    Ok(())
}

/// The field checks and `_validate_question` of `AskUserQuestion`, its
/// options' checks first, as Pydantic validates the nested models first.
pub fn check_question(question: &AskUserQuestion) -> Result<(), String> {
    for option in &question.options {
        check_option(option)?;
    }
    text_bounds(
        "question",
        &question.question,
        1,
        ASK_USER_QUESTION_MAX_LENGTH,
    )?;
    if let Some(header) = &question.header {
        text_bounds("header", header, 1, ASK_USER_HEADER_MAX_LENGTH)?;
    }
    list_bounds("options", question.options.len(), 0, ASK_USER_MAX_OPTIONS)?;
    if question.options.is_empty() && !question.allow_custom {
        return Err("a question must carry options or set allow_custom=True".to_owned());
    }
    if question.multi_select && question.options.is_empty() {
        return Err("multiSelect is only meaningful with options".to_owned());
    }
    let mut labels = HashSet::new();
    if !question
        .options
        .iter()
        .all(|option| labels.insert(&option.label))
    {
        return Err("option labels must be unique within a question".to_owned());
    }
    Ok(())
}

/// The checks of `AskUserInput`: every question's, the count, and
/// `_validate_input` (question texts unique within one call).
pub fn check_input(input: &AskUserInput) -> Result<(), String> {
    for question in &input.questions {
        check_question(question)?;
    }
    list_bounds(
        "questions",
        input.questions.len(),
        1,
        ASK_USER_MAX_QUESTIONS,
    )?;
    let mut texts = HashSet::new();
    if !input
        .questions
        .iter()
        .all(|question| texts.insert(&question.question))
    {
        return Err("question texts must be unique within one AskUser call".to_owned());
    }
    Ok(())
}

/// The field checks of `AskUserAnswer`.
pub fn check_answer(answer: &AskUserAnswer) -> Result<(), String> {
    if let Some(custom) = &answer.custom {
        text_bounds("custom", custom, 1, usize::MAX)?;
    }
    Ok(())
}

/// The checks of `AskUserOutput`.
pub fn check_output(output: &AskUserOutput) -> Result<(), String> {
    for answer in &output.answers {
        check_answer(answer)?;
    }
    list_bounds("answers", output.answers.len(), 1, usize::MAX)
}

/// `_inline_json_schema(schema)`: the schema with every `#/$defs/<name>`
/// reference replaced by the definition it names (resolved in turn), the
/// keys written beside a reference kept on the resolved object, and every
/// `$defs` map dropped.
///
/// A definition that refers to itself expands without end; the reference's
/// walk stops with `RecursionError` when it is `max_depth` frames deep (its
/// interpreter's recursion limit), and so does this one, with
/// [`SchemaTooDeep`].
pub fn inline_json_schema(
    schema: &Map<String, Value>,
    max_depth: usize,
) -> Result<Map<String, Value>, SchemaTooDeep> {
    let empty = Map::new();
    let defs = match schema.get("$defs") {
        Some(Value::Object(defs)) => defs,
        _ => &empty,
    };
    let top: Map<String, Value> = schema
        .iter()
        .filter(|(key, _)| key.as_str() != "$defs")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Ok(match resolve(&Value::Object(top), defs, max_depth)? {
        Value::Object(resolved) => resolved,
        _ => Map::new(),
    })
}

/// [`inline_json_schema`] went past its depth: a definition refers to
/// itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaTooDeep;

impl std::fmt::Display for SchemaTooDeep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::exec::stack::TOO_DEEP)
    }
}

impl std::error::Error for SchemaTooDeep {}

fn resolve(node: &Value, defs: &Map<String, Value>, budget: usize) -> Result<Value, SchemaTooDeep> {
    let Some(budget) = budget.checked_sub(1) else {
        return Err(SchemaTooDeep);
    };
    crate::exec::stack::deep(|| resolve_level(node, defs, budget))
}

fn resolve_level(
    node: &Value,
    defs: &Map<String, Value>,
    budget: usize,
) -> Result<Value, SchemaTooDeep> {
    Ok(match node {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get("$ref")
                && reference.starts_with("#/$defs/")
                && let Some(target @ Value::Object(_)) =
                    defs.get(reference.rsplit('/').next().unwrap_or(reference))
            {
                let mut merged = match resolve(target, defs, budget)? {
                    Value::Object(merged) => merged,
                    _ => Map::new(),
                };
                for (key, value) in object {
                    if key != "$ref" {
                        merged.insert(key.clone(), resolve(value, defs, budget)?);
                    }
                }
                return Ok(Value::Object(merged));
            }
            Value::Object(
                object
                    .iter()
                    .filter(|(key, _)| key.as_str() != "$defs")
                    .map(|(key, value)| Ok((key.clone(), resolve(value, defs, budget)?)))
                    .collect::<Result<_, SchemaTooDeep>>()?,
            )
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| resolve(item, defs, budget))
                .collect::<Result<_, _>>()?,
        ),
        other => other.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn question(text: &str) -> AskUserQuestion {
        AskUserQuestion {
            question: text.to_owned(),
            header: None,
            options: Vec::new(),
            multi_select: false,
            allow_custom: true,
        }
    }

    #[test]
    fn a_question_needs_options_or_a_custom_answer() {
        let mut q = question("x");
        q.allow_custom = false;
        assert!(check_question(&q).is_err());
        q.multi_select = true;
        q.allow_custom = true;
        assert!(check_question(&q).is_err());
    }

    #[test]
    fn question_texts_are_unique_within_an_input() {
        let input = AskUserInput {
            questions: vec![question("same"), question("same")],
        };
        assert!(check_input(&input).unwrap_err().contains("unique"));
        let input = AskUserInput {
            questions: vec![question("one"), question("two")],
        };
        assert!(check_input(&input).is_ok());
    }

    #[test]
    fn bounds_count_characters() {
        let option = AskUserOption {
            label: "ж".repeat(ASK_USER_OPTION_LABEL_MAX_LENGTH),
            description: None,
            preview: None,
        };
        assert!(check_option(&option).is_ok());
    }

    #[test]
    #[cfg_attr(miri, ignore = "a stack switch is inline assembly")]
    fn a_definition_that_refers_to_itself_stops_at_the_depth_limit() {
        let schema = json!({
            "$defs": {"Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}}},
            "properties": {"head": {"$ref": "#/$defs/Node"}},
        });
        // On a thread with little stack: the limit is the error, not the stack.
        let outcome = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || inline_json_schema(schema.as_object().unwrap(), 100_000))
            .unwrap()
            .join()
            .expect("no stack overflow");
        assert_eq!(outcome, Err(SchemaTooDeep));
    }

    #[test]
    fn references_are_inlined_with_their_siblings() {
        let schema = json!({
            "$defs": {"Opt": {"type": "object", "properties": {"label": {"type": "string"}}}},
            "properties": {"o": {"$ref": "#/$defs/Opt", "description": "an option"}},
        });
        let inlined = inline_json_schema(schema.as_object().unwrap(), 1000).unwrap();
        assert_eq!(
            Value::Object(inlined),
            json!({"properties": {"o": {
                "type": "object",
                "properties": {"label": {"type": "string"}},
                "description": "an option",
            }}})
        );
    }
}
