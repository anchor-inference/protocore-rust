// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every pattern of the pin, read through `pyre`, finds in every text of the
//! corpus what Python's `re` finds: the same matches in `re.finditer`'s
//! order, the same span of every group. The answers of `re` are in
//! `tests/tools/pyre_corpus.json`, written on the reference interpreter by
//! `export/scripts/gen_pyre_corpus.py`.

use protocore::runtime::text_analysis::pyre;
use serde_json::Value;

type Spans = Vec<Option<(usize, usize)>>;

fn found(re: &pyre::Regex, text: &str) -> Vec<Spans> {
    re.captures_iter(text)
        .iter()
        .map(|caps| {
            (0..caps.len())
                .map(|group| caps.get(group).map(|m| (m.start(), m.end())))
                .collect()
        })
        .collect()
}

fn expected(value: &Value) -> Vec<Spans> {
    value
        .as_array()
        .expect("matches")
        .iter()
        .map(|groups| {
            groups
                .as_array()
                .expect("groups")
                .iter()
                .map(|span| {
                    span.as_array().map(|pair| {
                        (
                            pair[0].as_u64().expect("start") as usize,
                            pair[1].as_u64().expect("end") as usize,
                        )
                    })
                })
                .collect()
        })
        .collect()
}

#[test]
fn every_pattern_of_the_pin_finds_what_re_finds() {
    let corpus: Value =
        serde_json::from_str(include_str!("tools/pyre_corpus.json")).expect("the corpus is JSON");
    let texts: Vec<&str> = corpus["texts"]
        .as_array()
        .expect("texts")
        .iter()
        .map(|t| t.as_str().expect("a text"))
        .collect();
    // The interpreter that answered: its `re` is the one read.
    let python = corpus["python"].as_str().expect("the interpreter");
    let minor: u32 = python
        .split('.')
        .nth(1)
        .and_then(|minor| minor.parse().ok())
        .expect("major.minor");
    let patterns = corpus["patterns"].as_array().expect("patterns");
    assert!(patterns.len() >= 120, "{} patterns", patterns.len());
    let mut cases = 0;
    let mut wrong: Vec<String> = Vec::new();
    for row in patterns {
        let source = row["pattern"].as_str().expect("pattern");
        let flags = pyre::Flags::from_bits(row["flags"].as_u64().expect("flags") as u32);
        let name = row["name"].as_str().expect("name");
        let re = match pyre::compile_for(source, flags, minor) {
            Ok(re) => re,
            Err(error) => {
                wrong.push(format!("{name} {source:?}: not compiled: {error}"));
                continue;
            }
        };
        for (text, answer) in texts.iter().zip(row["found"].as_array().expect("found")) {
            cases += 1;
            let want = expected(answer);
            let have = found(&re, text);
            if have != want {
                wrong.push(format!(
                    "{name} {source:?} on {text:?}: re {want:?}, pyre {have:?}"
                ));
            }
        }
    }
    assert!(cases >= 5000, "{cases} cases");
    assert!(
        wrong.is_empty(),
        "{} of {cases} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn a_pattern_re_refuses_is_refused_as_re_refuses_it() {
    for pattern in [r"a\q", "(?<n>a)", "[a", "a)", "(a", "x(?i)y", r"[z-a]"] {
        let error = pyre::compile(pattern, false).expect_err(pattern);
        assert!(error.refused_by_re(), "{pattern}: {error}");
    }
    let error = pyre::compile(r"\N{LATIN SMALL LETTER A}", false).expect_err("named escape");
    assert!(!error.refused_by_re(), "{error}");
}
