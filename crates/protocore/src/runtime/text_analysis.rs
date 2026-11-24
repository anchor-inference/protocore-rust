// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/text_analysis.py @ 0e80b0c.
//!
//! Tokenising text for tool retrieval: identifiers, case, stopwords, stems.
//! One analyser serves both sides of a match, so a word reaches the index in
//! exactly the form a query looks it up in. The steps, in order: identifier
//! splitting (CamelCase, `snake_case`, `kebab-case`, dotted and slashed
//! paths, letter/digit boundaries, with the joined form and the joined form
//! of every tail kept), case folding with `ё` spelled `е`, English and
//! Russian stopwords, stemming ([`crate::runtime::stemmers`]).
//!
//! The reference reads characters through Python's `str` and `re`, whose
//! classes come from the interpreter's Unicode database. [`pystr`] answers
//! the same questions from tables read off the reference interpreter
//! (`text_analysis/tables.rs`, written by `export/scripts/gen_text_tables.py`).

use std::collections::HashSet;
use std::sync::OnceLock;

use crate::runtime::stemmers::stem;

// Generated (`export/scripts/gen_text_tables.py`), checked byte for byte: not formatted.
#[rustfmt::skip]
mod tables;

/// A class of characters on every interpreter of [`tables::VERSIONS`]: the
/// ranges all of them share, and per interpreter the ranges only it adds.
struct RangeTable {
    common: &'static [(u32, u32)],
    only: &'static [&'static [(u32, u32)]],
}

/// A map from characters on every interpreter of [`tables::VERSIONS`]: the
/// entries all of them share, and per interpreter the entries only it has.
struct MapTable {
    common: &'static [(u32, &'static str)],
    only: &'static [&'static [(u32, &'static str)]],
}

fn within(table: &[(u32, u32)], code: u32) -> bool {
    table
        .binary_search_by(|&(low, high)| {
            if high < code {
                std::cmp::Ordering::Less
            } else if low > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// The place of CPython `3.<minor>` in [`tables::VERSIONS`]: its own, else
/// the newest older one, else the oldest.
fn version_index(minor: u32) -> usize {
    tables::VERSIONS
        .iter()
        .rposition(|&(version, _)| version <= minor)
        .unwrap_or(0)
}

/// Ranges merged in order, adjacent ones joined.
fn merge_ranges(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (low, high) in ranges {
        match out.last_mut() {
            Some(last) if low <= last.1.saturating_add(1) => last.1 = last.1.max(high),
            _ => out.push((low, high)),
        }
    }
    out
}

impl RangeTable {
    fn contains(&self, minor: u32, c: char) -> bool {
        let code = c as u32;
        within(self.common, code)
            || self
                .only
                .get(version_index(minor))
                .is_some_and(|only| within(only, code))
    }

    /// Every range of the class on CPython `3.<minor>`, in order.
    fn ranges(&self, minor: u32) -> Vec<(u32, u32)> {
        let only = self.only.get(version_index(minor)).copied().unwrap_or(&[]);
        merge_ranges(self.common.iter().chain(only).copied().collect())
    }
}

impl RangeTable {
    /// The range of the class that holds `c` on CPython `3.<minor>`.
    fn range_of(&self, minor: u32, c: char) -> Option<(u32, u32)> {
        let code = c as u32;
        let find = |table: &[(u32, u32)]| {
            table
                .binary_search_by(|&(low, high)| {
                    if high < code {
                        std::cmp::Ordering::Less
                    } else if low > code {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .ok()
                .map(|index| table[index])
        };
        find(self.common).or_else(|| {
            self.only
                .get(version_index(minor))
                .and_then(|only| find(only))
        })
    }
}

impl MapTable {
    fn get(&self, minor: u32, c: char) -> Option<&'static str> {
        let code = c as u32;
        let find = |entries: &'static [(u32, &'static str)]| {
            entries
                .binary_search_by_key(&code, |&(key, _)| key)
                .ok()
                .map(|index| entries[index].1)
        };
        self.only
            .get(version_index(minor))
            .and_then(|only| find(only))
            .or_else(|| find(self.common))
    }

    /// Every entry on CPython `3.<minor>`, by code point.
    fn entries(&self, minor: u32) -> Vec<(u32, &'static str)> {
        let only = self.only.get(version_index(minor)).copied().unwrap_or(&[]);
        let mut out: Vec<(u32, &'static str)> = self.common.iter().chain(only).copied().collect();
        out.sort_unstable_by_key(|&(code, _)| code);
        out
    }
}

/// The Unicode version of CPython `3.<minor>`'s database, as the tables
/// carry it (`unicodedata.unidata_version`).
pub fn unicode_version(minor: u32) -> &'static str {
    tables::VERSIONS
        .get(version_index(minor))
        .map_or("", |&(_, version)| version)
}

/// Python's `str` predicates and `re` classes, by the Unicode database of the
/// interpreter the text analysis answers as ([`python_minor`]).
pub mod pystr {
    use super::{python_minor, tables};

    /// The Unicode version the classes are read from now.
    pub fn unicode_version() -> &'static str {
        super::unicode_version(python_minor())
    }

    /// `re`'s `\w`.
    #[inline]
    pub fn is_word(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_alphanumeric() || c == '_';
        }
        tables::WORD.contains(python_minor(), c)
    }

    /// `re`'s `\d`.
    #[inline]
    pub fn is_digit(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_digit();
        }
        tables::DIGIT.contains(python_minor(), c)
    }

    /// `re`'s `\s`, and what `str.split()` / `str.strip()` cut at.
    #[inline]
    pub fn is_space(c: char) -> bool {
        if c.is_ascii() {
            return matches!(
                c,
                ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1f'
            );
        }
        tables::SPACE.contains(python_minor(), c)
    }

    /// `c.isalpha()`.
    #[inline]
    pub fn is_alpha(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_alphabetic();
        }
        tables::ALPHA.contains(python_minor(), c)
    }

    /// `c.islower()` of one character.
    #[inline]
    pub fn is_lower(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_lowercase();
        }
        tables::LOWER.contains(python_minor(), c)
    }

    /// `c.isupper()` of one character.
    #[inline]
    pub fn is_upper(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_uppercase();
        }
        tables::UPPER.contains(python_minor(), c)
    }

    /// A titlecase character that is not upper case.
    #[inline]
    fn is_title_only(c: char) -> bool {
        !c.is_ascii() && tables::TITLE.contains(python_minor(), c)
    }

    /// `text.isalpha()`.
    pub fn str_is_alpha(text: &str) -> bool {
        !text.is_empty() && text.chars().all(is_alpha)
    }

    /// `text.islower()`.
    pub fn str_is_lower(text: &str) -> bool {
        let mut cased = false;
        for c in text.chars() {
            if is_upper(c) || is_title_only(c) {
                return false;
            }
            if !cased && is_lower(c) {
                cased = true;
            }
        }
        cased
    }

    /// `text.istitle()`.
    pub fn str_is_title(text: &str) -> bool {
        let mut cased = false;
        let mut previous_is_cased = false;
        for c in text.chars() {
            if is_upper(c) || is_title_only(c) {
                if previous_is_cased {
                    return false;
                }
                previous_is_cased = true;
                cased = true;
            } else if is_lower(c) {
                if !previous_is_cased {
                    return false;
                }
                previous_is_cased = true;
                cased = true;
            } else {
                previous_is_cased = false;
            }
        }
        cased
    }

    /// `text.isupper()`.
    pub fn str_is_upper(text: &str) -> bool {
        let mut cased = false;
        for c in text.chars() {
            if is_lower(c) || is_title_only(c) {
                return false;
            }
            if !cased && is_upper(c) {
                cased = true;
            }
        }
        cased
    }

    /// Append `c.casefold()` to `out`.
    #[inline]
    pub fn push_casefold(out: &mut String, c: char) {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
            return;
        }
        match tables::FOLD.get(python_minor(), c) {
            Some(folded) => out.push_str(folded),
            None => out.push(c),
        }
    }

    /// `text.casefold()`.
    pub fn casefold(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            push_casefold(&mut out, c);
        }
        out
    }

    /// `text.strip()`.
    pub fn strip(text: &str) -> &str {
        text.trim_matches(is_space)
    }

    /// `text.split()`.
    pub fn split_whitespace(text: &str) -> impl Iterator<Item = &str> {
        text.split(is_space).filter(|piece| !piece.is_empty())
    }

    /// `re.findall(r"\w+", text)`.
    pub fn words(text: &str) -> impl Iterator<Item = &str> {
        text.split(|c: char| !is_word(c))
            .filter(|piece| !piece.is_empty())
    }

    /// `c.isdecimal()`: the same class as `re`'s `\d`.
    #[inline]
    pub fn is_decimal(c: char) -> bool {
        is_digit(c)
    }

    /// `unicodedata.decimal(c)`: the value of a decimal digit of any script.
    /// Unicode keeps every run of decimal digits whole, zero to nine, so a
    /// range of the class starts at a zero.
    pub fn decimal_value(c: char) -> Option<u32> {
        if c.is_ascii() {
            return c.to_digit(10);
        }
        tables::DIGIT
            .range_of(python_minor(), c)
            .map(|(low, _)| (c as u32 - low) % 10)
    }

    /// `c.isdigit()` of one character.
    #[inline]
    pub fn is_str_digit(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_digit();
        }
        tables::STR_DIGIT.contains(python_minor(), c)
    }

    /// `c.isnumeric()` of one character.
    #[inline]
    pub fn is_numeric(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_digit();
        }
        tables::NUMERIC.contains(python_minor(), c)
    }

    /// `c.isalnum()` of one character: alphabetic or numeric (`isdecimal`
    /// and `isdigit` are within `isnumeric`).
    #[inline]
    pub fn is_alnum(c: char) -> bool {
        is_alpha(c) || is_numeric(c)
    }

    /// `c.isprintable()` of one character.
    #[inline]
    pub fn is_printable(c: char) -> bool {
        if c.is_ascii() {
            return !c.is_ascii_control();
        }
        tables::PRINTABLE.contains(python_minor(), c)
    }

    /// Unicode's `Cased`: lower case, upper case or title case.
    #[inline]
    pub fn is_cased(c: char) -> bool {
        is_lower(c) || is_upper(c) || is_title_only(c)
    }

    /// `text.isnumeric()`, `text.isdigit()`, `text.isdecimal()`,
    /// `text.isalnum()`, `text.isspace()`: every character, and one at least.
    pub fn str_all(text: &str, test: fn(char) -> bool) -> bool {
        !text.is_empty() && text.chars().all(test)
    }

    const CAPITAL_SIGMA: char = '\u{3A3}';

    /// `text[at]` as `str.lower` writes it: a capital sigma ends a word
    /// (`ς`) after a cased character and before none, case-ignorable ones
    /// skipped (`handle_capital_sigma` of CPython).
    fn push_lower_at(out: &mut String, text: &[char], at: usize) {
        let c = text[at];
        if c == CAPITAL_SIGMA {
            let minor = python_minor();
            let ignorable = |c: char| tables::SIGMA_IGNORABLE.contains(minor, c);
            let cased = |c: char| tables::SIGMA_CASED.contains(minor, c);
            let before = text[..at].iter().rev().find(|&&c| !ignorable(c));
            let mut final_sigma = before.is_some_and(|&c| cased(c));
            if final_sigma {
                let after = text[at + 1..].iter().find(|&&c| !ignorable(c));
                final_sigma = after.is_none_or(|&c| !cased(c));
            }
            out.push(if final_sigma { '\u{3C2}' } else { '\u{3C3}' });
            return;
        }
        push_mapped(out, &tables::LOWER_MAP, c);
    }

    fn push_mapped(out: &mut String, table: &super::MapTable, c: char) {
        match table.get(python_minor(), c) {
            Some(mapped) => out.push_str(mapped),
            None => out.push(c),
        }
    }

    fn push_upper(out: &mut String, c: char) {
        push_mapped(out, &tables::UPPER_MAP, c);
    }

    fn push_title(out: &mut String, c: char) {
        match tables::TITLE_MAP.get(python_minor(), c) {
            Some(mapped) => out.push_str(mapped),
            None => push_upper(out, c),
        }
    }

    /// `text.lower()`.
    pub fn lower(text: &str) -> String {
        if text.is_ascii() {
            return text.to_ascii_lowercase();
        }
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        for at in 0..chars.len() {
            push_lower_at(&mut out, &chars, at);
        }
        out
    }

    /// `text.upper()`.
    pub fn upper(text: &str) -> String {
        if text.is_ascii() {
            return text.to_ascii_uppercase();
        }
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            push_upper(&mut out, c);
        }
        out
    }

    /// `text.capitalize()`: the first character in title case, the rest
    /// lower case.
    pub fn capitalize(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        if let Some(&first) = chars.first() {
            push_title(&mut out, first);
        }
        for at in 1..chars.len() {
            push_lower_at(&mut out, &chars, at);
        }
        out
    }

    /// `text.title()`: a character after a cased one lower case, any other
    /// in title case.
    pub fn title(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut previous_is_cased = false;
        for at in 0..chars.len() {
            let c = chars[at];
            if previous_is_cased {
                push_lower_at(&mut out, &chars, at);
            } else {
                push_title(&mut out, c);
            }
            previous_is_cased = is_cased(c);
        }
        out
    }

    /// `text.swapcase()`.
    pub fn swapcase(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        for at in 0..chars.len() {
            let c = chars[at];
            if is_upper(c) {
                push_lower_at(&mut out, &chars, at);
            } else if is_lower(c) {
                push_upper(&mut out, c);
            } else {
                out.push(c);
            }
        }
        out
    }
}

const STOPWORDS_EN_TEXT: &str = "
    a an the and or but of for in on at to from with without as is are was were
    be been being this that these those it its by if then else do does did have
    has had i you he she we they them us our your my me his her their not no so
    than too very can will just only also into any all each which what who when
    where how why there here please pls plz can could would should may might must
    shall let lets want need get got make im hey hi ok okay thanks thank
";

const STOPWORDS_RU_TEXT: &str = "
    и в во не на что я с со как а то все она так его но да ты к у же вы за бы по
    только ее мне было вот от меня еще нет о об из ему теперь когда даже ну вдруг
    ли если уже или ни быть был него до вас нибудь опять уж вам ведь там потом
    себя ничего ей может они тут где есть надо ней для мы тебя их чем была сам
    это этот эта эти этого этой мой моя мои мое твой наш наша наши ваш свой свою
    свое который которая которые которое какой какая какие очень просто тоже
    также сейчас пока тогда вообще чтобы чтоб
    пожалуйста плз плиз пжл пжлст слушай короче давай давайте можешь можете
    можно нужно нужен нужна хочу хотел хотела типа кстати ладно окей ок
    спасибо спс блин
";

/// The English stopwords (`_STOPWORDS_EN`), sorted.
pub fn stopwords_en() -> Vec<&'static str> {
    sorted_words(STOPWORDS_EN_TEXT)
}

/// The Russian stopwords (`_STOPWORDS_RU`), sorted.
pub fn stopwords_ru() -> Vec<&'static str> {
    sorted_words(STOPWORDS_RU_TEXT)
}

fn sorted_words(text: &'static str) -> Vec<&'static str> {
    let mut words: Vec<&'static str> = text.split_whitespace().collect();
    words.sort_unstable();
    words.dedup();
    words
}

/// Every stopword, already case-folded and with `ё` folded to `е` (`STOPWORDS`).
pub fn stopwords() -> &'static HashSet<&'static str> {
    static STOPWORDS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    STOPWORDS.get_or_init(|| {
        STOPWORDS_EN_TEXT
            .split_whitespace()
            .chain(STOPWORDS_RU_TEXT.split_whitespace())
            .collect()
    })
}

/// Whether `word` is a stopword.
#[inline]
pub fn is_stopword(word: &str) -> bool {
    stopwords().contains(word)
}

/// The patterns of the reference module, as the reference spells them.
pub mod patterns {
    /// `_WORD`.
    pub const WORD: &str = r"\w+";
    /// `_IDENTIFIER`.
    pub const IDENTIFIER: &str = r"[\w\-./]+";
    /// `_SEPARATORS`.
    pub const SEPARATORS: &str = r"[_\-./]+";
    /// `_CAMEL_LOWER_UPPER`.
    pub const CAMEL_LOWER_UPPER: &str = r"(?<=[a-zа-яё])(?=[A-ZА-ЯЁ])";
    /// `_CAMEL_ACRONYM`.
    pub const CAMEL_ACRONYM: &str = r"(?<=[A-ZА-ЯЁ])(?=[A-ZА-ЯЁ][a-zа-яё])";
    /// `_LETTER_DIGIT`.
    pub const LETTER_DIGIT: &str = r"(?<=[^\W\d_])(?=\d)|(?<=\d)(?=[^\W\d_])";
}

/// Case-fold `text` and spell `ё` as `е` (`fold`).
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_fold(&mut out, text);
    out
}

fn push_fold(out: &mut String, text: &str) {
    let start = out.len();
    for c in text.chars() {
        pystr::push_casefold(out, c);
    }
    if out[start..].contains('ё') {
        let folded = out[start..].replace('ё', "е");
        out.truncate(start);
        out.push_str(&folded);
    }
}

#[inline]
fn is_separator(c: char) -> bool {
    matches!(c, '_' | '-' | '.' | '/')
}

#[inline]
fn is_identifier_char(c: char) -> bool {
    pystr::is_word(c) || matches!(c, '-' | '.' | '/')
}

#[inline]
fn is_camel_lower(c: char) -> bool {
    c.is_ascii_lowercase() || ('а'..='я').contains(&c) || c == 'ё'
}

#[inline]
fn is_camel_upper(c: char) -> bool {
    c.is_ascii_uppercase() || ('А'..='Я').contains(&c) || c == 'Ё'
}

/// `[^\W\d_]`: a word character that is neither a digit nor `_`.
#[inline]
fn is_letterish(c: char) -> bool {
    pystr::is_word(c) && !pystr::is_digit(c) && c != '_'
}

/// The three zero-width substitutions of `split_identifier`, on one piece.
fn split_piece(piece: &str, parts: &mut Vec<String>) {
    // _CAMEL_LOWER_UPPER: a space between a lower and an upper letter.
    let chars: Vec<char> = piece.chars().collect();
    let mut first: Vec<char> = Vec::with_capacity(chars.len() + 4);
    for (index, &c) in chars.iter().enumerate() {
        if index > 0 && is_camel_lower(chars[index - 1]) && is_camel_upper(c) {
            first.push(' ');
        }
        first.push(c);
    }
    // _CAMEL_ACRONYM: before an upper letter followed by a lower one, after an upper one.
    let mut second: Vec<char> = Vec::with_capacity(first.len() + 4);
    for (index, &c) in first.iter().enumerate() {
        if index > 0
            && is_camel_upper(first[index - 1])
            && is_camel_upper(c)
            && first
                .get(index + 1)
                .is_some_and(|&next| is_camel_lower(next))
        {
            second.push(' ');
        }
        second.push(c);
    }
    // _LETTER_DIGIT: between a letter and a digit, either way round.
    let mut third = String::with_capacity(second.len() + 4);
    for (index, &c) in second.iter().enumerate() {
        if index > 0 {
            let before = second[index - 1];
            if (is_letterish(before) && pystr::is_digit(c))
                || (pystr::is_digit(before) && is_letterish(c))
            {
                third.push(' ');
            }
        }
        third.push(c);
    }
    for word in pystr::split_whitespace(&third) {
        parts.push(fold(word));
    }
}

/// The folded parts of one identifier-shaped chunk (`split_identifier`).
///
/// `Mcp_Github_list_pull_requests` -> `mcp github list pull requests`;
/// `HTTPServer` -> `http server`; `e5-small` -> `e 5 small`.
pub fn split_identifier(chunk: &str) -> Vec<String> {
    let mut parts = Vec::new();
    // re.split keeps the empty pieces at either end and between nothing.
    for piece in split_separators(chunk) {
        split_piece(piece, &mut parts);
    }
    parts
}

/// `_SEPARATORS.split(chunk)`: runs of separators cut, empty pieces kept.
fn split_separators(chunk: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut in_run = false;
    for (index, c) in chunk.char_indices() {
        if is_separator(c) {
            if !in_run {
                pieces.push(&chunk[start..index]);
                in_run = true;
            }
        } else if in_run {
            start = index;
            in_run = false;
        }
    }
    if in_run {
        pieces.push("");
    } else {
        pieces.push(&chunk[start..]);
    }
    pieces
}

/// Each `_IDENTIFIER` chunk of `text`.
fn identifier_chunks(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !is_identifier_char(c))
        .filter(|piece| !piece.is_empty())
}

/// Folded words of `text`, identifiers split with their joined forms kept
/// (`raw_tokens`). Stopwords are still present; [`analyze`] removes them.
pub fn raw_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for_each_raw_token(text, |token| tokens.push(token));
    tokens
}

fn for_each_raw_token(text: &str, mut emit: impl FnMut(String)) {
    for chunk in identifier_chunks(text) {
        // Most chunks are plain words; splitting one would yield the word
        // itself, and skipping the split is most of the cost of analysing prose.
        if pystr::str_is_alpha(chunk) && (pystr::str_is_lower(chunk) || pystr::str_is_title(chunk))
        {
            emit(fold(chunk));
            continue;
        }
        let parts = split_identifier(chunk);
        let stripped: String = chunk.chars().filter(|&c| !is_separator(c)).collect();
        let joined = fold(&stripped);
        if parts.len() > 1 {
            let tails: Vec<String> = (1..parts.len() - 1)
                .map(|start| parts[start..].concat())
                .collect();
            for part in parts {
                emit(part);
            }
            emit(joined);
            for tail in tails {
                emit(tail);
            }
        } else {
            for word in pystr::words(&joined) {
                emit(word.to_owned());
            }
        }
    }
}

/// Folded, identifier-split words of `text` with stopwords removed (`content_words`).
pub fn content_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    for_each_raw_token(text, |token| {
        if !is_stopword(&token) {
            words.push(token);
        }
    });
    words
}

/// Index terms of `text`: [`content_words`], each stemmed (`analyze`).
pub fn analyze(text: &str) -> Vec<String> {
    content_words(text)
        .iter()
        .map(|token| stem(token))
        .collect()
}

pub mod pyre;

/// The minor version (`sys.version_info.minor`; the major is 3) of the
/// interpreter whose `str` and `re` the text analysis answers as, when no
/// interpreter said otherwise: 14, the gate's reference interpreter
/// (CPython 3.14). A Rust host without Python gets these answers.
pub const DEFAULT_PYTHON_MINOR: u32 = 14;

static PYTHON_MINOR: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(DEFAULT_PYTHON_MINOR);

/// The interpreter the text analysis answers as: what [`set_python_minor`]
/// set last, else [`DEFAULT_PYTHON_MINOR`].
///
/// What reads it - the tables of [`pystr`], the translation of a pattern by
/// [`pyre`] - is the pin's behaviour on that interpreter, where the
/// interpreters differ (their Unicode databases, `re`'s rules). The Python
/// binding sets it once, from `sys.version_info`, when its extension is
/// imported and before anything reads it.
pub fn python_minor() -> u32 {
    PYTHON_MINOR.load(std::sync::atomic::Ordering::Relaxed)
}

/// Answer as CPython `3.<minor>` from now on. A pattern already compiled
/// keeps the answers of the interpreter it was compiled for, so a host sets
/// this before it analyses any text.
pub fn set_python_minor(minor: u32) {
    PYTHON_MINOR.store(minor, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Characters the interpreters' Unicode databases disagree on, read
    /// from the tables by an explicit interpreter.
    #[test]
    fn the_tables_answer_as_each_interpreter() {
        assert_eq!(unicode_version(12), "15.0.0");
        assert_eq!(unicode_version(13), "15.1.0");
        assert_eq!(unicode_version(14), "16.0.0");
        assert_eq!(unicode_version(15), "17.0.0");
        // An interpreter between or beyond the tables reads the newest older one.
        assert_eq!(unicode_version(11), "15.0.0");
        assert_eq!(unicode_version(16), "17.0.0");
        // LATIN CAPITAL LETTER PEN: Unicode 17.0.
        for minor in [12, 13, 14] {
            assert!(!tables::UPPER.contains(minor, '\u{A7CE}'));
        }
        assert!(tables::UPPER.contains(15, '\u{A7CE}'));
        assert_eq!(tables::FOLD.get(15, '\u{A7CE}'), Some("\u{A7CF}"));
        assert_eq!(tables::FOLD.get(14, '\u{A7CE}'), None);
        // CJK UNIFIED IDEOGRAPH-2EBF0: Unicode 15.1.
        let cjk = '\u{2EBF0}';
        assert!(!tables::ALPHA.contains(12, cjk));
        assert!(tables::ALPHA.contains(13, cjk));
        assert!(tables::WORD.contains(14, cjk));
        // CYRILLIC CAPITAL LETTER TJE: Unicode 16.0.
        let tje = '\u{1C89}';
        for minor in [12, 13] {
            assert!(!tables::ALPHA.contains(minor, tje));
            assert!(!tables::UPPER.contains(minor, tje));
            assert_eq!(tables::FOLD.get(minor, tje), None);
            assert_eq!(tables::CASE.get(minor, tje), None);
        }
        assert!(tables::ALPHA.contains(14, tje));
        assert!(tables::UPPER.contains(14, tje));
        assert_eq!(tables::FOLD.get(14, tje), Some("\u{1C8A}"));
        assert_eq!(tables::CASE.get(14, tje), Some("\u{1C89}\u{1C8A}"));
        // GARAY DIGIT ZERO: Unicode 16.0.
        assert!(!tables::DIGIT.contains(13, '\u{10D40}'));
        assert!(tables::DIGIT.contains(14, '\u{10D40}'));
        // What every interpreter shares stays.
        for minor in [12, 13, 14, 15] {
            assert!(tables::ALPHA.contains(minor, 'ж'));
            assert_eq!(tables::FOLD.get(minor, 'ß'), Some("ss"));
        }
    }

    #[test]
    fn merged_ranges_are_the_union_in_order() {
        for minor in [12, 13, 14, 15] {
            let ranges = tables::WORD.ranges(minor);
            assert!(ranges.windows(2).all(|w| w[0].1 + 1 < w[1].0));
            for c in ['a', 'ж', '\u{2EBF0}', '\u{1C89}', '\u{10D40}', ' ', '-'] {
                assert_eq!(
                    within(&ranges, c as u32),
                    tables::WORD.contains(minor, c),
                    "{minor} {c:?}"
                );
            }
            let entries = tables::CASE.entries(minor);
            assert!(entries.windows(2).all(|w| w[0].0 < w[1].0));
        }
    }

    /// The library's tests run side by side and read the interpreter, so
    /// none of them sets it (`tests/tools_text_tables_versions.rs` does, in
    /// a process of its own).
    #[test]
    fn the_interpreter_is_the_reference_until_a_host_names_another() {
        assert_eq!(DEFAULT_PYTHON_MINOR, 14);
        assert_eq!(python_minor(), DEFAULT_PYTHON_MINOR);
    }

    /// `bool(re.search(pattern, text, flags))` on the reference interpreter
    /// (3.12), for patterns with each translated construct.
    #[test]
    fn translated_patterns_match_what_python_matches() {
        let cases: &[(&str, bool, &str, bool)] = &[
            (r"a\sb", false, "a\u{1c}b", true),
            (r"a\sb", false, "a\u{1f}b", true),
            (r"a\sb", false, "a b", true),
            (r"a\Sb", false, "a\u{1d}b", false),
            (r"a\Sb", false, "axb", true),
            (r"a[\s,]b", false, "a\u{1e}b", true),
            (r"a[^\s]b", false, "a\u{1e}b", false),
            (r"think", true, "th\u{130}nk", true),
            (r"think", true, "th\u{131}nk", true),
            (r"THINK", true, "th\u{131}nk", true),
            (r"think", false, "th\u{131}nk", false),
            (r"(?i)think", false, "TH\u{130}NK", true),
            (
                r"(?si)<think>.*?</think>",
                false,
                "<th\u{131}nk>x</think>",
                true,
            ),
            (r"[a-z]+", true, "\u{130}", true),
            (r"[hi]", true, "\u{131}", true),
            (r"[^a-z]", true, "\u{130}", false),
            (r"(?P<name>x)i", true, "x\u{130}", true),
            (r"\p{Lu}", false, "A", true),
            (r"(?:in|on)", true, "\u{130}N", true),
            (r"\bkelvin\b", true, "\u{212a}elv\u{131}n", true),
            (r"x\x{2014}i", true, "x\u{2014}\u{131}", true),
            // `\w` is `str.isalnum()` or `_`: a decomposed `ё` ends a word
            // before its combining mark, and `²` is a word character.
            (r"\bвс(?:е|ё)\b", false, "вс\u{435}\u{308} ясно", true),
            (r"\b\d+\b", false, "code 12\u{b2}", false),
            (r"^\w+$", false, "x\u{b2}", true),
            (r"^\w+$", false, "e\u{301}", false),
            // A scoped flag folds its group only.
            (r"(?i:i)", false, "\u{130}", true),
            (r"(?i)(?-i:i)", false, "\u{130}", false),
            (r"(?i)(?-i:i)", false, "I", false),
            (r"a$", false, "a\n", true),
            (r"a\Z", false, "a\n", false),
        ];
        for &(pattern, ignorecase, text, expected) in cases {
            let compiled = pyre::compile(pattern, ignorecase).expect(pattern);
            assert_eq!(compiled.is_match(text), expected, "{pattern:?} on {text:?}");
        }
    }

    #[test]
    fn identifiers_split_with_their_joined_forms() {
        assert_eq!(
            split_identifier("Mcp_Github_list_pull_requests"),
            ["mcp", "github", "list", "pull", "requests"]
        );
        assert_eq!(split_identifier("HTTPServer"), ["http", "server"]);
        assert_eq!(split_identifier("e5-small"), ["e", "5", "small"]);
        assert_eq!(
            raw_tokens("BrowserOpen"),
            ["browser", "open", "browseropen"]
        );
        assert_eq!(
            raw_tokens("mcp__github__get_issue"),
            [
                "mcp",
                "github",
                "get",
                "issue",
                "mcpgithubgetissue",
                "githubgetissue",
                "getissue"
            ]
        );
    }

    #[test]
    fn folding_spells_yo_as_ye() {
        assert_eq!(fold("ЁЛКА Straße"), "елка strasse");
        assert_eq!(
            content_words("Слушай, найди ещё файл please"),
            ["найди", "файл"]
        );
    }

    #[test]
    fn python_predicates() {
        assert!(pystr::str_is_title("Hello"));
        assert!(!pystr::str_is_title("HeLLo"));
        assert!(pystr::str_is_lower("hello1"));
        assert!(!pystr::str_is_lower("123"));
        assert!(pystr::is_space('\x1c'));
        assert_eq!(pystr::strip("\u{3000} x \x1f"), "x");
    }
}
