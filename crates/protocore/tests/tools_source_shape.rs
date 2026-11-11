// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The bundled lexicon is shipped: the file the crate embeds holds the
//! translations the reference's does, and the lexicon built from it is as
//! large (`test_the_bundled_lexicon_is_shipped` reads the package's resource).

use protocore::runtime::tool_retrieval::Lexicon;
use serde_json::Value;

const SHIPPED: &str = include_str!("../src/runtime/tool_retrieval_lexicon.json");

#[test]
fn the_bundled_lexicon_is_shipped() {
    let Value::Object(translations) = serde_json::from_str::<Value>(SHIPPED).unwrap() else {
        panic!("the bundled lexicon is not an object");
    };
    assert!(translations.len() > 1500, "{} entries", translations.len());
    assert!(
        translations
            .values()
            .all(|words| words.as_array().is_some_and(|list| !list.is_empty()))
    );
    assert!(Lexicon::bundled().len() > 1500);
}
