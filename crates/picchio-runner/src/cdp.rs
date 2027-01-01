//! Chrome's DevTools protocol over a pipe. Unlike a port, no web page and no other program can reach it.

use picchio::{Failure, FailureKind};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::sync::{mpsc, oneshot};

/// Also a long PDF fits. A longer message ends the connection.
const MAX_MESSAGE: usize = 256 << 20;
const PATIENCE: Duration = Duration::from_secs(60);

pub type Result<T> = std::result::Result<T, Fail>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail {
    pub kind: FailureKind,
    pub message: String,
}
impl Fail {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Fail { kind, message: message.into() }
    }
    pub fn crashed(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Crashed, message)
    }
    pub fn at(self, step: Option<usize>) -> Failure {
        Failure { step, kind: self.kind, message: self.message }
    }
}

#[derive(Debug)]
pub struct Event {
    /// `None` for what concerns the whole browser, which every page hears.
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

type Answer = std::result::Result<Value, String>;
struct Listener {
    session: String,
    /// Also events of the browser, which belong to no session.
    browser: bool,
    to: mpsc::UnboundedSender<Arc<Event>>,
}

#[derive(Default)]
struct Inner {
    next: AtomicU64,
    closed: AtomicBool,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Answer>>>,
    listeners: Mutex<Vec<Listener>>,
}

#[derive(Clone)]
pub struct Cdp {
    out: mpsc::UnboundedSender<Vec<u8>>,
    inner: Arc<Inner>,
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Cdp {
    pub fn new(from: OwnedFd, to: OwnedFd) -> std::io::Result<Cdp> {
        let mut from = pipe::Receiver::from_owned_fd(from)?;
        let mut to = pipe::Sender::from_owned_fd(to)?;
        let (out, mut messages) = mpsc::unbounded_channel::<Vec<u8>>();
        let inner = Arc::new(Inner::default());
        tokio::spawn(async move {
            while let Some(m) = messages.recv().await {
                if to.write_all(&m).await.is_err() {
                    return;
                }
            }
        });
        let i = inner.clone();
        tokio::spawn(async move {
            let mut b = Vec::with_capacity(64 * 1024);
            let mut seen = 0;
            while matches!(from.read_buf(&mut b).await, Ok(n) if n > 0) {
                let mut start = 0;
                while let Some(n) = b[seen..].iter().position(|c| *c == 0) {
                    i.receive(&b[start..seen + n]);
                    seen += n + 1;
                    start = seen;
                }
                b.drain(..start);
                seen = b.len();
                if b.len() > MAX_MESSAGE {
                    break;
                }
            }
            i.close();
        });
        Ok(Cdp { out, inner })
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// Events of this session, and those of the whole browser if `browser` is set.
    pub fn listen(&self, session: &str, browser: bool) -> mpsc::UnboundedReceiver<Arc<Event>> {
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&self.inner.listeners).push(Listener { session: session.to_owned(), browser, to: tx });
        rx
    }

    /// Without waiting for the answer.
    pub fn tell(&self, session: Option<&str>, method: &str, params: Value) {
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        self.write(id, session, method, params);
    }

    fn write(&self, id: u64, session: Option<&str>, method: &str, params: Value) {
        let mut m = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            m["sessionId"] = s.into();
        }
        let mut bytes = m.to_string().into_bytes();
        bytes.push(0);
        let _ = self.out.send(bytes); // if Chrome is gone, whoever waits for the answer learns it
    }

    pub async fn ask(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.inner.waiting).insert(id, tx);
        let _forget = Forget(&self.inner, id);
        if self.is_closed() {
            return Err(Fail::crashed("Chrome has ended"));
        }
        self.write(id, session, method, params);
        match tokio::time::timeout(PATIENCE, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            // the message could contain what was typed, but Chrome only names the parameter
            Ok(Ok(Err(e))) => Err(Fail::crashed(format!("{method}: {e}"))),
            Ok(Err(_)) => Err(Fail::crashed("Chrome has ended")),
            Err(_) => Err(Fail::new(FailureKind::TimedOut, format!("Chrome does not answer to {method}"))),
        }
    }
}

/// Also when whoever asked has given up.
struct Forget<'a>(&'a Inner, u64);
impl Drop for Forget<'_> {
    fn drop(&mut self) {
        lock(&self.0.waiting).remove(&self.1);
    }
}

/// Pages can have half a character, such as `\ud83d` of an emoji, which isn't valid text. Replaces all characters that are written
/// in halves, also complete ones, so this is only for messages that can't be read otherwise.
fn without_halves(message: &[u8]) -> Vec<u8> {
    let mut out = message.to_vec();
    let mut i = 0;
    while i + 5 < out.len() {
        if out[i] != b'\\' {
            i += 1;
        } else if out[i + 1] == b'u' && out[i + 2].eq_ignore_ascii_case(&b'd') && matches!(out[i + 3].to_ascii_lowercase(), b'8'..=b'9' | b'a'..=b'f') {
            out[i + 2..i + 6].copy_from_slice(b"fffd");
            i += 6;
        } else {
            i += 2;
        }
    }
    out
}

impl Inner {
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        lock(&self.waiting).clear();
        lock(&self.listeners).clear();
    }

    fn receive(&self, message: &[u8]) {
        let parsed = serde_json::from_slice::<Value>(message).or_else(|_| serde_json::from_slice(&without_halves(message)));
        let Ok(mut m) = parsed else { return };
        if let Some(id) = m["id"].as_u64() {
            if let Some(w) = lock(&self.waiting).remove(&id) {
                let _ = w.send(match m["error"]["message"].as_str() {
                    Some(e) => Err(e.to_owned()),
                    None => Ok(m["result"].take()),
                });
            }
        } else if let Some(method) = m["method"].as_str() {
            let session = m["sessionId"].as_str().map(str::to_owned);
            let e = Arc::new(Event { session: session.clone(), method: method.to_owned(), params: m["params"].take() });
            lock(&self.listeners).retain(|l| match session.as_ref().map_or(l.browser, |s| *s == l.session) {
                true => l.to.send(e.clone()).is_ok(),
                false => !l.to.is_closed(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_characters() {
        let m = br#"{"a":"x\ud83dy","b":"\\ud83d \n"}"#;
        assert!(serde_json::from_slice::<Value>(m).is_err());
        assert_eq!(serde_json::from_slice::<Value>(&without_halves(m)).unwrap(), json!({ "a": "x\u{fffd}y", "b": "\\ud83d \n" }));
    }
}
