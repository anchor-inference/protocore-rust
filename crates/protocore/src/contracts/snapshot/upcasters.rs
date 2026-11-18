// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `read_schema_version`, `UpcasterRegistry` and the chain v1 → v11 of
//! `contracts/snapshot.py`, written once over [`Payload`].

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use super::payload::{Payload, SchemaVersion, Shape, VersionNumber};
use super::{
    PENDING_INTERRUPTS_SNAPSHOT_KEY, RUN_SCOPED_STATE_SNAPSHOT_KEY, SNAPSHOT_SCHEMA_KEY,
    SnapshotSchemaError, UpcasterInputError, V5_PENDING_APPROVAL_STATE,
};

/// How many hex digits of the parked call id's SHA-256 name a lifted
/// version-5 interrupt (`int_<digits>`).
const V5_INTERRUPT_ID_HEX_DIGITS: usize = 16;

/// The prefix of a lifted version-5 interrupt's id.
const V5_INTERRUPT_ID_PREFIX: &str = "int_";

/// The `kind` of a lifted version-5 wait held at a gate.
const V5_KIND_APPROVAL: &str = "approval";

/// The `kind` of a lifted version-5 wait on a tool that already asked.
const V5_KIND_QUESTION: &str = "question";

/// The loop state a version-5 payload names a waiting run by.
const V5_AWAITING_STATE: &str = "awaiting";

/// The first version: a payload without a version field.
const FIRST_VERSION: i64 = 1;

/// The version a payload declares, as `read_schema_version` reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadVersion {
    /// The integer.
    pub number: VersionNumber,
    /// Whether the payload carried the field (`False`: version 1 by absence).
    pub present: bool,
}

/// `read_schema_version(snapshot)`: the version a payload declares, or the
/// reference's refusal.
pub fn read_schema_version<P: Payload>(snapshot: &P) -> Result<ReadVersion, P::Error> {
    if snapshot.shape() != Shape::Map {
        return Err(SnapshotSchemaError::new(format!(
            "snapshot must be a mapping, got {}",
            snapshot.type_name()?
        ))
        .into());
    }
    if !snapshot.contains(SNAPSHOT_SCHEMA_KEY)? {
        return Ok(ReadVersion {
            number: VersionNumber::Small(FIRST_VERSION),
            present: false,
        });
    }
    let version = snapshot.get(SNAPSHOT_SCHEMA_KEY)?;
    let number = match version.schema_version()? {
        SchemaVersion::Int(number) => number,
        SchemaVersion::NotInt => {
            return Err(SnapshotSchemaError::new(format!(
                "snapshot {} must be an integer, got {}",
                python_quoted(SNAPSHOT_SCHEMA_KEY),
                version.type_name()?
            ))
            .into());
        }
    };
    let below_first = match number {
        VersionNumber::Small(value) => value < FIRST_VERSION,
        VersionNumber::Big { negative } => negative,
    };
    if below_first {
        return Err(SnapshotSchemaError::new(format!(
            "snapshot {} must be at least 1, got {}",
            python_quoted(SNAPSHOT_SCHEMA_KEY),
            version.display()?
        ))
        .into());
    }
    Ok(ReadVersion {
        number,
        present: true,
    })
}

/// `repr()` of a plain ASCII key, as the reference's `{KEY!r}` prints it.
fn python_quoted(key: &str) -> String {
    format!("'{key}'")
}

/// Why `UpcasterRegistry.register` refused a step (the reference's
/// `ValueError`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct RegisterError(pub String);

/// Bring `snapshot` to `current_version`, one step at a time:
/// `UpcasterRegistry.upgrade` of the reference with the registry's table
/// read through `step_for` on every step (as the reference reads
/// `self._steps` on every step) and a step run by `apply`.
///
/// The input is left alone: the chain works on `dict(snapshot)`.
pub fn upgrade_with<P, S>(
    current_version: i64,
    snapshot: P,
    mut step_for: impl FnMut(i64) -> Result<Option<S>, P::Error>,
    mut apply: impl FnMut(S, P) -> Result<P, P::Error>,
) -> Result<P, P::Error>
where
    P: Payload,
{
    let read = read_schema_version(&snapshot)?;
    let mut version = match read.number {
        VersionNumber::Small(value) if value <= current_version => value,
        _ => {
            let shown = if read.present {
                snapshot.get(SNAPSHOT_SCHEMA_KEY)?.display()?
            } else {
                FIRST_VERSION.to_string()
            };
            return Err(SnapshotSchemaError::new(format!(
                "snapshot schema version {shown} was written by a newer build; this one reads at most {current_version}"
            ))
            .into());
        }
    };
    let cx = snapshot.cx();
    let mut upgraded = snapshot.copy_map()?;
    while version < current_version {
        let Some(step) = step_for(version)? else {
            return Err(SnapshotSchemaError::new(format!(
                "no upcaster brings a snapshot from schema version {version} to {}; this build cannot read it",
                version + 1
            ))
            .into());
        };
        upgraded = apply(step, upgraded)?;
        // The step is trusted to fill the fields, not to remember the
        // bookkeeping: the version is stamped here.
        upgraded.set(SNAPSHOT_SCHEMA_KEY, P::int(cx, version + 1))?;
        version += 1;
    }
    Ok(upgraded)
}

/// The chain that brings an older payload forward, one version at a time:
/// the reference's `UpcasterRegistry`, generic over what a step is.
#[derive(Debug, Clone)]
pub struct UpcasterRegistry<S> {
    current_version: i64,
    steps: BTreeMap<i64, S>,
}

impl<S> UpcasterRegistry<S> {
    /// An empty chain that upgrades to `current_version`.
    pub fn new(current_version: i64) -> Self {
        Self {
            current_version,
            steps: BTreeMap::new(),
        }
    }

    /// The version this registry upgrades to.
    pub fn current_version(&self) -> i64 {
        self.current_version
    }

    /// The registered steps, by the version each reads.
    pub fn steps(&self) -> &BTreeMap<i64, S> {
        &self.steps
    }

    /// Add the step that reads `from_version` and produces the next one.
    pub fn register(&mut self, from_version: i64, step: S) -> Result<(), RegisterError> {
        if from_version < FIRST_VERSION {
            return Err(RegisterError(format!(
                "upcaster source version must be at least 1, got {from_version}"
            )));
        }
        if from_version >= self.current_version {
            return Err(RegisterError(format!(
                "upcaster from version {from_version} produces {}, which is not below the current version {}",
                i128::from(from_version) + 1,
                self.current_version
            )));
        }
        if self.steps.contains_key(&from_version) {
            return Err(RegisterError(format!(
                "an upcaster from version {from_version} is already registered"
            )));
        }
        self.steps.insert(from_version, step);
        Ok(())
    }
}

impl UpcasterRegistry<BuiltinUpcaster> {
    /// The chain this build reads with (the reference's `UPCASTERS`).
    pub fn builtin() -> Self {
        let mut registry = Self::new(super::SNAPSHOT_SCHEMA_VERSION);
        for step in BuiltinUpcaster::ALL {
            registry.steps.insert(step.from_version(), step);
        }
        registry
    }

    /// `upgrade(snapshot)`: `snapshot` at the current version, or the
    /// refusal.
    pub fn upgrade<P: Payload>(&self, snapshot: P) -> Result<P, P::Error> {
        upgrade_with(
            self.current_version,
            snapshot,
            |version| Ok(self.steps.get(&version).copied()),
            |step, payload| step.apply(payload),
        )
    }
}

/// One step of the reference's chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BuiltinUpcaster {
    /// `_v1_to_v2`: the run continuity a re-armed turn keeps.
    V1ToV2,
    /// `_v2_to_v3`: the manifest of the last request.
    V2ToV3,
    /// `_v3_to_v4`: the run's allowances under one named state.
    V3ToV4,
    /// `_v4_to_v5`: a tool result's reference and path.
    V4ToV5,
    /// `_v5_to_v6`: what the run is waiting for.
    V5ToV6,
    /// `_v6_to_v7`: discovered tools in discovery order.
    V6ToV7,
    /// `_v7_to_v8`: why the run is winding down.
    V7ToV8,
    /// `_v8_to_v9`: the recovery budget.
    V8ToV9,
    /// `_v9_to_v10`: the last step's settings.
    V9ToV10,
    /// `_v10_to_v11`: a tool result's images.
    V10ToV11,
}

impl BuiltinUpcaster {
    /// Every step, in the order of the chain.
    pub const ALL: [Self; 10] = [
        Self::V1ToV2,
        Self::V2ToV3,
        Self::V3ToV4,
        Self::V4ToV5,
        Self::V5ToV6,
        Self::V6ToV7,
        Self::V7ToV8,
        Self::V8ToV9,
        Self::V9ToV10,
        Self::V10ToV11,
    ];

    /// The version the step reads.
    pub fn from_version(self) -> i64 {
        match self {
            Self::V1ToV2 => 1,
            Self::V2ToV3 => 2,
            Self::V3ToV4 => 3,
            Self::V4ToV5 => 4,
            Self::V5ToV6 => 5,
            Self::V6ToV7 => 6,
            Self::V7ToV8 => 7,
            Self::V8ToV9 => 8,
            Self::V9ToV10 => 9,
            Self::V10ToV11 => 10,
        }
    }

    /// The reference's name of the step function.
    pub fn name(self) -> &'static str {
        match self {
            Self::V1ToV2 => "_v1_to_v2",
            Self::V2ToV3 => "_v2_to_v3",
            Self::V3ToV4 => "_v3_to_v4",
            Self::V4ToV5 => "_v4_to_v5",
            Self::V5ToV6 => "_v5_to_v6",
            Self::V6ToV7 => "_v6_to_v7",
            Self::V7ToV8 => "_v7_to_v8",
            Self::V8ToV9 => "_v8_to_v9",
            Self::V9ToV10 => "_v9_to_v10",
            Self::V10ToV11 => "_v10_to_v11",
        }
    }

    /// Run the step on `snapshot` (a mapping), returning a new payload;
    /// the input is left alone.
    pub fn apply<P: Payload>(self, snapshot: P) -> Result<P, P::Error> {
        if snapshot.shape() != Shape::Map {
            return Err(UpcasterInputError {
                type_name: snapshot.type_name()?,
            }
            .into());
        }
        match self {
            Self::V1ToV2 => v1_to_v2(snapshot),
            Self::V2ToV3 => v2_to_v3(snapshot),
            Self::V3ToV4 => v3_to_v4(snapshot),
            Self::V4ToV5 => v4_to_v5(snapshot),
            Self::V5ToV6 => v5_to_v6(snapshot),
            Self::V6ToV7 => v6_to_v7(snapshot),
            Self::V7ToV8 => set_defaults(snapshot, "run_cause"),
            Self::V8ToV9 => v8_to_v9(snapshot),
            Self::V9ToV10 => set_defaults(snapshot, "last_step_settings"),
            Self::V10ToV11 => v10_to_v11(snapshot),
        }
    }
}

fn v1_to_v2<P: Payload>(snapshot: P) -> Result<P, P::Error> {
    let cx = snapshot.cx();
    let defaults = vec![
        ("compact_checkpoint", P::none(cx)),
        ("active_rule_paths", P::list(cx, Vec::new())?),
        ("discovered_rules", P::list(cx, Vec::new())?),
        ("session_grants", P::list(cx, Vec::new())?),
        ("profile_audit", P::list(cx, Vec::new())?),
        ("spans", P::list(cx, Vec::new())?),
        ("context_manager_pinned_tools", P::list(cx, Vec::new())?),
        ("skill_catalog_block_sha256", P::none(cx)),
    ];
    snapshot.with_defaults(defaults)
}

fn v2_to_v3<P: Payload>(snapshot: P) -> Result<P, P::Error> {
    let cx = snapshot.cx();
    snapshot.with_defaults(vec![("last_request_manifest", P::none(cx))])
}

fn v3_to_v4<P: Payload>(snapshot: P) -> Result<P, P::Error> {
    let cx = snapshot.cx();
    let ledger = snapshot.get("run_work_ledger")?;
    let budget = snapshot.get("subagent_tree_budget")?;
    let mut lifted = snapshot.without(&["run_work_ledger", "subagent_tree_budget"])?;
    let state = P::map(
        cx,
        vec![
            ("run_work_ledger", ledger),
            ("subagent_tree_budget", budget),
        ],
    )?;
    lifted.set(RUN_SCOPED_STATE_SNAPSHOT_KEY, state)?;
    Ok(lifted)
}

/// The fields a step puts first on a lifted tool result.
type ResultDefaults<P> =
    fn(<P as Payload>::Cx) -> Result<Vec<(&'static str, P)>, <P as Payload>::Error>;

/// `{**defaults, **block}` on every `tool_result` block of every message of
/// the history; the rest as it is.
fn lift_tool_results<P: Payload>(snapshot: P, defaults: ResultDefaults<P>) -> Result<P, P::Error> {
    let cx = snapshot.cx();
    let mut lift_block = |block: P| -> Result<P, P::Error> {
        if block.shape() == Shape::Map && block.get("kind")?.eq_text("tool_result")? {
            block.with_defaults(defaults(cx)?)
        } else {
            Ok(block)
        }
    };
    let mut lift_message = |message: P| -> Result<P, P::Error> {
        if message.shape() != Shape::Map {
            return Ok(message);
        }
        message.map_list_field("content_blocks", false, &mut lift_block)
    };
    snapshot.map_list_field("history", true, &mut lift_message)
}

fn v4_to_v5<P: Payload>(snapshot: P) -> Result<P, P::Error> {
    lift_tool_results(snapshot, |cx| {
        Ok(vec![("canonical_ref", P::none(cx)), ("path", P::none(cx))])
    })
}

fn v10_to_v11<P: Payload>(snapshot: P) -> Result<P, P::Error> {
    lift_tool_results(snapshot, |cx| {
        Ok(vec![("images", P::list(cx, Vec::new())?)])
    })
}

/// `_open_intent_for(snapshot, tool_call_id)`: the stored intent record for
/// one call, when the payload carries one.
pub fn open_intent_for<P: Payload>(snapshot: &P, tool_call_id: &P) -> Result<Option<P>, P::Error> {
    let records = snapshot.get("open_intents")?;
    let Some(records) = records.items()? else {
        return Ok(None);
    };
    for record in records {
        if record.shape() == Shape::Map && record.get("tool_call_id")?.eq_value(tool_call_id)? {
            return Ok(Some(record));
        }
    }
    Ok(None)
}

fn v5_to_v6<P: Payload>(snapshot: P) -> Result<P, P::Error> {
    let cx = snapshot.cx();
    let parked = snapshot.get("pending_approval_tool_call_id")?;
    let awaiting = snapshot.get("state")?;
    let intent = if parked.shape() == Shape::Text && parked.truthy()? {
        Some(open_intent_for(&snapshot, &parked)?)
    } else {
        None
    };
    let mut lifted = snapshot.without(&["pending_approval_tool_call_id"])?;
    let interrupts = match intent {
        Some(intent) => {
            let mut kind = V5_KIND_APPROVAL;
            let mut tool_name = P::text(cx, "");
            if let Some(intent) = intent {
                let name = intent.get("tool_name")?;
                tool_name = if name.truthy()? {
                    name.to_text()?
                } else {
                    P::text(cx, "")
                };
                if intent.get("state")?.ne_text(V5_PENDING_APPROVAL_STATE)? {
                    kind = V5_KIND_QUESTION;
                }
            }
            let interrupt_id = {
                let utf8 = parked.utf8()?.expect("a str parked call reads as text");
                let digest = Sha256::digest(utf8.as_bytes());
                let mut id = String::from(V5_INTERRUPT_ID_PREFIX);
                for byte in digest.iter() {
                    let _ = write!(id, "{byte:02x}");
                }
                id.truncate(V5_INTERRUPT_ID_PREFIX.len() + V5_INTERRUPT_ID_HEX_DIGITS);
                id
            };
            let interrupt = P::map(
                cx,
                vec![
                    ("interrupt_id", P::text(cx, &interrupt_id)),
                    ("kind", P::text(cx, kind)),
                    ("tool_call_id", parked),
                    ("tool_name", tool_name),
                    ("payload", P::map(cx, Vec::new())?),
                    ("created_at_ms", P::int(cx, 0)),
                    ("expires_at_ms", P::none(cx)),
                ],
            )?;
            P::list(cx, vec![interrupt])?
        }
        None => {
            if awaiting.eq_text(V5_AWAITING_STATE)? {
                return Err(SnapshotSchemaError::new(
                    "snapshot is AWAITING with no parked call: nothing recorded in it could resume the run",
                )
                .into());
            }
            P::list(cx, Vec::new())?
        }
    };
    lifted.set(PENDING_INTERRUPTS_SNAPSHOT_KEY, interrupts)?;
    Ok(lifted)
}

fn v6_to_v7<P: Payload>(snapshot: P) -> Result<P, P::Error> {
    let cx = snapshot.cx();
    let names = snapshot.get("context_manager_pinned_tools")?;
    let mut rows = Vec::new();
    if let Some(names) = names.items()? {
        for (tick, name) in (1_i64..).zip(names) {
            if name.shape() == Shape::Text {
                rows.push(P::map(
                    cx,
                    vec![("name", name), ("last_used", P::int(cx, tick))],
                )?);
            }
        }
    }
    let mut lifted = snapshot.without(&["context_manager_pinned_tools"])?;
    lifted.set_default("discovered_tools", P::list(cx, rows)?)?;
    lifted.set_default("deferred_tool_groups", P::list(cx, Vec::new())?)?;
    lifted.set_default("tool_group_rules_given", P::list(cx, Vec::new())?)?;
    lifted.set_default("tool_group_rules_mark", P::text(cx, ""))?;
    Ok(lifted)
}

/// `dict(snapshot)` with `key` set to `None` where absent.
fn set_defaults<P: Payload>(snapshot: P, key: &str) -> Result<P, P::Error> {
    let cx = snapshot.cx();
    let mut lifted = snapshot.copy_map()?;
    lifted.set_default(key, P::none(cx))?;
    Ok(lifted)
}

fn v8_to_v9<P: Payload>(snapshot: P) -> Result<P, P::Error> {
    let cx = snapshot.cx();
    let mut lifted = snapshot.copy_map()?;
    lifted.update_map_field(RUN_SCOPED_STATE_SNAPSHOT_KEY, &mut |state| {
        state.set_default("recovery_budget", P::none(cx))
    })?;
    Ok(lifted)
}
