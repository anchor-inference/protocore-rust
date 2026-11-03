// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A fake chat-completions server on a local socket: one scripted reply per
//! request, the requests it saw, and a count of the connections it still has
//! open, so a test can tell that a dropped client closed its connection.
//!
//! HTTP/1.1, `Connection: close`, one request per connection. Nothing leaves
//! the machine.

#![allow(dead_code)]

pub mod cx;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use protocore::exec::lock::{Level, LevelLock};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// One piece of an event-stream body.
#[derive(Clone, Debug)]
pub enum Part {
    /// Bytes sent as one HTTP chunk.
    Chunk(String),
    /// A pause before the next piece.
    Pause(Duration),
}

/// How an event-stream body ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The terminating chunk, then close.
    Clean,
    /// Close with no terminating chunk: the connection broke mid-body.
    Abort,
    /// Say nothing more and keep the connection open.
    Hang,
}

/// What the server does with one request.
#[derive(Clone, Debug)]
pub enum Reply {
    /// A whole response with a `Content-Length` body.
    Json {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
    /// `200`, `text/event-stream`, chunked.
    Sse { parts: Vec<Part>, end: End },
    /// Read the request and never answer.
    Silent,
    /// Close the connection without a byte.
    Reset,
}

impl Reply {
    pub fn json(status: u16, body: &str) -> Self {
        Reply::Json {
            status,
            headers: Vec::new(),
            body: body.to_owned(),
        }
    }

    pub fn json_with(status: u16, headers: &[(&str, &str)], body: &str) -> Self {
        Reply::Json {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            body: body.to_owned(),
        }
    }

    /// An event stream of whole `data:` events, sent as they are, ended
    /// cleanly.
    pub fn sse(events: &[&str]) -> Self {
        Reply::Sse {
            parts: events
                .iter()
                .map(|event| Part::Chunk(format!("data: {event}\n\n")))
                .collect(),
            end: End::Clean,
        }
    }

    pub fn sse_ending(events: &[&str], end: End) -> Self {
        let Reply::Sse { parts, .. } = Reply::sse(events) else {
            unreachable!()
        };
        Reply::Sse { parts, end }
    }
}

/// A request as the server saw it.
#[derive(Clone, Debug)]
pub struct Seen {
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl Seen {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

struct Shared {
    script: LevelLock<Vec<Reply>>,
    seen: LevelLock<Vec<Seen>>,
    accepted: AtomicUsize,
    open: AtomicUsize,
    closed: Notify,
}

/// The fake server; dropped, it stops accepting.
pub struct FakeServer {
    pub addr: std::net::SocketAddr,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeServer {
    /// A server that answers request `n` with `script[n]`, the last reply
    /// again after the script runs out.
    pub async fn start(script: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let shared = Arc::new(Shared {
            script: LevelLock::new(Level::Cell, script),
            seen: LevelLock::new(Level::Cell, Vec::new()),
            accepted: AtomicUsize::new(0),
            open: AtomicUsize::new(0),
            closed: Notify::new(),
        });
        let accept = shared.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let nth = accept.accepted.fetch_add(1, Ordering::SeqCst);
                accept.open.fetch_add(1, Ordering::SeqCst);
                let shared = accept.clone();
                tokio::spawn(async move {
                    serve(socket, nth, &shared).await;
                    shared.open.fetch_sub(1, Ordering::SeqCst);
                    shared.closed.notify_waiters();
                });
            }
        });
        Self { addr, shared, task }
    }

    /// `http://127.0.0.1:port/v1`.
    pub fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    pub fn requests(&self) -> Vec<Seen> {
        self.shared.seen.with(|seen| seen.clone())
    }

    pub fn accepted(&self) -> usize {
        self.shared.accepted.load(Ordering::SeqCst)
    }

    pub fn open(&self) -> usize {
        self.shared.open.load(Ordering::SeqCst)
    }

    /// Wait until the server has no connection open; `false` on timeout.
    pub async fn wait_all_closed(&self, within: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let notified = self.shared.closed.notified();
            if self.open() == 0 {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.open() == 0;
            }
        }
    }
}

async fn read_request(socket: &mut TcpStream) -> Option<Seen> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let path = request_line.split(' ').nth(1)?.to_owned();
    let headers: BTreeMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_owned()))
        .collect();
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = buffer[head_end + 4..].to_vec();
    while body.len() < length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Some(Seen {
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

async fn serve(mut socket: TcpStream, nth: usize, shared: &Shared) {
    let Some(seen) = read_request(&mut socket).await else {
        return;
    };
    shared.seen.with(|all| all.push(seen));
    let reply = shared.script.with(|script| {
        script
            .get(nth)
            .or_else(|| script.last())
            .cloned()
            .unwrap_or(Reply::Reset)
    });
    let (mut reader, mut writer) = socket.into_split();
    // The client closing its end is read as EOF; the sender stops there.
    let gone = Arc::new(Notify::new());
    let watcher = gone.clone();
    let watch = tokio::spawn(async move {
        let mut sink = [0u8; 256];
        while matches!(reader.read(&mut sink).await, Ok(n) if n > 0) {}
        watcher.notify_one();
    });
    match reply {
        Reply::Reset => {}
        Reply::Silent => {
            gone.notified().await;
        }
        Reply::Json {
            status,
            headers,
            body,
        } => {
            let mut head = format!(
                "HTTP/1.1 {status} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
                reason(status),
                body.len()
            );
            for (name, value) in headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            let _ = writer.write_all(head.as_bytes()).await;
            let _ = writer.write_all(body.as_bytes()).await;
            let _ = writer.flush().await;
        }
        Reply::Sse { parts, end } => {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
            if writer.write_all(head.as_bytes()).await.is_err() {
                watch.abort();
                return;
            }
            for part in parts {
                match part {
                    Part::Pause(pause) => {
                        tokio::select! {
                            () = tokio::time::sleep(pause) => {}
                            () = gone.notified() => {
                                watch.abort();
                                return;
                            }
                        }
                    }
                    Part::Chunk(text) => {
                        let framed = format!("{:x}\r\n{text}\r\n", text.len());
                        if writer.write_all(framed.as_bytes()).await.is_err() {
                            watch.abort();
                            return;
                        }
                        let _ = writer.flush().await;
                    }
                }
            }
            match end {
                End::Clean => {
                    let _ = writer.write_all(b"0\r\n\r\n").await;
                    let _ = writer.flush().await;
                }
                End::Abort => {}
                End::Hang => {
                    gone.notified().await;
                }
            }
        }
    }
    watch.abort();
}
