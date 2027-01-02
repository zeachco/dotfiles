// The contract test harness for the los daemon's request path -- the Rust port
// of the node harness this suite started as (the old tests/autorouter/*.mjs).
//
// The router under test is the REAL los binary, spawned as a child process on
// an ephemeral port (its daemon half: the request path on AUTOROUTER_PORT).
// Behind it sits a fake llama.cpp router ("fake upstream") that serves the
// handful of endpoints the request path consumes:
//
//   GET  /v1/models           the model cards (mutable per test via set_models)
//   GET  /health              always ok, so the router reports upstream_healthy
//   GET  /slots               the busy-slot array (default empty -> busy 0)
//   POST /models/load         recorded in state.loads, answered ok
//   POST /v1/chat/completions echoes the requested model back; state.sse makes
//                             it answer with an SSE stream instead
//
// The daemon's own state (socket, snapshot, measured cache, overrides) goes to
// a private temp dir, so nothing here touches the real box: no real :7070, no
// GPU, no herdr (HERDR_BIN_PATH points nowhere, so every herdr call fails
// silently and the session is untouched), no overrides file. Run:
//   cargo test --manifest-path llamacpp/los/Cargo.toml --test autorouter

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

// Model ids the tests give the fake upstream. MAIN is the only resident one in
// the default state, so the routing target never depends on free GTT memory.
pub const MAIN: &str = "TestMain-7B";
pub const FAST: &str = "TestFast-3B";
pub const DEFAULT_MODEL: &str = "TestDefault-1B";
pub const SMALL: &str = "TestSmall-1B";

/// A router-shaped model card: status.value + status.args + architecture.
pub fn card(id: &str, status: &str) -> Value {
    let args = if status == "loaded" || status == "sleeping" {
        json!(["--port", "9123", "--parallel", "4", "--ctx-size", "65536"])
    } else {
        json!([])
    };
    json!({
        "id": id,
        "status": { "value": status, "args": args, "preset": "test" },
        "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
        "context_length": 65536,
    })
}

// ---- the fake upstream -----------------------------------------------------------

/// The mutable test surface of the fake upstream.
#[derive(Default)]
pub struct FakeState {
    pub models: Vec<Value>,
    pub busy: Vec<Value>,
    pub loads: Vec<Value>,
    pub sse: bool,
    pub last_chat: Option<Value>,
    /// The request headers of the last chat (as received, names as sent), and
    /// how many chats arrived in total -- the session-affinity tests read both.
    pub last_chat_headers: Option<Vec<(String, String)>>,
    pub chat_count: usize,
    pub bad: Option<String>,
    /// When set, a /models/load makes the named model resident (the way a real
    /// box would), so a hub's load-and-retry sees the new state on its next
    /// /v1/peers poll. Off by default: existing tests are unaffected.
    pub load_residents: bool,
}

/// The fake llama.cpp router: one connection at a time per accept, every
/// request answered and the connection closed (the daemon's client sends
/// Connection: close and reads to the end, so nothing needs keep-alive).
pub struct Fake {
    pub port: u16,
    pub state: Arc<Mutex<FakeState>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Fake {
    pub fn start() -> Fake {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake upstream");
        let port = listener.local_addr().expect("fake upstream port").port();
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let (st, sp) = (state.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !sp.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let st = st.clone();
                        thread::spawn(move || handle_conn(&mut sock, &st));
                    }
                    // Nothing to do yet: poll instead of blocking, so stop() lands.
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }
        });
        Fake {
            port,
            state,
            stop,
            thread: Some(thread),
        }
    }

    pub fn set_models(&self, models: Vec<Value>) {
        self.state.lock().unwrap().models = models;
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// One connection: read the request, answer it, close.
fn handle_conn(sock: &mut TcpStream, state: &Arc<Mutex<FakeState>>) {
    let mut reader = BufReader::new(sock.try_clone().expect("clone sock"));
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    // The path without its query string: the daemon polls /slots?model=... and
    // the routes below match on the bare path.
    let path = parts
        .next()
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .to_string();
    let mut content_length = 0usize;
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let (k, v) = (k.trim().to_string(), v.trim().to_string());
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.parse().unwrap_or(0);
            }
            headers.push((k, v));
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut body);
    }
    let body_str = String::from_utf8_lossy(&body).into_owned();
    let parsed: Value = serde_json::from_str(&body_str).unwrap_or(Value::Null);

    {
        let mut st = state.lock().unwrap();
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1/models") => {
                let out = json!({ "object": "list", "data": st.models.clone() });
                return write_json(sock, 200, &out);
            }
            ("GET", "/v1/peers") => {
                // The los peer-exchange shape: this fake stands in for a
                // federated los box, so it serves its models as
                // {id, state, architecture, context_length} -- the fields the
                // hub's poller reads. state comes from the router card's status.
                let models: Vec<Value> = st
                    .models
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c["id"],
                            "state": c["status"]["value"],
                            "architecture": c["architecture"],
                            "context_length": c["context_length"],
                        })
                    })
                    .collect();
                let out = json!({ "name": "peer", "up": true, "models": models, "free_gtt": null });
                return write_json(sock, 200, &out);
            }
            ("GET", "/health") => return write_json(sock, 200, &json!({ "status": "ok" })),
            ("GET", "/slots") => {
                let out = st.busy.clone();
                return write_json(sock, 200, &Value::Array(out));
            }
            ("POST", "/models/load") => {
                let model = parsed
                    .get("model")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string();
                st.loads.push(parsed);
                if st.load_residents
                    && let Some(c) = st
                        .models
                        .iter_mut()
                        .find(|c| c["id"].as_str() == Some(model.as_str()))
                {
                    c["status"]["value"] = json!("loaded");
                    c["status"]["args"] =
                        json!(["--port", "9123", "--parallel", "4", "--ctx-size", "65536"]);
                }
                return write_json(sock, 200, &json!({ "status": "ok" }));
            }
            ("POST", "/v1/chat/completions") | ("POST", "/v1/completions") => {
                st.last_chat = Some(parsed.clone());
                st.last_chat_headers = Some(headers.clone());
                st.chat_count += 1;
                if let Some(mode) = st.bad.clone() {
                    return bad_answer(sock, &mode);
                }
                if st.sse {
                    return sse_answer(
                        sock,
                        parsed.get("model").and_then(|m| m.as_str()).unwrap_or(""),
                    );
                }
                let model = parsed
                    .get("model")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string();
                return write_json(
                    sock,
                    200,
                    &json!({
                        "id": "chatcmpl-test",
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{ "index": 0, "message": { "role": "assistant", "content": "hello" }, "finish_reason": "stop" }],
                    }),
                );
            }
            _ => {}
        }
    }
    write_json(
        sock,
        404,
        &json!({ "error": format!("fake upstream: no route {method} {path}") }),
    );
}

fn write_json(sock: &mut TcpStream, status: u16, body: &Value) {
    let body = body.to_string();
    let _ = write!(
        sock,
        "HTTP/1.1 {status} Answer\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.flush();
}

/// The SSE answer: two content chunks carrying the requested model, then [DONE].
/// Chunked on the wire: the request path decodes the upstream stream with its
/// chunk decoder, so a raw body would never reach the rewriter.
fn sse_answer(sock: &mut TcpStream, model: &str) {
    let chunk = |content: &str| {
        format!(
            "data: {{\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"model\":\"{model}\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{content}\"}}}}]}}\n\n"
        )
    };
    let _ = write!(
        sock,
        "HTTP/1.1 200 Answer\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n"
    );
    for part in [chunk("Hel"), chunk("lo"), "data: [DONE]\n\n".to_string()] {
        let _ = write!(sock, "{:X}\r\n{part}\r\n", part.len());
    }
    let _ = sock.write_all(b"0\r\n\r\n");
    let _ = sock.flush();
}

///
/// The pathological upstream answers the limit tests need: raw bytes on the
/// socket, because a well-behaved writer would validate them.
///   head   -- a status line plus a header line past the 16 KiB per-line cap
///   length -- a JSON answer declaring usize::MAX as its content-length (an
///            allocation of that size aborts the process on the reading side)
///   chunk  -- a chunked answer whose first size line never ends
/// The socket is always ended: a dripping variant would need the test to hold
/// it open, and the caps are pinned by the daemon's log line either way.
fn bad_answer(sock: &mut TcpStream, mode: &str) {
    if mode == "head" {
        let _ = write!(
            sock,
            "HTTP/1.1 200 OK\r\nx-big: {}\r\ncontent-length: 2\r\n\r\n{{}}",
            "x".repeat(32 * 1024)
        );
    } else if mode == "length" {
        let _ = write!(
            sock,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 18446744073709551615\r\n\r\n"
        );
    } else if mode == "chunk" {
        let _ = write!(
            sock,
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n"
        );
        let _ = sock.write_all(&"x".repeat(64 * 1024).into_bytes());
    }
    let _ = sock.flush();
}

// ---- the fake cloud (openrouter stand-in) ----------------------------------------------

/// The mutable test surface of the fake cloud endpoint: what it received and
/// how it answers.
#[derive(Default)]
pub struct CloudState {
    /// One entry per received request: the parsed body.
    pub requests: Vec<Value>,
    /// The Authorization header of each received request, in order.
    pub auths: Vec<String>,
    /// true: answer with an SSE stream instead of a JSON completion.
    pub sse: bool,
    /// true: answer 500 (the overflow must then fall back to the local path).
    pub fail: bool,
}

/// The fake openrouter: a second local HTTP server that records the request
/// the overflow sent (model, Authorization) and answers like a cloud
/// completion endpoint. curl talks to it, so the body may arrive with
/// Content-Length or chunked -- both are handled.
pub struct FakeCloud {
    pub port: u16,
    pub state: Arc<Mutex<CloudState>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl FakeCloud {
    pub fn start() -> FakeCloud {
        let state = Arc::new(Mutex::new(CloudState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake cloud");
        let port = listener.local_addr().expect("fake cloud port").port();
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let (st, sp) = (state.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !sp.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let st = st.clone();
                        thread::spawn(move || cloud_conn(&mut sock, &st));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }
        });
        FakeCloud {
            port,
            state,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for FakeCloud {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// One cloud connection: read the request (headers + body), record it, answer.
fn cloud_conn(sock: &mut TcpStream, state: &Arc<Mutex<CloudState>>) {
    let mut reader = BufReader::new(sock.try_clone().expect("clone sock"));
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut content_length = 0usize;
    let mut chunked = false;
    let mut auth = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let k = k.trim().to_lowercase();
            let v = v.trim();
            if k == "content-length" {
                content_length = v.parse().unwrap_or(0);
            } else if k == "transfer-encoding" && v.to_lowercase().contains("chunked") {
                chunked = true;
            } else if k == "authorization" {
                auth = v.to_string();
            }
        }
    }
    let body = if chunked {
        let mut out = Vec::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let size =
                usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            let mut data = vec![0u8; size];
            if reader.read_exact(&mut data).is_err() {
                break;
            }
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
            out.extend_from_slice(&data);
        }
        out
    } else {
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            let _ = reader.read_exact(&mut body);
        }
        body
    };
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let model = parsed
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let sse = parsed.get("stream").and_then(|s| s.as_bool()) == Some(true);
    {
        let mut st = state.lock().unwrap();
        st.requests.push(parsed);
        st.auths.push(auth);
    }
    let fail = state.lock().unwrap().fail;
    let sse_mode = state.lock().unwrap().sse || sse;
    if fail {
        return write_json(sock, 500, &json!({ "error": "fake cloud is down" }));
    }
    if sse_mode {
        return cloud_sse_answer(sock, &model);
    }
    write_json(
        sock,
        200,
        &json!({
            "id": "chatcmpl-cloud",
            "object": "chat.completion",
            "model": model,
            "choices": [{ "index": 0, "message": { "role": "assistant", "content": "cloud hello" }, "finish_reason": "stop" }],
            "usage": { "completion_tokens": 2, "prompt_tokens": 3 },
        }),
    );
}

/// The cloud's SSE answer: two content chunks carrying the requested model,
/// then [DONE] -- chunked on the wire, like the fake upstream's.
fn cloud_sse_answer(sock: &mut TcpStream, model: &str) {
    let chunk = |content: &str| {
        format!(
            "data: {{\"id\":\"chatcmpl-cloud\",\"object\":\"chat.completion.chunk\",\"model\":\"{model}\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{content}\"}}}}]}}\n\n"
        )
    };
    let _ = write!(
        sock,
        "HTTP/1.1 200 Answer\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n"
    );
    for part in [chunk("Clo"), chunk("ud"), "data: [DONE]\n\n".to_string()] {
        let _ = write!(sock, "{:X}\r\n{part}\r\n", part.len());
    }
    let _ = sock.write_all(b"0\r\n\r\n");
    let _ = sock.flush();
}

// ---- the router under test --------------------------------------------------------

/// An ephemeral port the OS just handed out: bind, read the port, drop.
fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind probe port");
    let p = l.local_addr().expect("probe port").port();
    drop(l);
    p
}

/// The spawned los daemon: its request path on an ephemeral port, everything it
/// writes in a private temp dir. Kill on drop.
pub struct Router {
    pub port: u16,
    child: Child,
    tmp: PathBuf,
    output: Arc<Mutex<String>>,
}

impl Router {
    /// The daemon's journal so far, for failure reports.
    pub fn output(&self) -> String {
        self.output.lock().unwrap().clone()
    }

    /// The overrides file the daemon reads per request (the TUI writes it).
    /// Tests seed it -- e.g. a favorites list -- before the request that
    /// reads it.
    pub fn overrides_file(&self) -> PathBuf {
        self.tmp.join("overrides.json")
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.tmp);
    }
}

/// Spawn the real los daemon (request path) against the fake upstream and wait
/// until its /health answers. `extra_env` adds or overrides unit env vars
/// (e.g. AUTOROUTER_TIER_SMALL). The caller's HERDR_* / LOS_* env never
/// reaches the child, and HERDR_BIN_PATH points nowhere so the daemon cannot
/// touch a real herdr session.
pub fn start_router(upstream_port: u16, extra_env: &[(&str, &str)]) -> Router {
    let bin = env!("CARGO_BIN_EXE_los");
    let port = free_port();
    let tmp = std::env::temp_dir().join(format!("los-test-{}-{port}", std::process::id()));
    std::fs::create_dir_all(&tmp).expect("temp dir");
    let mut cmd = Command::new(bin);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("LOS_URL", format!("http://127.0.0.1:{upstream_port}"))
        .env("LOS_SOCKET", tmp.join("los.sock"))
        .env("LOS_STATE_FILE", tmp.join("resident"))
        .env("LOS_CACHE_FILE", tmp.join("resident.tsv"))
        .env("LOS_RESTORE", "0")
        .env("DOT_DIR", &tmp)
        .env("AUTOROUTER_OVERRIDES", tmp.join("overrides.json"))
        .env("AUTOROUTER_HOST", "127.0.0.1")
        .env("AUTOROUTER_PORT", port.to_string())
        .env("AUTOROUTER_DEFAULT", DEFAULT_MODEL)
        .env("AUTOROUTER_MAIN", MAIN)
        .env("AUTOROUTER_FAST", FAST)
        // Hermetic: the daemon under test must not touch real hardware. A
        // hardware addon (the keyboard LEDs) compiled into the binary
        // would otherwise grab the device here -- and several tests run at
        // once -- so no addon is started. See the LOS_NO_ADDONS note in
        // daemon.rs.
        .env("LOS_NO_ADDONS", "1")
        .env("HERDR_BIN_PATH", "/nonexistent/herdr");
    // Hermetic overflow: a key or base URL in the CALLER's environment must
    // not leak into the daemon under test (test (c) needs "no key" to mean
    // no key). extra_env, applied below, wins over this strip.
    for (k, _) in std::env::vars() {
        if k == "OPENROUTER_API_KEY" || k.starts_with("AUTOROUTER_OVERFLOW") {
            cmd.env_remove(k);
        }
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    for (k, _) in std::env::vars() {
        if k.starts_with("HERDR_") || k.starts_with("LOS_") {
            cmd.env_remove(k);
        }
    }
    let mut child = cmd.spawn().expect("spawn los daemon");
    let output = Arc::new(Mutex::new(String::new()));
    let mut pipes: Vec<Box<dyn Read + Send>> = vec![
        Box::new(child.stdout.take().expect("stdout pipe")),
        Box::new(child.stderr.take().expect("stderr pipe")),
    ];
    while let Some(mut pipe) = pipes.pop() {
        let output = output.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            output
                .lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buf));
        });
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(code) = child.try_wait().expect("try_wait") {
            panic!(
                "los daemon exited early (code {code:?}):\n{}",
                output.lock().unwrap()
            );
        }
        if let Ok(r) = http_get(port, "/health")
            && r.status == 200
        {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!(
                "los daemon did not become healthy:\n{}",
                output.lock().unwrap()
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
    Router {
        port,
        child,
        tmp,
        output,
    }
}

// ---- the test-side HTTP client ----------------------------------------------------

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

pub fn http_get(port: u16, path: &str) -> std::io::Result<Resp> {
    request(port, "GET", path, None, &[])
}

pub fn http_post(port: u16, path: &str, body: &str) -> std::io::Result<Resp> {
    request(port, "POST", path, Some(body), &[])
}

/// The same POST with extra request headers (the session-affinity tests send
/// the session headers the pi provider sends).
pub fn http_post_headers(
    port: u16,
    path: &str,
    body: &str,
    headers: &[(&str, &str)],
) -> std::io::Result<Resp> {
    request(port, "POST", path, Some(body), headers)
}

/// One request, one connection, read to the end: the request path forces
/// Connection: close on every answer, so the whole response arrives at once.
fn request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
    extra: &[(&str, &str)],
) -> std::io::Result<Resp> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let body = body.unwrap_or("");
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n"
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    stream.write_all(head.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "malformed http response")
        })?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let payload = String::from_utf8_lossy(&raw[split..]).into_owned();
    let mut status = 0u16;
    let mut headers = Vec::new();
    for (i, line) in head.lines().enumerate() {
        if i == 0 {
            status = line
                .split_whitespace()
                .nth(1)
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_lowercase(), v.trim().to_string()));
        }
    }
    Ok(Resp {
        status,
        headers,
        body: payload,
    })
}

/// Poll GET /v1/slots until pred(view); the router caches upstream state ~3 s.
/// The deadline has to cover the longest a view change can legitimately take to
/// surface: the 3 s model cache expiring, then a re-read of the upstream that
/// the router itself caps at 5 s (proxy.rs MODELS_CACHE + the models() timeout),
/// plus the poll step and scheduling slack while the whole suite runs in
/// parallel. 8 s was exactly that worst case with no margin, so a loaded box
/// could time out on a valid settle and flake. 20 s still bounds a true hang,
/// but never fails a change that is merely slow to show up.
pub fn wait_for_view(port: u16, pred: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let view = http_get(port, "/v1/slots").expect("slots view").json();
        if pred(&view) {
            return view;
        }
        assert!(
            Instant::now() < deadline,
            "slot view did not settle: {view}"
        );
        thread::sleep(Duration::from_millis(200));
    }
}

/// A lease token is a lowercase UUID; the tests pin the shape the arbiter mints.
pub fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, c) in b.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if *c != b'-' {
                    return false;
                }
            }
            _ => {
                if !c.is_ascii_hexdigit() || c.is_ascii_uppercase() {
                    return false;
                }
            }
        }
    }
    true
}
