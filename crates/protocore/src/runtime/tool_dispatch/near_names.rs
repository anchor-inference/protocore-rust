// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `difflib.get_close_matches` as the dispatcher's unknown-tool answer uses
//! it: `SequenceMatcher` over characters (with its `autojunk` rule), the
//! ratio cutoff, and the `heapq.nlargest` order of `(score, candidate)`.

use std::collections::HashMap;

/// `SequenceMatcher(None, a, b)` over characters: the matching blocks.
fn matching_blocks(a: &[char], b: &[char]) -> usize {
    // `b2j` with the `autojunk` popularity rule (n >= 200).
    let n = b.len();
    let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
    for (i, c) in b.iter().enumerate() {
        b2j.entry(*c).or_default().push(i);
    }
    if n >= 200 {
        let ntest = n / 100 + 1;
        b2j.retain(|_, idxs| idxs.len() <= ntest);
    }
    let longest = |alo: usize, ahi: usize, blo: usize, bhi: usize| -> (usize, usize, usize) {
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0usize);
        let mut j2len: HashMap<usize, usize> = HashMap::new();
        for (i, c) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut newj2len: HashMap<usize, usize> = HashMap::new();
            if let Some(idxs) = b2j.get(c) {
                for &j in idxs {
                    if j < blo {
                        continue;
                    }
                    if j >= bhi {
                        break;
                    }
                    let k = j
                        .checked_sub(1)
                        .and_then(|p| j2len.get(&p).copied())
                        .unwrap_or(0)
                        + 1;
                    newj2len.insert(j, k);
                    if k > bestsize {
                        besti = i + 1 - k;
                        bestj = j + 1 - k;
                        bestsize = k;
                    }
                }
            }
            j2len = newj2len;
        }
        // No junk is declared (`isjunk` is None), so a match extends through
        // equal neighbours, popular elements included; the two junk passes of
        // the reference never run.
        while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] {
            besti -= 1;
            bestj -= 1;
            bestsize += 1;
        }
        while besti + bestsize < ahi
            && bestj + bestsize < bhi
            && a[besti + bestsize] == b[bestj + bestsize]
        {
            bestsize += 1;
        }
        (besti, bestj, bestsize)
    };
    let mut queue = vec![(0, a.len(), 0, b.len())];
    let mut matched = 0usize;
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest(alo, ahi, blo, bhi);
        if k > 0 {
            matched += k;
            if alo < i && blo < j {
                queue.push((alo, i, blo, j));
            }
            if i + k < ahi && j + k < bhi {
                queue.push((i + k, ahi, j + k, bhi));
            }
        }
    }
    matched
}

/// `SequenceMatcher(None, word, x).ratio()` (`set_seq2(word)`,
/// `set_seq1(x)`: `a` is the candidate, `b` the word).
pub fn ratio(candidate: &str, word: &str) -> f64 {
    let a: Vec<char> = candidate.chars().collect();
    let b: Vec<char> = word.chars().collect();
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    2.0 * matching_blocks(&a, &b) as f64 / total as f64
}

/// `get_close_matches(word, possibilities, n, cutoff)`.
pub fn get_close_matches<'a>(
    word: &str,
    possibilities: impl IntoIterator<Item = &'a str>,
    n: usize,
    cutoff: f64,
) -> Vec<&'a str> {
    let mut scored: Vec<(f64, &'a str)> = possibilities
        .into_iter()
        .filter_map(|x| {
            let score = ratio(x, word);
            (score >= cutoff).then_some((score, x))
        })
        .collect();
    // `heapq.nlargest(n, result)` over `(score, x)` tuples.
    scored.sort_by(|l, r| {
        r.0.partial_cmp(&l.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| r.1.cmp(l.1))
    });
    scored.into_iter().take(n).map(|(_, x)| x).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratios_match_difflib() {
        // difflib.SequenceMatcher(None, "abcd", "bcde").ratio() == 0.75
        assert!((ratio("bcde", "abcd") - 0.75).abs() < 1e-12);
        assert!((ratio("read", "read") - 1.0).abs() < 1e-12);
        assert_eq!(ratio("", ""), 1.0);
    }

    #[test]
    fn close_matches_order_by_score_then_name_descending() {
        let names = ["mcp_github_x", "read", "write"];
        assert_eq!(
            get_close_matches("mcp_github_y", names, 3, 0.6),
            vec!["mcp_github_x"]
        );
        // equal scores: the larger string first, as tuples compare.
        assert_eq!(
            get_close_matches("ab", ["ac", "ad"], 3, 0.5),
            vec!["ad", "ac"]
        );
    }
}
