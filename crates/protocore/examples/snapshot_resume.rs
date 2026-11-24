// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A run written out, picked up by another engine and continued.
//!
//! The first engine answers one question; its snapshot (the JSON the
//! reference package writes) is turned into text, as a host stores it, and
//! read back. A second engine of the same run - another process, after a
//! restart - takes the snapshot up with `resume_from_snapshot` and answers
//! the next question with the first exchange in its history.
//!
//!     cargo run -p protocore --example snapshot_resume

mod common;

use std::sync::Arc;

use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::runtime::query_engine::resume::resume_from_snapshot;
use protocore::runtime::query_engine::snapshot::snapshot_with;
use protocore::tests_support::adapters::InMemoryLLMProvider;
use serde_json::{Map, Value};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // The first engine: one question, one answer.
    let first_llm = InMemoryLLMProvider::new();
    first_llm.queue_response("Paris.", StopReason::EndTurn, 12, 2);
    let first = common::engine("run-7", Arc::new(first_llm), common::tools());
    let question = Message::text_message(MessageRole::User, "What is the capital of France?");
    let events = common::run_turn(&first, Some(question))
        .await
        .expect("the first turn ends normally");
    println!("first engine, {} events:", events.len());
    common::print_events(&events);

    // Written out as text, the way a host keeps it between processes.
    let snapshot = snapshot_with(&common::outside_a_turn(&first), &first)
        .expect("a finished engine snapshots");
    let stored = protocore::json_utils::marker::to_string(&snapshot).expect("a snapshot is JSON");
    println!(
        "snapshot: {} bytes, {} fields",
        stored.len(),
        snapshot.len()
    );
    drop(first);

    // A second engine of the same run takes it up.
    let second_llm = InMemoryLLMProvider::new();
    second_llm.queue_response("About 2.1 million people.", StopReason::EndTurn, 20, 6);
    let second = common::engine("run-7", Arc::new(second_llm), common::tools());
    let read_back: Map<String, Value> =
        serde_json::from_str(&stored).expect("the stored text reads back");
    resume_from_snapshot(&second, &common::outside_a_turn(&second), &read_back)
        .await
        .expect("the snapshot is of this run");
    println!(
        "resumed: {} messages in the history",
        second.history().len()
    );
    assert_eq!(second.history().len(), 2);

    // The run it took up had ended (`completed`): the engine is re-armed for
    // the next one, as a host re-arms any engine between runs.
    second.rearm().expect("a finished engine re-arms");
    let follow_up = Message::text_message(MessageRole::User, "And how many people live there?");
    let events = common::run_turn(&second, Some(follow_up))
        .await
        .expect("the second turn ends normally");
    println!("second engine, {} events:", events.len());
    common::print_events(&events);
    let history = second.history();
    for message in history.iter() {
        println!("  {:<9} {:?}", message.role.as_str(), message.text());
    }
    assert_eq!(
        history.len(),
        4,
        "both exchanges, the first one carried over"
    );
}
