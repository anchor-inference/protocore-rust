// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Append-only usage ledger. A failed attempt and its retry are two rows.

use indexmap::IndexMap;
use serde_json::Value;

/// One recorded unit of spend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRow {
    pub seq: i64,
    pub kind: String,
    pub run_id: String,
    pub operation_id: Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub success: bool,
}

impl UsageRow {
    /// The fields in declaration order, which is the order a dump prints them.
    pub fn to_map(&self) -> IndexMap<String, Value> {
        let mut out = IndexMap::new();
        out.insert("seq".into(), Value::from(self.seq));
        out.insert("kind".into(), Value::from(self.kind.clone()));
        out.insert("run_id".into(), Value::from(self.run_id.clone()));
        out.insert(
            "operation_id".into(),
            match &self.operation_id {
                Some(id) => Value::from(id.clone()),
                None => Value::Null,
            },
        );
        out.insert("input_tokens".into(), Value::from(self.input_tokens));
        out.insert("output_tokens".into(), Value::from(self.output_tokens));
        out.insert("success".into(), Value::from(self.success));
        out
    }

    pub fn total_tokens(&self) -> i64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// The sequence number the next appended row takes.
pub fn next_seq(rows: &[UsageRow]) -> i64 {
    match rows.last() {
        Some(row) => row.seq + 1,
        None => 1,
    }
}

/// Every token this session has spent.
///
/// Summed saturating, which is the reference's answer for non-negative rows;
/// a negative row after the sum has saturated would land below it, and a row
/// records counts a provider reported, which are not negative.
pub fn session_total(rows: &[UsageRow]) -> i64 {
    rows.iter()
        .map(UsageRow::total_tokens)
        .fold(0, i64::saturating_add)
}

/// The rows written after `seq`.
pub fn from_seq(rows: &[UsageRow], seq: i64) -> Vec<UsageRow> {
    rows.iter().filter(|row| row.seq > seq).cloned().collect()
}

pub fn refuse_ledger_when_disabled(enabled: bool) -> Result<(), String> {
    if enabled {
        Ok(())
    } else {
        Err("usage_ledger_disabled".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(seq: i64, input: i64, output: i64) -> UsageRow {
        UsageRow {
            seq,
            kind: "inference".into(),
            run_id: "run".into(),
            operation_id: None,
            input_tokens: input,
            output_tokens: output,
            success: true,
        }
    }

    #[test]
    fn the_next_row_continues_the_sequence() {
        assert_eq!(next_seq(&[]), 1);
        assert_eq!(next_seq(&[row(4, 0, 0)]), 5);
    }

    #[test]
    fn a_session_total_sums_both_directions() {
        let rows = vec![row(1, 10, 5), row(2, 3, 2)];
        assert_eq!(session_total(&rows), 20);
        assert_eq!(from_seq(&rows, 1), vec![row(2, 3, 2)]);
        assert!(refuse_ledger_when_disabled(false).is_err());
    }

    #[test]
    fn a_dump_keeps_the_declared_field_order() {
        let keys: Vec<String> = row(1, 0, 0).to_map().keys().cloned().collect();
        assert_eq!(keys[0], "seq");
        assert_eq!(keys[6], "success");
    }
}
