// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! AskUser tool input/output models.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const ASK_USER_TOOL_NAME: &str = "AskUser";
pub const ASK_USER_MAX_QUESTIONS: usize = 10;
pub const ASK_USER_QUESTION_MAX_LENGTH: usize = 2000;
pub const ASK_USER_HEADER_MAX_LENGTH: usize = 24;
pub const ASK_USER_MAX_OPTIONS: usize = 20;
pub const ASK_USER_OPTION_LABEL_MAX_LENGTH: usize = 200;
pub const ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH: usize = 1000;
pub const ASK_USER_PREVIEW_MAX_LENGTH: usize = 8000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskUserOption {
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub preview: Option<String>,
}

impl AskUserOption {
    pub fn validate(&self) -> Result<(), String> {
        if self.label.is_empty() || self.label.chars().count() > ASK_USER_OPTION_LABEL_MAX_LENGTH {
            return Err("label length must be 1..=ASK_USER_OPTION_LABEL_MAX_LENGTH".into());
        }
        if let Some(d) = &self.description {
            if d.chars().count() > ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH {
                return Err("description exceeds ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH".into());
            }
        }
        if let Some(p) = &self.preview {
            if p.chars().count() > ASK_USER_PREVIEW_MAX_LENGTH {
                return Err("preview exceeds ASK_USER_PREVIEW_MAX_LENGTH".into());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskUserQuestion {
    pub question: String,
    #[serde(default)]
    pub header: Option<String>,
    #[serde(default)]
    pub options: Vec<AskUserOption>,
    #[serde(default, rename = "multiSelect")]
    pub multi_select: bool,
    #[serde(default)]
    pub allow_custom: bool,
}

impl AskUserQuestion {
    pub fn validate(&self) -> Result<(), String> {
        let qlen = self.question.chars().count();
        if qlen < 1 || qlen > ASK_USER_QUESTION_MAX_LENGTH {
            return Err("question length must be 1..=ASK_USER_QUESTION_MAX_LENGTH".into());
        }
        if let Some(h) = &self.header {
            let hlen = h.chars().count();
            if hlen < 1 || hlen > ASK_USER_HEADER_MAX_LENGTH {
                return Err("header length must be 1..=ASK_USER_HEADER_MAX_LENGTH".into());
            }
        }
        if self.options.len() > ASK_USER_MAX_OPTIONS {
            return Err("options exceeds ASK_USER_MAX_OPTIONS".into());
        }
        for opt in &self.options {
            opt.validate()?;
        }
        if self.options.is_empty() && !self.allow_custom {
            return Err("a question must carry options or set allow_custom=True".into());
        }
        if self.multi_select && self.options.is_empty() {
            return Err("multiSelect is only meaningful with options".into());
        }
        if !self.options.is_empty() {
            let mut labels = Vec::with_capacity(self.options.len());
            for opt in &self.options {
                if labels.iter().any(|l| l == &opt.label) {
                    return Err("option labels must be unique within a question".into());
                }
                labels.push(opt.label.clone());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskUserInput {
    pub questions: Vec<AskUserQuestion>,
}

impl AskUserInput {
    pub fn validate(&self) -> Result<(), String> {
        if self.questions.is_empty() || self.questions.len() > ASK_USER_MAX_QUESTIONS {
            return Err("questions length must be 1..=ASK_USER_MAX_QUESTIONS".into());
        }
        for q in &self.questions {
            q.validate()?;
        }
        let mut texts = Vec::with_capacity(self.questions.len());
        for q in &self.questions {
            if texts.iter().any(|t| t == &q.question) {
                return Err("question texts must be unique within one AskUser call".into());
            }
            texts.push(q.question.clone());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskUserAnswer {
    pub question: String,
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub custom: Option<String>,
}

impl AskUserAnswer {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(c) = &self.custom {
            if c.is_empty() {
                return Err("custom must be omitted or non-empty".into());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskUserOutput {
    pub answers: Vec<AskUserAnswer>,
}

impl AskUserOutput {
    pub fn validate(&self) -> Result<(), String> {
        if self.answers.is_empty() {
            return Err("answers must contain at least one item".into());
        }
        for a in &self.answers {
            a.validate()?;
        }
        Ok(())
    }
}

pub fn ask_user_input_json_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["questions"],
        "properties": {
            "questions": {
                "type": "array",
                "minItems": 1,
                "maxItems": ASK_USER_MAX_QUESTIONS,
                "description": "One or more questions to ask the user, each independently single/multi-select with an optional free-text custom answer.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["question"],
                    "properties": {
                        "question": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": ASK_USER_QUESTION_MAX_LENGTH,
                            "description": "The question text. Plain text; markdown permitted, not required."
                        },
                        "header": {
                            "anyOf": [
                                {"type": "string", "minLength": 1, "maxLength": ASK_USER_HEADER_MAX_LENGTH},
                                {"type": "null"}
                            ],
                            "description": "Optional short chip label (≈12 chars) shown above the question."
                        },
                        "options": {
                            "type": "array",
                            "maxItems": ASK_USER_MAX_OPTIONS,
                            "description": "Selectable options. Omit (and set allow_custom=True) for a free-text question.",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["label"],
                                "properties": {
                                    "label": {
                                        "type": "string",
                                        "minLength": 1,
                                        "maxLength": ASK_USER_OPTION_LABEL_MAX_LENGTH,
                                        "description": "Option label shown to the user and returned verbatim if picked."
                                    },
                                    "description": {
                                        "anyOf": [
                                            {"type": "string", "maxLength": ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH},
                                            {"type": "null"}
                                        ],
                                        "description": "Optional helper text shown under the option label."
                                    },
                                    "preview": {
                                        "anyOf": [
                                            {"type": "string", "maxLength": ASK_USER_PREVIEW_MAX_LENGTH},
                                            {"type": "null"}
                                        ],
                                        "description": "Optional ASCII/diagram preview the UI renders in a split pane when this option is selected."
                                    }
                                }
                            }
                        },
                        "multiSelect": {
                            "type": "boolean",
                            "default": false,
                            "description": "When true, the user may select multiple options (only with options)."
                        },
                        "allow_custom": {
                            "type": "boolean",
                            "default": false,
                            "description": "When true, the user may submit a free-text custom answer in addition to (or instead of) the options. Required for a pure free-text question."
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_rejects_empty_label() {
        let opt = AskUserOption {
            label: String::new(),
            description: None,
            preview: None,
        };
        assert!(opt.validate().is_err());
    }

    #[test]
    fn question_requires_options_or_custom() {
        let q = AskUserQuestion {
            question: "dangling?".into(),
            header: None,
            options: vec![],
            multi_select: false,
            allow_custom: false,
        };
        assert!(q.validate().is_err());
    }

    #[test]
    fn question_rejects_duplicate_labels() {
        let q = AskUserQuestion {
            question: "x".into(),
            header: None,
            options: vec![
                AskUserOption {
                    label: "A".into(),
                    description: None,
                    preview: None,
                },
                AskUserOption {
                    label: "A".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: false,
            allow_custom: false,
        };
        assert!(q.validate().unwrap_err().to_lowercase().contains("unique"));
    }

    #[test]
    fn input_rejects_duplicate_question_text() {
        let input = AskUserInput {
            questions: vec![
                AskUserQuestion {
                    question: "Pick one".into(),
                    header: None,
                    options: vec![AskUserOption {
                        label: "A".into(),
                        description: None,
                        preview: None,
                    }],
                    multi_select: false,
                    allow_custom: false,
                },
                AskUserQuestion {
                    question: "Pick one".into(),
                    header: None,
                    options: vec![AskUserOption {
                        label: "B".into(),
                        description: None,
                        preview: None,
                    }],
                    multi_select: false,
                    allow_custom: false,
                },
            ],
        };
        assert!(
            input
                .validate()
                .unwrap_err()
                .to_lowercase()
                .contains("unique")
        );
    }

    #[test]
    fn output_rejects_empty_answers_and_empty_custom() {
        let out = AskUserOutput { answers: vec![] };
        assert!(out.validate().is_err());
        let ans = AskUserAnswer {
            question: "Deadline?".into(),
            selected: vec![],
            custom: Some(String::new()),
        };
        assert!(ans.validate().is_err());
    }

    #[test]
    fn json_schema_is_inlined() {
        let schema = ask_user_input_json_schema();
        let text = schema.to_string();
        assert!(!text.contains("$ref"));
        assert!(!text.contains("$defs"));
        assert_eq!(schema["properties"]["questions"]["type"], "array");
        assert_eq!(
            schema["properties"]["questions"]["items"]["properties"]["multiSelect"]["type"],
            "boolean"
        );
    }
}
