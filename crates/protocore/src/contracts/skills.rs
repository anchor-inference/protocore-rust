// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/skills.py @ 5e0f073.
//!
//! The data of the skill catalog: the entry point of a skill bundle, an index
//! entry, the create/update payload, a file of a multi-file bundle, and the
//! error hierarchy, and the full payload of a skill (its manifest, a
//! `contracts::types::SkillManifest`, and its body). The catalog itself
//! (`ISkillStore`) is a port (`crate::ports`).

use serde::Serialize;

use crate::contracts::types::SkillManifest;
use crate::contracts::types::lax::document::{
    Document, Fields, boolean, integer_ge, model, nullable, string,
};

/// The bundle-relative path of a skill's entry point; every bundle has
/// exactly one file there.
pub const SKILL_ENTRY_PATH: &str = "SKILL.md";

/// The MIME type of the entry point.
pub const SKILL_ENTRY_MIME_TYPE: &str = "text/markdown";

/// The skill catalog's errors (`SkillStoreError` and its subclasses).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SkillStoreError {
    /// `SkillStoreError` itself.
    #[error("{0}")]
    Other(String),
    /// `SkillNotFoundError`: no skill by that id or name.
    #[error("{0}")]
    NotFound(String),
    /// `SkillConflictError`: the name is taken in the bank.
    #[error("{0}")]
    Conflict(String),
}

impl SkillStoreError {
    /// The reference's class names, from this error's class up to the base.
    pub fn lineage(&self) -> &'static [&'static str] {
        match self {
            SkillStoreError::Other(_) => &["SkillStoreError"],
            SkillStoreError::NotFound(_) => &["SkillNotFoundError", "SkillStoreError"],
            SkillStoreError::Conflict(_) => &["SkillConflictError", "SkillStoreError"],
        }
    }

    /// The reference's class name of this error.
    pub fn class_name(&self) -> &'static str {
        self.lineage()[0]
    }
}

/// A skill's index entry, without its body (`SkillIndexEntry`, frozen).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SkillIndexEntry {
    /// The skill's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// What it is for, as the model reads it in the catalogue.
    pub description: String,
    /// Whether it is offered to the model.
    pub enabled: bool,
}

impl Document for SkillIndexEntry {
    const CLASS: &'static str = "SkillIndexEntry";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let id = f.required("id", string);
        let name = f.required("name", string);
        let description = f.required("description", string);
        let enabled = f.optional("enabled", || true, boolean);
        Some(Self {
            id: id?,
            name: name?,
            description: description?,
            enabled: enabled?,
        })
    }
}

/// The create / update payload (`SkillUpsertInput`, frozen).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SkillUpsertInput {
    /// The skill's name.
    pub name: String,
    /// What it is for.
    pub description: String,
    /// Its body, in Markdown.
    pub body_md: String,
    /// Whether it is offered to the model.
    pub enabled: bool,
}

impl Document for SkillUpsertInput {
    const CLASS: &'static str = "SkillUpsertInput";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let name = f.required("name", string);
        let description = f.required("description", string);
        let body_md = f.required("body_md", string);
        let enabled = f.optional("enabled", || true, boolean);
        Some(Self {
            name: name?,
            description: description?,
            body_md: body_md?,
            enabled: enabled?,
        })
    }
}

/// One file of a multi-file skill bundle (`SkillFileRef`, frozen); its bytes
/// live in the blob store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SkillFileRef {
    /// Bundle-relative (`SKILL.md`, `helpers/util.py`).
    pub path: String,
    /// At least 0.
    pub size_bytes: i64,
    /// The file's media type.
    pub mime_type: String,
    /// Lowercase hex SHA-256 of the body.
    pub content_hash: String,
}

impl Document for SkillFileRef {
    const CLASS: &'static str = "SkillFileRef";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let path = f.required("path", string);
        let size_bytes = f.required("size_bytes", integer_ge(0));
        let mime_type = f.required("mime_type", string);
        let content_hash = f.required("content_hash", string);
        Some(Self {
            path: path?,
            size_bytes: size_bytes?,
            mime_type: mime_type?,
            content_hash: content_hash?,
        })
    }
}

/// A manifest read as a field of a store model: `SkillManifest` is
/// `contracts::types`'s, read here by the same rules as the models around it.
impl Document for SkillManifest {
    const CLASS: &'static str = "SkillManifest";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let id = f.required("id", string);
        let name = f.required("name", string);
        let description = f.required("description", string);
        let tenant_id = f.optional("tenant_id", || None, nullable(string));
        let bundle_ref = f.optional("bundle_ref", || None, nullable(string));
        Some(Self {
            id: id?,
            name: name?,
            description: description?,
            tenant_id: tenant_id?,
            bundle_ref: bundle_ref?,
        })
    }
}

/// A skill's full payload: manifest and body markdown (`SkillBundle`, frozen).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SkillBundle {
    /// The skill's manifest.
    pub manifest: SkillManifest,
    /// Its body, in Markdown.
    pub body: String,
}

impl Document for SkillBundle {
    const CLASS: &'static str = "SkillBundle";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let manifest = f.required("manifest", model::<SkillManifest>);
        let body = f.required("body", string);
        Some(Self {
            manifest: manifest?,
            body: body?,
        })
    }
}

crate::store_document_serde!(SkillIndexEntry, SkillUpsertInput, SkillFileRef, SkillBundle);
