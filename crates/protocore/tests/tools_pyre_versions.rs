// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `pyre` reads a pattern as the `re` of the interpreter it is compiled for.
//!
//! The interpreters' `re` differ: from CPython 3.14 `\B` matches an empty
//! text (`re.search(r"\B", "")` finds `(0, 0)`), where 3.12 and 3.13 find
//! nothing. Everywhere else `\B` is the same on all three.

use protocore::runtime::text_analysis::{self, pyre};

fn spans(minor: u32, pattern: &str, text: &str) -> Vec<(usize, usize)> {
    let re = pyre::compile_for(pattern, pyre::Flags::NONE, minor).expect("compiles");
    re.try_find_iter(text)
        .expect("no give-up")
        .iter()
        .map(|m| (m.start(), m.end()))
        .collect()
}

#[test]
fn non_boundary_in_an_empty_text_is_the_interpreters() {
    assert_eq!(spans(12, r"\B", ""), Vec::<(usize, usize)>::new());
    assert_eq!(spans(13, r"\B", ""), Vec::<(usize, usize)>::new());
    assert_eq!(spans(14, r"\B", ""), vec![(0, 0)]);
    assert_eq!(spans(14, r"^\B$", ""), vec![(0, 0)]);
}

#[test]
fn non_boundary_elsewhere_is_alike() {
    for text in ["ab", "a b", " ", "ё-ж", "x_1"] {
        assert_eq!(spans(12, r"\B", text), spans(14, r"\B", text), "{text:?}");
    }
    assert_eq!(spans(14, r"\B", "ab"), vec![(1, 1)]);
}

#[test]
fn compiled_without_a_version_it_is_the_selected_interpreters() {
    let re = pyre::compile_with(r"\B", pyre::Flags::NONE).expect("compiles");
    let found = re.try_find_iter("").expect("no give-up").len();
    let want = usize::from(text_analysis::python_minor() >= 14);
    assert_eq!(found, want);
}
