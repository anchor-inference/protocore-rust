// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ 5e0f073: the engine's
//! optional verification lifecycle (`:2935-3120`) — the evidence ledger of
//! one execution attempt, the sealed candidate, and the restore seam that
//! validates a lifecycle against the engine's run tree.
//!
//! The lifecycle is immutable: every method builds the replacement first,
//! so a refusal leaves the current one untouched. The messages are the
//! reference's `ValueError` texts.

use crate::contracts::evidence::{
    CandidateBundle, CandidateReleasedProjection, EvidenceLedger, EvidenceProducerBinding,
    EvidenceRecord, RunTreeOrigin, VerificationLifecycle, VerificationState,
};

use super::QueryEngine;

impl QueryEngine {
    /// `verification_lifecycle` (`:2936`).
    pub fn verification_lifecycle(&self) -> VerificationLifecycle {
        self.with_state_host(|s| s.verification_lifecycle.clone())
    }

    /// `_engine_evidence_origin()` (`:2987`): this attempt's typed identity.
    pub fn engine_evidence_origin(&self) -> RunTreeOrigin {
        let config = self.config();
        RunTreeOrigin {
            run_id: config.run_id.clone(),
            root_run_id: config.root_run_id.clone(),
            depth: config.run_depth,
            parent_run_id: config.parent_run_id.clone(),
            subagent_id: config.subagent_id.clone(),
        }
    }

    /// `_evidence_origin_belongs_to_engine_tree(origin)` (`:2991`): typed
    /// evidence belongs to this engine's whole run tree.
    pub fn belongs_to_engine_tree(&self, origin: &RunTreeOrigin) -> bool {
        origin.belongs_to_root(&self.config().root_run_id)
    }

    /// `_evidence_origin_belongs_to_exact_engine(origin)` (`:2981`):
    /// evidence carries this engine's complete identity.
    pub fn belongs_to_exact_engine(&self, origin: &RunTreeOrigin) -> bool {
        let config = self.config();
        origin.run_id == config.run_id
            && origin.root_run_id == config.root_run_id
            && origin.depth == config.run_depth
            && origin.parent_run_id == config.parent_run_id
            && origin.subagent_id == config.subagent_id
    }

    /// `replace_verification_lifecycle(value)` (`:2940`): install a restored
    /// lifecycle once its candidate, its ledger's owner and every record are
    /// bound to this engine.
    pub fn replace_verification_lifecycle(
        &self,
        value: VerificationLifecycle,
    ) -> Result<(), String> {
        let config = self.config();
        if let Some(candidate) = &value.candidate
            && candidate.run_id != config.run_id
        {
            return Err("verification candidate run_id does not match engine run_id".into());
        }
        if let Some(ledger) = &value.ledger {
            let owner = &ledger.attempt_owner;
            if value.candidate.is_none() {
                if *owner != self.engine_evidence_origin() {
                    return Err(
                        "open verification evidence attempt owner does not match engine identity"
                            .into(),
                    );
                }
            } else if !self.belongs_to_engine_tree(owner) {
                return Err(
                    "verification evidence attempt owner is outside the candidate run tree".into(),
                );
            }
            if ledger
                .records
                .iter()
                .any(|record| !self.belongs_to_engine_tree(&record.origin))
            {
                return Err(
                    "verification evidence origin is outside this engine's run tree".into(),
                );
            }
        }
        self.with_state_host(|s| s.verification_lifecycle = value);
        Ok(())
    }

    /// `begin_evidence_collection(*, ledger_id)` (`:2998`).
    pub fn begin_evidence_collection(&self, ledger_id: &str) -> Result<(), String> {
        if ledger_id.is_empty() || ledger_id.trim() != ledger_id {
            return Err("ledger_id must not be empty or padded".into());
        }
        let owner = self.engine_evidence_origin();
        self.with_state_host(|s| {
            let current = &s.verification_lifecycle;
            if !matches!(
                current.state,
                VerificationState::NotRequested | VerificationState::RepairRequested
            ) {
                return Err(
                    "evidence collection can begin only for a new execution attempt".into(),
                );
            }
            s.verification_lifecycle = VerificationLifecycle {
                state: VerificationState::Executing,
                ledger: Some(EvidenceLedger {
                    ledger_id: ledger_id.to_owned(),
                    attempt_owner: owner,
                    records: Vec::new(),
                    inherited: None,
                }),
                repair_cycles: current.repair_cycles,
                ..VerificationLifecycle::default()
            };
            Ok(())
        })
    }

    /// `append_tool_evidence(records, *, producer=None)` (`:3016`):
    /// atomically append observations of this exact engine identity.
    pub fn append_tool_evidence(
        &self,
        records: &[EvidenceRecord],
        producer: Option<&EvidenceProducerBinding>,
    ) -> Result<(), String> {
        let origin = self.engine_evidence_origin();
        let lifecycle = self.verification_lifecycle();
        let ledger = match (&lifecycle.ledger, lifecycle.state) {
            (Some(ledger), VerificationState::Executing) => ledger,
            _ => return Err("tool evidence requires an open executing ledger".into()),
        };
        if lifecycle.candidate.is_some() {
            return Err("tool evidence cannot be appended after candidate sealing".into());
        }
        if ledger.attempt_owner != origin {
            return Err("open evidence ledger attempt owner does not match engine identity".into());
        }
        let mut new_ids = std::collections::HashSet::new();
        for record in records {
            let given = &record.origin;
            if given.run_id != origin.run_id {
                return Err("evidence origin run_id does not match engine run_id".into());
            }
            if given.root_run_id != origin.root_run_id {
                return Err("evidence origin root_run_id does not match engine root_run_id".into());
            }
            if given.depth != origin.depth {
                return Err("evidence origin depth does not match engine run_depth".into());
            }
            if given.parent_run_id != origin.parent_run_id {
                return Err(
                    "evidence origin parent_run_id does not match engine parent_run_id".into(),
                );
            }
            if given.subagent_id != origin.subagent_id {
                return Err("evidence origin subagent_id does not match engine subagent_id".into());
            }
            if let Some(producer) = producer
                && (record.producer_id != producer.producer_id
                    || record.producer_revision != producer.producer_revision)
            {
                return Err("evidence producer does not match registered tool binding".into());
            }
            let existing = ledger
                .records
                .iter()
                .any(|known| known.record_id == record.record_id);
            if existing || !new_ids.insert(record.record_id.clone()) {
                return Err(format!(
                    "evidence record already exists: {}",
                    record.record_id
                ));
            }
        }
        let mut updated = ledger.clone();
        for record in records {
            updated = updated.append(record.clone())?;
        }
        let mut next = lifecycle.clone();
        next.ledger = Some(updated);
        self.with_state_host(|s| s.verification_lifecycle = next);
        Ok(())
    }

    /// `seal_candidate(candidate)` (`:3065`): pin the candidate to the exact
    /// current ledger.
    pub fn seal_candidate(&self, candidate: CandidateBundle) -> Result<(), String> {
        let lifecycle = self.verification_lifecycle();
        let ledger = match (&lifecycle.ledger, lifecycle.state) {
            (Some(ledger), VerificationState::Executing) => ledger,
            _ => return Err("candidate sealing requires an open executing ledger".into()),
        };
        if candidate.run_id != self.config().run_id {
            return Err("verification candidate run_id does not match engine run_id".into());
        }
        if ledger.attempt_owner != self.engine_evidence_origin() {
            return Err("open evidence ledger attempt owner does not match engine identity".into());
        }
        let reference = &candidate.evidence_ledger;
        if reference.ledger_id != ledger.ledger_id || reference.digest != ledger.digest() {
            return Err("candidate evidence ledger reference does not match current ledger".into());
        }
        let next = VerificationLifecycle {
            state: VerificationState::CandidateReady,
            ledger: Some(ledger.clone()),
            candidate: Some(candidate),
            repair_cycles: lifecycle.repair_cycles,
            ..VerificationLifecycle::default()
        };
        self.with_state_host(|s| s.verification_lifecycle = next);
        Ok(())
    }

    /// `candidate_released_projection()` (`:3112`).
    pub fn candidate_released_projection(&self) -> Result<CandidateReleasedProjection, String> {
        CandidateReleasedProjection::from_lifecycle(&self.verification_lifecycle())
    }
}
