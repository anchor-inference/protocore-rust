// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.stemmers` and `protocore.runtime.text_analysis`.
//!
//! The functions are the crate's. The reference's pattern constants are
//! compiled by Python's `re` from the reference's own spelling, so a reader
//! of `_RU_VERB.pattern` sees what the pin holds; the native stemmer does not
//! run them.

use protocore::runtime::stemmers as core;
use protocore::runtime::text_analysis as analysis;
use pyo3::exceptions::PyIndexError;
use pyo3::prelude::*;
use pyo3::types::{PyFrozenSet, PyModule, PyTuple};

use crate::bind::leaves::add_function;
use crate::surface::namespace;

const STEMMERS: &str = "protocore.runtime.stemmers";
const TEXT: &str = "protocore.runtime.text_analysis";

/// `re.compile(pattern)`.
pub(crate) fn compile<'py>(py: Python<'py>, pattern: &str) -> PyResult<Bound<'py, PyAny>> {
    py.import("re")?.call_method1("compile", (pattern,))
}

fn chars(word: &str) -> Vec<char> {
    word.chars().collect()
}

/// Snowball Russian stem of a lower-case word; ``ё`` is folded to ``е``.
#[pyfunction]
fn stem_russian(word: &str) -> String {
    core::stem_russian(word)
}

/// Porter (1980) stem of a lower-case ASCII word.
#[pyfunction]
fn stem_english(word: &str) -> String {
    core::stem_english(word)
}

/// Stem one folded token with the stemmer its script calls for.
#[pyfunction]
fn stem(token: &str) -> String {
    core::stem(token)
}

/// Start of the Snowball R2 region of ``word``.
#[pyfunction]
fn _ru_r2_start(word: &str) -> usize {
    core::ru_r2_start(&chars(word))
}

/// `word[index]` as Python indexes a string.
fn position(word: &[char], index: isize) -> PyResult<usize> {
    let length = word.len() as isize;
    let at = if index < 0 { index + length } else { index };
    if at < 0 || at >= length {
        return Err(PyIndexError::new_err("string index out of range"));
    }
    Ok(at as usize)
}

/// The reference's recursion, on Python's indexing (a negative index
/// counts from the end; walking past the start is an `IndexError`).
fn is_consonant_at(py: Python<'_>, word: &[char], index: isize) -> PyResult<bool> {
    // One level of the reference's recursion each: a run of `y` long enough
    // is its `RecursionError`.
    crate::rt::depth::level(py, c" in _is_consonant", || {
        let letter = word[position(word, index)?];
        Ok(match letter {
            'a' | 'e' | 'i' | 'o' | 'u' => false,
            'y' => index == 0 || !is_consonant_at(py, word, index - 1)?,
            _ => true,
        })
    })
}

#[pyfunction]
fn _is_consonant(py: Python<'_>, word: &str, index: isize) -> PyResult<bool> {
    is_consonant_at(py, &chars(word), index)
}

/// Porter's *m*: the number of vowel-consonant sequences in ``word``.
#[pyfunction]
fn _measure(word: &str) -> usize {
    core::measure(&chars(word))
}

#[pyfunction]
fn _has_vowel(word: &str) -> bool {
    core::has_vowel(&chars(word))
}

#[pyfunction]
fn _ends_double_consonant(word: &str) -> bool {
    core::ends_double_consonant(&chars(word))
}

/// Consonant-vowel-consonant ending whose last letter is not w, x or y.
#[pyfunction]
fn _ends_cvc(word: &str) -> bool {
    core::ends_cvc(&chars(word))
}

/// Case-fold ``text`` and spell ``ё`` as ``е``.
#[pyfunction]
fn fold(text: &str) -> String {
    analysis::fold(text)
}

/// The folded parts of one identifier-shaped chunk.
#[pyfunction]
fn split_identifier(chunk: &str) -> Vec<String> {
    analysis::split_identifier(chunk)
}

/// Folded words of ``text``, identifiers split with their joined forms kept.
#[pyfunction]
fn raw_tokens(text: &str) -> Vec<String> {
    analysis::raw_tokens(text)
}

/// Folded, identifier-split words of ``text`` with stopwords removed.
#[pyfunction]
fn content_words(text: &str) -> Vec<String> {
    analysis::content_words(text)
}

/// Index terms of ``text``: :func:`content_words`, each stemmed.
#[pyfunction]
fn analyze(text: &str) -> Vec<String> {
    analysis::analyze(text)
}

fn pairs<'py>(py: Python<'py>, table: &[(&str, &str)]) -> PyResult<Bound<'py, PyTuple>> {
    let items = table
        .iter()
        .map(|(suffix, replacement)| PyTuple::new(py, [*suffix, *replacement]))
        .collect::<PyResult<Vec<_>>>()?;
    PyTuple::new(py, items)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, STEMMERS)?;
    ns.add("MIN_STEM_LENGTH", core::MIN_STEM_LENGTH)?;
    ns.add("_RU_VOWELS", core::RU_VOWELS)?;
    for (name, pattern) in [
        ("_CYRILLIC", core::patterns::CYRILLIC),
        ("_RU_RV", core::patterns::RU_RV),
        (
            "_RU_PERFECTIVE_GERUND",
            core::patterns::RU_PERFECTIVE_GERUND,
        ),
        ("_RU_REFLEXIVE", core::patterns::RU_REFLEXIVE),
        ("_RU_ADJECTIVE", core::patterns::RU_ADJECTIVE),
        ("_RU_PARTICIPLE", core::patterns::RU_PARTICIPLE),
        ("_RU_VERB", core::patterns::RU_VERB),
        ("_RU_NOUN", core::patterns::RU_NOUN),
        ("_RU_FINAL_I", core::patterns::RU_FINAL_I),
        ("_RU_DERIVATIONAL", core::patterns::RU_DERIVATIONAL),
        ("_RU_SUPERLATIVE", core::patterns::RU_SUPERLATIVE),
        ("_RU_DOUBLE_N", core::patterns::RU_DOUBLE_N),
        ("_RU_SOFT_SIGN", core::patterns::RU_SOFT_SIGN),
    ] {
        ns.add(name, compile(py, pattern)?)?;
    }
    ns.add("_EN_STEP2", pairs(py, core::EN_STEP2)?)?;
    ns.add("_EN_STEP3", pairs(py, core::EN_STEP3)?)?;
    ns.add("_EN_STEP4", PyTuple::new(py, core::EN_STEP4)?)?;
    for function in [
        wrap_pyfunction!(stem_russian, &ns)?,
        wrap_pyfunction!(stem_english, &ns)?,
        wrap_pyfunction!(stem, &ns)?,
        wrap_pyfunction!(_ru_r2_start, &ns)?,
        wrap_pyfunction!(_is_consonant, &ns)?,
        wrap_pyfunction!(_measure, &ns)?,
        wrap_pyfunction!(_has_vowel, &ns)?,
        wrap_pyfunction!(_ends_double_consonant, &ns)?,
        wrap_pyfunction!(_ends_cvc, &ns)?,
    ] {
        add_function(&ns, STEMMERS, function)?;
    }

    let ns = namespace::module(m, TEXT)?;
    ns.add(
        "_STOPWORDS_EN",
        PyFrozenSet::new(py, analysis::stopwords_en())?,
    )?;
    ns.add(
        "_STOPWORDS_RU",
        PyFrozenSet::new(py, analysis::stopwords_ru())?,
    )?;
    for (name, pattern) in [
        ("_WORD", analysis::patterns::WORD),
        ("_IDENTIFIER", analysis::patterns::IDENTIFIER),
        ("_SEPARATORS", analysis::patterns::SEPARATORS),
        ("_CAMEL_LOWER_UPPER", analysis::patterns::CAMEL_LOWER_UPPER),
        ("_CAMEL_ACRONYM", analysis::patterns::CAMEL_ACRONYM),
        ("_LETTER_DIGIT", analysis::patterns::LETTER_DIGIT),
    ] {
        ns.add(name, compile(py, pattern)?)?;
    }
    for function in [
        wrap_pyfunction!(fold, &ns)?,
        wrap_pyfunction!(split_identifier, &ns)?,
        wrap_pyfunction!(raw_tokens, &ns)?,
        wrap_pyfunction!(content_words, &ns)?,
        wrap_pyfunction!(analyze, &ns)?,
    ] {
        add_function(&ns, TEXT, function)?;
    }
    Ok(())
}
