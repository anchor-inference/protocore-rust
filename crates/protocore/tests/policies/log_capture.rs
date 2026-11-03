// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A `tracing` subscriber that keeps the records a test provokes, as
//! `(target, level, message)`: the stand-in of the reference tests' `caplog`.

#![allow(dead_code)]

use std::fmt::Write as _;
use std::sync::Arc;

use protocore::exec::lock::{Level, LevelLock};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record3 {
    pub target: String,
    pub level: String,
    pub message: String,
}

#[derive(Clone)]
pub struct Captured(Arc<LevelLock<Vec<Record3>>>);

impl Captured {
    pub fn records(&self) -> Vec<Record3> {
        self.0.with(|records| records.clone())
    }
}

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        }
    }
}

struct Sink(Captured);

impl Subscriber for Sink {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut message = Message(String::new());
        event.record(&mut message);
        let meta = event.metadata();
        self.0.0.with(|records| {
            records.push(Record3 {
                target: meta.target().to_owned(),
                level: meta.level().to_string(),
                message: message.0,
            })
        });
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// Run `f` and hand back what it logged.
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Vec<Record3>) {
    let captured = Captured(Arc::new(LevelLock::new(Level::Cell, Vec::new())));
    let out = tracing::subscriber::with_default(Sink(captured.clone()), f);
    (out, captured.records())
}
