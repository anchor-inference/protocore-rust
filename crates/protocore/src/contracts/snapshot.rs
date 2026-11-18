// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/snapshot.py @ 5e0f073.
//!
//! The run snapshot's schema: how it states its own version, and who may read
//! it. A snapshot is written by one process and read by another, and the two
//! are not guaranteed to be the same build, so the payload states its schema
//! version and a reader that cannot place it refuses it. An older payload is
//! brought forward by an upcaster chain, one step per version; a version with
//! no step is a refusal.
//!
//! The chain is written once, over [`Payload`]: what a step reads of a value
//! and how it builds one. The crate reads `serde_json::Value` payloads
//! ([`migrate_snapshot`], with `preserve_order`, so key order is the
//! reference's); the binding implements [`Payload`] over Python objects, so a
//! payload a host hands in is read in place and keeps its values' identity
//! where the reference keeps it.

mod json;
mod payload;
mod pyrepr;
mod upcasters;

pub use json::{JsonPayload, migrate_snapshot, read_json_schema_version};
pub use payload::{Payload, SchemaVersion, Shape, VersionNumber};
pub use pyrepr::python_compact_json;
pub use upcasters::{
    BuiltinUpcaster, RegisterError, UpcasterRegistry, open_intent_for, read_schema_version,
    upgrade_with,
};

/// Where the version lives inside the snapshot payload.
pub const SNAPSHOT_SCHEMA_KEY: &str = "schema_version";

/// The schema version this build writes and can read after upcasting.
pub const SNAPSHOT_SCHEMA_VERSION: i64 = 11;

/// Where the run's own state sits inside the snapshot payload: the tree's
/// cumulative work ledger and the capacity of its concurrency budget.
pub const RUN_SCOPED_STATE_SNAPSHOT_KEY: &str = "run_scoped_state";

/// Where everything the run is waiting for sits inside the snapshot payload.
pub const PENDING_INTERRUPTS_SNAPSHOT_KEY: &str = "pending_interrupts";

/// The intent state a version-5 build stamped on a call a gate had parked.
/// Any other state on the parked call means the tool had already been
/// reached.
pub const V5_PENDING_APPROVAL_STATE: &str = "PENDING_APPROVAL";

/// A snapshot cannot be read as the schema this build understands.
///
/// The reference's `SnapshotSchemaError` subclasses `ValueError`; the
/// binding raises the facade's class with this message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SnapshotSchemaError {
    message: String,
}

impl SnapshotSchemaError {
    /// A refusal with the reference's message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The message, as the reference words it.
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// A built-in step was handed a value that is not a mapping.
///
/// The reference's steps read their input with `dict(...)`, `.get` and
/// `**`, which accept any mapping; the crate's steps read a mapping of the
/// payload's own kind (a `dict` in Python) and refuse anything else loudly
/// rather than guess at a foreign mapping's protocol. Inside the chain this
/// cannot happen: the chain starts from a mapping and every built-in step
/// returns one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a snapshot upcaster reads a dict, got {type_name}")]
pub struct UpcasterInputError {
    /// The Python name of the value's type.
    pub type_name: String,
}

/// Every way reading a `serde_json::Value` snapshot can fail.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SnapshotError {
    /// The reference's `SnapshotSchemaError`.
    #[error(transparent)]
    Schema(#[from] SnapshotSchemaError),
    /// A built-in step was handed something other than a mapping.
    #[error(transparent)]
    Input(#[from] UpcasterInputError),
    /// A value the reference would render with `str()` that this crate cannot
    /// render exactly as Python does (a container holding non-ASCII text);
    /// refused rather than rendered differently.
    #[error("cannot render {0} as Python's str() does")]
    Unrenderable(String),
    /// A step of a host's registry returned a value the chain cannot stamp
    /// its version on (the reference's `upgraded[key] = ...` on a non-mapping).
    #[error("'{type_name}' object does not support item assignment")]
    NotAssignable {
        /// The Python name of the value's type.
        type_name: String,
    },
    /// A host step failed.
    #[error("{0}")]
    Step(String),
}
