// The control API: one unix socket, one JSON request per line, one JSON reply
// per line. The TUI, every `los <verb>` CLI call and anything else that wants to
// drive the box talks through here; the daemon is the one process that touches
// the router's lifecycle, so the load gate (LOS_LOAD_PARALLEL) and the restore
// replay live with it instead of being re-invented per client.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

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

fn handle(stream: UnixStream, handler: &Arc<dyn Fn(Value) -> Value + Send + Sync>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let req: Value = serde_json::from_str(line.trim()).unwrap_or_else(|_| json!({"op": ""}));
    let reply = handler(req);
    let mut stream = stream;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut out = serde_json::to_string(&reply).unwrap_or_else(|_| json!({"ok": false, "error": "serialization"}).to_string());
    out.push('\n');
    stream.write_all(out.as_bytes())?;
    stream.flush()?;
    Ok(())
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
    let mut stream = UnixStream::connect(socket).map_err(|e| format!("no los daemon at {} ({e})", socket.display()))?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    stream.flush().ok();
    let mut reply = String::new();
    BufReader::new(stream)
        .read_line(&mut reply)
        .map_err(|e| format!("the daemon did not answer: {e}"))?;
    let v: Value = serde_json::from_str(reply.trim()).map_err(|e| format!("bad reply from the daemon: {e}"))?;
    Ok(v)
}