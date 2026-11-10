// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the turn's
//! compaction rounds.
//!
//! `_drive_turn` takes the manual `/compact` checkpoint (`query.py:2479-
//! 2519`), calibrates the estimate near the trigger
//! (`_calibrate_near_compaction_trigger`, `:5885`) and runs a pass when the
//! history is over it (`_run_compaction`, `:2856`); the loop calibrates
//! again after every tool round when per-iteration compaction is on
//! (`:4833`). What is not built is [`TurnError::Unbuilt`].

use super::HistoryEstimate;
use crate::contracts::types::Message;
use crate::ports::drive::CallCx;
use crate::runtime::context::budgets::derive_budgets;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::request_budget::near_limit;

const AREA: &str = "stream";

/// The manual checkpoint of a message that starts with `/compact`
/// (`build_checkpoint(..., reason="manual")`, `query.py:2484-2519`).
pub async fn manual_compact_checkpoint(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    _latest: &Message,
) -> Result<(), TurnError> {
    Err(TurnError::unbuilt(AREA, "the manual /compact checkpoint"))
}

/// `await _calibrate_near_compaction_trigger(engine)` (`query.py:5885`):
/// an exact count of the request near the trigger, by a provider that
/// counts requests; nothing to calibrate otherwise. `estimate` is the
/// turn's one estimate of the history.
pub async fn calibrate_near_compaction_trigger(
    engine: &QueryEngine,
    cx: &mut CallCx,
    estimate: &HistoryEstimate,
) -> Result<(), TurnError> {
    let rc = engine.rc();
    if !rc.exact_token_count_enabled || engine.history().is_empty() {
        return Ok(());
    }
    let budgets = derive_budgets(&rc);
    if near_limit(estimate.calibrated, budgets.compaction_trigger_tokens, &rc)
        && cx.ports().llm.request_token_counter().is_some()
    {
        return Err(TurnError::unbuilt(
            AREA,
            "_calibrate_near_compaction_trigger with a provider that counts requests",
        ));
    }
    Ok(())
}

/// `async for evt in _run_compaction(engine, force=..., reason=...)`
/// (`query.py:2856`).
pub async fn run_compaction(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    force: bool,
    reason: &str,
) -> Result<(), TurnError> {
    Err(TurnError::unbuilt(
        AREA,
        format!("_run_compaction(force={force}, reason={reason:?})"),
    ))
}
