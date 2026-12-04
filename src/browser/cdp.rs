//! Chrome's DevTools protocol over the pipe RAST holds (`--remote-debugging-pipe`,
//! NUL-separated JSON messages), from RAST AI's browser.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        unix::{OwnedReadHalf, OwnedWriteHalf},
        UnixStream,
    },
    sync::{mpsc, oneshot},
};

/// How long one command may take by default.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The browser stopped.
pub const GONE: &str = "the browser stopped";

type Reply = oneshot::Sender<Result<Value, String>>;

pub struct Cdp {
    writer: tokio::sync::Mutex<OwnedWriteHalf>,
    pending: Mutex<HashMap<u64, Reply>>,
    next: AtomicU64,
    closed: AtomicBool,
    events: Mutex<Option<mpsc::UnboundedSender<Value>>>,
}

impl Cdp {
    /// Talk to Chrome over `stream`; its events go to the receiver (until
    /// Chrome stops).
    pub fn start(
        stream: UnixStream,
        max_message: usize,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<Value>) {
        let (read, write) = stream.into_split();
        let (tx, rx) = mpsc::unbounded_channel();
        let cdp = Arc::new(Self {
            writer: tokio::sync::Mutex::new(write),
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            events: Mutex::new(Some(tx)),
        });
        tokio::spawn(read_messages(read, Arc::downgrade(&cdp), max_message));
        (cdp, rx)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Reply>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One command (of a tab's `session`, or of the browser).
    pub async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.call_for(session, method, params, CALL_TIMEOUT).await
    }

    /// One command, waiting for its answer at most `limit`.
    pub async fn call_for(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value, String> {
        if self.is_closed() {
            return Err(GONE.into());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending().insert(id, tx);
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let mut bytes = serde_json::to_vec(&message).map_err(|e| e.to_string())?;
        bytes.push(0);
        let sent = self.writer.lock().await.write_all(&bytes).await;
        if sent.is_err() {
            self.pending().remove(&id);
            return Err(GONE.into());
        }
        match tokio::time::timeout(limit, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(GONE.into()),
            Err(_) => {
                self.pending().remove(&id);
                Err(format!("the browser did not answer in time ({method})"))
            }
        }
    }

    /// Send a command without waiting for its answer, in order with the
    /// other commands sent from the same task (input, acks).
    pub async fn post(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<(), String> {
        if self.is_closed() {
            return Err(GONE.into());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let mut bytes = serde_json::to_vec(&message).map_err(|e| e.to_string())?;
        bytes.push(0);
        self.writer
            .lock()
            .await
            .write_all(&bytes)
            .await
            .map_err(|_| GONE.to_string())
    }

    fn handle(&self, message: Value) {
        if let Some(id) = message.get("id").and_then(Value::as_u64) {
            if let Some(reply) = self.pending().remove(&id) {
                let result = match message.get("error") {
                    Some(error) => Err(error["message"]
                        .as_str()
                        .unwrap_or("the browser refused")
                        .to_string()),
                    None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = reply.send(result);
            }
            return;
        }
        if let Some(events) = self
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = events.send(message);
        }
    }

    fn fail_all(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.events.lock().unwrap_or_else(|e| e.into_inner()).take();
        for (_, reply) in self.pending().drain() {
            let _ = reply.send(Err(GONE.into()));
        }
    }

    /// End the connection (Chrome stops when its pipe closes).
    pub async fn close(&self) {
        let _ = self.writer.lock().await.shutdown().await;
        self.fail_all();
    }
}

/// Read NUL-separated messages until Chrome closes its end.
async fn read_messages(mut read: OwnedReadHalf, cdp: Weak<Cdp>, max_message: usize) {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 256 * 1024];
    let mut scanned = 0;
    loop {
        let n = match read.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buffer.extend_from_slice(&chunk[..n]);
        while let Some(at) = buffer[scanned..].iter().position(|&b| b == 0) {
            let end = scanned + at;
            let Some(cdp) = cdp.upgrade() else {
                return;
            };
            if let Ok(message) = serde_json::from_slice::<Value>(&buffer[..end]) {
                cdp.handle(message);
            }
            buffer.drain(..=end);
            scanned = 0;
        }
        scanned = buffer.len();
        if buffer.len() > max_message {
            break;
        }
    }
    if let Some(cdp) = cdp.upgrade() {
        cdp.fail_all();
    }
}
