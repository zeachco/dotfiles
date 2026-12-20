// The control API: one unix socket, one JSON request per line, one JSON reply
// per line. The TUI, every `los <verb>` CLI call and anything else that wants to
// drive the box talks through here; the daemon is the one process that touches
// the router's lifecycle, so the load gate (LOS_LOAD_PARALLEL) and the restore
// replay live with it instead of being re-invented per client.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::util;

/// The cap on the one request line: far past any real op (the largest is a
/// load/unload with a model id), and a bound on what a client that never
/// sends a newline can grow the read buffer to -- the same rule the request
/// path's parser keeps (proxy.rs, MAX_LINE).
const MAX_LINE: usize = 64 * 1024;
/// A request line that has not arrived within this is a dead client: the
/// thread goes, not the daemon. Same value the request path gives a
/// connection (proxy.rs, handle_conn).
const READ_TIMEOUT: Duration = Duration::from_secs(60);

// ---- the reply contract ---------------------------------------------------------
//
// Every reply carries "ok"; a refused reply adds "error" with the reason.
// Producers build replies through the first two, readers read them through
// the last two, so the shape is defined here once -- this module owns the
// protocol, and the daemon and its clients cannot drift apart. A reply that
// carries a payload (snapshot, state, freed, ...) keeps its json! literal.

/// An accepted reply, the bare shape.
pub fn ok_reply() -> Value {
    json!({"ok": true})
}

/// A refused reply: the reason the op did not run.
pub fn error_reply(error: impl Into<String>) -> Value {
    json!({"ok": false, "error": error.into()})
}

/// Whether a reply is an acceptance: built by `ok_reply`, or a payload
/// reply whose "ok" is true.
pub fn is_ok(v: &Value) -> bool {
    v.get("ok").and_then(|b| b.as_bool()) == Some(true)
}

/// The reason a refused reply carries; "failed" when it names none.
pub fn err_of(v: &Value) -> String {
    v.get("error")
        .and_then(|e| e.as_str())
        .unwrap_or("failed")
        .to_string()
}

/// One request in, one reply out. The handler is the daemon's dispatch table.
pub fn serve(socket: &Path, handler: Arc<dyn Fn(Value) -> Value + Send + Sync>) {
    // A stale socket from a killed daemon would make every connect fail; the
    // listener needs the name free.
    let _ = std::fs::remove_file(socket);
    if let Some(dir) = socket.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let listener = UnixListener::bind(socket).expect("bind los socket");
    // Group-writable would let another user's processes drive the router; 0600
    // keeps it to this user (the TUI and the CLI run as the same user).
    set_owner_only(socket);
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let handler = handler.clone();
                std::thread::spawn(move || {
                    let _ = handle(stream, &handler);
                });
            }
            Err(_) => continue,
        }
    }
}

fn handle(
    stream: UnixStream,
    handler: &Arc<dyn Fn(Value) -> Value + Send + Sync>,
) -> std::io::Result<()> {
    // The cap binds DURING the read and a deadline bounds the wait: a client
    // that never sends a newline (or nothing at all) must not grow the read
    // buffer or hold the thread forever. The request path enforces the same
    // two rules on its HTTP parser.
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    let mut stream = stream;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    if (&mut reader)
        .take(MAX_LINE as u64 + 1)
        .read_line(&mut line)?
        == 0
    {
        return Ok(());
    }
    if line.len() > MAX_LINE {
        let _ = write_reply(&mut stream, &error_reply("request line too large"));
        reader
            .get_mut()
            .set_read_timeout(Some(util::DRAIN_TIMEOUT))
            .ok();
        util::drain_rest(&mut reader);
        return Ok(());
    }
    let req: Value = serde_json::from_str(line.trim()).unwrap_or_else(|_| json!({"op": ""}));
    let reply = handler(req);
    write_reply(&mut stream, &reply)?;
    Ok(())
}

/// One JSON reply line -- the API's only answer shape.
fn write_reply(stream: &mut UnixStream, reply: &Value) -> std::io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut out =
        serde_json::to_string(reply).unwrap_or_else(|_| error_reply("serialization").to_string());
    out.push('\n');
    stream.write_all(out.as_bytes())?;
    stream.flush()
}

#[cfg(unix)]
fn set_owner_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}
#[cfg(not(unix))]
fn set_owner_only(_path: &Path) {}

/// Client side: one call, with a timeout. Long operations (a load waits up to 10
/// minutes) pass their own timeout.
pub fn call(socket: &Path, req: Value, timeout: Duration) -> Result<Value, String> {
    let mut stream = UnixStream::connect(socket)
        .map_err(|e| format!("no los daemon at {} ({e})", socket.display()))?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| e.to_string())?;
    stream.flush().ok();
    let mut reply = String::new();
    BufReader::new(stream)
        .read_line(&mut reply)
        .map_err(|e| format!("the daemon did not answer: {e}"))?;
    let v: Value = serde_json::from_str(reply.trim())
        .map_err(|e| format!("bad reply from the daemon: {e}"))?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for the daemon's dispatch: "ping" answers, anything else
    /// (including the empty op a malformed line becomes) is refused.
    fn handler() -> Arc<dyn Fn(Value) -> Value + Send + Sync> {
        Arc::new(|req: Value| match req.get("op").and_then(|v| v.as_str()) {
            Some("ping") => json!({"ok": true}),
            _ => json!({"ok": false, "error": "unknown op"}),
        })
    }

    /// One request in, one reply out, over a socket pair: the client side
    /// writes `send`, then reads until the daemon closes.
    fn round_trip(send: &[u8]) -> String {
        let (client, daemon_end) = UnixStream::pair().unwrap();
        let h = handler();
        let send = send.to_vec();
        let reader = std::thread::spawn(move || {
            let mut client = client;
            let _ = client.write_all(&send);
            let _ = client.flush();
            let mut out = Vec::new();
            let _ = client.read_to_end(&mut out);
            String::from_utf8_lossy(&out).into_owned()
        });
        handle(daemon_end, &h).unwrap();
        reader.join().unwrap()
    }

    #[test]
    fn a_normal_request_gets_its_reply() {
        let out = round_trip(b"{\"op\": \"ping\"}\n");
        assert!(out.contains("\"ok\":true"), "{out}");
    }

    #[test]
    fn an_over_cap_line_gets_an_error_instead_of_a_grown_buffer() {
        // A line past the cap, with no newline: the read is bounded (the
        // take() stops at the cap + 1), and the client gets the error reply
        // -- a silent close reads as a dead daemon.
        let big = vec![b'x'; MAX_LINE + 4096];
        let out = round_trip(&big);
        assert!(out.contains("request line too large"), "{out}");
    }

    #[test]
    fn garbage_still_answers_the_way_it_always_did() {
        // The cap did not change the malformed-line rule: a line that is not
        // JSON is an empty op, which the handler refuses.
        let out = round_trip(b"not json\n");
        assert!(out.contains("unknown op"), "{out}");
    }

    #[test]
    fn the_reply_contract_round_trips() {
        // The shape the producers build through and the readers parse through,
        // pinned here so a change to either side has to pass through it.
        let ok = ok_reply();
        assert!(is_ok(&ok));
        let refused = error_reply("no room");
        assert!(!is_ok(&refused));
        assert_eq!(err_of(&refused), "no room");
        // A payload reply is accepted through the same reader.
        assert!(is_ok(&json!({"ok": true, "state": "loaded"})));
        // A reply that names no reason still reads.
        assert_eq!(err_of(&json!({"ok": false})), "failed");
    }
}
