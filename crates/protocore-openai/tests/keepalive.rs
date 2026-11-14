// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A streamed answer gives its connection back to the pool when the server
//! ends the body after `[DONE]` in a write of its own, as model servers do.
//!
//! The server here keeps its connections alive and sends the end of an event
//! stream a moment after `[DONE]`. The client's resolver lets the first
//! connection through and holds every other one until the server has seen a
//! connection closed by the client: a request that finds no connection idle
//! then waits for the one the pool gets back, so the count of connections
//! does not depend on which of the pool's return and a fresh connect comes
//! first.

pub mod support;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use protocore::contracts::llm::{LLMRequest, ProviderDeltaKind};
use protocore::contracts::types::{Message, MessageRole};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::llm::{LlmProvider, StreamItem};
use protocore_openai::provider::ProviderOptions;
use protocore_openai::{EndpointSpec, OpenAiCompatProvider};
use serde_json::json;
use support::cx::cx_with;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// How long the server waits after `[DONE]` before it ends the body: long
/// enough that a client which gave the connection up at `[DONE]` has closed
/// it by then.
const END_AFTER_DONE: Duration = Duration::from_millis(200);

/// What the server answers a request with.
#[derive(Clone, Copy)]
enum Answer {
    /// A whole answer with a `content-length` body, in one write.
    Whole,
    /// An event stream; its end comes [`END_AFTER_DONE`] after `[DONE]`.
    Stream,
}

#[derive(Default)]
struct Seen {
    /// The connection (in the order accepted) each request came on.
    connection_of: Vec<usize>,
}

struct State {
    script: Vec<Answer>,
    seen: LevelLock<Seen>,
    accepted: AtomicUsize,
    closed_by_client: AtomicBool,
    client_closed: Notify,
}

struct KeepAliveServer {
    addr: SocketAddr,
    state: Arc<State>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for KeepAliveServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl KeepAliveServer {
    async fn start(script: Vec<Answer>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let state = Arc::new(State {
            script,
            seen: LevelLock::new(Level::Cell, Seen::default()),
            accepted: AtomicUsize::new(0),
            closed_by_client: AtomicBool::new(false),
            client_closed: Notify::new(),
        });
        let accepting = Arc::clone(&state);
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let nth = accepting.accepted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve(socket, nth, Arc::clone(&accepting)));
            }
        });
        Self { addr, state, task }
    }

    fn accepted(&self) -> usize {
        self.state.accepted.load(Ordering::SeqCst)
    }

    fn connection_of(&self) -> Vec<usize> {
        self.state.seen.with(|seen| seen.connection_of.clone())
    }
}

/// The client closed a connection: every connect held back may go on.
fn closed_by_client(state: &State) {
    state.closed_by_client.store(true, Ordering::SeqCst);
    state.client_closed.notify_waiters();
}

/// Serve requests on one connection until the client closes it.
async fn serve(mut socket: TcpStream, connection: usize, state: Arc<State>) {
    let mut buffer = Vec::new();
    loop {
        if read_request(&mut socket, &mut buffer).await.is_none() {
            closed_by_client(&state);
            return;
        }
        let nth = state.seen.with(|seen| {
            seen.connection_of.push(connection);
            seen.connection_of.len() - 1
        });
        let answer = state
            .script
            .get(nth)
            .or(state.script.last())
            .copied()
            .unwrap_or(Answer::Whole);
        let kept = match answer {
            Answer::Whole => {
                let body = json!({
                    "choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 3, "completion_tokens": 1},
                })
                .to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: keep-alive\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.is_ok()
            }
            Answer::Stream => stream(&mut socket, &mut buffer).await,
        };
        if !kept {
            closed_by_client(&state);
            return;
        }
    }
}

/// An event stream ended cleanly, its terminating chunk a moment after
/// `[DONE]`; `false` when the client closed the connection before.
async fn stream(socket: &mut TcpStream, buffer: &mut Vec<u8>) -> bool {
    let mut body = String::from(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: keep-alive\r\n\r\n",
    );
    for event in [
        json!({"choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": "stop"}]})
            .to_string(),
        json!({"choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 1}}).to_string(),
        "[DONE]".to_owned(),
    ] {
        let data = format!("data: {event}\n\n");
        body.push_str(&format!("{:x}\r\n{data}\r\n", data.len()));
    }
    if socket.write_all(body.as_bytes()).await.is_err() {
        return false;
    }
    let mut chunk = [0u8; 1024];
    match tokio::time::timeout(END_AFTER_DONE, socket.read(&mut chunk)).await {
        Ok(Ok(0) | Err(_)) => return false,
        Ok(Ok(read)) => buffer.extend_from_slice(&chunk[..read]),
        Err(_elapsed) => {}
    }
    socket.write_all(b"0\r\n\r\n").await.is_ok()
}

/// The next request of the connection, its bytes taken from `buffer`;
/// `None` when the client closed the connection.
async fn read_request(socket: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<()> {
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(head_end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..head_end]).to_lowercase();
            let length: usize = head
                .split("\r\n")
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            if buffer.len() >= head_end + 4 + length {
                buffer.drain(..head_end + 4 + length);
                return Some(());
            }
        }
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// Resolves the server's name to its address; the first connection at once,
/// every later one once the server has seen the client close a connection.
struct HeldResolver {
    addr: SocketAddr,
    state: Arc<State>,
    resolved: AtomicUsize,
}

impl reqwest::dns::Resolve for HeldResolver {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let first = self.resolved.fetch_add(1, Ordering::SeqCst) == 0;
        let state = Arc::clone(&self.state);
        let addr = self.addr;
        Box::pin(async move {
            while !first && !state.closed_by_client.load(Ordering::SeqCst) {
                let closed = state.client_closed.notified();
                if state.closed_by_client.load(Ordering::SeqCst) {
                    break;
                }
                closed.await;
            }
            Ok(Box::new(std::iter::once(addr)) as reqwest::dns::Addrs)
        })
    }
}

fn provider(server: &KeepAliveServer) -> OpenAiCompatProvider {
    let mut spec = EndpointSpec::new(
        "fake",
        format!("http://keepalive.test:{}/v1", server.addr.port()),
    );
    spec.api_key = protocore_openai::spec::ApiKey::new("sk-test");
    let client = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .read_timeout(Duration::from_secs(5))
        .dns_resolver(Arc::new(HeldResolver {
            addr: server.addr,
            state: Arc::clone(&server.state),
            resolved: AtomicUsize::new(0),
        }))
        .build()
        .expect("client");
    OpenAiCompatProvider::with_client(spec, client, ProviderOptions::default()).expect("provider")
}

fn request() -> LLMRequest {
    LLMRequest::new(
        "m-1",
        vec![Message::text_message(MessageRole::User, "hello")],
    )
}

async fn streamed(provider: &OpenAiCompatProvider) -> Vec<ProviderDeltaKind> {
    let (cx, _guard) = cx_with(Arc::new(provider.clone()), support::cx::memory_blobs());
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    let mut kinds = Vec::new();
    while let Some(item) = stream.next(&cx).await.expect("an item") {
        match item {
            StreamItem::Delta(delta) => kinds.push(delta.kind),
            StreamItem::Event(_) => unreachable!("a provider streams deltas"),
        }
    }
    kinds
}

#[tokio::test]
async fn a_stream_whose_body_ends_after_done_gives_its_connection_back() {
    let server = KeepAliveServer::start(vec![Answer::Stream, Answer::Stream, Answer::Whole]).await;
    let provider = provider(&server);
    for _ in 0..2 {
        assert_eq!(
            streamed(&provider).await,
            [
                ProviderDeltaKind::Text,
                ProviderDeltaKind::Usage,
                ProviderDeltaKind::Finish
            ]
        );
    }
    let answer = provider
        .complete_text_async(&request())
        .await
        .expect("answer");
    assert_eq!(answer.message.text(), "hi");
    assert_eq!(
        server.connection_of(),
        [0, 0, 0],
        "every request goes on the first connection"
    );
    assert_eq!(server.accepted(), 1);
    assert!(
        !server.state.closed_by_client.load(Ordering::SeqCst),
        "the client closed a connection the server kept alive"
    );
}
