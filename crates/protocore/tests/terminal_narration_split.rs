// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The durable blocks of a message whose live stream collapsed a leading
//! narration (`_split_answer_text_blocks`, `query.py:3512`).

use protocore::contracts::types::{BlockVisibility, ContentBlock};
use protocore::runtime::query::stream::split_answer_text_blocks;

fn texts(blocks: &[ContentBlock]) -> Vec<(String, BlockVisibility)> {
    blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Text(t) => (t.text.clone(), t.visibility),
            other => panic!("not text: {other:?}"),
        })
        .collect()
}

#[test]
fn the_cut_is_made_where_the_stream_made_it_in_characters() {
    let blocks = split_answer_text_blocks("Ищу файл. Ответ: 42", 10).unwrap();
    assert_eq!(
        texts(&blocks),
        [
            ("Ищу файл. ".to_string(), BlockVisibility::Collapsed),
            ("Ответ: 42".to_string(), BlockVisibility::Public),
        ]
    );
}

#[test]
fn no_cut_or_a_cut_at_the_end_is_one_block() {
    for cut in [0, 10, 11] {
        let blocks = split_answer_text_blocks("the answer", cut).unwrap();
        assert_eq!(
            texts(&blocks),
            [("the answer".to_string(), BlockVisibility::Public)]
        );
    }
}
