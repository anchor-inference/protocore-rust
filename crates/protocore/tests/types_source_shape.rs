// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Two properties the reference asserts over the text of its package, asserted
//! over the text of this one: the evidence names kept only for their type are
//! still used as one, and the tool context's metadata bag is read only
//! through the accessors of `contracts/tools.rs`.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// Declarations of `contracts/evidence.py` reachable only as the type of a
/// field or an argument of a model the loop builds (its own list).
const REACHED_ONLY_AS_A_TYPE: [&str; 15] = [
    "ArtifactDeclaration",
    "CitationSpan",
    "DeliveryMode",
    "EvidenceLedgerReference",
    "InheritedEvidencePrefix",
    "InvalidVerificationTransitionError",
    "ReleaseDecision",
    "RequirementsManifest",
    "VerificationCheckResult",
    "VerificationCheckStatus",
    "VerificationFinding",
    "VerificationReport",
    "VerificationResourceUse",
    "VerificationSeverity",
    "assert_verification_transition",
];

fn occurrences(text: &str, name: &str) -> usize {
    let mut found = 0;
    let mut from = 0;
    while let Some(at) = text[from..].find(name) {
        let start = from + at;
        let end = start + name.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        if !word(before) && !word(after) {
            found += 1;
        }
        from = end;
    }
    found
}

#[test]
fn every_retained_evidence_name_is_defined_and_used_as_a_type() {
    let text = fs::read_to_string(root().join("protocore/src/contracts/evidence.rs")).unwrap();
    for name in REACHED_ONLY_AS_A_TYPE {
        // The definition, and at least one other mention: a field's type, an
        // argument's, a constructor's. Without the second the name is an
        // ordinary unused declaration and the reason for keeping it is gone.
        let found = occurrences(&text, name);
        assert!(
            found >= 2,
            "{name} is defined but no longer used as a type ({found})"
        );
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn nothing_reaches_into_the_bag_behind_the_accessors() {
    let mut files = Vec::new();
    for crate_dir in ["protocore/src", "protocore-py/src", "protocore-openai/src"] {
        rust_files(&root().join(crate_dir), &mut files);
    }
    assert!(
        files.len() > 100,
        "the sweep found only {} files",
        files.len()
    );
    let accessors = Path::new("protocore")
        .join("src")
        .join("contracts")
        .join("tools.rs");
    let mut offenders = Vec::new();
    for path in files {
        let relative = path.strip_prefix(root()).unwrap().to_path_buf();
        if relative == accessors {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for (number, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            for bag in ["ctx", "context", "tool_context", "tool_ctx"] {
                let pattern = format!("{bag}.metadata");
                let reads = occurrences(code, &pattern);
                if reads > 0 {
                    offenders.push(format!("{}:{}", relative.display(), number + 1));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these read the metadata bag directly instead of through read_metadata / has_metadata / copy_metadata: {offenders:?}"
    );
}

#[test]
fn the_accessors_are_the_one_module_that_reads_the_bag() {
    // The sweep above would pass over a tree that never read the bag at all.
    let text = fs::read_to_string(root().join("protocore/src/contracts/tools.rs")).unwrap();
    assert!(occurrences(&text, "context.metadata") >= 3);
}
