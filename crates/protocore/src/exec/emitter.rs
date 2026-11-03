// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Handing a turn's events to its consumer in lockstep, without a buffer.
//!
//! In the reference a turn is an async generator: `yield event` suspends the
//! turn until the consumer asks for the **next** event. While the consumer
//! runs the body of its `async for`, the turn stands on that `yield` — which
//! is what lets `engine.stop()` in the body find the turn there.
//!
//! [`Emitter::emit`] is that `yield`: it hands the event over and completes
//! when the consumer calls [`EventPull::next`] again — or fails with
//! [`Closed`] when the consumer closes the stream instead (`aclose()`, a
//! dropped generator: `GeneratorExit` at the `yield`). There is no
//! prefetch: the turn never runs ahead of its consumer by more than the
//! event the consumer holds.

use tokio::sync::{mpsc, oneshot};

/// The consumer closed the stream: the `GeneratorExit` a closed async
/// generator receives at its `yield`. A turn that gets it runs its teardown
/// and emits nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the consumer closed the event stream")]
pub struct Closed;

type Handover<T> = (T, oneshot::Sender<()>);

/// The turn's end of the stream. Clones emit into the same stream; each
/// `emit` waits for its own event to be consumed.
#[derive(Debug)]
pub struct Emitter<T> {
    tx: mpsc::Sender<Handover<T>>,
}

impl<T> Clone for Emitter<T> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
        }
    }
}

/// The consumer's end of the stream.
#[derive(Debug)]
pub struct EventPull<T> {
    rx: mpsc::Receiver<Handover<T>>,
    /// Resumes the `emit` of the event the consumer holds.
    held: Option<oneshot::Sender<()>>,
}

/// A stream with no event in it yet.
pub fn channel<T>() -> (Emitter<T>, EventPull<T>) {
    // One slot: the handover itself. An emitter does not return before its
    // event is consumed, so nothing queues behind it but other emitters.
    let (tx, rx) = mpsc::channel(1);
    (Emitter { tx }, EventPull { rx, held: None })
}

impl<T> Emitter<T> {
    /// `yield event`: hand `event` to the consumer and wait until the
    /// consumer asks for the next one. [`Closed`] when the consumer closed
    /// the stream, before or after taking the event.
    pub async fn emit(&self, event: T) -> Result<(), Closed> {
        let (resume, resumed) = oneshot::channel();
        self.tx.send((event, resume)).await.map_err(|_| Closed)?;
        resumed.await.map_err(|_| Closed)
    }

    /// Whether the consumer has closed the stream.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

impl<T> EventPull<T> {
    /// `__anext__`: resume the turn from the event the consumer holds and
    /// wait for the next one; `None` once every emitter is gone (the turn
    /// ended).
    ///
    /// Cancel-safe: dropping the returned future loses no event; the turn has
    /// been resumed and its next event waits for the next call.
    pub async fn next(&mut self) -> Option<T> {
        if let Some(resume) = self.held.take() {
            // The turn may have stopped waiting (it was dropped); nothing to
            // resume then.
            let _ = resume.send(());
        }
        let (event, resume) = self.rx.recv().await?;
        self.held = Some(resume);
        Some(event)
    }

    /// `aclose()`: the `emit` holding the consumer's event and every later
    /// one fail with [`Closed`].
    pub fn close(&mut self) {
        self.held = None;
        self.rx.close();
        // Events already handed over and not taken are dropped with their
        // resume senders, so their emitters see `Closed` too.
        while self.rx.try_recv().is_ok() {}
    }

    /// Whether the consumer holds an event whose `emit` is still waiting.
    pub fn holds_event(&self) -> bool {
        self.held.is_some()
    }
}

impl<T> Drop for EventPull<T> {
    fn drop(&mut self) {
        self.close();
    }
}
