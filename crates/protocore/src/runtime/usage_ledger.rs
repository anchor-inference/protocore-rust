// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/usage_ledger.py @ 0e80b0c.
//!
//! Append-only usage ledger. A failed attempt and its retry are two rows.

use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;

/// `UsageKind = str`.
pub type UsageKind = String;

/// The ledger is off (`ValueError("usage_ledger_disabled")`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("usage_ledger_disabled")]
pub struct UsageLedgerDisabled;

/// One row of the session's usage ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageRow {
    /// The row's number in the ledger.
    pub seq: i64,
    /// What the usage is for.
    pub kind: UsageKind,
    /// The run that used it.
    pub run_id: String,
    /// The operation it belongs to.
    pub operation_id: Option<String>,
    /// Input tokens.
    pub input_tokens: i64,
    /// Output tokens.
    pub output_tokens: i64,
    /// Whether the operation succeeded.
    pub success: bool,
}

impl UsageRow {
    /// The row as the JSON object the reference writes.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("seq".to_owned(), Value::from(self.seq));
        out.insert("kind".to_owned(), Value::from(self.kind.clone()));
        out.insert("run_id".to_owned(), Value::from(self.run_id.clone()));
        out.insert(
            "operation_id".to_owned(),
            self.operation_id.clone().map_or(Value::Null, Value::from),
        );
        out.insert("input_tokens".to_owned(), Value::from(self.input_tokens));
        out.insert("output_tokens".to_owned(), Value::from(self.output_tokens));
        out.insert("success".to_owned(), Value::Bool(self.success));
        out
    }

    /// Its input and output tokens together.
    pub fn total_tokens(&self) -> i64 {
        // A resumed row's counts are held to `±(2**53 - 1)` and a recorded
        // one comes from counts held to the same range, so the sum is exact;
        // a row built past it saturates rather than panics.
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// The fields of one row to append (everything but its `seq`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageEntry {
    /// What the usage is for.
    pub kind: UsageKind,
    /// The run that used it.
    pub run_id: String,
    /// Input tokens.
    pub input_tokens: i64,
    /// Output tokens.
    pub output_tokens: i64,
    /// Whether the operation succeeded.
    pub success: bool,
    /// The operation it belongs to.
    pub operation_id: Option<String>,
}

/// The ledger with one more row, numbered after the last one (the first is
/// 1); the same rows while `usage_ledger_enabled` is off.
pub fn append_usage(rows: &[UsageRow], entry: UsageEntry, rc: &LoopConstants) -> Vec<UsageRow> {
    if !rc.usage_ledger_enabled {
        return rows.to_vec();
    }
    let next = rows.last().map_or(1, |row| row.seq + 1);
    let mut out = rows.to_vec();
    out.push(UsageRow {
        seq: next,
        kind: entry.kind,
        run_id: entry.run_id,
        operation_id: entry.operation_id,
        input_tokens: entry.input_tokens,
        output_tokens: entry.output_tokens,
        success: entry.success,
    });
    out
}

/// The tokens of every row.
pub fn session_total(rows: &[UsageRow]) -> i64 {
    rows.iter().map(UsageRow::total_tokens).sum()
}

/// The rows after `seq`, in order.
pub fn from_seq(rows: &[UsageRow], seq: i64) -> Vec<UsageRow> {
    rows.iter().filter(|item| item.seq > seq).cloned().collect()
}

/// Refuse when the ledger is off.
pub fn refuse_ledger_when_disabled(enabled: bool) -> Result<(), UsageLedgerDisabled> {
    if !enabled {
        return Err(UsageLedgerDisabled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc(enabled: bool) -> LoopConstants {
        LoopConstants {
            usage_ledger_enabled: enabled,
            ..LoopConstants::default()
        }
    }

    fn entry(kind: &str, input: i64, output: i64, success: bool) -> UsageEntry {
        UsageEntry {
            kind: kind.to_owned(),
            run_id: "r".to_owned(),
            input_tokens: input,
            output_tokens: output,
            success,
            operation_id: None,
        }
    }

    #[test]
    fn the_ledger_is_off_by_default() {
        assert!(!LoopConstants::default().usage_ledger_enabled);
    }

    #[test]
    fn a_disabled_ledger_appends_nothing() {
        let out = append_usage(&[], entry("llm", 1, 2, true), &rc(false));
        assert!(out.is_empty());
    }

    #[test]
    fn the_first_row_is_numbered_one() {
        let out = append_usage(&[], entry("llm", 1, 2, true), &rc(true));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].seq, 1);
        assert_eq!(out[0].kind, "llm");
        assert_eq!(out[0].operation_id, None);
    }

    #[test]
    fn a_failed_attempt_and_its_retry_are_two_rows() {
        let first = append_usage(&[], entry("llm", 5, 0, false), &rc(true));
        let mut retry = entry("llm", 5, 3, true);
        retry.operation_id = Some("op".to_owned());
        let second = append_usage(&first, retry, &rc(true));
        assert_eq!(second.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 2]);
        assert!(!second[0].success);
        assert_eq!(second[1].operation_id.as_deref(), Some("op"));
        // The input slice is not extended.
        assert_eq!(first.len(), 1);
    }

    #[test]
    fn the_next_seq_follows_the_last_row_not_the_count() {
        let rows = vec![UsageRow {
            seq: 41,
            kind: "k".to_owned(),
            run_id: "r".to_owned(),
            operation_id: None,
            input_tokens: 0,
            output_tokens: 0,
            success: true,
        }];
        let out = append_usage(&rows, entry("k", 0, 0, true), &rc(true));
        assert_eq!(out[1].seq, 42);
    }

    #[test]
    fn session_total_sums_input_and_output_of_every_row() {
        let mut rows = append_usage(&[], entry("a", 1, 2, true), &rc(true));
        rows = append_usage(&rows, entry("b", 10, 20, false), &rc(true));
        assert_eq!(session_total(&rows), 33);
        assert_eq!(session_total(&[]), 0);
    }

    #[test]
    fn from_seq_keeps_the_rows_after_it() {
        let mut rows = Vec::new();
        for _ in 0..4 {
            rows = append_usage(&rows, entry("a", 1, 1, true), &rc(true));
        }
        assert_eq!(
            from_seq(&rows, 2).iter().map(|r| r.seq).collect::<Vec<_>>(),
            [3, 4]
        );
        assert_eq!(from_seq(&rows, 0).len(), 4);
        assert!(from_seq(&rows, 9).is_empty());
    }

    #[test]
    fn refuse_ledger_when_disabled_raises_its_text() {
        assert_eq!(refuse_ledger_when_disabled(true), Ok(()));
        let error = refuse_ledger_when_disabled(false).unwrap_err();
        assert_eq!(error.to_string(), "usage_ledger_disabled");
    }

    #[test]
    fn to_dict_and_total_tokens() {
        let rows = append_usage(&[], entry("a", 4, 6, true), &rc(true));
        assert_eq!(rows[0].total_tokens(), 10);
        let dict = rows[0].to_dict();
        assert_eq!(
            dict.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "seq",
                "kind",
                "run_id",
                "operation_id",
                "input_tokens",
                "output_tokens",
                "success"
            ]
        );
        assert_eq!(dict["operation_id"], Value::Null);
    }
}
