// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust Protocore runtime.
//!
//! This crate is the native translation of `protocore-community`. It has no
//! PyO3 dependency; Python substitution lives in `protocore-py`. Module
//! layout follows `export/SOURCE_MAP.toml` and is filled in as files are
//! exported. Until then this crate only advertises the package version
//! matching the pinned community release.

/// Package version, lockstep with community `pyproject.toml`.
pub const VERSION: &str = "2.0.0a3";

/// Pinned `protocore-community` commit this crate is translating.
pub const UPSTREAM_COMMIT: &str = "c326b1a7ad6eab880a37e98d4d48a8ba9fba52d4";

#[cfg(test)]
mod tests {
    #[test]
    fn version_matches_community_pyproject() {
        assert_eq!(crate::VERSION, "2.0.0a3");
    }
}
