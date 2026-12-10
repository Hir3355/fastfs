//! Optional MCP stdio transport. One reader remains responsive to ping and
//! cancellation while a persistent worker executes native read operations.
mod tools;

use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, Read, Write},
    sync::{Arc, Mutex, atomic::Ordering, mpsc},
};

const VERSION: &str = "2025-11-25";
const MAX_FRAME: usize = 1024 * 1024;
const MAX_IN_FLIGHT: usize = 16;
type Pending = Mutex<HashMap<String, Arc<Signals>>>;

#[derive(Default)]
struct Signals {
    cancelled: std::sync::atomic::AtomicBool,
    stop_native: Arc<std::sync::atomic::AtomicBool>,
}
impl Signals {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.stop_native.store(true, Ordering::Relaxed);
    }
}
struct Job {
    id: Value,
    key: String,
    signals: Arc<Signals>,
    call: tools::Call,
}

fn send(msg: Value) -> io::Result<()> {
    // Serialize outside the lock; never interleave two JSON lines.
    let mut bytes = serde_json::to_vec(&msg)?;
    bytes.push(b'\n');
    let mut out = io::stdout().lock();
    out.write_all(&bytes)?;
    out.flush()
}
fn reply(id: &Value, result: Value) -> io::Result<()> {
    send(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
fn error(id: &Value, code: i32, message: &str) -> io::Result<()> {
    send(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
}
fn worker(rx: mpsc::Receiver<Job>, pending: &Pending) -> io::Result<()> {
    for Job {
        id,
        key,
        signals,
        call,
    } in rx
    {
        let result = if signals.cancelled.load(Ordering::Relaxed) {
            None
        } else {
            Some(
                std::panic::catch_unwind(|| call.run(signals.stop_native.clone()))
                    .unwrap_or_else(|_| tools::error("FastFs operation failed internally")),
            )
        };
        pending.lock().unwrap().remove(&key);
        // Native parallel searches may set their own stop flag on output
        // truncation. Only a client cancellation suppresses an RPC reply.
        if !signals.cancelled.load(Ordering::Relaxed)
            && let Some(v) = result
        {
            reply(&id, v)?;
        }
    }
    Ok(())
}

enum Phase {
    New,
    Initializing,
    Ready,
}
struct Session<'a> {
    phase: Phase,
    queue: mpsc::SyncSender<Job>,
    pending: &'a Pending,
}
fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

impl Session<'_> {
    fn message(&mut self, msg: Value) -> io::Result<()> {
        if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
            return error(&Value::Null, -32600, "Expected a JSON-RPC 2.0 request");
        }
        let method = msg["method"].as_str().unwrap();
        let params = &msg["params"];
        let Some(id) = msg.get("id") else {
            match method {
                "notifications/initialized" if matches!(self.phase, Phase::Initializing) => {
                    self.phase = Phase::Ready
                }
                "notifications/cancelled" if valid_id(&params["requestId"]) => {
                    if let Some(flag) = self
                        .pending
                        .lock()
                        .unwrap()
                        .get(&params["requestId"].to_string())
                    {
                        flag.cancel();
                    }
                }
                _ => {}
            }
            return Ok(());
        };
        if !valid_id(id) {
            return error(
                &Value::Null,
                -32600,
                "Expected an integer or string request id",
            );
        }
        if method == "ping" {
            return reply(id, json!({}));
        }
        if method == "initialize" && matches!(self.phase, Phase::New) {
            let Some(v) = params["protocolVersion"].as_str() else {
                return error(id, -32602, "Expected initialize.protocolVersion");
            };
            if !params["capabilities"].is_object()
                || !params["clientInfo"]["name"].is_string()
                || !params["clientInfo"]["version"].is_string()
            {
                return error(id, -32602, "Expected clientInfo and capabilities");
            }
            let version = match v {
                "2024-11-05" | "2025-03-26" | "2025-06-18" => v,
                _ => VERSION,
            };
            self.phase = Phase::Initializing;
            return reply(
                id,
                json!({"protocolVersion":version,"capabilities":{"tools":{}},
                "serverInfo":{"name":"fastfs","version":env!("CARGO_PKG_VERSION")}}),
            );
        }
        if !matches!(self.phase, Phase::Ready) {
            return error(id, -32600, "Initialize the session first");
        }
        match method {
            "tools/list" => reply(id, tools::list()),
            "tools/call" => {
                let Some(name) = params["name"].as_str().filter(|n| tools::known(n)) else {
                    return error(id, -32602, "Missing or unknown tool name");
                };
                let empty = Map::new();
                let args = match params.get("arguments") {
                    Some(Value::Object(args)) => args,
                    None => &empty,
                    _ => return error(id, -32602, "arguments must be an object"),
                };
                let call = match tools::prepare(name, args) {
                    Ok(call) => call,
                    Err(msg) => return reply(id, tools::error(msg)),
                };
                let key = id.to_string();
                let signals = Arc::new(Signals::default());
                {
                    let mut pending = self.pending.lock().unwrap();
                    if pending.contains_key(&key) {
                        drop(pending);
                        return error(id, -32600, "Duplicate active request id");
                    }
                    if pending.len() >= MAX_IN_FLIGHT {
                        drop(pending);
                        return error(id, -32000, "Too many pending calls; retry later");
                    }
                    pending.insert(key.clone(), signals.clone());
                }
                // Only this reader enqueues jobs. The pending-count limit above
                // includes the running job and guarantees room in this channel.
                self.queue
                    .send(Job {
                        id: id.clone(),
                        key,
                        signals,
                        call,
                    })
                    .map_err(|_| io::Error::other("MCP worker stopped"))
            }
            _ => error(id, -32601, "Method not found"),
        }
    }

    fn read(&mut self, mut input: impl BufRead) -> io::Result<()> {
        let mut line = Vec::new();
        loop {
            line.clear();
            // Close a malformed/oversized transport rather than buffering an
            // unbounded line or interpreting its tail as another request.
            if std::io::Read::by_ref(&mut input)
                .take((MAX_FRAME + 1) as u64)
                .read_until(b'\n', &mut line)?
                == 0
            {
                return Ok(());
            }
            if line.len() > MAX_FRAME {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "MCP request exceeds 1 MiB",
                ));
            }
            match serde_json::from_slice(&line) {
                Ok(msg) => self.message(msg)?,
                Err(_) => error(&Value::Null, -32700, "Parse error")?,
            }
        }
    }
}

pub(crate) fn serve() -> io::Result<()> {
    let pending = Pending::default();
    let (queue, rx) = mpsc::sync_channel(MAX_IN_FLIGHT);
    std::thread::scope(|scope| {
        let handler = scope.spawn(|| worker(rx, &pending));
        let mut session = Session {
            phase: Phase::New,
            queue,
            pending: &pending,
        };
        let read = session.read(io::stdin().lock());
        for flag in pending.lock().unwrap().values() {
            flag.cancel();
        }
        drop(session);
        let wrote = handler
            .join()
            .map_err(|_| io::Error::other("MCP worker panicked"))?;
        read.and(wrote)
    })
}
