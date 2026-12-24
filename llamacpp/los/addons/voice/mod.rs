// The voice addon (specs/voice.md, slice 1): the speak path. One api surface
// -- {"op":"voice","action":"status"|"speak",...} -- that speaks through the
// Kokoro TTS daemon when it is loaded (or the request explicitly allows a
// load), plays the float32 PCM it streams back (pw-play on Linux, a
// WAV-wrapped afplay on macOS), falls back to the system TTS (say, espeak-ng,
// espeak) when Kokoro cannot speak, and stamps the spoke file after speech
// ends -- the same contract bin/ai-say keeps for bin/micd's reply window.
//
// No hardware to claim and nothing to tick: start/on_tick/stop are no-ops and
// the Kokoro line is already in the daemon's snapshot via src/tts.rs. The
// gate: a speak only loads the model when the request says so (allow_load),
// mirroring KOKORO_ALLOW_LOAD -- the RAM budget belongs to the router.
//
// The api handler runs on the API thread that serves this connection (one
// thread per connection), so the speak runs synchronously here; no thread of
// its own is spawned.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(target_os = "linux")]
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::addons::HardwareAddon;
use crate::api;
use crate::daemon::Snapshot;
use crate::tts;

/// The speak request's read timeout: a cold model load takes seconds, and a
/// hung load must never hold the connection (and its API thread) forever.
const SPEAK_READ_TIMEOUT: Duration = Duration::from_secs(120);

/// The voice addon: stateless -- every request does its own work.
pub struct VoiceAddon;

impl VoiceAddon {
    pub fn new() -> Self {
        Self
    }

    // ---- the control-API surface (HardwareAddon::api) ------------------------------

    /// Answer one `{"op":"voice","action":...}` request. Never panics; the
    /// speak runs synchronously on the API thread that serves this connection.
    fn api_reply(&self, req: &Value) -> Value {
        match req.get("action").and_then(|v| v.as_str()).unwrap_or("") {
            "status" => self.api_status(),
            "speak" => self.api_speak(req),
            other => api::error_reply(format!("unknown voice action: {other}")),
        }
    }

    /// The Kokoro state (whatever src/tts.rs sees) plus the system-TTS
    /// fallback this box would use: the first of say / espeak-ng / espeak on
    /// PATH, or null when the box has none.
    fn api_status(&self) -> Value {
        json!({"ok": true, "tts": tts::status(), "fallback": pick_fallback(&on_path)})
    }

    /// One speak. The gate (specs/voice.md): the Kokoro path is only tried
    /// when the model is ALREADY loaded or the request allows a load; every
    /// failure of that path degrades to the system TTS, never to silence.
    fn api_speak(&self, req: &Value) -> Value {
        let text = req.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if text.trim().is_empty() {
            return api::error_reply("voice speak: no text given");
        }
        let voice = req.get("voice").and_then(|v| v.as_str());
        let allow_load = req.get("allow_load").and_then(|v| v.as_bool()).unwrap_or(false);

        let loaded = tts::status().map(|t| t.loaded).unwrap_or(false);
        let mut reason: Option<String> = None;
        if loaded || allow_load {
            match kokoro_speak(text, voice) {
                Ok(()) => {
                    stamp_spoke();
                    return json!({"ok": true, "via": "kokoro"});
                }
                Err(e) => reason = Some(e),
            }
        }

        // The system-TTS fallback: used when Kokoro is not loaded and the
        // load is not allowed, or when the Kokoro path just failed.
        match pick_fallback(&on_path) {
            None => api::error_reply(match &reason {
                Some(r) => format!("no TTS available: kokoro failed ({r}) and no say/espeak-ng/espeak on PATH"),
                None => "no TTS available: no say/espeak-ng/espeak on PATH".to_string(),
            }),
            Some(bin) => match run_fallback(bin, text) {
                Ok(()) => {
                    stamp_spoke();
                    let mut out = json!({"ok": true, "via": bin});
                    if let Some(r) = reason {
                        out["fallback_reason"] = json!(r);
                    }
                    out
                }
                Err(e) => api::error_reply(e),
            },
        }
    }
}

impl HardwareAddon for VoiceAddon {
    fn name(&self) -> &str {
        "voice"
    }

    /// Nothing to claim: no hardware, no thread. The degrade happens at
    /// speak time (no Kokoro -> system TTS -> error reply), never at start.
    fn start(&self) -> Result<(), String> {
        Ok(())
    }

    /// Nothing: the Kokoro line is already in the snapshot via src/tts.rs.
    fn on_tick(&self, _snap: &Snapshot) {}

    /// Nothing to stop: the addon owns no state between requests.
    fn stop(&self) -> Result<(), String> {
        Ok(())
    }

    fn api(&self, req: &Value) -> Option<Value> {
        Some(self.api_reply(req))
    }
}

// ---- the Kokoro speak path ---------------------------------------------------------

/// One connection to the Kokoro daemon: write ONE speak request line,
/// half-close (the server answers after the request is complete), then read
/// everything back -- either raw float32 LE PCM (24000 Hz, mono) until the
/// daemon closes, or one JSON line `{"ok":false,"error":...}` when it
/// refused. Err carries the reason the caller reports as fallback_reason.
fn kokoro_speak(text: &str, voice: Option<&str>) -> Result<(), String> {
    let path = tts::socket_path();
    let mut stream = UnixStream::connect(&path)
        .map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
    stream
        .set_read_timeout(Some(SPEAK_READ_TIMEOUT))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .write_all(speak_request(text, voice, true).as_bytes())
        .map_err(|e| format!("write speak request: {e}"))?;
    // Half-close: the daemon answers after the request is complete.
    stream
        .shutdown(std::net::Shutdown::Write)
        .map_err(|e| format!("half-close: {e}"))?;
    let mut pcm = Vec::new();
    stream
        .read_to_end(&mut pcm)
        .map_err(|e| format!("read speech: {e}"))?;

    // A refusal answers with one JSON line instead of PCM. Parse it rather
    // than byte-match: audio that happens to start with b"{" fails the parse
    // and falls through as audio (the same rule bin/ai-say keeps).
    if pcm.first() == Some(&b'{') {
        let head = pcm.splitn(2, |b| *b == b'\n').next().unwrap_or(&pcm);
        if let Ok(v) = serde_json::from_slice::<Value>(head) {
            if v.get("ok").and_then(|b| b.as_bool()) == Some(false) {
                let err = v
                    .get("error")
                    .and_then(|e| e.as_str())
                    .unwrap_or("refused")
                    .to_string();
                return Err(format!("kokoro refused: {err}"));
            }
        }
    }
    if pcm.is_empty() {
        return Err("kokoro sent no audio".to_string());
    }
    play_pcm(&pcm)
}

/// The speak request as ONE JSON line: op, text, the optional voice, and the
/// load gate. The voice addon only reaches the Kokoro path when the model is
/// loaded or the request allows the load, so the wire line always carries
/// allow_load:true here (the gate itself lives in api_speak).
fn speak_request(text: &str, voice: Option<&str>, allow_load: bool) -> String {
    let mut req = json!({"op": "speak", "text": text, "allow_load": allow_load});
    if let Some(v) = voice {
        req["voice"] = json!(v);
    }
    serde_json::to_string(&req).expect("a flat json object always serializes")
}

/// Play float32 LE PCM (24000 Hz, mono) through the box's player. Linux:
/// pw-play reads raw PCM from stdin. macOS: afplay cannot reliably read raw
/// PCM from stdin, so the PCM is wrapped in a canonical WAV header and played
/// from a temp file. Any other OS: no player, the caller falls back.
#[cfg(target_os = "linux")]
fn play_pcm(pcm: &[u8]) -> Result<(), String> {
    let mut child = Command::new("pw-play")
        .args(["--raw", "--rate", "24000", "--channels", "1", "--format", "f32", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn pw-play: {e}"))?;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "pw-play has no stdin".to_string())?;
        stdin
            .write_all(pcm)
            .map_err(|e| format!("write pcm to pw-play: {e}"))?;
        // Dropping stdin closes the pipe: the player sees end-of-stream.
    }
    let status = child.wait().map_err(|e| format!("wait pw-play: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("pw-play exited with {status}"))
    }
}

#[cfg(target_os = "macos")]
fn play_pcm(pcm: &[u8]) -> Result<(), String> {
    let file = std::env::temp_dir().join(format!(
        "los-voice-{}-{}.wav",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::write(&file, wav_bytes(pcm)).map_err(|e| format!("write {}: {e}", file.display()))?;
    let status = Command::new("afplay")
        .arg(&file)
        .status()
        .map_err(|e| format!("spawn afplay: {e}"))?;
    let _ = fs::remove_file(&file);
    if status.success() {
        Ok(())
    } else {
        Err(format!("afplay exited with {status}"))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn play_pcm(_pcm: &[u8]) -> Result<(), String> {
    Err("no PCM player on this OS".to_string())
}

/// The 44-byte canonical WAV header for the PCM Kokoro streams: RIFF/WAVE,
/// one fmt chunk (size 16, audioFormat 3 = IEEE float, mono, 24000 Hz,
/// 32-bit), one data chunk holding the whole PCM. Pure, so the tests can
/// check every field.
#[cfg(any(target_os = "macos", test))]
fn wav_header(pcm_len: usize) -> [u8; 44] {
    let n = pcm_len as u32;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + n).to_le_bytes()); // file size - 8
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    h[20..22].copy_from_slice(&3u16.to_le_bytes()); // audioFormat: IEEE float
    h[22..24].copy_from_slice(&1u16.to_le_bytes()); // channels: mono
    h[24..28].copy_from_slice(&24000u32.to_le_bytes()); // sample rate
    h[28..32].copy_from_slice(&96000u32.to_le_bytes()); // byte rate: 24000 * 4
    h[32..34].copy_from_slice(&4u16.to_le_bytes()); // block align: 1 * 4
    h[34..36].copy_from_slice(&32u16.to_le_bytes()); // bits per sample
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&n.to_le_bytes()); // data chunk size
    h
}

/// The WAV file afplay plays: the canonical header, then the PCM. Only the
/// macOS player needs it (Linux streams raw PCM to pw-play), but the tests
/// run on every box.
#[cfg(any(target_os = "macos", test))]
fn wav_bytes(pcm: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(&wav_header(pcm.len()));
    out.extend_from_slice(pcm);
    out
}

// ---- the system-TTS fallback -------------------------------------------------------

/// The fallback candidates, in order (the same order bin/ai-say keeps):
/// `say` first (macOS), then espeak-ng, then espeak. Pure -- the PATH check
/// is injected so the tests can drive the selection.
fn pick_fallback(exists: &dyn Fn(&str) -> bool) -> Option<&'static str> {
    ["say", "espeak-ng", "espeak"].into_iter().find(|n| exists(n))
}

/// Whether a command is on PATH and executable -- the real PATH check the
/// fallback selection runs against.
fn on_path(name: &str) -> bool {
    let Ok(paths) = std::env::var("PATH") else {
        return false;
    };
    paths.split(':').any(|dir| {
        let p = Path::new(dir).join(name);
        p.is_file()
            && fs::metadata(&p)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
    })
}

/// Speak with the system TTS. `say` takes the text as one argument;
/// espeak/espeak-ng take it as an argument too. Ok means the player exited 0.
fn run_fallback(bin: &str, text: &str) -> Result<(), String> {
    let status = Command::new(bin)
        .arg(text)
        .status()
        .map_err(|e| format!("spawn {bin}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{bin} exited with {status}"))
    }
}

// ---- the spoke stamp (the bin/ai-say contract) --------------------------------------

/// Where the spoke stamp lives, from injected env lookups (the tests drive
/// both branches): the AUDIO_MODE_SPOKE override wins; else
/// $XDG_RUNTIME_DIR/audio-mode.spoke; else
/// $XDG_CACHE_HOME (or ~/.cache)/voice/audio-mode.spoke -- never bare /tmp,
/// the same reason bin/ai-say keeps it out of /tmp (micd watches the private
/// dir).
fn resolve_spoke_path(get: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(p) = get("AUDIO_MODE_SPOKE") {
        return Some(PathBuf::from(p));
    }
    if let Some(dir) = get("XDG_RUNTIME_DIR") {
        return Some(PathBuf::from(dir).join("audio-mode.spoke"));
    }
    let cache = get("XDG_CACHE_HOME")
        .or_else(|| get("HOME").map(|h| format!("{h}/.cache")))?;
    Some(PathBuf::from(cache).join("voice").join("audio-mode.spoke"))
}

/// Stamp the spoke file after speech ends: best-effort, never fails the
/// speech. The contract bin/ai-say keeps (and bin/micd reads): the file is
/// EMPTY -- the stamp IS its mtime, the reply window opens around it -- and
/// the cache fallback directory is private (0700), like ai-say's.
fn stamp_spoke() {
    let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let Some(path) = resolve_spoke_path(&get) else {
        return;
    };
    if let Some(dir) = path.parent() {
        if fs::create_dir_all(dir).is_ok() {
            // ai-say chmods the cache fallback to 0700 (a pre-existing
            // directory may carry looser permissions); the runtime dir is
            // already private per the XDG spec, so only that branch needs it.
            #[cfg(unix)]
            if std::env::var("XDG_RUNTIME_DIR").unwrap_or_default().is_empty() {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            }
        }
    }
    // Open-for-append creates the file when missing and never touches the
    // content; then the mtime is the stamp.
    if let Ok(f) = fs::OpenOptions::new().append(true).create(true).open(&path) {
        let _ = f.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An env lookup over a fixed table: the tests drive the path resolution
    /// without touching the real environment.
    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let table: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| {
            table
                .iter()
                .find(|(kk, _)| kk == k)
                .map(|(_, v)| v.clone())
        }
    }

    #[test]
    fn wav_header_carries_the_canonical_float_pcm_fields() {
        let pcm_len = 96000;
        let h = wav_header(pcm_len);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 36 + pcm_len as u32);
        assert_eq!(&h[8..12], b"WAVE");
        assert_eq!(&h[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(h[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(h[20..22].try_into().unwrap()), 3); // IEEE float
        assert_eq!(u16::from_le_bytes(h[22..24].try_into().unwrap()), 1); // mono
        assert_eq!(u32::from_le_bytes(h[24..28].try_into().unwrap()), 24000);
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 96000);
        assert_eq!(u16::from_le_bytes(h[32..34].try_into().unwrap()), 4);
        assert_eq!(u16::from_le_bytes(h[34..36].try_into().unwrap()), 32);
        assert_eq!(&h[36..40], b"data");
        assert_eq!(u32::from_le_bytes(h[40..44].try_into().unwrap()), pcm_len as u32);
    }

    #[test]
    fn wav_bytes_is_the_header_plus_the_pcm() {
        let pcm = vec![7u8; 1234];
        let w = wav_bytes(&pcm);
        assert_eq!(w.len(), 44 + pcm.len());
        assert_eq!(&w[44..], pcm.as_slice());
    }

    #[test]
    fn fallback_prefers_say_then_espeak_ng_then_espeak() {
        // Everything present: say wins (the macOS preference).
        assert_eq!(pick_fallback(&|_| true), Some("say"));
        // No say: espeak-ng before espeak.
        assert_eq!(pick_fallback(&|n| n != "say"), Some("espeak-ng"));
        // Only the oldest: espeak.
        assert_eq!(pick_fallback(&|n| n == "espeak"), Some("espeak"));
        // Nothing: no fallback.
        assert_eq!(pick_fallback(&|_| false), None);
    }

    #[test]
    fn spoke_path_follows_the_ai_say_rule() {
        // XDG_RUNTIME_DIR set: the stamp lives right in it.
        let p = resolve_spoke_path(&env_from(&[("XDG_RUNTIME_DIR", "/run/user/1000")]));
        assert_eq!(p, Some(PathBuf::from("/run/user/1000/audio-mode.spoke")));
        // Unset: the cache fallback, under XDG_CACHE_HOME when set.
        let p = resolve_spoke_path(&env_from(&[
            ("XDG_CACHE_HOME", "/home/u/.cache"),
            ("HOME", "/home/u"),
        ]));
        assert_eq!(p, Some(PathBuf::from("/home/u/.cache/voice/audio-mode.spoke")));
        // Unset, no XDG_CACHE_HOME: ~/.cache.
        let p = resolve_spoke_path(&env_from(&[("HOME", "/home/u")]));
        assert_eq!(p, Some(PathBuf::from("/home/u/.cache/voice/audio-mode.spoke")));
        // The AUDIO_MODE_SPOKE override wins over everything.
        let p = resolve_spoke_path(&env_from(&[
            ("AUDIO_MODE_SPOKE", "/tmp/spoke"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]));
        assert_eq!(p, Some(PathBuf::from("/tmp/spoke")));
        // No HOME and no runtime dir: nothing to resolve (the stamp is skipped).
        assert_eq!(resolve_spoke_path(&env_from(&[])), None);
    }

    #[test]
    fn speak_request_carries_text_voice_and_the_gate() {
        let v: Value =
            serde_json::from_str(&speak_request("hello", Some("af_heart"), true)).unwrap();
        assert_eq!(v["op"], "speak");
        assert_eq!(v["text"], "hello");
        assert_eq!(v["voice"], "af_heart");
        assert_eq!(v["allow_load"], true);
        // No voice named: the field is absent (the daemon uses its default).
        let v: Value = serde_json::from_str(&speak_request("hello", None, false)).unwrap();
        assert!(v.get("voice").is_none());
        assert_eq!(v["allow_load"], false);
    }
}