//! The bridge itself: stdin/stdout of the IDE on one side, the shared server's
//! TCP socket on the other, with `didOpen` injected for library classes on the
//! way through.
//!
//! Both directions share one write lock on the socket because the downstream
//! thread also injects: a `definition` response can point *into* a jar, and the
//! client will only be able to resolve it after that document is registered.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::frame;
use crate::inject;

pub struct Proxy {
    socket: Arc<Mutex<TcpStream>>,
    /// Virtual documents already registered, so no URI is opened twice.
    seen: Arc<Mutex<HashSet<String>>>,
    /// Decompiled text per URI, once the client has fetched it.
    content: Arc<Mutex<HashMap<String, String>>>,
    /// `workspace/textDocumentContent` request id → URI it asked about.
    pending: Arc<Mutex<HashMap<String, String>>>,
    debug: bool,
}

fn log(on: bool, message: &str) {
    if on {
        eprintln!("[ij-lsp] {message}");
    }
}

fn short(uri: &str) -> &str {
    uri.rsplit_once("!/").map(|(_, tail)| tail).unwrap_or(uri)
}

impl Proxy {
    pub fn new(socket: TcpStream, debug: bool) -> Self {
        Self {
            socket: Arc::new(Mutex::new(socket)),
            seen: Arc::new(Mutex::new(HashSet::new())),
            content: Arc::new(Mutex::new(HashMap::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            debug,
        }
    }

    fn send(&self, bytes: &[u8]) {
        let mut socket = match self.socket.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Err(e) = socket.write_all(bytes) {
            log(self.debug, &format!("写后端失败：{e}"));
        }
    }

    /// The `didOpen` this URI still needs, if any.
    fn ensure_open(&self, uri: &str) -> Option<Vec<u8>> {
        let text = {
            let mut seen = match self.seen.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if !seen.insert(uri.to_owned()) {
                return None;
            }
            let content = match self.content.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            content.get(uri).cloned().unwrap_or_default()
        };
        log(
            self.debug,
            &format!(
                "登记 {}（{}）",
                short(uri),
                if text.is_empty() { "空内容" } else { "带反编译内容" }
            ),
        );
        Some(frame::encode(&inject::did_open(uri, &text).to_string().into_bytes()))
    }

    fn method(message: &Value) -> Option<&str> {
        message.get("method").and_then(Value::as_str)
    }

    fn id_key(message: &Value) -> Option<String> {
        message.get("id").map(|id| id.to_string())
    }

    /// Client → server. Returns false when the frame must not be forwarded
    /// (the client re-opening a document we already registered).
    fn inspect_upstream(&self, message: &Value) -> bool {
        let method = Self::method(message);
        let content_request = inject::is_content_request(method, message.get("id"));

        if content_request {
            if let Some(uri) = message.get("params").and_then(|p| p.get("uri")).and_then(Value::as_str) {
                if let Some(id) = Self::id_key(message) {
                    if let Ok(mut pending) = self.pending.lock() {
                        pending.insert(id, uri.to_owned());
                    }
                }
            }
        }

        if method == Some("textDocument/didOpen") {
            if let Some(uri) = message.get("params").and_then(inject::notification_uri) {
                if inject::is_virtual(uri) {
                    let already = {
                        let mut seen = match self.seen.lock() {
                            Ok(guard) => guard,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        let already = !seen.insert(uri.to_owned());
                        if !already {
                            if let Some(text) = message
                                .get("params")
                                .and_then(|p| p.get("textDocument"))
                                .and_then(|t| t.get("text"))
                                .and_then(Value::as_str)
                            {
                                if let Ok(mut content) = self.content.lock() {
                                    content.insert(uri.to_owned(), text.to_owned());
                                }
                            }
                        }
                        already
                    };
                    if already {
                        log(self.debug, &format!("丢弃重复 didOpen {}", short(uri)));
                        return false;
                    }
                }
            }
        }

        // Registering a document before asking for its text would make the
        // server hand back an empty shell instead of a decompiled class.
        if !content_request {
            for uri in inject::virtual_uris(message) {
                if let Some(open) = self.ensure_open(&uri) {
                    self.send(&open);
                }
            }
        }
        true
    }

    /// Server → client. Caches library text and registers what the server
    /// points at.
    fn inspect_downstream(&self, message: &Value) {
        if let Some(id) = Self::id_key(message) {
            let uri = match self.pending.lock() {
                Ok(mut pending) => pending.remove(&id),
                Err(poisoned) => poisoned.into_inner().remove(&id),
            };
            if let Some(uri) = uri {
                let text = message
                    .get("result")
                    .and_then(|r| r.get("text"))
                    .and_then(Value::as_str);
                if let Some(text) = text {
                    let len = text.len();
                    if let Ok(mut content) = self.content.lock() {
                        content.insert(uri.clone(), text.to_owned());
                    }
                    log(self.debug, &format!("缓存 {} 的反编译文本 {len} 字节", short(&uri)));
                }
            }
        }

        for uri in inject::virtual_uris(message) {
            if let Some(open) = self.ensure_open(&uri) {
                self.send(&open);
            }
        }
    }

    fn upstream_loop(&self) -> io::Result<()> {
        let stdin = io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        while let Some(incoming) = frame::read(&mut reader)? {
            let parsed: Option<Value> = serde_json::from_slice(incoming.body()).ok();
            let forward = match &parsed {
                Some(message) => self.inspect_upstream(message),
                None => true,
            };
            if forward {
                self.send(&incoming.raw);
            }
        }
        Ok(())
    }

    fn downstream_loop(&self) -> io::Result<()> {
        let socket = match self.socket.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut reader = BufReader::new(socket.try_clone()?);
        drop(socket);

        let stdout = io::stdout();
        let mut writer = stdout.lock();
        while let Some(incoming) = frame::read(&mut reader)? {
            if let Some(message) = serde_json::from_slice::<Value>(incoming.body()).ok() {
                self.inspect_downstream(&message);
            }
            writer.write_all(&incoming.raw)?;
            writer.flush()?;
        }
        Ok(())
    }

    /// Runs until the client goes away.
    pub fn run(self) -> io::Result<()> {
        let (done, finished) = mpsc::channel();
        let downstream = {
            let me = Arc::new(self);
            let other = Arc::clone(&me);
            let handle = thread::spawn(move || {
                let result = other.downstream_loop();
                let _ = done.send(());
                result
            });
            (me, handle)
        };
        let (me, handle) = downstream;

        let upshot = me.upstream_loop();
        // The client is gone: stop writing, but let responses already on the
        // wire reach it before the pipe closes.
        if let Ok(socket) = me.socket.lock() {
            let _ = socket.shutdown(Shutdown::Write);
        }
        if finished.recv_timeout(Duration::from_secs(3)).is_ok() {
            let _ = handle.join();
        }
        upshot
    }
}
