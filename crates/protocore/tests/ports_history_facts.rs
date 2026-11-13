// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A fact kept with a history is the fold over the whole list, whatever
//! was done to the list before it was asked: appended to, cloned and
//! appended to on both sides, cut, rebuilt, a message replaced in the
//! middle. And asked again after an append it takes the appended messages
//! only.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::history::{HistoryFact, HistorySnapshot};

/// A small generator of the same numbers on every run.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n.max(1)).unwrap()).unwrap()
    }
}

fn message(tag: u64) -> Arc<Message> {
    Arc::new(Message::text_message(MessageRole::User, format!("m{tag}")))
}

/// The identity of a shared message.
fn id(message: &Arc<Message>) -> usize {
    Arc::as_ptr(message) as usize
}

/// The fold under test: which messages were taken, in which order, at
/// which index. Any fold is a function of exactly that.
#[derive(Default, Clone, PartialEq, Eq, Debug)]
struct Seen(Vec<(usize, usize)>);

static SEEN_TAKEN: AtomicU64 = AtomicU64::new(0);

impl HistoryFact for Seen {
    fn take(&mut self, index: usize, message: &Arc<Message>) {
        SEEN_TAKEN.fetch_add(1, Ordering::Relaxed);
        self.0.push((index, id(message)));
    }
}

fn by_pass(history: &HistorySnapshot) -> Seen {
    Seen(
        (0..history.len())
            .map(|i| (i, id(history.get_shared(i).unwrap())))
            .collect(),
    )
}

fn shared_prefix_by_pass(a: &HistorySnapshot, b: &HistorySnapshot) -> usize {
    (0..a.len().min(b.len()))
        .take_while(|i| Arc::ptr_eq(a.get_shared(*i).unwrap(), b.get_shared(*i).unwrap()))
        .count()
}

/// A pool of versions made the ways the engine makes them.
fn versions(seed: u64, steps: usize) -> Vec<HistorySnapshot> {
    let mut numbers = Numbers(seed);
    let mut next_tag = 0u64;
    let mut fresh = move || {
        next_tag += 1;
        message(next_tag)
    };
    let mut pool: Vec<HistorySnapshot> = vec![HistorySnapshot::new()];
    for _ in 0..steps {
        let from = pool[numbers.below(pool.len())].clone();
        let made = match numbers.below(10) {
            // Appends, most of the time: one message or a run of them, long
            // enough to move tails into the trie and to grow it a level.
            0..=4 => {
                let mut next = from;
                let run = match numbers.below(6) {
                    0 => 1 + numbers.below(200),
                    1 => 1000 + numbers.below(200),
                    _ => 1 + numbers.below(3),
                };
                for _ in 0..run {
                    next.push(fresh());
                }
                next
            }
            // The same list built again from its messages (`replace_history`
            // with the same messages, a resume).
            5 => (0..from.len())
                .map(|i| from.get_shared(i).unwrap().clone())
                .collect(),
            // Cut short (a rearm that drops a tail, a compaction's keep).
            6 => {
                let keep = numbers.below(from.len() + 1);
                (0..keep)
                    .map(|i| from.get_shared(i).unwrap().clone())
                    .collect()
            }
            // One message replaced in the middle (an eviction, a repair).
            7 => {
                let at = numbers.below(from.len().max(1));
                (0..from.len())
                    .map(|i| {
                        if i == at {
                            fresh()
                        } else {
                            from.get_shared(i).unwrap().clone()
                        }
                    })
                    .collect()
            }
            // One message taken out of the middle (a notice removed).
            8 => {
                let at = numbers.below(from.len().max(1));
                (0..from.len())
                    .filter(|i| *i != at)
                    .map(|i| from.get_shared(i).unwrap().clone())
                    .collect()
            }
            // A compaction: a summary in place of a prefix.
            _ => {
                let keep_from = numbers.below(from.len() + 1);
                std::iter::once(fresh())
                    .chain((keep_from..from.len()).map(|i| from.get_shared(i).unwrap().clone()))
                    .collect()
            }
        };
        pool.push(made);
    }
    pool
}

#[test]
fn a_fact_is_the_fold_over_the_whole_list_whatever_was_done_to_it() {
    for seed in 1..=12u64 {
        let pool = versions(seed, 70);
        let mut numbers = Numbers(seed ^ 0x9E37_79B9_7F4A_7C15);
        // In the order they were made, then in any order (a fact asked of
        // an older version after a newer one, of a diverged sibling).
        let order: Vec<usize> = (0..pool.len())
            .chain((0..3 * pool.len()).map(|_| numbers.below(pool.len())))
            .collect();
        for at in order {
            let history = &pool[at];
            let kept = history.fact(|seen: &Seen| seen.clone());
            assert_eq!(kept, by_pass(history), "seed {seed}, version {at}");
        }
    }
}

#[test]
fn the_shared_prefix_is_what_a_pass_over_both_lists_counts() {
    for seed in 1..=6u64 {
        let pool = versions(seed.wrapping_mul(977), 40);
        for a in &pool {
            for b in &pool {
                assert_eq!(a.shared_prefix_len(b), shared_prefix_by_pass(a, b));
            }
        }
    }
}

/// A fact of its own for the count below: the tests of this file run side
/// by side.
#[derive(Default)]
struct Counted(usize);

static COUNTED_TAKEN: AtomicU64 = AtomicU64::new(0);

impl HistoryFact for Counted {
    fn take(&mut self, _index: usize, _message: &Arc<Message>) {
        COUNTED_TAKEN.fetch_add(1, Ordering::Relaxed);
        self.0 += 1;
    }
}

#[test]
fn a_fact_asked_again_after_an_append_takes_the_appended_messages_only() {
    let taken = || COUNTED_TAKEN.load(Ordering::Relaxed);
    let mut history: HistorySnapshot = (0..5000).map(message).collect();
    assert_eq!(history.fact(|c: &Counted| c.0), 5000);
    assert_eq!(taken(), 5000);
    // Asked again of the same version, and of a clone: nothing is taken.
    assert_eq!(history.fact(|c: &Counted| c.0), 5000);
    assert_eq!(history.clone().fact(|c: &Counted| c.0), 5000);
    assert_eq!(taken(), 5000);
    // The engine's way: read the list, append, write it back, ask; across
    // the points where a tail moves into the trie and the trie grows.
    for round in 0..3000u64 {
        let read = history.clone();
        history = read.pushed(message(10_000 + round));
        let before = taken();
        let len = history.len();
        assert_eq!(history.fact(|c: &Counted| c.0), len);
        assert_eq!(taken() - before, 1, "after append {round}");
    }
    // A reader that kept an older version asks of it: folded again, and the
    // newer one after it is folded again once, then kept.
    let older: HistorySnapshot = (0..10)
        .map(|i| history.get_shared(i).unwrap().clone())
        .collect();
    assert_eq!(older.fact(|c: &Counted| c.0), 10);
    let before = taken();
    assert_eq!(history.fact(|c: &Counted| c.0), 8000);
    assert_eq!(history.fact(|c: &Counted| c.0), 8000);
    assert_eq!(
        taken() - before,
        0,
        "the rebuilt list keeps facts of its own"
    );
}

#[test]
fn two_lists_appended_from_one_keep_each_its_own_fact() {
    let base: HistorySnapshot = (0..100).map(message).collect();
    assert_eq!(base.fact(|seen: &Seen| seen.0.len()), 100);
    let left = base.pushed(message(1000));
    let right = base.pushed(message(2000));
    for _ in 0..3 {
        assert_eq!(left.fact(|seen: &Seen| seen.clone()), by_pass(&left));
        assert_eq!(right.fact(|seen: &Seen| seen.clone()), by_pass(&right));
        assert_eq!(base.fact(|seen: &Seen| seen.clone()), by_pass(&base));
    }
}

/// How many messages there are, for the read inside a read below.
#[derive(Default)]
struct Length(usize);

impl HistoryFact for Length {
    fn take(&mut self, _index: usize, _message: &Arc<Message>) {
        self.0 += 1;
    }
}

#[test]
fn a_fact_is_read_without_a_lock_held() {
    // `read` may ask for another fact, and for the same one.
    let history: HistorySnapshot = (0..40).map(message).collect();
    let nested = history.fact(|seen: &Seen| {
        let again = history.fact(|inner: &Seen| inner.0.len());
        let other = history.fact(|length: &Length| length.0);
        (seen.0.len(), again, other)
    });
    assert_eq!(nested, (40, 40, 40));
    assert_eq!(history.fact(|seen: &Seen| seen.clone()), by_pass(&history));
}
