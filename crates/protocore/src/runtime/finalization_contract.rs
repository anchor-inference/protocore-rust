// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The leader's `<finalization_contract>` block for declared deliverables.
//!
//! The leader prompt carries a small XML-shaped block asking the model to
//! declare, at run start, the workspace artifacts it intends to produce. The
//! block is rendered into the system prompt by the executor and read back into
//! a list of declarations once the model has answered.
//!
//! The contract is deliberately lightweight: the agent emits a JSON fragment,
//! not free-form prose, so the declarations can be extracted without regex
//! heuristics. The XML wrapper is a visual delimiter for the prompt, not a
//! parser invariant — what is looked for is the JSON object inside it.
//!
//! An agent MAY declare zero deliverables for a genuinely analytic task, but
//! only when the reply itself is substantive prose above the configured floor.
//! An empty contract emitted as a gate bypass — mutation tool calls with
//! nothing declared, or a short reply with no tool work at all — is caught by
//! the host-side gate and downgrades the run. Read-only chains do not trip it:
//! they are informational and produce nothing verifiable.

use serde_json::Value;

use crate::contracts::attempt_ledger::DeliverableDeclaration;

/// The block sentinels the executor renders around the JSON body.
///
/// They are what lets the reader find the contract deterministically even when
/// the model echoes the block inside a longer message.
pub const CONTRACT_OPEN_TAG: &str = "<finalization_contract>";
pub const CONTRACT_CLOSE_TAG: &str = "</finalization_contract>";

/// Paths from the fill-in template a model may echo back verbatim.
///
/// Such an entry is not a declared deliverable — it is the scaffolding the
/// model was asked to replace — so it is skipped rather than minted into a
/// phantom required deliverable that can never verify on disk. The
/// single-character ellipsis is treated the same way, for a model that renders
/// the template with it.
pub const PLACEHOLDER_PATHS: [&str; 2] = ["...", "…"];

pub fn is_placeholder_path(path: &str) -> bool {
    PLACEHOLDER_PATHS.contains(&path.trim())
}

// The contract's file-receipt line, in both mirrors. It is the twin of the
// leader template's receipt directive and it assumed the same reader: someone
// who can open what the agent wrote. On a chat-only surface the reply is the
// only thing the user ever sees, so "reference artifacts by name and point at
// the workspace" is followed straight into an empty answer — measured on a
// live stand as an article written to a file and delivered as a 66-word note
// naming the path and listing the sections. The template's twin was already
// made conditional; this site was missed, and it is the one rendered LAST,
// after the persona, so it is also the one a persona demanding the opposite
// loses to.
pub const RECEIPT_VISIBLE_RU: &str = "  - НЕ копируй содержимое файлов в финальный ответ — упоминай артефакты по имени и сошлись на workspace.\n";

pub const RECEIPT_VISIBLE_EN: &str = "  - do NOT inline file contents in the final reply — reference artifacts by name and point at the workspace.\n";

pub const RECEIPT_CHAT_ONLY_RU: &str = "  - пользователь читает ТОЛЬКО финальный ответ и не может открыть объявленные артефакты: суть излагай в самом ответе целиком. Артефакт упомяни одной строкой и не отсылай к workspace — путь с перечнем разделов для этого читателя пустой ответ.\n";

pub const RECEIPT_CHAT_ONLY_EN: &str = "  - the user reads ONLY the final reply and cannot open the artifacts you declare: put the substance in the reply itself, in full. Name an artifact in one line at most and do NOT point at the workspace — a path with a list of sections is an empty answer to this reader.\n";

pub const LEADER_FINALIZATION_CONTRACT_PROMPT: &str = concat!(
    "Контракт финализации (/ A4).\n",
    "Перед выполнением задачи объяви ожидаемые рабочие артефакты в JSON-блоке ниже. Используется orchestrator для финальной проверки: если требуемый артефакт отсутствует — статус run = partial.\n",
    "`finalization_contract` — это НЕ имя инструмента. Когда вы видите его в шаблоне system-prompt, это формат JSON-блока, который вы пишете В КОНЦЕ финального сообщения ассистента, ПОСЛЕ выполнения всех Write / Edit / Bash действий. Если хочется «вызвать» его как инструмент — это знак, что нужно использовать Write или Edit.\n",
    "Блок контракта — это ФИНАЛЬНЫЙ сигнал — отправляйте его ПОСЛЕ всех tool calls (Write/Edit/Bash), не как план и не до работы.\n",
    "ОБЯЗАТЕЛЬНО:\n",
    "  - объяви только реальные пути, относительные к workspace (без '/').\n",
    "  - kind ∈ {\"file\", \"directory\", \"artifact_id\"}.\n",
    "  - required=true для критических, false для опциональных.\n",
    "  - чисто аналитические задачи (только текст, без файлов): оставь \"declared_deliverables\": [] ТОЛЬКО если ты выдал содержательный аналитический ответ (≥100 символов). Пустой контракт + пустой/короткий ответ = run будет помечен FAIL. Не используй [] как способ \"мне нечего было делать\".\n",
    "  - если ты использовал инструменты записи Write/Edit/Bash для создания/изменения файлов — ОБЯЗАН объявить каждый файл результата в declared_deliverables (read-only инструменты Read/Glob/Grep контракт не запускают).\n",
    "@@RECEIPT_RU@@Finalization contract (/ A4).\n",
    "Before executing the task, declare expected workspace artifacts inside the JSON block below. The orchestrator uses these for the final gate: if a required artifact is missing the run is classified as partial.\n",
    "`finalization_contract` is NOT a tool name — when you see it in the system prompt template, it is the format of the JSON block you write AT THE END of your final assistant message, AFTER you have completed all Write / Edit / Bash work. If you find yourself wanting to 'call' it like a tool, that is a sign you should be using Write or Edit instead.\n",
    "The contract block is the FINAL signal — emit it AFTER all tool calls (Write/Edit/Bash) complete, not as a plan or before work.\n",
    "REQUIRED:\n",
    "  - declare only workspace-relative paths (no leading '/').\n",
    "  - kind ∈ {\"file\", \"directory\", \"artifact_id\"}.\n",
    "  - required=true for critical outputs, false for optional ones.\n",
    "  - pure analytic tasks (text-only answer, no files): leave \"declared_deliverables\": [] ONLY IF you have provided a substantive analytic response (>=100 chars). An empty contract paired with an empty/short response will FAIL. Do NOT use [] as a shortcut for \"I had nothing to do\".\n",
    "  - if you used MUTATION tools (Write/Edit/Bash) to produce or modify files, you MUST declare each output file in declared_deliverables (read-only Read/Glob/Grep do NOT require a contract entry).\n",
    "@@RECEIPT_EN@@\n",
    "Контракт-шаблон (нужно заполнить):\n",
    "<finalization_contract>\n",
    "{\n",
    "  \"declared_deliverables\": [\n",
    "    {\"path\": \"...\", \"kind\": \"file\", \"required\": true, \"summary\": \"...\"}\n",
    "  ]\n",
    "}\n",
    "</finalization_contract>",
);

/// The leader's finalization-contract prompt section.
///
/// Renders the bilingual instruction plus the empty JSON template the model is
/// expected to fill in.
///
/// `workspace_visible_to_user` selects the file-receipt line, exactly as it
/// does for that line's twin in the leader template. It defaults true at the
/// binding, so a caller that does not pass it renders the block exactly as the
/// unconditional version did.
///
/// The flag has to reach HERE and not only the template, because this block is
/// appended AFTER the persona — it is the last thing in the system prompt, and
/// a persona instructing the opposite loses to it. Leaving one of the two
/// sites unconditional recreates the whole contradiction for precisely the
/// chat-only tenants the flag exists to serve, and does so from the position
/// closest to the answer. Both mirrors switch together for the same reason.
pub fn build_finalization_contract_block(workspace_visible_to_user: bool) -> String {
    let (receipt_ru, receipt_en) = if workspace_visible_to_user {
        (RECEIPT_VISIBLE_RU, RECEIPT_VISIBLE_EN)
    } else {
        (RECEIPT_CHAT_ONLY_RU, RECEIPT_CHAT_ONLY_EN)
    };
    LEADER_FINALIZATION_CONTRACT_PROMPT
        .replace("@@RECEIPT_RU@@", receipt_ru)
        .replace("@@RECEIPT_EN@@", receipt_en)
}

/// The body between the first sentinel pair, or nothing when there is none.
///
/// The first opening tag that has any closing tag after it wins, and the body
/// runs to the nearest of those closing tags. A stray opening tag earlier in
/// the message therefore swallows a well-formed block that follows it, and the
/// swallowed text does not parse — which is the reference's own reading and
/// not an accident of this one.
fn contract_body(text: &str) -> Option<&str> {
    let mut from = 0;
    while let Some(open) = text[from..].find(CONTRACT_OPEN_TAG) {
        let body_start = from + open + CONTRACT_OPEN_TAG.len();
        if let Some(close) = text[body_start..].find(CONTRACT_CLOSE_TAG) {
            return Some(text[body_start..body_start + close].trim());
        }
        from = body_start;
    }
    None
}

/// Extract the declarations from a `<finalization_contract>` block.
///
/// Answers with nothing when the sentinel is missing, when the body does not
/// parse, when the `declared_deliverables` key is absent or is not a list, and
/// per entry when that entry is malformed or is an unfilled placeholder — one
/// bad item is skipped, it does not abort the contract.
///
/// Never fails: a malformed contract degrades to "no declarations", which the
/// gate reads as an unknown outcome rather than a refusal.
pub fn parse_finalization_contract(text: &str) -> Vec<DeliverableDeclaration> {
    if text.is_empty() {
        return Vec::new();
    }
    let Some(body) = contract_body(text) else {
        return Vec::new();
    };
    if body.is_empty() {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let Some(object) = parsed.as_object() else {
        return Vec::new();
    };
    let Some(entries) = object.get("declared_deliverables").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut declarations = Vec::new();
    for entry in entries {
        if !entry.is_object() {
            continue;
        }
        let Ok(declaration) = serde_json::from_value::<DeliverableDeclaration>(entry.clone())
        else {
            continue;
        };
        if declaration.validate().is_err() {
            continue;
        }
        if is_placeholder_path(&declaration.path) {
            continue;
        }
        declarations.push(declaration);
    }
    declarations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(body: &str) -> String {
        format!("{CONTRACT_OPEN_TAG}\n{body}\n{CONTRACT_CLOSE_TAG}")
    }

    #[test]
    fn the_receipt_line_switches_with_the_reader() {
        let visible = build_finalization_contract_block(true);
        let chat_only = build_finalization_contract_block(false);
        assert!(visible.contains("point at the workspace"));
        assert!(chat_only.contains("do NOT point at the workspace"));
        assert!(!visible.contains("@@RECEIPT_RU@@"));
        assert!(!visible.contains("@@RECEIPT_EN@@"));
        assert!(!chat_only.contains("@@RECEIPT_RU@@"));
        assert!(!chat_only.contains("@@RECEIPT_EN@@"));
        assert!(visible.ends_with(CONTRACT_CLOSE_TAG));
    }

    #[test]
    fn a_filled_in_contract_reads_back_as_declarations() {
        let found = parse_finalization_contract(&block(
            r#"{"declared_deliverables": [
                {"path": "site.html", "kind": "file", "required": true,
                 "summary": "Rendered HTML"}
            ]}"#,
        ));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "site.html");
        assert_eq!(found[0].kind, "file");
        assert!(found[0].required);
        assert_eq!(found[0].summary.as_deref(), Some("Rendered HTML"));
    }

    #[test]
    fn an_echoed_template_declares_nothing() {
        for placeholder in ["...", "…", "  ...  "] {
            let found = parse_finalization_contract(&block(&format!(
                r#"{{"declared_deliverables": [{{"path": "{placeholder}"}}]}}"#
            )));
            assert!(found.is_empty(), "{placeholder} minted a deliverable");
        }
    }

    #[test]
    fn one_bad_entry_does_not_lose_the_others() {
        let found = parse_finalization_contract(&block(
            r#"{"declared_deliverables": [
                {"path": ""},
                "not an object",
                {"path": "a.txt", "kind": "nonsense"},
                {"path": "b.txt", "unknown": 1},
                {"path": "keep.txt"}
            ]}"#,
        ));
        assert_eq!(
            found.iter().map(|d| d.path.as_str()).collect::<Vec<_>>(),
            vec!["keep.txt"]
        );
    }

    #[test]
    fn a_contract_that_says_nothing_usable_declares_nothing() {
        assert!(parse_finalization_contract("").is_empty());
        assert!(parse_finalization_contract("no block here").is_empty());
        assert!(parse_finalization_contract(&block("")).is_empty());
        assert!(parse_finalization_contract(&block("not json")).is_empty());
        assert!(parse_finalization_contract(&block("[1, 2]")).is_empty());
        assert!(parse_finalization_contract(&block("{}")).is_empty());
        assert!(
            parse_finalization_contract(&block(r#"{"declared_deliverables": {}}"#)).is_empty()
        );
        assert!(parse_finalization_contract(CONTRACT_OPEN_TAG).is_empty());
    }

    #[test]
    fn the_first_opening_tag_is_the_one_that_counts() {
        // A stray opening tag earlier in the message wins, and the body it
        // then encloses is not JSON, so nothing is declared. That is the
        // reference's own reading and it is worth pinning: a scan that
        // preferred the later, well-formed block would accept a contract the
        // reference rejects.
        let text = format!(
            "{CONTRACT_OPEN_TAG} dangling\n{}",
            block(r#"{"declared_deliverables": [{"path": "late.txt"}]}"#)
        );
        assert!(parse_finalization_contract(&text).is_empty());
    }

    #[test]
    fn the_first_complete_block_is_the_contract() {
        let text = format!(
            "{} tail {}",
            block(r#"{"declared_deliverables": [{"path": "a"}]}"#),
            block(r#"{"declared_deliverables": [{"path": "b"}]}"#)
        );
        let found = parse_finalization_contract(&text);
        assert_eq!(
            found.iter().map(|d| d.path.as_str()).collect::<Vec<_>>(),
            vec!["a"]
        );
    }

    #[test]
    fn the_block_is_found_inside_a_longer_message() {
        let text = format!(
            "here is my work\n{}\nthanks",
            block(r#"{"declared_deliverables": [{"path": "x.md", "required": false}]}"#)
        );
        let found = parse_finalization_contract(&text);
        assert_eq!(found.len(), 1);
        assert!(!found[0].required);
    }
}
