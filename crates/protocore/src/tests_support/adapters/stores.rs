// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The in-memory blob store, event stream and hook manager
//! (`tests_support/adapters.py:430-503`, `:1977-2093`), each implementing
//! its port. A handle is shared: clones are the same store.

use std::collections::HashMap;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::contracts::hooks::{HookResult, HookSpec};
use crate::contracts::types::{BlobMetadata, Event, HookEvent, Timestamp};
use crate::exec::lock::{Level, LevelLock};
use crate::ports::drive::{CallCx, EventStream, PortStream};
use crate::ports::hooks::HookManager;
use crate::ports::snapshot::SnapshotEvent;
use crate::ports::stores::BlobStore;
use crate::ports::{PortError, PortFuture, native, ready};

/// The chunk `get_stream` yields (`64 * 1024`).
pub const BLOB_STREAM_CHUNK: usize = 64 * 1024;
/// `list_prefix`'s `limit` when none is given.
pub const DEFAULT_LIST_PREFIX_LIMIT: i64 = 1000;

/// `BlobNotFoundError(ref)`.
pub fn blob_not_found(reference: &str) -> PortError {
    PortError::exception(
        [
            "protocore.contracts.blob.BlobNotFoundError",
            "builtins.KeyError",
            "builtins.LookupError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        format!("'{reference}'"),
    )
}

/// `python slice [:limit]` of a list: a negative limit counts from the end.
pub fn py_head<T: Clone>(items: &[T], limit: i64) -> Vec<T> {
    let len = items.len() as i64;
    let end = if limit < 0 {
        (len + limit).max(0)
    } else {
        limit.min(len)
    };
    items[..end as usize].to_vec()
}

/// A stored blob: its bytes and its metadata.
pub type StoredBlob = (Arc<Vec<u8>>, BlobMetadata);

/// The stored blobs by `(tenant_id, ref)`.
type Blobs = IndexMap<(String, String), StoredBlob>;

/// `InMemoryBlobStore` (`:430`).
#[derive(Clone)]
pub struct InMemoryBlobStore {
    store: Arc<LevelLock<Blobs>>,
}

impl Default for InMemoryBlobStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryBlobStore {
    pub fn new() -> Self {
        Self {
            store: Arc::new(LevelLock::new(Level::Cell, IndexMap::new())),
        }
    }

    /// `put`: the blob is keyed by its SHA-256 under the tenant.
    pub fn put_now(
        &self,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<Map<String, Value>>,
    ) -> BlobMetadata {
        let sha = hex(&Sha256::digest(&content));
        let reference = format!("{tenant_id}/{sha}");
        let md = BlobMetadata {
            reference: reference.clone(),
            tenant_id: tenant_id.to_owned(),
            content_type: content_type.to_owned(),
            size_bytes: content.len() as i64,
            sha256: sha,
            created_at: Timestamp::now_utc(),
            metadata: metadata.unwrap_or_default(),
        };
        let stored = (Arc::new(content), md.clone());
        self.store
            .with(|store| store.insert((tenant_id.to_owned(), reference), stored));
        md
    }

    pub fn get_now(&self, tenant_id: &str, reference: &str) -> Result<Arc<Vec<u8>>, PortError> {
        self.store
            .with(|store| {
                store
                    .get(&(tenant_id.to_owned(), reference.to_owned()))
                    .map(|(content, _)| content.clone())
            })
            .ok_or_else(|| blob_not_found(reference))
    }

    pub fn head_now(&self, tenant_id: &str, reference: &str) -> Result<BlobMetadata, PortError> {
        self.store
            .with(|store| {
                store
                    .get(&(tenant_id.to_owned(), reference.to_owned()))
                    .map(|(_, md)| md.clone())
            })
            .ok_or_else(|| blob_not_found(reference))
    }

    pub fn exists_now(&self, tenant_id: &str, reference: &str) -> bool {
        self.store
            .with(|store| store.contains_key(&(tenant_id.to_owned(), reference.to_owned())))
    }

    /// `delete`: `dict.pop` keeps the order of the others.
    pub fn delete_now(&self, tenant_id: &str, reference: &str) -> bool {
        self.store.with(|store| {
            store
                .shift_remove(&(tenant_id.to_owned(), reference.to_owned()))
                .is_some()
        })
    }

    pub fn list_prefix_now(&self, tenant_id: &str, prefix: &str, limit: i64) -> Vec<BlobMetadata> {
        let found: Vec<BlobMetadata> = self.store.with(|store| {
            store
                .iter()
                .filter(|((t, r), _)| t == tenant_id && r.starts_with(prefix))
                .map(|(_, (_, md))| md.clone())
                .collect()
        });
        py_head(&found, limit)
    }

    /// `_store.items()`: every stored blob by `(tenant_id, ref)`, in the
    /// order stored.
    pub fn entries_now(&self) -> Vec<((String, String), StoredBlob)> {
        self.store.with(|store| {
            store
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
    }

    /// The chunks of `get_stream`.
    pub fn chunks(content: &[u8]) -> Vec<Vec<u8>> {
        content
            .chunks(BLOB_STREAM_CHUNK)
            .map(<[u8]>::to_vec)
            .collect()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `hashlib.sha256(content).hexdigest()`.
pub fn sha256_hex(content: &[u8]) -> String {
    hex(&Sha256::digest(content))
}

/// `get_stream` reads the blob at its first item, as the reference's async
/// generator does.
struct BlobStream {
    store: InMemoryBlobStore,
    key: Option<(String, String)>,
    chunks: std::collections::VecDeque<Vec<u8>>,
}

impl PortStream<Vec<u8>> for BlobStream {
    fn next<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, Option<Vec<u8>>> {
        if let Some((tenant, reference)) = self.key.take() {
            match self.store.get_now(&tenant, &reference) {
                Ok(content) => self.chunks = InMemoryBlobStore::chunks(&content).into(),
                Err(error) => return ready(Err(error)),
            }
        }
        ready(Ok(self.chunks.pop_front()))
    }

    fn aclose<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, ()> {
        self.key = None;
        self.chunks.clear();
        ready(Ok(()))
    }
}

impl BlobStore for InMemoryBlobStore {
    fn put<'a>(
        &'a self,
        _cx: &CallCx,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<Map<String, Value>>,
    ) -> PortFuture<'a, BlobMetadata> {
        ready(Ok(self.put_now(tenant_id, content, content_type, metadata)))
    }

    fn get<'a>(
        &'a self,
        _cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> PortFuture<'a, Vec<u8>> {
        ready(
            self.get_now(tenant_id, reference)
                .map(|c| c.as_ref().clone()),
        )
    }

    fn get_stream(
        &self,
        _cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> Result<Box<dyn PortStream<Vec<u8>>>, PortError> {
        Ok(Box::new(BlobStream {
            store: self.clone(),
            key: Some((tenant_id.to_owned(), reference.to_owned())),
            chunks: Default::default(),
        }))
    }

    fn head<'a>(
        &'a self,
        _cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> PortFuture<'a, BlobMetadata> {
        ready(self.head_now(tenant_id, reference))
    }

    fn exists<'a>(
        &'a self,
        _cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> PortFuture<'a, bool> {
        ready(Ok(self.exists_now(tenant_id, reference)))
    }

    fn delete<'a>(
        &'a self,
        _cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> PortFuture<'a, bool> {
        ready(Ok(self.delete_now(tenant_id, reference)))
    }

    fn list_prefix<'a>(
        &'a self,
        _cx: &CallCx,
        tenant_id: &str,
        prefix: &str,
        limit: i64,
    ) -> PortFuture<'a, Vec<BlobMetadata>> {
        ready(Ok(self.list_prefix_now(tenant_id, prefix, limit)))
    }
}

// Event stream -------------------------------------------------------------

/// One event of a stream: whole, or a snapshot event whose history is
/// dumped when it is first read.
#[derive(Clone)]
enum Stored {
    Whole(Event),
    Snapshot(Arc<SnapshotEvent>),
}

impl Stored {
    fn id(&self) -> &str {
        match self {
            Self::Whole(event) => &event.id,
            Self::Snapshot(event) => &event.header().id,
        }
    }

    /// The event as `emit` was handed it. Called outside the streams' lock:
    /// a dump takes the engine's own cache lock.
    fn event(&self) -> Event {
        match self {
            Self::Whole(event) => event.clone(),
            Self::Snapshot(event) => event.materialize(),
        }
    }
}

fn events_of(stored: Vec<Stored>) -> Vec<Event> {
    stored.iter().map(Stored::event).collect()
}

#[derive(Default)]
struct Streams {
    /// In the order the keys were first emitted to, as the reference's dict.
    streams: IndexMap<(String, String), Vec<Stored>>,
    /// Bumped on every emit to a key someone subscribed to.
    generations: HashMap<(String, String), Arc<tokio::sync::Notify>>,
}

/// `InMemoryEventStream` (`:1977`).
#[derive(Clone)]
pub struct InMemoryEventStream {
    state: Arc<LevelLock<Streams>>,
}

impl Default for InMemoryEventStream {
    fn default() -> Self {
        Self::new()
    }
}

/// The tenant an event is filed under: `str(payload.get("tenant_id",
/// "default"))`.
pub fn event_tenant(event: &Event) -> String {
    match event.payload.get("tenant_id") {
        None => "default".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "None".to_owned(),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Bool(false)) => "False".to_owned(),
        Some(other) => crate::json_utils::marker::text(other),
    }
}

impl InMemoryEventStream {
    pub fn new() -> Self {
        Self {
            state: Arc::new(LevelLock::with_default(Level::Cell)),
        }
    }

    /// `emit(event)`.
    pub fn emit_now(&self, event: Event) {
        let key = (event_tenant(&event), event.run_id.clone());
        self.store(key, Stored::Whole(event));
    }

    /// `emit(event)` of a snapshot event, kept as it is: the history is
    /// dumped by the first read.
    pub fn emit_snapshot_now(&self, event: SnapshotEvent) {
        let key = (event_tenant(event.header()), event.header().run_id.clone());
        self.store(key, Stored::Snapshot(Arc::new(event)));
    }

    fn store(&self, key: (String, String), event: Stored) {
        let notify = self.state.with(|state| {
            state.streams.entry(key.clone()).or_default().push(event);
            state.generations.get(&key).cloned()
        });
        if let Some(notify) = notify {
            notify.notify_waiters();
        }
    }

    /// `trim(run_id, tenant_id, *, max_len)`: keep the last `max_len`
    /// (`stream[-max_len:]`, so 0 keeps everything).
    pub fn trim_now(&self, run_id: &str, tenant_id: &str, max_len: i64) {
        self.state.with(|state| {
            let Some(stream) = state
                .streams
                .get_mut(&(tenant_id.to_owned(), run_id.to_owned()))
            else {
                return;
            };
            let len = stream.len() as i64;
            if len <= max_len {
                return;
            }
            let start = if max_len == 0 {
                0
            } else if max_len > 0 {
                len - max_len
            } else {
                (-max_len).min(len)
            };
            stream.drain(..start as usize);
        });
    }

    /// `_streams.items()`: every key's events, keys in the order first
    /// emitted to.
    pub fn entries_now(&self) -> Vec<((String, String), Vec<Event>)> {
        let held: Vec<((String, String), Vec<Stored>)> = self.state.with(|state| {
            state
                .streams
                .iter()
                .map(|(key, stored)| (key.clone(), stored.clone()))
                .collect()
        });
        held.into_iter()
            .map(|(key, stored)| (key, events_of(stored)))
            .collect()
    }

    /// `stream_for(tenant_id, run_id)`.
    pub fn stream_for(&self, tenant_id: &str, run_id: &str) -> Vec<Event> {
        events_of(self.state.with(|state| {
            state
                .streams
                .get(&(tenant_id.to_owned(), run_id.to_owned()))
                .cloned()
                .unwrap_or_default()
        }))
    }

    /// `subscribe`'s start: the backlog to replay (after `from_event_id`
    /// when given; all of it when that id is not found), the cursor of the
    /// tail, and the wake-up of the key.
    pub fn open_subscription(
        &self,
        run_id: &str,
        tenant_id: &str,
        from_event_id: Option<&str>,
    ) -> (Vec<Event>, usize, Arc<tokio::sync::Notify>) {
        let key = (tenant_id.to_owned(), run_id.to_owned());
        let (backlog, cursor, notify) = self.state.with(|state| {
            let notify = state.generations.entry(key.clone()).or_default().clone();
            let mut backlog = state.streams.get(&key).cloned().unwrap_or_default();
            let cursor = backlog.len();
            if let Some(from) = from_event_id {
                let idx = backlog
                    .iter()
                    .position(|e| e.id() == from)
                    .map_or(0, |i| i + 1);
                backlog.drain(..idx);
            }
            (backlog, cursor, notify)
        });
        (events_of(backlog), cursor, notify)
    }

    /// The notification an emit to the key sends.
    pub fn wake_up(&self, run_id: &str, tenant_id: &str) -> Arc<tokio::sync::Notify> {
        self.state.with(|state| {
            state
                .generations
                .entry((tenant_id.to_owned(), run_id.to_owned()))
                .or_default()
                .clone()
        })
    }

    /// The events of a key past `cursor`, and the new cursor.
    pub fn tail(&self, run_id: &str, tenant_id: &str, cursor: usize) -> (Vec<Event>, usize) {
        let (tail, cursor) = self.state.with(|state| {
            let stream = state
                .streams
                .get(&(tenant_id.to_owned(), run_id.to_owned()));
            match stream {
                Some(stream) => (
                    stream
                        .get(cursor..)
                        .map(<[Stored]>::to_vec)
                        .unwrap_or_default(),
                    stream.len(),
                ),
                None => (Vec::new(), 0),
            }
        });
        (events_of(tail), cursor)
    }
}

/// `subscribe`: the backlog, then every new event, forever.
struct Subscription {
    stream: InMemoryEventStream,
    run_id: String,
    tenant_id: String,
    from_event_id: Option<String>,
    started: bool,
    pending: std::collections::VecDeque<Event>,
    cursor: usize,
    notify: Option<Arc<tokio::sync::Notify>>,
    closed: bool,
}

impl PortStream<Event> for Subscription {
    fn next<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, Option<Event>> {
        native(async move {
            if self.closed {
                return Ok(None);
            }
            if !self.started {
                self.started = true;
                let (backlog, cursor, notify) = self.stream.open_subscription(
                    &self.run_id,
                    &self.tenant_id,
                    self.from_event_id.as_deref(),
                );
                self.pending = backlog.into();
                self.cursor = cursor;
                self.notify = Some(notify);
            }
            loop {
                if let Some(event) = self.pending.pop_front() {
                    return Ok(Some(event));
                }
                let notify = self.notify.clone().expect("opened");
                let woken = notify.notified();
                tokio::pin!(woken);
                // Registered before the tail is read: an emit in between
                // is not lost.
                woken.as_mut().enable();
                let (tail, cursor) = self.stream.tail(&self.run_id, &self.tenant_id, self.cursor);
                if tail.is_empty() {
                    woken.await;
                    continue;
                }
                self.cursor = cursor;
                self.pending = tail.into();
            }
        })
    }

    fn aclose<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, ()> {
        self.closed = true;
        self.pending.clear();
        ready(Ok(()))
    }
}

impl EventStream for InMemoryEventStream {
    fn emit<'a>(&'a self, _cx: &CallCx, event: Event) -> PortFuture<'a, ()> {
        self.emit_now(event);
        ready(Ok(()))
    }

    fn emit_snapshot<'a>(&'a self, _cx: &CallCx, event: SnapshotEvent) -> PortFuture<'a, ()> {
        self.emit_snapshot_now(event);
        ready(Ok(()))
    }

    fn subscribe(
        &self,
        _cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        from_event_id: Option<&str>,
    ) -> Result<Box<dyn PortStream<Event>>, PortError> {
        Ok(Box::new(Subscription {
            stream: self.clone(),
            run_id: run_id.to_owned(),
            tenant_id: tenant_id.to_owned(),
            from_event_id: from_event_id.map(str::to_owned),
            started: false,
            pending: Default::default(),
            cursor: 0,
            notify: None,
            closed: false,
        }))
    }

    fn trim<'a>(
        &'a self,
        _cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        max_len: i64,
    ) -> PortFuture<'a, ()> {
        self.trim_now(run_id, tenant_id, max_len);
        ready(Ok(()))
    }
}

// Hook manager --------------------------------------------------------------

#[derive(Default)]
struct Hooks {
    specs: IndexMap<String, HookSpec>,
    scripted: HashMap<HookEvent, std::collections::VecDeque<HookResult>>,
    invocations: Vec<(HookEvent, Map<String, Value>, String)>,
}

/// `InMemoryHookManager` (`:2039`).
#[derive(Clone)]
pub struct InMemoryHookManager {
    state: Arc<LevelLock<Hooks>>,
}

impl Default for InMemoryHookManager {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryHookManager {
    pub fn new() -> Self {
        Self {
            state: Arc::new(LevelLock::with_default(Level::Cell)),
        }
    }

    /// `queue_action(event, result)`.
    pub fn queue_action(&self, event: HookEvent, result: HookResult) {
        self.state
            .with(|state| state.scripted.entry(event).or_default().push_back(result));
    }

    /// `invocations`.
    pub fn invocations(&self) -> Vec<(HookEvent, Map<String, Value>, String)> {
        self.state.with(|state| state.invocations.clone())
    }

    /// `invoke`: record it, then the next scripted result or `ALLOW`.
    pub fn invoke_now(
        &self,
        event: HookEvent,
        payload: Map<String, Value>,
        tenant_id: &str,
    ) -> HookResult {
        self.state.with(|state| {
            state
                .invocations
                .push((event, payload, tenant_id.to_owned()));
            state
                .scripted
                .get_mut(&event)
                .and_then(std::collections::VecDeque::pop_front)
                .unwrap_or_default()
        })
    }

    pub fn register_now(&self, spec: HookSpec) {
        self.state.with(|state| {
            state.specs.insert(spec.id.clone(), spec);
        });
    }

    /// `unregister`: only the tenant's own hook goes.
    pub fn unregister_now(&self, hook_id: &str, tenant_id: &str) {
        self.state.with(|state| {
            if state
                .specs
                .get(hook_id)
                .is_some_and(|s| s.tenant_id == tenant_id)
            {
                state.specs.shift_remove(hook_id);
            }
        });
    }

    pub fn list_now(&self, tenant_id: &str, event: Option<HookEvent>) -> Vec<HookSpec> {
        self.state.with(|state| {
            state
                .specs
                .values()
                .filter(|s| s.tenant_id == tenant_id && event.is_none_or(|e| s.event == e))
                .cloned()
                .collect()
        })
    }
}

impl HookManager for InMemoryHookManager {
    fn invoke<'a>(
        &'a self,
        _cx: &CallCx,
        event: HookEvent,
        payload: Map<String, Value>,
        tenant_id: &str,
    ) -> PortFuture<'a, HookResult> {
        ready(Ok(self.invoke_now(event, payload, tenant_id)))
    }

    fn register<'a>(&'a self, _cx: &CallCx, spec: HookSpec) -> PortFuture<'a, ()> {
        self.register_now(spec);
        ready(Ok(()))
    }

    fn unregister<'a>(
        &'a self,
        _cx: &CallCx,
        hook_id: &str,
        tenant_id: &str,
    ) -> PortFuture<'a, ()> {
        self.unregister_now(hook_id, tenant_id);
        ready(Ok(()))
    }

    fn list<'a>(
        &'a self,
        _cx: &CallCx,
        tenant_id: &str,
        event: Option<HookEvent>,
    ) -> PortFuture<'a, Vec<HookSpec>> {
        ready(Ok(self.list_now(tenant_id, event)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blobs_are_keyed_by_their_digest() {
        let store = InMemoryBlobStore::new();
        let md = store.put_now("t", b"hello".to_vec(), "text/plain", None);
        assert_eq!(md.size_bytes, 5);
        assert_eq!(
            md.reference,
            "t/2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(
            store.get_now("t", &md.reference).unwrap().as_slice(),
            b"hello"
        );
        assert!(store.get_now("u", &md.reference).is_err());
        assert_eq!(store.list_prefix_now("t", "t/", 1000).len(), 1);
        assert!(store.delete_now("t", &md.reference));
        assert!(!store.delete_now("t", &md.reference));
        assert_eq!(
            InMemoryBlobStore::chunks(&vec![0u8; BLOB_STREAM_CHUNK + 1]).len(),
            2
        );
    }

    #[test]
    fn python_slices() {
        assert_eq!(py_head(&[1, 2, 3], 2), [1, 2]);
        assert_eq!(py_head(&[1, 2, 3], -1), [1, 2]);
        assert_eq!(py_head(&[1, 2, 3], 10), [1, 2, 3]);
    }
}
