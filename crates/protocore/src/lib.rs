// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust Protocore runtime.
//!
//! This crate is the native translation of the upstream core (`anchor-inference/protocore`). A turn
//! runs here without the Python interpreter: no GIL, no CPython GC, no
//! Pydantic, no asyncio. That is a feature of the crate, not a property of
//! the bindings.
//!
//! This crate must not depend on PyO3. Python substitution lives in
//! `protocore-py` and may yield events to a Python host at the boundary;
//! it must not move the loop here. Module layout follows
//! `export/SOURCE_MAP.toml`.

// One call needs unsafe code (the monotonic clock, `exec::clock`); it is
// allowed where it is made and nowhere else.
#![deny(unsafe_code)]
// Every public item says what it is: the crate is a library for Rust hosts.
#![deny(missing_docs)]

pub mod constants;
pub mod contracts;
pub mod events;
pub mod exec;
pub mod hooks;
pub mod ingress;
pub mod json_utils;
pub mod ports;
pub mod prompts;
pub mod providers;
pub mod runtime;
pub mod safety;
/// In-memory adapters and test doubles (feature `test-support`): what tests
/// build a turn from. Outside the crate's semver promise.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod tests_support;
pub mod tools;

/// The version the package reports as `protocore.__version__`, character for
/// character as the reference states it. A host that reads a version off the
/// package reads the same string here, whichever of the two it installed.
pub const VERSION: &str = "2.0.0a26";

/// Pinned upstream core commit (`anchor-inference/protocore`) this crate is translating.
pub const UPSTREAM_COMMIT: &str = "5e0f07377fd0f2868db300d162e7be5cbe1a7e47";

#[cfg(test)]
mod tests {
    #[test]
    fn version_matches_the_reference_package() {
        assert_eq!(crate::VERSION, "2.0.0a26");
    }

    #[test]
    fn the_test_doubles_are_built_only_on_request() {
        let manifest = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        let features = manifest
            .split("[features]")
            .nth(1)
            .and_then(|rest| rest.split("\n[").next())
            .expect("the manifest declares features");
        assert!(features.contains("test-support = []"));
        assert!(
            !features
                .lines()
                .any(|line| line.trim_start().starts_with("default")),
            "no default feature turns the test doubles on"
        );
        let lib = include_str!("lib.rs");
        let gated =
            "#[cfg(any(test, feature = \"test-support\"))]\n#[doc(hidden)]\npub mod tests_support;";
        assert!(
            lib.contains(gated),
            "tests_support is gated on the feature and hidden"
        );
    }

    #[test]
    fn runtime_crate_does_not_depend_on_bindings() {
        let manifest = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        let needle = ["py", "o3"].concat();
        let lower = manifest.to_ascii_lowercase();
        assert!(
            !lower.contains(&needle),
            "crates/protocore must stay GIL-free: no interpreter bindings in the manifest"
        );
    }
}
