// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Finalization gate: verify declared deliverables and decide a run's outcome.
//!
//! Closes a finalization gap. A subagent that successfully writes the
//! user-visible artifact and then runs out of iterations without calling its
//! terminal tool would otherwise produce a failed run, and the leader would
//! apologise to the user for something that is sitting on disk.
//!
//! Two responsibilities, and they are separate on purpose:
//!
//! 1. **Verify** — walk the ledger's declarations, stat each one, and record
//!    what was found: existence, size, an optional content hash, an optional
//!    parse.
//! 2. **Decide** — compute how the leader's final turn should frame its
//!    answer, with the concrete paths written into the instruction.
//!
//! That second point is load-bearing. An instruction that says "list the
//! artifacts" without listing them pushes the model to invent names, or to
//! fall back on apologising and pasting the file into the reply. The paths go
//! in the prompt.
//!
//! Nothing here reaches a workspace. The caller injects one, and in production
//! that wraps the same workspace runtime the subagent wrote through.

use sha2::{Digest, Sha256};

use crate::contracts::attempt_ledger::{DeliverableDeclaration, VerificationRecord};

/// The stat shape the gate needs, and no more.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceStatResult {
    pub exists: bool,
    pub size_bytes: Option<i64>,
    pub is_file: bool,
    pub is_directory: bool,
}

/// How the leader's final turn should frame its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalizationDecision {
    pub outcome: String,
    pub artifacts_present: Vec<String>,
    pub artifacts_missing: Vec<String>,
    /// The paragraph appended to the leader's finalization prompt: reference
    /// the workspace artifacts, or say what exists against what does not, or
    /// name the single blocker without offering a workaround in its place.
    pub prompt_injection: String,
}

/// How many bytes the gate reads for a hash or a parse before giving up.
///
/// A schema check must never be the thing that blocks a finish on an enormous
/// artifact; past this size the stat verdict stands on its own.
pub const DEFAULT_FINALIZATION_CONTENT_VERIFY_MAX_BYTES: i64 = 2_000_000;

/// The leader's framing when everything declared is on disk.
pub const FINALIZATION_PROMPT_SUCCESS_HEADER: &str = concat!(
    "Финализация: задача завершена успешно. В workspace уже есть готовые артефакты:\n",
    "{artifacts_present}\n",
    "Перечисли их пользователю коротко: имя, размер, что внутри по существу. НЕ копируй содержимое файлов в ответ; пользователь видит их через workspace-браузер. Не извиняйся — артефакт существует.\n",
    "Finalization: task completed. The workspace already contains these artifacts:\n",
    "{artifacts_present}\n",
    "List them for the user briefly: name, size, what is inside. Do NOT inline the file contents in the reply; the user can open them through the workspace browser. Do not apologize — the artifact exists.",
);

/// The leader's framing when some of what was declared is on disk.
pub const FINALIZATION_PROMPT_PARTIAL_HEADER: &str = concat!(
    "Финализация: задача завершена частично.\n",
    "Создано: {artifacts_present}\n",
    "Не создано: {artifacts_missing}\n",
    "Перечисли что уже создано (с именами файлов), что не получилось, и короткую рекомендацию по продолжению. НЕ давай inline workaround content для недостающих артефактов.\n",
    "Finalization: task is partial.\n",
    "Present: {artifacts_present}\n",
    "Missing: {artifacts_missing}\n",
    "List what exists (by file name), what is missing, and a short recommendation. Do NOT provide inline workaround content for the missing artifacts.",
);

/// The leader's framing when what was declared is not there.
pub const FINALIZATION_PROMPT_FAILED_HEADER: &str = concat!(
    "Финализация: задача не выполнена.\n",
    "Ожидались, но отсутствуют: {artifacts_missing}\n",
    "Назови конкретный блокер в одно предложение и сошлись на конкретный недостающий путь. НЕ предлагай пользователю inline workaround для артефакта, который должен был быть в workspace.\n",
    "Finalization: task failed.\n",
    "Expected but missing: {artifacts_missing}\n",
    "Name the specific blocker in one sentence and reference the concrete missing path. Do NOT offer the user inline workaround content for an artifact that was supposed to live in the workspace.",
);

/// The leader's framing when nothing was declared at all.
pub const FINALIZATION_PROMPT_UNKNOWN: &str = concat!(
    "Финализация: артефакты не объявлены (analytic task). Дай короткий ответ по существу задачи.\n",
    "Finalization: no artifacts were declared (analytic task). Give a short substantive answer to the user's question.",
);

/// What the gate should do next about one declaration.
///
/// The stat has been taken; either that is enough to write the record, or the
/// content has to be read as well. Splitting it here is what keeps every
/// decision testable without a workspace.
#[derive(Clone, Debug, PartialEq)]
pub enum VerifyStep {
    /// Nothing more to read — this is the record.
    Done(Box<VerificationRecord>),
    /// Read up to the cap and come back through [`verify_with_payload`].
    ReadContent { size_bytes: i64 },
}

fn record(
    declaration: &DeliverableDeclaration,
    verifier_id: &str,
    exists: bool,
) -> VerificationRecord {
    let mut out = VerificationRecord::new(declaration.path.clone(), exists);
    out.verifier_id = verifier_id.to_string();
    out
}

/// The record for a declaration whose stat could not be taken at all.
///
/// A workspace that says the path is not there and a workspace that fails to
/// answer are both "not verified", and the difference is kept in the error
/// rather than in the verdict.
pub fn verify_stat_failed(
    declaration: &DeliverableDeclaration,
    verifier_id: &str,
    error: Option<&str>,
) -> VerificationRecord {
    let mut out = record(declaration, verifier_id, false);
    out.error = error.map(|text| text.chars().take(500).collect());
    out
}

/// Read one stat and say whether that settles the declaration.
pub fn verify_from_stat(
    declaration: &DeliverableDeclaration,
    stat: &WorkspaceStatResult,
    verifier_id: &str,
    content_verify_max_bytes: i64,
) -> VerifyStep {
    if !stat.exists {
        let mut out = record(declaration, verifier_id, false);
        out.size_bytes = stat.size_bytes;
        return VerifyStep::Done(Box::new(out));
    }

    // It is there. Whether it is the KIND that was declared is a separate
    // question, and a directory where a file was promised is not a deliverable.
    if declaration.kind == "file" && !stat.is_file {
        let mut out = record(declaration, verifier_id, false);
        out.size_bytes = stat.size_bytes;
        out.error = Some("declared kind=file but workspace reports not a file".to_string());
        return VerifyStep::Done(Box::new(out));
    }
    if declaration.kind == "directory" && !stat.is_directory {
        let mut out = record(declaration, verifier_id, false);
        out.size_bytes = stat.size_bytes;
        out.error =
            Some("declared kind=directory but workspace reports not a directory".to_string());
        return VerifyStep::Done(Box::new(out));
    }

    // An UNKNOWN size is not a zero size. The floor is only applied when the
    // workspace reported a concrete number; reading an absent size as zero
    // fails every positive floor for a file that genuinely exists.
    if let (Some(size), Some(floor)) = (stat.size_bytes, declaration.min_size_bytes)
        && size < floor
    {
        let mut out = record(declaration, verifier_id, true);
        out.size_bytes = Some(size);
        out.valid_by_schema = Some(false);
        out.schema_kind = Some("min_size".to_string());
        out.error = Some(format!("size {size} below declared min_size_bytes {floor}"));
        return VerifyStep::Done(Box::new(out));
    }

    // Below the content gate an unknown size only widens eligibility, so it is
    // read as zero there — unlike the floor above.
    let size_bytes = stat.size_bytes.unwrap_or(0);

    if declaration.kind == "file"
        && (declaration.sha256_expected.is_some() || supports_schema_check(&declaration.path))
        && size_bytes <= content_verify_max_bytes
    {
        return VerifyStep::ReadContent { size_bytes };
    }

    let mut out = record(declaration, verifier_id, true);
    out.size_bytes = Some(size_bytes);
    VerifyStep::Done(Box::new(out))
}

/// Finish a declaration whose content was read, or could not be.
pub fn verify_with_payload(
    declaration: &DeliverableDeclaration,
    payload: Option<&[u8]>,
    size_bytes: i64,
    verifier_id: &str,
) -> VerificationRecord {
    let Some(payload) = payload else {
        let mut out = record(declaration, verifier_id, true);
        out.size_bytes = Some(size_bytes);
        return out;
    };
    let content_hash = hex_digest(payload);
    if let Some(expected) = &declaration.sha256_expected
        && &content_hash != expected
    {
        let mut out = record(declaration, verifier_id, true);
        out.size_bytes = Some(size_bytes);
        out.content_hash = Some(content_hash);
        out.valid_by_schema = Some(false);
        out.schema_kind = Some("sha256".to_string());
        out.error = Some("sha256 mismatch with declared expected value".to_string());
        return out;
    }
    let (schema_kind, valid_by_schema) = schema_check_payload(&declaration.path, payload);
    let mut out = record(declaration, verifier_id, true);
    out.size_bytes = Some(size_bytes);
    out.content_hash = Some(content_hash);
    out.valid_by_schema = valid_by_schema;
    out.schema_kind = schema_kind;
    out
}

fn hex_digest(payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(payload);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Only formats where a parse failure is unambiguous get a schema check.
///
/// Markup is deliberately excluded. A four-kilobyte fragment is legitimate
/// output for a snippet deliverable and a strict tag check would call it
/// invalid; conversely a JSON file that happens to contain a tag-looking
/// substring would pass. Existence and the size floor are enough there. A JSON
/// parse says exactly one thing, so that one is kept.
pub fn supports_schema_check(path: &str) -> bool {
    let lower = path.to_lowercase();
    lower.ends_with(".json") || lower.ends_with(".jsonl")
}

/// Best-effort content-shape validation: the kind checked, and whether it held.
///
/// A kind that cannot be evaluated answers with nothing rather than with
/// false, so an unrecognised format is not counted against the run.
pub fn schema_check_payload(path: &str, payload: &[u8]) -> (Option<String>, Option<bool>) {
    let lower = path.to_lowercase();
    if lower.ends_with(".jsonl") {
        for line in split_lines(payload) {
            if line.iter().all(|b| b.is_ascii_whitespace()) {
                continue;
            }
            // A line arrives as bytes and the reader this mirrors decides its
            // encoding from the bytes themselves; one it cannot decode is a
            // failed line, not a skipped one.
            let Some(text) = decode_json_bytes(line) else {
                return (Some("json".to_string()), Some(false));
            };
            if !json_text_is_valid(&text) {
                return (Some("json".to_string()), Some(false));
            }
        }
        return (Some("json".to_string()), Some(true));
    }
    if lower.ends_with(".json") {
        // Undecodable bytes are replaced rather than refused, exactly as the
        // read this mirrors does, so the parse is what decides and not the
        // encoding.
        let text = String::from_utf8_lossy(payload);
        return (Some("json".to_string()), Some(json_text_is_valid(&text)));
    }
    (None, None)
}

// ---- the reference's own JSON grammar ------------------------------------
//
// Not a strict-JSON reading. The standard library's decoder accepts three
// literals the specification does not — `NaN`, `Infinity` and `-Infinity` —
// and its own writer EMITS them for a non-finite float, so a deliverable
// produced by that writer round-trips through it and would be called invalid
// by a stricter parser. Since the verdict here decides whether a run's
// artifact counts, it has to be the same verdict that reader would give.

/// A stand-in for a code point a `String` cannot hold.
///
/// The reader this mirrors decodes an unpaired surrogate rather than refusing
/// it. Nothing about validity turns on which character it is — a surrogate can
/// be neither a quote, a backslash, nor a control character — so it is
/// replaced and the parse proceeds.
const UNPAIRED: char = '\u{fffd}';

/// True when the reference's decoder would read this text without complaint.
pub fn json_text_is_valid(text: &str) -> bool {
    // Text that still carries a byte-order mark is refused outright there,
    // with a message telling the caller which codec to have used.
    if text.starts_with('\u{feff}') {
        return false;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut idx = skip_ws(&chars, 0);
    let Some(after) = scan_value(&chars, idx) else {
        return false;
    };
    idx = skip_ws(&chars, after);
    idx == chars.len()
}

fn skip_ws(chars: &[char], mut idx: usize) -> usize {
    while idx < chars.len() && matches!(chars[idx], ' ' | '\t' | '\n' | '\r') {
        idx += 1;
    }
    idx
}

fn literal_at(chars: &[char], idx: usize, word: &str) -> bool {
    let word: Vec<char> = word.chars().collect();
    idx + word.len() <= chars.len() && chars[idx..idx + word.len()] == word[..]
}

/// Consume one value, answering with the position just past it.
fn scan_value(chars: &[char], idx: usize) -> Option<usize> {
    match chars.get(idx)? {
        '"' => scan_string(chars, idx),
        '{' => scan_object(chars, idx),
        '[' => scan_array(chars, idx),
        'n' if literal_at(chars, idx, "null") => Some(idx + 4),
        't' if literal_at(chars, idx, "true") => Some(idx + 4),
        'f' if literal_at(chars, idx, "false") => Some(idx + 5),
        _ => {
            if let Some(end) = scan_number(chars, idx) {
                return Some(end);
            }
            // The three the number grammar does not reach. `-Infinity` is
            // tried here rather than in the number scan because the number
            // grammar demands a digit after its sign and so never claims it.
            if literal_at(chars, idx, "NaN") {
                return Some(idx + 3);
            }
            if literal_at(chars, idx, "Infinity") {
                return Some(idx + 8);
            }
            if literal_at(chars, idx, "-Infinity") {
                return Some(idx + 9);
            }
            None
        }
    }
}

fn scan_number(chars: &[char], idx: usize) -> Option<usize> {
    let mut pos = idx;
    if chars.get(pos) == Some(&'-') {
        pos += 1;
    }
    match chars.get(pos)? {
        '0' => pos += 1,
        c if c.is_ascii_digit() => {
            while pos < chars.len() && chars[pos].is_ascii_digit() {
                pos += 1;
            }
        }
        _ => return None,
    }
    // A fraction needs at least one digit, and a fraction that has none is not
    // a shorter number — the whole group simply does not match.
    if chars.get(pos) == Some(&'.') {
        let mut probe = pos + 1;
        let start = probe;
        while probe < chars.len() && chars[probe].is_ascii_digit() {
            probe += 1;
        }
        if probe > start {
            pos = probe;
        }
    }
    if matches!(chars.get(pos), Some('e') | Some('E')) {
        let mut probe = pos + 1;
        if matches!(chars.get(probe), Some('+') | Some('-')) {
            probe += 1;
        }
        let start = probe;
        while probe < chars.len() && chars[probe].is_ascii_digit() {
            probe += 1;
        }
        if probe > start {
            pos = probe;
        }
    }
    Some(pos)
}

fn scan_string(chars: &[char], idx: usize) -> Option<usize> {
    let mut pos = idx + 1;
    loop {
        let c = *chars.get(pos)?;
        match c {
            '"' => return Some(pos + 1),
            // A literal control character inside a string is refused; only its
            // escaped form is admitted.
            c if (c as u32) < 0x20 => return None,
            '\\' => {
                let escape = *chars.get(pos + 1)?;
                match escape {
                    '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => pos += 2,
                    'u' => {
                        for offset in 2..6 {
                            if !chars.get(pos + offset)?.is_ascii_hexdigit() {
                                return None;
                            }
                        }
                        pos += 6;
                    }
                    _ => return None,
                }
            }
            _ => pos += 1,
        }
    }
}

fn scan_object(chars: &[char], idx: usize) -> Option<usize> {
    let mut pos = skip_ws(chars, idx + 1);
    if chars.get(pos) == Some(&'}') {
        return Some(pos + 1);
    }
    loop {
        if chars.get(pos) != Some(&'"') {
            return None;
        }
        pos = skip_ws(chars, scan_string(chars, pos)?);
        if chars.get(pos) != Some(&':') {
            return None;
        }
        pos = skip_ws(chars, pos + 1);
        pos = skip_ws(chars, scan_value(chars, pos)?);
        match chars.get(pos)? {
            '}' => return Some(pos + 1),
            ',' => pos = skip_ws(chars, pos + 1),
            _ => return None,
        }
    }
}

fn scan_array(chars: &[char], idx: usize) -> Option<usize> {
    let mut pos = skip_ws(chars, idx + 1);
    if chars.get(pos) == Some(&']') {
        return Some(pos + 1);
    }
    loop {
        pos = skip_ws(chars, scan_value(chars, pos)?);
        match chars.get(pos)? {
            ']' => return Some(pos + 1),
            ',' => pos = skip_ws(chars, pos + 1),
            _ => return None,
        }
    }
}

/// Decode bytes the way the reference decodes them before parsing.
///
/// The encoding is guessed from the bytes: a byte-order mark settles it, and
/// failing that the placement of zero bytes in the first four does. Nothing
/// declares the encoding, so this guess IS the encoding.
fn decode_json_bytes(payload: &[u8]) -> Option<String> {
    if payload.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        return decode_utf32(&payload[4..], false);
    }
    if payload.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) {
        return decode_utf32(&payload[4..], true);
    }
    if payload.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&payload[2..], false);
    }
    if payload.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&payload[2..], true);
    }
    if payload.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8(&payload[3..]);
    }
    if payload.len() >= 4 {
        if payload[0] == 0 {
            return if payload[1] == 0 {
                decode_utf32(payload, true)
            } else {
                decode_utf16(payload, true)
            };
        }
        if payload[1] == 0 {
            return if payload[2] != 0 || payload[3] != 0 {
                decode_utf16(payload, false)
            } else {
                decode_utf32(payload, false)
            };
        }
    } else if payload.len() == 2 {
        if payload[0] == 0 {
            return decode_utf16(payload, true);
        }
        if payload[1] == 0 {
            return decode_utf16(payload, false);
        }
    }
    decode_utf8(payload)
}

/// Decode UTF-8, admitting the encoded form of an unpaired surrogate.
///
/// The reference passes surrogates through rather than refusing them; every
/// other malformed sequence is still a refusal.
fn decode_utf8(payload: &[u8]) -> Option<String> {
    if let Ok(text) = std::str::from_utf8(payload) {
        return Some(text.to_string());
    }
    let mut out = String::with_capacity(payload.len());
    let mut idx = 0;
    while idx < payload.len() {
        if payload[idx] == 0xED
            && idx + 2 < payload.len()
            && (0xA0..=0xBF).contains(&payload[idx + 1])
            && (0x80..=0xBF).contains(&payload[idx + 2])
        {
            out.push(UNPAIRED);
            idx += 3;
            continue;
        }
        let rest = &payload[idx..];
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                return Some(out);
            }
            Err(err) => {
                let good = err.valid_up_to();
                if good == 0 {
                    return None;
                }
                out.push_str(std::str::from_utf8(&rest[..good]).ok()?);
                idx += good;
            }
        }
    }
    Some(out)
}

fn decode_utf16(payload: &[u8], big_endian: bool) -> Option<String> {
    if !payload.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = payload
        .chunks_exact(2)
        .map(|pair| {
            if big_endian {
                u16::from_be_bytes([pair[0], pair[1]])
            } else {
                u16::from_le_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    let mut out = String::with_capacity(units.len());
    for unit in char::decode_utf16(units) {
        out.push(unit.unwrap_or(UNPAIRED));
    }
    Some(out)
}

fn decode_utf32(payload: &[u8], big_endian: bool) -> Option<String> {
    if !payload.len().is_multiple_of(4) {
        return None;
    }
    let mut out = String::with_capacity(payload.len() / 4);
    for quad in payload.chunks_exact(4) {
        let raw = if big_endian {
            u32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]])
        } else {
            u32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]])
        };
        match char::from_u32(raw) {
            Some(c) => out.push(c),
            // A surrogate is passed through; anything outside Unicode is not a
            // code point at all and the decode fails.
            None if (0xD800..=0xDFFF).contains(&raw) => out.push(UNPAIRED),
            None => return None,
        }
    }
    Some(out)
}

/// Split on the line boundaries a byte string recognises: LF, CR and CRLF.
fn split_lines(payload: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut idx = 0;
    while idx < payload.len() {
        match payload[idx] {
            b'\n' => {
                out.push(&payload[start..idx]);
                idx += 1;
                start = idx;
            }
            b'\r' => {
                out.push(&payload[start..idx]);
                idx += 1;
                if idx < payload.len() && payload[idx] == b'\n' {
                    idx += 1;
                }
                start = idx;
            }
            _ => idx += 1,
        }
    }
    if start < payload.len() {
        out.push(&payload[start..]);
    }
    out
}

/// One declaration as the decision reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclarationVerdict {
    pub path: String,
    pub required: bool,
    /// The latest verification, when there is one: whether it found the
    /// artifact, and what a content check said about it.
    pub latest: Option<(bool, Option<bool>)>,
}

impl DeclarationVerdict {
    /// True when the latest verification found the artifact and nothing said
    /// its content was wrong.
    ///
    /// A content check that was never attempted is not a failure — only an
    /// explicit no counts against it.
    pub fn present(&self) -> bool {
        match self.latest {
            Some((exists, valid)) => exists && valid != Some(false),
            None => false,
        }
    }
}

/// Compute the framing the leader uses for its final turn.
pub fn decide_finalization(outcome: &str, verdicts: &[DeclarationVerdict]) -> FinalizationDecision {
    let mut present: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for verdict in verdicts {
        if verdict.present() {
            present.push(verdict.path.clone());
        } else if verdict.required {
            missing.push(verdict.path.clone());
        }
    }
    let present_text = format_paths_for_prompt(&present);
    let missing_text = format_paths_for_prompt(&missing);
    let prompt_injection = match outcome {
        "completed" => {
            FINALIZATION_PROMPT_SUCCESS_HEADER.replace("{artifacts_present}", &present_text)
        }
        "partial" => FINALIZATION_PROMPT_PARTIAL_HEADER
            .replace("{artifacts_present}", &present_text)
            .replace("{artifacts_missing}", &missing_text),
        "failed" => FINALIZATION_PROMPT_FAILED_HEADER.replace("{artifacts_missing}", &missing_text),
        _ => FINALIZATION_PROMPT_UNKNOWN.to_string(),
    };
    FinalizationDecision {
        outcome: outcome.to_string(),
        artifacts_present: present,
        artifacts_missing: missing,
        prompt_injection,
    }
}

/// The paths as the prompt lists them, or a stated absence.
///
/// An empty list is written out rather than left blank: a prompt with a
/// heading and nothing under it reads as a rendering bug to the model.
pub fn format_paths_for_prompt(paths: &[String]) -> String {
    if paths.is_empty() {
        return "  (none)".to_string();
    }
    paths
        .iter()
        .map(|path| format!("  - {path}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declaration(path: &str) -> DeliverableDeclaration {
        DeliverableDeclaration::new(path)
    }

    fn found(size: Option<i64>) -> WorkspaceStatResult {
        WorkspaceStatResult {
            exists: true,
            size_bytes: size,
            is_file: true,
            is_directory: false,
        }
    }

    fn done(step: VerifyStep) -> VerificationRecord {
        match step {
            VerifyStep::Done(record) => *record,
            VerifyStep::ReadContent { .. } => panic!("expected a finished record"),
        }
    }

    #[test]
    fn an_absent_artifact_is_recorded_as_absent() {
        let record = done(verify_from_stat(
            &declaration("a.txt"),
            &WorkspaceStatResult::default(),
            "gate",
            2_000_000,
        ));
        assert!(!record.exists);
        assert_eq!(record.verifier_id, "gate");
        assert_eq!(record.error, None);
    }

    #[test]
    fn a_workspace_that_could_not_answer_is_not_a_verification() {
        let record = verify_stat_failed(&declaration("a.txt"), "gate", Some("boom"));
        assert!(!record.exists);
        assert_eq!(record.error.as_deref(), Some("boom"));
        let long = "x".repeat(900);
        let clipped = verify_stat_failed(&declaration("a.txt"), "gate", Some(&long));
        assert_eq!(clipped.error.map(|e| e.chars().count()), Some(500));
        assert_eq!(
            verify_stat_failed(&declaration("a.txt"), "gate", None).error,
            None
        );
    }

    #[test]
    fn the_wrong_kind_is_not_the_deliverable_that_was_promised() {
        let stat = WorkspaceStatResult {
            exists: true,
            size_bytes: Some(10),
            is_file: false,
            is_directory: true,
        };
        let record = done(verify_from_stat(
            &declaration("a.txt"),
            &stat,
            "gate",
            2_000_000,
        ));
        assert!(!record.exists);
        assert!(record.error.unwrap().contains("not a file"));

        let mut want_dir = declaration("d");
        want_dir.kind = "directory".to_string();
        let file_stat = found(Some(3));
        let record = done(verify_from_stat(&want_dir, &file_stat, "gate", 2_000_000));
        assert!(!record.exists);
        assert!(record.error.unwrap().contains("not a directory"));
    }

    #[test]
    fn an_unknown_size_does_not_fail_a_floor_a_known_one_would() {
        let mut with_floor = declaration("a.txt");
        with_floor.min_size_bytes = Some(100);
        let unknown = done(verify_from_stat(
            &with_floor,
            &found(None),
            "gate",
            2_000_000,
        ));
        assert!(unknown.exists);
        assert_eq!(unknown.valid_by_schema, None);
        assert_eq!(unknown.size_bytes, Some(0));

        let small = done(verify_from_stat(
            &with_floor,
            &found(Some(10)),
            "gate",
            2_000_000,
        ));
        assert!(small.exists);
        assert_eq!(small.valid_by_schema, Some(false));
        assert_eq!(small.schema_kind.as_deref(), Some("min_size"));
        assert!(
            small
                .error
                .unwrap()
                .contains("below declared min_size_bytes")
        );
    }

    #[test]
    fn only_a_file_worth_reading_asks_for_its_content() {
        // Nothing to check: no hash declared and not a parseable kind.
        assert!(matches!(
            verify_from_stat(&declaration("a.txt"), &found(Some(10)), "gate", 2_000_000),
            VerifyStep::Done(_)
        ));
        assert!(matches!(
            verify_from_stat(&declaration("a.json"), &found(Some(10)), "gate", 2_000_000),
            VerifyStep::ReadContent { size_bytes: 10 }
        ));
        // Too large to read: the stat verdict stands on its own.
        assert!(matches!(
            verify_from_stat(
                &declaration("a.json"),
                &found(Some(9_999_999)),
                "gate",
                2_000_000
            ),
            VerifyStep::Done(_)
        ));
        let mut hashed = declaration("a.txt");
        hashed.sha256_expected = Some("a".repeat(64));
        assert!(matches!(
            verify_from_stat(&hashed, &found(Some(10)), "gate", 2_000_000),
            VerifyStep::ReadContent { .. }
        ));
    }

    #[test]
    fn a_hash_that_does_not_match_is_recorded_as_a_mismatch() {
        let mut hashed = declaration("a.txt");
        hashed.sha256_expected = Some("b".repeat(64));
        let record = verify_with_payload(&hashed, Some(b"hello"), 5, "gate");
        assert!(record.exists);
        assert_eq!(record.valid_by_schema, Some(false));
        assert_eq!(record.schema_kind.as_deref(), Some("sha256"));
        assert_eq!(
            record.content_hash.as_deref(),
            Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
        );
    }

    #[test]
    fn a_hash_that_matches_leaves_the_verdict_to_the_parse() {
        let mut hashed = declaration("a.json");
        hashed.sha256_expected =
            Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".to_string());
        let record = verify_with_payload(&hashed, Some(b"hello"), 5, "gate");
        assert!(record.exists);
        assert_eq!(record.schema_kind.as_deref(), Some("json"));
        assert_eq!(record.valid_by_schema, Some(false));
    }

    #[test]
    fn content_that_could_not_be_read_leaves_the_stat_verdict_alone() {
        let record = verify_with_payload(&declaration("a.json"), None, 12, "gate");
        assert!(record.exists);
        assert_eq!(record.size_bytes, Some(12));
        assert_eq!(record.content_hash, None);
        assert_eq!(record.valid_by_schema, None);
    }

    #[test]
    fn a_parse_says_one_thing_and_markup_is_not_asked() {
        assert!(supports_schema_check("a.JSON"));
        assert!(supports_schema_check("a.jsonl"));
        assert!(!supports_schema_check("a.html"));
        assert_eq!(
            schema_check_payload("a.json", b"{\"a\": 1}"),
            (Some("json".to_string()), Some(true))
        );
        assert_eq!(
            schema_check_payload("a.json", b"{oops"),
            (Some("json".to_string()), Some(false))
        );
        assert_eq!(
            schema_check_payload("a.jsonl", b"{\"a\":1}\n\n{\"b\":2}\r\n"),
            (Some("json".to_string()), Some(true))
        );
        assert_eq!(
            schema_check_payload("a.jsonl", b"{\"a\":1}\nnope\n"),
            (Some("json".to_string()), Some(false))
        );
        assert_eq!(schema_check_payload("a.html", b"<div>"), (None, None));
    }

    #[test]
    fn the_grammar_admits_what_the_reference_admits_and_no_more() {
        for text in [
            "{}",
            "[]",
            " {\"a\": 1} ",
            "null",
            "true",
            "false",
            "0",
            "-0",
            "1e5",
            "1E+5",
            "-1.5e-3",
            "\"x\"",
            "\"\\u00e9\"",
            "\"\\ud800\"",
            "[1, 2, {\"a\": [null]}]",
            "{\"a\": 1, \"a\": 2}",
            "NaN",
            "Infinity",
            "-Infinity",
            "[NaN, Infinity, -Infinity]",
            "{\"a\": NaN}",
            "\"\\/\\b\\f\\n\\r\\t\"",
        ] {
            assert!(json_text_is_valid(text), "should be valid: {text}");
        }
        for text in [
            "",
            " ",
            "{",
            "[",
            "{,}",
            "[1,]",
            "{\"a\": 1,}",
            "01",
            "+1",
            "1.",
            ".5",
            "1e",
            "1e+",
            "\"unterminated",
            "\"\\x\"",
            "\"\\u12\"",
            "'x'",
            "{a: 1}",
            "{\"a\" 1}",
            "[1 2]",
            "1 2",
            "nan",
            "INFINITY",
            "tru",
            "{\"a\": }",
            "\u{feff}{}",
            "\"\u{1}\"",
            "--1",
            "-",
        ] {
            assert!(!json_text_is_valid(text), "should be invalid: {text}");
        }
    }

    #[test]
    fn a_line_carries_its_own_encoding() {
        assert_eq!(decode_json_bytes(b"{}").as_deref(), Some("{}"));
        assert_eq!(
            decode_json_bytes(&[0xEF, 0xBB, 0xBF, b'{', b'}']).as_deref(),
            Some("{}")
        );
        assert_eq!(
            decode_json_bytes(&[0xFE, 0xFF, 0x00, 0x31]).as_deref(),
            Some("1")
        );
        assert_eq!(decode_json_bytes(&[0x00, 0x31]).as_deref(), Some("1"));
        assert_eq!(decode_json_bytes(&[0x31, 0x00]).as_deref(), Some("1"));
        assert_eq!(
            decode_json_bytes(&[0xFF, 0xFE, 0x00, 0x00, 0x31, 0x00, 0x00, 0x00]).as_deref(),
            Some("1")
        );
        // Bytes that decode to nothing at all.
        assert_eq!(decode_json_bytes(&[0xFF]), None);
        assert_eq!(decode_json_bytes(&[0x00, 0x31, 0x32, 0x33, 0x34]), None);
        // The encoded form of an unpaired surrogate survives the decode.
        assert_eq!(
            decode_json_bytes(&[0xED, 0xA0, 0x80]).as_deref(),
            Some("\u{fffd}")
        );
    }

    #[test]
    fn a_jsonl_line_is_judged_after_it_is_decoded() {
        assert_eq!(
            schema_check_payload("a.jsonl", &[0x00, 0x31]),
            (Some("json".to_string()), Some(true))
        );
        assert_eq!(
            schema_check_payload("a.jsonl", &[0xFF]),
            (Some("json".to_string()), Some(false))
        );
        assert_eq!(
            schema_check_payload("a.json", b"{\"a\": NaN}"),
            (Some("json".to_string()), Some(true))
        );
    }

    #[test]
    fn the_decision_writes_the_paths_into_the_prompt() {
        let verdicts = vec![
            DeclarationVerdict {
                path: "site.html".to_string(),
                required: true,
                latest: Some((true, None)),
            },
            DeclarationVerdict {
                path: "data.json".to_string(),
                required: true,
                latest: Some((true, Some(false))),
            },
            DeclarationVerdict {
                path: "notes.md".to_string(),
                required: false,
                latest: None,
            },
        ];
        let decision = decide_finalization("partial", &verdicts);
        assert_eq!(decision.artifacts_present, vec!["site.html".to_string()]);
        assert_eq!(decision.artifacts_missing, vec!["data.json".to_string()]);
        assert!(decision.prompt_injection.contains("  - site.html"));
        assert!(decision.prompt_injection.contains("  - data.json"));
        assert!(!decision.prompt_injection.contains("notes.md"));
    }

    #[test]
    fn each_outcome_gets_its_own_framing() {
        let one = vec![DeclarationVerdict {
            path: "a".to_string(),
            required: true,
            latest: Some((true, None)),
        }];
        assert!(
            decide_finalization("completed", &one)
                .prompt_injection
                .contains("task completed")
        );
        assert!(
            decide_finalization("failed", &one)
                .prompt_injection
                .contains("task failed")
        );
        let unknown = decide_finalization("unknown", &[]);
        assert!(
            unknown
                .prompt_injection
                .contains("no artifacts were declared")
        );
        assert!(unknown.artifacts_present.is_empty());
        assert!(unknown.artifacts_missing.is_empty());
        assert_eq!(unknown.outcome, "unknown");
    }

    #[test]
    fn an_empty_list_is_written_out_rather_than_left_blank() {
        assert_eq!(format_paths_for_prompt(&[]), "  (none)");
        assert_eq!(
            format_paths_for_prompt(&["a".to_string(), "b".to_string()]),
            "  - a\n  - b"
        );
        assert!(
            decide_finalization("failed", &[])
                .prompt_injection
                .contains("  (none)")
        );
    }
}
