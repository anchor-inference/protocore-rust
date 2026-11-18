// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/text_analysis.py @ 5e0f073.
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

mod tables;

/// Python's `str` predicates and `re` classes, by the reference's Unicode.
pub mod pystr {
    use super::tables;

    fn within(table: &[(u32, u32)], c: char) -> bool {
        let code = c as u32;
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

    /// The Unicode version the classes were read from.
    pub const UNICODE_VERSION: &str = tables::UNICODE_VERSION;

    /// `re`'s `\w`.
    #[inline]
    pub fn is_word(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_alphanumeric() || c == '_';
        }
        within(tables::WORD, c)
    }

    /// `re`'s `\d`.
    #[inline]
    pub fn is_digit(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_digit();
        }
        within(tables::DIGIT, c)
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
        within(tables::SPACE, c)
    }

    /// `c.isalpha()`.
    #[inline]
    pub fn is_alpha(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_alphabetic();
        }
        within(tables::ALPHA, c)
    }

    /// `c.islower()` of one character.
    #[inline]
    pub fn is_lower(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_lowercase();
        }
        within(tables::LOWER, c)
    }

    /// `c.isupper()` of one character.
    #[inline]
    pub fn is_upper(c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_uppercase();
        }
        within(tables::UPPER, c)
    }

    /// A titlecase character that is not upper case.
    #[inline]
    fn is_title_only(c: char) -> bool {
        !c.is_ascii() && within(tables::TITLE, c)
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
        match tables::FOLD.binary_search_by_key(&(c as u32), |&(code, _)| code) {
            Ok(index) => out.push_str(tables::FOLD[index].1),
            Err(_) => out.push(c),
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

/// A pattern of the reference, written for Python's `re`, as the `regex`
/// crate has to read it to match what `re` matches.
///
/// Both engines take their classes and their case folding from Unicode, but
/// their tables part at two places: Python's `\s` (`str.isspace()`) also
/// matches the information separators U+001C..U+001F, and Python's
/// IGNORECASE folds `i` and `I` together with `İ` (U+0130, whose lowercase
/// is `i`) and `ı` (U+0131, which `re` holds equivalent to `i`), where the
/// crate's simple case folding has neither. Every other fold of `re` (the
/// Kelvin sign, the long s, the micro sign, ...) is the crate's too.
pub mod pyre {
    /// `pattern` with `\s` and `\S` as Python's, and, where the pattern is
    /// case-insensitive (`ignorecase`, or a leading inline flag group with
    /// `i`), every `i` and `I` it matches - a literal, in a class, in a
    /// range of a class - matching `İ` and `ı` too. Escapes, group names,
    /// inline flags and `\p{...}` names are kept as written.
    pub fn translate(pattern: &str, ignorecase: bool) -> String {
        let chars: Vec<char> = pattern.chars().collect();
        let ignorecase =
            ignorecase || leading_flags(&chars).is_some_and(|flags| flags.contains('i'));
        let mut out = String::with_capacity(pattern.len() + 16);
        let mut at = 0;
        // In a class: whether it covers `i` or `I` (so `İ` and `ı` join it).
        let mut class: Option<bool> = None;
        while at < chars.len() {
            let c = chars[at];
            if c == '\\' && at + 1 < chars.len() {
                let next = chars[at + 1];
                match next {
                    's' => out.push_str(r"[\s\x1c-\x1f]"),
                    'S' => out.push_str(r"[\S&&[^\x1c-\x1f]]"),
                    'p' | 'P' | 'x' if chars.get(at + 2) == Some(&'{') => {
                        let end = chars[at..]
                            .iter()
                            .position(|&c| c == '}')
                            .map_or(chars.len(), |p| at + p + 1);
                        out.extend(&chars[at..end]);
                        at = end;
                        continue;
                    }
                    _ => {
                        out.push('\\');
                        out.push(next);
                    }
                }
                at += 2;
                continue;
            }
            match class {
                Some(covers) => {
                    if c == ']' {
                        if ignorecase && covers {
                            out.push_str("\u{130}\u{131}");
                        }
                        out.push(']');
                        class = None;
                    } else if chars.get(at + 1) == Some(&'-')
                        && chars.get(at + 2).is_some_and(|&hi| hi != ']' && hi != '\\')
                    {
                        let hi = chars[at + 2];
                        let range = c..=hi;
                        class = Some(covers || range.contains(&'i') || range.contains(&'I'));
                        out.push(c);
                        out.push('-');
                        out.push(hi);
                        at += 3;
                        continue;
                    } else {
                        class = Some(covers || c == 'i' || c == 'I');
                        out.push(c);
                    }
                    at += 1;
                }
                None => {
                    if c == '[' {
                        out.push('[');
                        at += 1;
                        if chars.get(at) == Some(&'^') {
                            out.push('^');
                            at += 1;
                        }
                        // A `]` first in a class is one of its members.
                        if chars.get(at) == Some(&']') {
                            out.push(']');
                            at += 1;
                        }
                        class = Some(false);
                        continue;
                    }
                    if c == '(' && chars.get(at + 1) == Some(&'?') {
                        let end = group_header_end(&chars, at);
                        out.extend(&chars[at..end]);
                        at = end;
                        continue;
                    }
                    if ignorecase && (c == 'i' || c == 'I') {
                        out.push_str("[iI\u{130}\u{131}]");
                    } else {
                        out.push(c);
                    }
                    at += 1;
                }
            }
        }
        out
    }

    /// The flags of a leading `(?flags)` group of `chars`.
    fn leading_flags(chars: &[char]) -> Option<String> {
        if chars.first() != Some(&'(') || chars.get(1) != Some(&'?') {
            return None;
        }
        let flags: String = chars[2..]
            .iter()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        (chars.get(2 + flags.len()) == Some(&')')).then_some(flags)
    }

    /// Where the header of the group opened at `start` (`(?`) ends: after
    /// the flags of `(?flags)` / `(?flags:`, after the name of `(?P<name>`
    /// / `(?<name>`, after `(?:`, `(?=`, `(?!`, `(?<=`, `(?<!`.
    fn group_header_end(chars: &[char], start: usize) -> usize {
        let mut at = start + 2;
        let named = match chars.get(at) {
            Some('P') if chars.get(at + 1) == Some(&'<') => Some(at + 2),
            Some('<') if !matches!(chars.get(at + 1), Some('=') | Some('!')) => Some(at + 1),
            _ => None,
        };
        if let Some(from) = named {
            return chars[from..]
                .iter()
                .position(|&c| c == '>')
                .map_or(chars.len(), |p| from + p + 1);
        }
        while at < chars.len() && (chars[at].is_ascii_alphabetic() || chars[at] == '-') {
            at += 1;
        }
        if matches!(chars.get(at), Some(':') | Some(')')) {
            at += 1;
        } else if matches!(chars.get(at), Some('=') | Some('!')) {
            at += 1;
        } else if chars.get(at) == Some(&'<') && matches!(chars.get(at + 1), Some('=') | Some('!'))
        {
            at += 2;
        }
        at
    }

    /// `re.compile(pattern)` (case-insensitive with `ignorecase`) as the
    /// `regex` crate compiles it.
    pub fn compile(pattern: &str, ignorecase: bool) -> Result<regex::Regex, regex::Error> {
        regex::RegexBuilder::new(&translate(pattern, ignorecase))
            .case_insensitive(ignorecase)
            .build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
