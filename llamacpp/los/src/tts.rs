// The Kokoro TTS daemon (bin/kokoro-serve behind kokoro-tts.service): not a
// router model, but it holds ~1 GiB of the same RAM while loaded, so it is part
// of every view and of drain. One JSON request in, one JSON line out, over a
// unix socket. Socket path rule (mirror of bin/kokoro-serve _socket_path and the
// old _los_tts_socket): KOKORO_SOCKET wins; else $XDG_RUNTIME_DIR/kokoro-tts.sock;
// else /tmp/kokoro-tts-<uid>.sock.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
pub struct Tts {
    pub loaded: bool,
    pub busy: u64,
    pub rss_mb: u64,
    pub idle_s: u64,
    pub idle_unload_s: Option<u64>,
    pub loads: u64,
    pub spoken_s: f64,
    pub uptime_s: u64,
    pub load_s: Option<f64>,
}

impl Tts {
    /// Kokoro holds exactly one slot, and the daemon may report busy > 1 while
    /// a request is served. Every view clamps through these two, so the "1
    /// slot" rule lives here and not in six format strings.
    pub fn slot_busy(&self) -> u64 {
        self.busy.min(1)
    }

    pub fn slot_total(&self) -> u64 {
        1
    }
}

pub fn socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("KOKORO_SOCKET") {
        return PathBuf::from(p);
    }
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("kokoro-tts.sock");
    }
    PathBuf::from(format!("/tmp/kokoro-tts-{}.sock", crate::config::uid()))
}

/// One op in, one JSON line out. None when there is no daemon (callers can tell
/// "no daemon" from "daemon said no").
pub fn rpc(op: &str, timeout: Duration) -> Option<serde_json::Value> {
    let path = socket_path();
    if !path.exists() {
        return None;
    }
    let mut stream = UnixStream::connect(&path).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream
        .write_all(format!("{{\"op\":\"{op}\"}}\n").as_bytes())
        .ok()?;
    // Half-close: the daemon answers after the request is complete.
    stream.shutdown(std::net::Shutdown::Write).ok()?;
    let mut out = Vec::new();
    stream.read_to_end(&mut out).ok()?;
    serde_json::from_slice(&out).ok()
}

pub fn status() -> Option<Tts> {
    let d = rpc("status", Duration::from_secs(3))?;
    let u64f = |k: &str| d.get(k).and_then(|v| v.as_u64());
    let f = |k: &str| d.get(k).and_then(|v| v.as_f64());
    Some(Tts {
        loaded: d.get("loaded").and_then(|v| v.as_bool()).unwrap_or(false),
        busy: u64f("busy").unwrap_or(0),
        rss_mb: u64f("rss_mb").unwrap_or(0),
        idle_s: u64f("idle_s").unwrap_or(0),
        idle_unload_s: u64f("idle_unload_s"),
        loads: u64f("loads").unwrap_or(0),
        spoken_s: f("spoken_s").unwrap_or(0.0),
        uptime_s: u64f("uptime_s").unwrap_or(0),
        load_s: f("load_s"),
    })
}

/// load / unload through the daemon; the reply carries ok + error.
pub fn control(op: &str) -> Result<(), String> {
    let d = rpc(op, Duration::from_secs(120)).ok_or_else(|| {
        format!(
            "no daemon at {} -- systemctl --user start kokoro-tts.service",
            socket_path().display()
        )
    })?;
    if d.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        Ok(())
    } else {
        Err(d
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("refused")
            .to_string())
    }
}
