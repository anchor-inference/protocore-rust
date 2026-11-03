// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The emitter is the `yield` of the turn's generator: an event is handed
//! over and the turn resumes only when the consumer asks for the next one.

#[path = "ports/fake.rs"]
mod fake;

use std::task::Poll;

use fake::poll_once;
use protocore::exec::emitter::{Closed, channel};
use protocore::ports::contract::TurnEvent;
use protocore::ports::{DriveScope, NativeDrive};
use protocore::runtime::events::types::EventType;

#[test]
fn emit_resumes_only_on_the_next_request() {
    let (emitter, mut pull) = channel::<u32>();
    let mut emitting = Box::pin(emitter.emit(1));
    assert_eq!(poll_once(&mut emitting), Poll::Pending);
    let mut next = Box::pin(pull.next());
    assert_eq!(poll_once(&mut next), Poll::Ready(Some(1)));
    drop(next);
    // The consumer holds the event and runs the body of its loop: the turn
    // stands on its `yield`.
    assert_eq!(poll_once(&mut emitting), Poll::Pending);
    assert!(pull.holds_event());
    let mut next = Box::pin(pull.next());
    assert_eq!(poll_once(&mut next), Poll::Pending);
    assert_eq!(poll_once(&mut emitting), Poll::Ready(Ok(())));
}

#[test]
fn closing_the_stream_fails_the_waiting_emit_and_every_later_one() {
    let (emitter, mut pull) = channel::<u32>();
    let mut emitting = Box::pin(emitter.emit(1));
    assert_eq!(poll_once(&mut emitting), Poll::Pending);
    assert_eq!(poll_once(&mut Box::pin(pull.next())), Poll::Ready(Some(1)));
    pull.close();
    assert_eq!(poll_once(&mut emitting), Poll::Ready(Err(Closed)));
    assert!(emitter.is_closed());
    assert_eq!(
        poll_once(&mut Box::pin(emitter.emit(2))),
        Poll::Ready(Err(Closed))
    );
}

#[test]
fn an_event_not_yet_taken_fails_its_emit_on_close() {
    let (emitter, mut pull) = channel::<u32>();
    let mut emitting = Box::pin(emitter.emit(1));
    assert_eq!(poll_once(&mut emitting), Poll::Pending);
    pull.close();
    assert_eq!(poll_once(&mut emitting), Poll::Ready(Err(Closed)));
}

#[test]
fn the_end_of_the_turn_ends_the_stream() {
    let (emitter, mut pull) = channel::<u32>();
    drop(emitter);
    assert_eq!(poll_once(&mut Box::pin(pull.next())), Poll::Ready(None));
}

#[tokio::test]
async fn ten_thousand_events_arrive_in_order_in_lockstep() {
    const EVENTS: u32 = 10_000;
    let (emitter, mut pull) = channel::<u32>();
    let in_flight = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let seen = in_flight.clone();
    let turn = async move {
        for i in 0..EVENTS {
            seen.store(i, std::sync::atomic::Ordering::SeqCst);
            emitter.emit(i).await.unwrap();
        }
    };
    let consumer = async move {
        let mut expected = 0;
        while let Some(ev) = pull.next().await {
            assert_eq!(ev, expected);
            // No prefetch: the turn has not moved past the event we hold.
            assert_eq!(in_flight.load(std::sync::atomic::Ordering::SeqCst), ev);
            expected += 1;
        }
        expected
    };
    let ((), count) = tokio::join!(turn, consumer);
    assert_eq!(count, EVENTS);
}

#[test]
fn concurrent_emitters_each_wait_for_their_own_event() {
    let (emitter, mut pull) = channel::<u32>();
    let other = emitter.clone();
    let mut a = Box::pin(emitter.emit(1));
    let mut b = Box::pin(other.emit(2));
    assert_eq!(poll_once(&mut a), Poll::Pending);
    assert_eq!(poll_once(&mut b), Poll::Pending);
    assert_eq!(poll_once(&mut Box::pin(pull.next())), Poll::Ready(Some(1)));
    assert_eq!(
        poll_once(&mut b),
        Poll::Pending,
        "b's event waits behind a's"
    );
    assert_eq!(poll_once(&mut Box::pin(pull.next())), Poll::Ready(Some(2)));
    assert_eq!(poll_once(&mut a), Poll::Ready(Ok(())));
    assert_eq!(poll_once(&mut b), Poll::Pending);
}

#[test]
fn a_native_drive_emits_to_its_pull_and_starts_uncancelled() {
    let (drive, mut pull) = NativeDrive::open();
    assert_eq!(drive.cancel().pending(), 0);
    assert!(drive.host().is_none());
    let ev = TurnEvent::new(
        EventType::ContentBlockDelta,
        "run-1",
        serde_json::Map::new(),
    );
    let mut emitting = drive.emit(ev.clone());
    assert!(poll_once(&mut emitting).is_pending());
    assert_eq!(poll_once(&mut Box::pin(pull.next())), Poll::Ready(Some(ev)));
}
