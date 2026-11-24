// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The text analysis reads `str` and `re` by the Unicode database of the
//! interpreter it answers as: CPython 3.12 has Unicode 15.0, 3.13 15.1, 3.14
//! 16.0 and 3.15 17.0, and a character one of them assigned is a letter, a
//! digit or a cased character there and nothing in the older ones.
//!
//! One test: the interpreter is a setting of the whole process.

use protocore::runtime::text_analysis::{self, analyze, fold, pyre, pystr};

fn finds(pattern: &str, text: &str) -> Vec<String> {
    let re = pyre::compile(pattern, false).expect("compiles");
    re.try_find_iter(text)
        .expect("no give-up")
        .iter()
        .map(|m| text[m.start()..m.end()].to_string())
        .collect()
}

#[test]
fn each_interpreter_reads_its_own_unicode() {
    let before = text_analysis::python_minor();
    assert_eq!(before, text_analysis::DEFAULT_PYTHON_MINOR);
    // CYRILLIC CAPITAL LETTER TJE + its small letter, GARAY DIGIT ONE,
    // CJK UNIFIED IDEOGRAPH-2EBF0.
    let tje = "\u{1C89}\u{1C8A}";
    // LATIN CAPITAL LETTER PEN + its small letter, TOLONG SIKI DIGIT ONE: Unicode 17.0.
    let pen = "\u{A7CE}\u{A7CF}";
    for minor in [12, 13, 14, 15] {
        text_analysis::set_python_minor(minor);
        let new16 = minor >= 14;
        let new151 = minor >= 13;
        let new17 = minor >= 15;
        assert_eq!(
            pystr::unicode_version(),
            text_analysis::unicode_version(minor)
        );
        assert_eq!(pystr::is_alpha('\u{1C89}'), new16, "3.{minor}");
        assert_eq!(pystr::is_digit('\u{10D41}'), new16, "3.{minor}");
        assert_eq!(pystr::is_alpha('\u{2EBF0}'), new151, "3.{minor}");
        assert_eq!(pystr::is_alpha('\u{A7CE}'), new17, "3.{minor}");
        assert_eq!(pystr::is_digit('\u{11DE1}'), new17, "3.{minor}");
        assert_eq!(
            fold(pen),
            if new17 { "\u{A7CF}\u{A7CF}" } else { pen },
            "3.{minor}"
        );
        assert_eq!(finds(r"\w+", pen).len(), usize::from(new17), "3.{minor}");
        assert_eq!(
            finds("(?i)\u{A7CF}", pen).len(),
            if new17 { 2 } else { 1 },
            "3.{minor}"
        );
        assert_eq!(
            fold(tje),
            if new16 { "\u{1C8A}\u{1C8A}" } else { tje },
            "3.{minor}"
        );
        assert_eq!(analyze(tje).is_empty(), !new16, "3.{minor}");
        // `re` on the same interpreter, `\w`, `\d` and IGNORECASE alike.
        assert_eq!(
            finds(r"\w+", tje),
            if new16 { vec![tje.to_string()] } else { vec![] }
        );
        assert_eq!(finds(r"\d", "\u{10D41}").len(), usize::from(new16));
        assert_eq!(
            finds("(?i)\u{1C8A}", tje).len(),
            if new16 { 2 } else { 1 },
            "3.{minor}"
        );
    }
    // A pattern compiled for an interpreter keeps its classes, whatever the
    // process answers as later.
    text_analysis::set_python_minor(12);
    let for14 = pyre::compile_for(r"\w+", pyre::Flags::NONE, 14).expect("compiles");
    assert_eq!(for14.try_find_iter(tje).expect("no give-up").len(), 1);
    let for12 = pyre::compile_for("(?i)\u{1C8A}", pyre::Flags::NONE, 12).expect("compiles");
    text_analysis::set_python_minor(14);
    assert_eq!(for12.try_find_iter(tje).expect("no give-up").len(), 1);
    // `str`'s case mappings by the same database, a final sigma as CPython places it.
    for minor in [12, 14] {
        text_analysis::set_python_minor(minor);
        let new16 = minor >= 14;
        assert_eq!(
            pystr::upper(tje),
            if new16 { "\u{1C89}\u{1C89}" } else { tje }
        );
        assert_eq!(
            pystr::lower(tje),
            if new16 { "\u{1C8A}\u{1C8A}" } else { tje }
        );
        assert_eq!(
            pystr::swapcase(tje),
            if new16 { "\u{1C8A}\u{1C89}" } else { tje }
        );
        assert_eq!(
            pystr::lower("ΑΣ ΑΣ. Σ ΑΣΑ ἈΣ\u{313}"),
            "ας ας. σ ασα ἀς\u{313}"
        );
        assert_eq!(pystr::title("ǆx ΑΣ ßa"), "ǅx Ας Ssa");
        assert_eq!(pystr::capitalize("ǆX ΑΣ"), "ǅx ας");
        assert_eq!(pystr::upper("ß ﬁ ŉ"), "SS FI ʼN");
        assert_eq!(pystr::lower("İ"), "i\u{307}");
        assert!(pystr::str_all("½٣", pystr::is_numeric));
        assert!(!pystr::str_all("½", pystr::is_str_digit));
        assert!(pystr::str_all("²", pystr::is_str_digit));
        assert!(!pystr::str_all("²", pystr::is_decimal));
        assert_eq!(pystr::is_printable('\u{1C89}'), new16);
        assert!(!pystr::is_printable('\u{A0}'));
    }
    text_analysis::set_python_minor(before);
}
