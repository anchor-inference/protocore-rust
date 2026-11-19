// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `int()` / `float()` read a decimal digit of any script by the Unicode
//! database of the interpreter the crate answers as: GARAY DIGIT ZERO..NINE
//! (U+10D40..U+10D49) are digits from Unicode 16.0, CPython 3.14.
//!
//! One test: the interpreter is a setting of the whole process.

use protocore::contracts::types::lax::{python_float, python_int};
use protocore::runtime::text_analysis;

#[test]
fn digits_of_any_script_are_the_interpreters() {
    let before = text_analysis::python_minor();
    for (minor, new16) in [(12, false), (13, false), (14, true)] {
        text_analysis::set_python_minor(minor);
        assert_eq!(
            python_int("\u{10D41}\u{10D42}"),
            new16.then_some(12),
            "3.{minor}"
        );
        assert_eq!(
            python_float("\u{10D41}.5"),
            new16.then_some(1.5),
            "3.{minor}"
        );
        // Digits every interpreter has.
        assert_eq!(python_int("\u{661}\u{662}"), Some(12));
        assert_eq!(python_int("\u{1d7ce}\u{1d7d9}"), Some(1));
        assert_eq!(python_int("\u{1fbf9}"), Some(9));
    }
    text_analysis::set_python_minor(before);
}
