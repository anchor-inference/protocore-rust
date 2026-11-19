// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A `Timestamp` of a Python `datetime`: an offset with seconds, or of a
//! whole day, written as pydantic-core writes it, and read back through serde
//! as the value it stands for.

use protocore::contracts::types::Timestamp;
use protocore::contracts::types::timestamp::with_python_values;

fn at(offset: Option<i32>) -> Timestamp {
    Timestamp::from_python_parts(2024, 1, 1, 0, 0, 0, 0, offset).expect("a value Python holds")
}

#[test]
fn an_offset_with_seconds_is_written_with_its_seconds_cut_and_its_sign_kept() {
    // pydantic-core 2.46.4: `datetime(2024, 1, 1, tzinfo=timezone(timedelta(seconds=s)))`.
    for (seconds, written) in [
        (3_615, "2024-01-01T00:00:00+01:00"),
        (-3_615, "2024-01-01T00:00:00-01:00"),
        (59, "2024-01-01T00:00:00+00:00"),
        (-59, "2024-01-01T00:00:00-00:00"),
        (1, "2024-01-01T00:00:00+00:00"),
        (0, "2024-01-01T00:00:00Z"),
        (86_400, "2024-01-01T00:00:00+24:00"),
        (-86_400, "2024-01-01T00:00:00-24:00"),
    ] {
        assert_eq!(at(Some(seconds)).to_iso(), written, "offset {seconds}");
        assert_eq!(at(Some(seconds)).offset_seconds(), Some(seconds));
    }
    assert_eq!(at(None).to_iso(), "2024-01-01T00:00:00");
}

#[test]
fn a_python_value_keeps_the_instant_its_offset_names() {
    let east = at(Some(3_615));
    let plain = at(Some(3_600));
    assert_ne!(
        east, plain,
        "fifteen seconds apart, as Python compares them"
    );
    assert_eq!(
        plain.unix_micros().unwrap() - east.unix_micros().unwrap(),
        15_000_000
    );
}

#[test]
fn an_offset_past_a_whole_day_or_a_bad_part_is_no_python_value() {
    assert!(Timestamp::from_python_parts(2024, 1, 1, 0, 0, 0, 0, Some(86_401)).is_none());
    assert!(Timestamp::from_python_parts(2024, 1, 1, 0, 0, 0, 0, Some(-86_401)).is_none());
    assert!(Timestamp::from_python_parts(0, 1, 1, 0, 0, 0, 0, None).is_none());
    assert!(Timestamp::from_python_parts(2024, 2, 30, 0, 0, 0, 0, None).is_none());
    assert!(Timestamp::from_python_parts(2024, 1, 1, 0, 0, 0, 1_000_000, None).is_none());
    // The ordinary constructor still refuses a whole day, as text does.
    assert!(Timestamp::from_parts(2024, 1, 1, 0, 0, 0, 0, Some(86_400)).is_none());
}

#[test]
fn serde_reads_the_text_of_a_python_value_as_that_value_only_while_it_is_held() {
    let held = at(Some(-59));
    let text = serde_json::Value::String(held.to_iso());
    let outside: Timestamp = serde_json::from_value(text.clone()).unwrap();
    assert_eq!(
        outside.offset_seconds(),
        Some(0),
        "the text alone says -00:00"
    );
    let inside: Timestamp = with_python_values(vec![(held.to_iso(), held)], || {
        serde_json::from_value(text.clone()).unwrap()
    });
    assert_eq!(inside.offset_seconds(), Some(-59));
    assert_eq!(inside.to_iso(), "2024-01-01T00:00:00-00:00");
    // Another text is read as always, inside too.
    let other: Timestamp = with_python_values(vec![(held.to_iso(), held)], || {
        serde_json::from_value(serde_json::Value::String(
            "2024-01-01T00:00:00+00:00".into(),
        ))
        .unwrap()
    });
    assert_eq!(other.offset_seconds(), Some(0));
    // And the entries end with the read, a nested one included.
    with_python_values(vec![(held.to_iso(), held)], || {
        with_python_values(vec![("x".into(), at(None))], || {
            let nested: Timestamp = serde_json::from_value(text.clone()).unwrap();
            assert_eq!(nested.offset_seconds(), Some(-59));
        });
        let after: Timestamp = serde_json::from_value(text.clone()).unwrap();
        assert_eq!(after.offset_seconds(), Some(-59));
    });
    let after: Timestamp = serde_json::from_value(text).unwrap();
    assert_eq!(after.offset_seconds(), Some(0));
}

#[test]
fn a_whole_day_offset_goes_through_serde_only_as_a_python_value() {
    let held = at(Some(86_400));
    let text = serde_json::Value::String(held.to_iso());
    assert!(
        serde_json::from_value::<Timestamp>(text.clone()).is_err(),
        "Pydantic refuses +24:00 as text"
    );
    let read: Timestamp = with_python_values(vec![(held.to_iso(), held)], || {
        serde_json::from_value(text).unwrap()
    });
    assert_eq!(read.offset_seconds(), Some(86_400));
}

#[test]
fn a_document_reader_reads_the_text_of_a_python_value_as_that_value_too() {
    let held = at(Some(3_615));
    let text = serde_json::Value::String(held.to_iso());
    assert_eq!(
        Timestamp::from_json(&text).unwrap().offset_seconds(),
        Some(3_600)
    );
    let read = with_python_values(vec![(held.to_iso(), held)], || {
        Timestamp::from_json(&text).unwrap()
    });
    assert_eq!(read.offset_seconds(), Some(3_615));
}
