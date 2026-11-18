// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/stemmers.py @ 5e0f073.
//!
//! Russian and English stemmers for tool retrieval. Russian follows the
//! Snowball Russian stemmer over the RV region; English follows the original
//! Porter (1980) stemmer. A token shorter than [`MIN_STEM_LENGTH`] is
//! returned unchanged.
//!
//! The reference writes the Russian steps as regular expressions anchored at
//! the end (`(...)$`, `re.sub(count=1)`): the leftmost match wins, which for
//! a set of literal suffixes is the longest one present, and an alternative
//! written `(?<=[ая])...` also needs the letter before it, inside RV, to be
//! `а` or `я`. That is what `strip_suffix` does, on characters.

/// Tokens shorter than this are never stemmed.
pub const MIN_STEM_LENGTH: usize = 3;

/// The Russian vowels (`_RU_VOWELS`).
pub const RU_VOWELS: &str = "аеиоуыэюя";

/// The reference's patterns, as it spells them (`_RU_*`, `_CYRILLIC`).
pub mod patterns {
    /// A Cyrillic letter: a word with one is stemmed as Russian.
    pub const CYRILLIC: &str = "[а-яё]";
    /// Splits a word at its RV region (after the first vowel).
    pub const RU_RV: &str = "^(.*?[аеиоуыэюя])(.*)$";
    /// Perfective gerund endings.
    pub const RU_PERFECTIVE_GERUND: &str =
        "((ив|ивши|ившись|ыв|ывши|ывшись)|((?<=[ая])(в|вши|вшись)))$";
    /// Reflexive endings.
    pub const RU_REFLEXIVE: &str = "(с[яь])$";
    /// Adjective endings.
    pub const RU_ADJECTIVE: &str =
        "(ее|ие|ые|ое|ими|ыми|ей|ий|ый|ой|ем|им|ым|ом|его|ого|ему|ому|их|ых|ую|юю|ая|яя|ою|ею)$";
    /// Participle endings.
    pub const RU_PARTICIPLE: &str = "((ивш|ывш|ующ)|((?<=[ая])(ем|нн|вш|ющ|щ)))$";
    /// Verb endings.
    pub const RU_VERB: &str = "((ила|ыла|ена|ейте|уйте|ите|или|ыли|ей|уй|ил|ыл|им|ым|ен|ило|ыло|ено|ят|ует|уют|ит|ыт|ены|ить|ыть|ишь|ую|ю)|((?<=[ая])(ла|на|ете|йте|ли|й|л|ем|н|ло|но|ет|ют|ны|ть|ешь|нно)))$";
    /// Noun endings.
    pub const RU_NOUN: &str = "(а|ев|ов|ие|ье|е|иями|ями|ами|еи|ии|и|ией|ей|ой|ий|й|иям|ям|ием|ем|ам|ом|о|у|ах|иях|ях|ы|ь|ию|ью|ю|ия|ья|я)$";
    /// A final `и`.
    pub const RU_FINAL_I: &str = "и$";
    /// Derivational endings.
    pub const RU_DERIVATIONAL: &str = "ость?$";
    /// Superlative endings.
    pub const RU_SUPERLATIVE: &str = "(ейше|ейш)$";
    /// A final double `н`.
    pub const RU_DOUBLE_N: &str = "нн$";
    /// A final soft sign.
    pub const RU_SOFT_SIGN: &str = "ь$";
}

const PERFECTIVE_GERUND: &[&str] = &["ив", "ивши", "ившись", "ыв", "ывши", "ывшись"];
const PERFECTIVE_GERUND_AFTER_A: &[&str] = &["в", "вши", "вшись"];
const REFLEXIVE: &[&str] = &["ся", "сь"];
const ADJECTIVE: &[&str] = &[
    "ее", "ие", "ые", "ое", "ими", "ыми", "ей", "ий", "ый", "ой", "ем", "им", "ым", "ом", "его",
    "ого", "ему", "ому", "их", "ых", "ую", "юю", "ая", "яя", "ою", "ею",
];
const PARTICIPLE: &[&str] = &["ивш", "ывш", "ующ"];
const PARTICIPLE_AFTER_A: &[&str] = &["ем", "нн", "вш", "ющ", "щ"];
const VERB: &[&str] = &[
    "ила", "ыла", "ена", "ейте", "уйте", "ите", "или", "ыли", "ей", "уй", "ил", "ыл", "им", "ым",
    "ен", "ило", "ыло", "ено", "ят", "ует", "уют", "ит", "ыт", "ены", "ить", "ыть", "ишь", "ую",
    "ю",
];
const VERB_AFTER_A: &[&str] = &[
    "ла", "на", "ете", "йте", "ли", "й", "л", "ем", "н", "ло", "но", "ет", "ют", "ны", "ть", "ешь",
    "нно",
];
const NOUN: &[&str] = &[
    "а", "ев", "ов", "ие", "ье", "е", "иями", "ями", "ами", "еи", "ии", "и", "ией", "ей", "ой",
    "ий", "й", "иям", "ям", "ием", "ем", "ам", "ом", "о", "у", "ах", "иях", "ях", "ы", "ь", "ию",
    "ью", "ю", "ия", "ья", "я",
];
const SUPERLATIVE: &[&str] = &["ейше", "ейш"];

/// Step 2 of Porter (1980), in the order tried (`_EN_STEP2`).
pub const EN_STEP2: &[(&str, &str)] = &[
    ("ational", "ate"),
    ("tional", "tion"),
    ("enci", "ence"),
    ("anci", "ance"),
    ("izer", "ize"),
    ("abli", "able"),
    ("alli", "al"),
    ("entli", "ent"),
    ("eli", "e"),
    ("ousli", "ous"),
    ("ization", "ize"),
    ("ation", "ate"),
    ("ator", "ate"),
    ("alism", "al"),
    ("iveness", "ive"),
    ("fulness", "ful"),
    ("ousness", "ous"),
    ("aliti", "al"),
    ("iviti", "ive"),
    ("biliti", "ble"),
];
/// Step 3 (`_EN_STEP3`).
pub const EN_STEP3: &[(&str, &str)] = &[
    ("icate", "ic"),
    ("ative", ""),
    ("alize", "al"),
    ("iciti", "ic"),
    ("ical", "ic"),
    ("ful", ""),
    ("ness", ""),
];
/// Step 4 (`_EN_STEP4`).
pub const EN_STEP4: &[&str] = &[
    "al", "ance", "ence", "er", "ic", "able", "ible", "ant", "ement", "ment", "ent", "ion", "ou",
    "ism", "ate", "iti", "ous", "ive", "ize",
];

#[inline]
fn is_ru_vowel(c: char) -> bool {
    matches!(c, 'а' | 'е' | 'и' | 'о' | 'у' | 'ы' | 'э' | 'ю' | 'я')
}

fn ends_with(word: &[char], suffix: &str) -> bool {
    let length = suffix.chars().count();
    length <= word.len()
        && word[word.len() - length..]
            .iter()
            .copied()
            .eq(suffix.chars())
}

/// The start of the leftmost match of `(plain|(?<=[ая])(after_a))$` in
/// `word`, if any.
fn suffix_start(word: &[char], plain: &[&str], after_a: &[&str]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for suffix in plain {
        if ends_with(word, suffix) {
            let start = word.len() - suffix.chars().count();
            best = Some(best.map_or(start, |b| b.min(start)));
        }
    }
    for suffix in after_a {
        if ends_with(word, suffix) {
            let start = word.len() - suffix.chars().count();
            if start > 0 && matches!(word[start - 1], 'а' | 'я') {
                best = Some(best.map_or(start, |b| b.min(start)));
            }
        }
    }
    best
}

/// `pattern.sub("", word, count=1)` for a suffix pattern: whether it removed one.
fn strip_suffix(word: &mut Vec<char>, plain: &[&str], after_a: &[&str]) -> bool {
    match suffix_start(word, plain, after_a) {
        Some(start) => {
            word.truncate(start);
            true
        }
        None => false,
    }
}

/// Start of the Snowball R2 region of `word` (`_ru_r2_start`).
pub fn ru_r2_start(word: &[char]) -> usize {
    let region_after = |start: usize| -> usize {
        for index in (start + 1)..word.len() {
            if !is_ru_vowel(word[index]) && is_ru_vowel(word[index - 1]) {
                return index + 1;
            }
        }
        word.len()
    };
    region_after(region_after(0))
}

/// `_RU_RV.match(word)`: the prefix up to and with the first vowel, and the
/// rest. `.` does not cross a newline and `$` also matches before a final
/// one, which the match then leaves out.
fn ru_rv(word: &[char]) -> Option<(usize, usize)> {
    let vowel = word.iter().position(|&c| is_ru_vowel(c) || c == '\n')?;
    if word[vowel] == '\n' {
        return None;
    }
    let rest = &word[vowel + 1..];
    match rest.iter().position(|&c| c == '\n') {
        None => Some((vowel + 1, word.len())),
        Some(at) if at == rest.len() - 1 => Some((vowel + 1, word.len() - 1)),
        Some(_) => None,
    }
}

/// Snowball Russian stem of a lower-case word; `ё` is folded to `е` (`stem_russian`).
pub fn stem_russian(word: &str) -> String {
    let folded: Vec<char> = word
        .chars()
        .map(|c| if c == 'ё' { 'е' } else { c })
        .collect();
    if folded.len() < MIN_STEM_LENGTH {
        return folded.into_iter().collect();
    }
    let Some((rv_start, rv_end)) = ru_rv(&folded) else {
        return folded.into_iter().collect();
    };
    let prefix = &folded[..rv_start];
    let mut rv: Vec<char> = folded[rv_start..rv_end].to_vec();

    // Step 1: a perfective gerund, or else reflexive + adjectival / verb / noun.
    if !strip_suffix(&mut rv, PERFECTIVE_GERUND, PERFECTIVE_GERUND_AFTER_A) {
        strip_suffix(&mut rv, REFLEXIVE, &[]);
        if strip_suffix(&mut rv, ADJECTIVE, &[]) {
            strip_suffix(&mut rv, PARTICIPLE, PARTICIPLE_AFTER_A);
        } else if !strip_suffix(&mut rv, VERB, VERB_AFTER_A) {
            strip_suffix(&mut rv, NOUN, &[]);
        }
    }

    // Step 2: a trailing и.
    if rv.last() == Some(&'и') {
        rv.pop();
    }

    // Step 3: a derivational ость / ост, only when it lies inside R2.
    let mut whole: Vec<char> = Vec::with_capacity(prefix.len() + rv.len());
    whole.extend_from_slice(prefix);
    whole.extend_from_slice(&rv);
    let derivational = if ends_with(&whole, "ость") {
        Some(whole.len() - 4)
    } else if ends_with(&whole, "ост") {
        Some(whole.len() - 3)
    } else {
        None
    };
    if let Some(start) = derivational
        && start >= ru_r2_start(&whole)
    {
        let cut = whole.len() - start;
        rv.truncate(rv.len().saturating_sub(cut));
    }

    // Step 4: a soft sign, or else a superlative and then нн -> н.
    if rv.last() == Some(&'ь') {
        rv.pop();
    } else {
        strip_suffix(&mut rv, SUPERLATIVE, &[]);
        if ends_with(&rv, "нн") {
            rv.pop();
        }
    }
    prefix.iter().chain(rv.iter()).collect()
}

/// `_is_consonant(word, index)`.
pub fn is_consonant(word: &[char], index: usize) -> bool {
    crate::exec::stack::deep(|| match word[index] {
        'a' | 'e' | 'i' | 'o' | 'u' => false,
        'y' => index == 0 || !is_consonant(word, index - 1),
        _ => true,
    })
}

/// Porter's *m*: the number of vowel-consonant sequences in `word` (`_measure`).
pub fn measure(word: &[char]) -> usize {
    let (mut count, mut index, length) = (0, 0, word.len());
    while index < length && is_consonant(word, index) {
        index += 1;
    }
    while index < length {
        while index < length && !is_consonant(word, index) {
            index += 1;
        }
        if index >= length {
            break;
        }
        while index < length && is_consonant(word, index) {
            index += 1;
        }
        count += 1;
    }
    count
}

/// `_has_vowel(word)`.
pub fn has_vowel(word: &[char]) -> bool {
    (0..word.len()).any(|index| !is_consonant(word, index))
}

/// `_ends_double_consonant(word)`.
pub fn ends_double_consonant(word: &[char]) -> bool {
    let n = word.len();
    n >= 2 && word[n - 1] == word[n - 2] && is_consonant(word, n - 1)
}

/// Consonant-vowel-consonant ending whose last letter is not w, x or y (`_ends_cvc`).
pub fn ends_cvc(word: &[char]) -> bool {
    let n = word.len();
    n >= 3
        && is_consonant(word, n - 3)
        && !is_consonant(word, n - 2)
        && is_consonant(word, n - 1)
        && !matches!(word[n - 1], 'w' | 'x' | 'y')
}

fn replace_suffix(word: &mut Vec<char>, length: usize, replacement: &str) {
    word.truncate(word.len() - length);
    word.extend(replacement.chars());
}

/// Porter (1980) stem of a lower-case ASCII word (`stem_english`).
pub fn stem_english(word: &str) -> String {
    let mut w: Vec<char> = word.chars().collect();
    if w.len() < MIN_STEM_LENGTH {
        return word.to_owned();
    }

    // Step 1a: plurals.
    if ends_with(&w, "sses") || ends_with(&w, "ies") {
        w.truncate(w.len() - 2);
    } else if !ends_with(&w, "ss") && ends_with(&w, "s") {
        w.truncate(w.len() - 1);
    }

    // Step 1b: past tense and progressive.
    let mut tidy_up = false;
    if ends_with(&w, "eed") {
        if measure(&w[..w.len() - 3]) > 0 {
            w.truncate(w.len() - 1);
        }
    } else if ends_with(&w, "ed") && has_vowel(&w[..w.len() - 2]) {
        w.truncate(w.len() - 2);
        tidy_up = true;
    } else if ends_with(&w, "ing") && has_vowel(&w[..w.len() - 3]) {
        w.truncate(w.len() - 3);
        tidy_up = true;
    }
    if tidy_up {
        if ends_with(&w, "at") || ends_with(&w, "bl") || ends_with(&w, "iz") {
            w.push('e');
        } else if ends_double_consonant(&w) && !matches!(w[w.len() - 1], 'l' | 's' | 'z') {
            w.pop();
        } else if measure(&w) == 1 && ends_cvc(&w) {
            w.push('e');
        }
    }

    // Step 1c: a terminal y after a vowel becomes i.
    if ends_with(&w, "y") && has_vowel(&w[..w.len() - 1]) {
        let last = w.len() - 1;
        w[last] = 'i';
    }

    // Steps 2 and 3: only the first matching suffix is considered.
    for table in [EN_STEP2, EN_STEP3] {
        for (suffix, replacement) in table {
            if ends_with(&w, suffix) {
                let length = suffix.len();
                if measure(&w[..w.len() - length]) > 0 {
                    replace_suffix(&mut w, length, replacement);
                }
                break;
            }
        }
    }

    // Step 4: strip a suffix when what remains is long enough.
    for suffix in EN_STEP4 {
        if ends_with(&w, suffix) {
            let base = &w[..w.len() - suffix.len()];
            if measure(base) > 1
                && (*suffix != "ion" || base.last().is_some_and(|&c| c == 's' || c == 't'))
            {
                w.truncate(w.len() - suffix.len());
            }
            break;
        }
    }

    // Step 5: a final e, and a double l.
    if ends_with(&w, "e") {
        let base = &w[..w.len() - 1];
        let m = measure(base);
        if m > 1 || (m == 1 && !ends_cvc(base)) {
            w.pop();
        }
    }
    if ends_with(&w, "ll") && measure(&w) > 1 {
        w.pop();
    }
    w.into_iter().collect()
}

/// Stem one folded token with the stemmer its script calls for (`stem`).
///
/// Tokens mixing digits, other scripts or symbols are returned as they are.
pub fn stem(token: &str) -> String {
    if token.chars().any(|c| ('а'..='я').contains(&c) || c == 'ё') {
        return stem_russian(token);
    }
    if token.is_ascii() && !token.is_empty() && token.bytes().all(|b| b.is_ascii_alphabetic()) {
        return stem_english(token);
    }
    token.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porter_examples() {
        for (word, stemmed) in [
            ("caresses", "caress"),
            ("ponies", "poni"),
            ("relational", "relat"),
            ("hopping", "hop"),
            ("filing", "file"),
            ("generalization", "gener"),
            ("id", "id"),
        ] {
            assert_eq!(stem_english(word), stemmed, "{word}");
        }
    }

    #[test]
    fn snowball_russian_examples() {
        for (word, stemmed) in [
            ("файлы", "файл"),
            ("памяти", "памят"),
            ("редактировать", "редактирова"),
            ("найди", "найд"),
            ("ёлки", "елк"),
        ] {
            assert_eq!(stem_russian(word), stemmed, "{word}");
        }
    }
}
