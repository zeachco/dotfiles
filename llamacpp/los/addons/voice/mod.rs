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
    /// PATH, or null when the box has none. `native` says whether this build
    /// carries the in-process Kokoro (feature `tts-native`).
    fn api_status(&self) -> Value {
        json!({"ok": true, "tts": tts::status(), "fallback": pick_fallback(&on_path), "native": native::available()})
    }

    /// One speak. The gate (specs/voice.md): a Kokoro path is only tried when
    /// a model is ALREADY loaded or the request allows a load; every failure
    /// of that path degrades to the system TTS, never to silence.
    fn api_speak(&self, req: &Value) -> Value {
        let text = req.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if text.trim().is_empty() {
            return api::error_reply("voice speak: no text given");
        }
        let voice = req.get("voice").and_then(|v| v.as_str());
        let allow_load = req
            .get("allow_load")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let daemon_loaded = tts::status().map(|t| t.loaded).unwrap_or(false);
        // Either Kokoro counts as "already spent": the daemon's model, or the
        // in-process one this build loaded on an earlier speak.
        let ready = daemon_loaded || native::loaded();
        // Every Kokoro path that was tried and failed, in order. Both reasons
        // matter when both were tried: they are different failures.
        let mut reasons: Vec<String> = Vec::new();
        if ready || allow_load {
            // The in-process path first when this build has it: no daemon to
            // reach and no socket to open. It carries the same gate, because
            // loading the model is the RAM the gate exists to ration.
            if native::available() {
                match native::speak(text, voice) {
                    Ok(()) => {
                        stamp_spoke();
                        return json!({"ok": true, "via": "kokoro-native"});
                    }
                    Err(e) => reasons.push(e),
                }
            }
            match kokoro_speak(text, voice) {
                Ok(()) => {
                    stamp_spoke();
                    return json!({"ok": true, "via": "kokoro"});
                }
                Err(e) => reasons.push(e),
            }
        }

        // The system-TTS fallback: used when Kokoro is not loaded and the
        // load is not allowed, or when the Kokoro path just failed.
        let why = if reasons.is_empty() {
            None
        } else {
            Some(reasons.join("; "))
        };
        match pick_fallback(&on_path) {
            None => api::error_reply(match &why {
                Some(r) => format!(
                    "no TTS available: kokoro failed ({r}) and no say/espeak-ng/espeak on PATH"
                ),
                None => "no TTS available: no say/espeak-ng/espeak on PATH".to_string(),
            }),
            Some(bin) => match run_fallback(bin, text) {
                Ok(()) => {
                    stamp_spoke();
                    let mut out = json!({"ok": true, "via": bin});
                    if let Some(r) = why {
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
        .args([
            "--raw",
            "--rate",
            "24000",
            "--channels",
            "1",
            "--format",
            "f32",
            "-",
        ])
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

// ---- the in-process Kokoro (feature `tts-native`) -----------------------------------

/// This build carries the in-process Kokoro: synthesize here, with any-tts
/// (candle), instead of asking a Kokoro daemon over a socket.
///
/// WHY: the socket path needs a Python daemon -- a venv, a Python version
/// that still exists on the box, torch wheels for it, and a service unit per
/// OS. None of that is a dependency of los, and each piece is a way for the
/// voice to disappear (a mise upgrade dropped the Python the venv pointed at,
/// and the voice went with it). Here the weights are read from disk and the
/// model runs in the daemon process.
///
/// The weights are the hexgrad/Kokoro-82M Hugging Face cache, which is what
/// the Python daemon leaves behind, or $LOS_KOKORO_DIR. Nothing is downloaded:
/// a box without the weights keeps the socket path and the system fallback.
#[cfg(feature = "tts-native")]
mod native {
    use std::sync::{Mutex, OnceLock};

    use any_tts::{ModelType, SynthesisRequest, TtsConfig};

    use super::{Path, PathBuf, SystemTime, fs};

    /// The loaded model, kept for the life of the daemon: loading reads a few
    /// hundred MB of weights and takes about half a second. `TtsModel` is
    /// Send + Sync, so one instance serves every API thread; the mutex also
    /// serializes speaks, which is what you want -- two voices at once is
    /// noise, and the player is one device.
    static MODEL: OnceLock<Mutex<Option<Box<dyn any_tts::TtsModel>>>> = OnceLock::new();

    fn slot() -> &'static Mutex<Option<Box<dyn any_tts::TtsModel>>> {
        MODEL.get_or_init(|| Mutex::new(None))
    }

    /// Whether this build has the path at all: yes, by construction.
    pub fn available() -> bool {
        true
    }

    /// Whether the model is already loaded -- the gate's "already spent" case,
    /// the same question the socket path answers with the daemon's state.
    pub fn loaded() -> bool {
        slot().lock().map(|g| g.is_some()).unwrap_or(false)
    }

    /// One speak, in process. The lock is held across the synthesis, so speaks
    /// queue instead of overlapping.
    pub fn speak(text: &str, voice: Option<&str>) -> Result<(), String> {
        let dir = model_dir().ok_or_else(|| "no Kokoro weights on this box".to_string())?;
        let mut guard = slot()
            .lock()
            .map_err(|e| format!("kokoro model lock: {e}"))?;
        if guard.is_none() {
            let config = TtsConfig::new(ModelType::Kokoro)
                .with_model_path(dir.display().to_string())
                .with_voices_dir(dir.join("voices"));
            let model =
                any_tts::load_model(config).map_err(|e| format!("kokoro load failed: {e}"))?;
            *guard = Some(model);
        }
        let model = guard.as_ref().ok_or("kokoro model vanished")?;
        let mut req = SynthesisRequest::new(text).with_language("en");
        if let Some(v) = voice {
            req = req.with_voice(v);
        }
        let audio = model
            .synthesize(&req)
            .map_err(|e| format!("kokoro synth failed: {e}"))?;
        // play_pcm and the WAV header both say 24000 Hz; a model that answered
        // at another rate would be played at the wrong speed, so it is a
        // failure the caller degrades on, not a surprise.
        if audio.sample_rate != 24000 {
            return Err(format!(
                "kokoro returned {} Hz, the player wants 24000",
                audio.sample_rate
            ));
        }
        let pcm: Vec<u8> = audio.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        super::play_pcm(&pcm)
    }

    /// The Kokoro weights on this box. $LOS_KOKORO_DIR wins; else the
    /// Hugging Face cache -- the hexgrad/Kokoro-82M snapshot the Python daemon
    /// leaves behind. None when neither holds a model. The env lookups are
    /// injected so the tests can drive both branches.
    pub fn model_dir() -> Option<PathBuf> {
        model_dir_in(&|k: &str| std::env::var(k).ok().filter(|v| !v.is_empty()))
    }

    fn model_dir_in(get: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
        if let Some(dir) = get("LOS_KOKORO_DIR") {
            let p = PathBuf::from(dir);
            if has_weights(&p) {
                return Some(p);
            }
        }
        let hub = get("HF_HOME")
            .map(|h| PathBuf::from(h).join("hub"))
            .or_else(|| Some(cache_home(get)?.join("huggingface").join("hub")))?;
        newest_snapshot(&hub.join("models--hexgrad--Kokoro-82M").join("snapshots"))
    }

    /// The cache root from the environment: $XDG_CACHE_HOME, else ~/.cache.
    fn cache_home(get: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
        let dir = get("XDG_CACHE_HOME").or_else(|| get("HOME").map(|h| format!("{h}/.cache")))?;
        Some(PathBuf::from(dir))
    }

    /// The snapshot directory that holds a model, newest first: a box can keep
    /// several, and the newest is the one a refresh wrote.
    fn newest_snapshot(root: &Path) -> Option<PathBuf> {
        let mut best: Option<(SystemTime, PathBuf)> = None;
        for e in fs::read_dir(root).ok()?.flatten() {
            let p = e.path();
            if !p.is_dir() || !has_weights(&p) {
                continue;
            }
            let mtime = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if best.as_ref().map(|(b, _)| mtime > *b).unwrap_or(true) {
                best = Some((mtime, p));
            }
        }
        best.map(|(_, p)| p)
    }

    /// Whether a directory holds a Kokoro model: the config, plus the weights
    /// in either form the backend documents -- model.safetensors, or a .pth.
    fn has_weights(dir: &Path) -> bool {
        if !dir.join("config.json").is_file() {
            return false;
        }
        if dir.join("model.safetensors").is_file() {
            return true;
        }
        fs::read_dir(dir)
            .map(|entries| {
                entries.flatten().any(|e| {
                    let p = e.path();
                    p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("pth")
                })
            })
            .unwrap_or(false)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::Duration;

        /// A directory under the system temp dir, removed when the test ends.
        struct TempDir(PathBuf);

        impl TempDir {
            fn new(tag: &str) -> Self {
                let mut p = std::env::temp_dir();
                p.push(format!(
                    "los-voice-{}-{}-{}",
                    tag,
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0)
                ));
                fs::create_dir_all(&p).expect("create the temp dir");
                Self(p)
            }
            fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        /// An env lookup over a fixed table, the same shape the rest of the
        /// addon's tests use.
        fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
            let table: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            move |k: &str| table.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone())
        }

        #[test]
        fn weights_need_the_config_and_one_of_the_two_forms() {
            let d = TempDir::new("weights");
            // An empty directory is not a model.
            assert!(!has_weights(d.path()));
            // The config alone is not a model either.
            fs::write(d.path().join("config.json"), "{}").unwrap();
            assert!(!has_weights(d.path()));
            // A .pth is one of the two documented weight forms.
            fs::write(d.path().join("kokoro-v1_0.pth"), "").unwrap();
            assert!(has_weights(d.path()));
        }

        #[test]
        fn the_newest_snapshot_that_holds_a_model_wins() {
            let root = TempDir::new("snaps");
            let hub = root.path().join("snapshots");
            fs::create_dir_all(&hub).unwrap();
            // A snapshot with no model is skipped.
            fs::create_dir_all(hub.join("empty")).unwrap();
            assert_eq!(newest_snapshot(&hub), None);

            let older = hub.join("older");
            fs::create_dir_all(&older).unwrap();
            fs::write(older.join("config.json"), "{}").unwrap();
            fs::write(older.join("model.safetensors"), "").unwrap();
            // Distinct mtimes, or the choice below is a coin toss.
            std::thread::sleep(Duration::from_millis(50));
            let newer = hub.join("newer");
            fs::create_dir_all(&newer).unwrap();
            fs::write(newer.join("config.json"), "{}").unwrap();
            fs::write(newer.join("model.safetensors"), "").unwrap();
            assert_eq!(newest_snapshot(&hub), Some(newer));
        }

        #[test]
        fn the_explicit_dir_wins_and_a_bad_one_is_passed_over() {
            let good = TempDir::new("explicit-good");
            fs::write(good.path().join("config.json"), "{}").unwrap();
            fs::write(good.path().join("model.safetensors"), "").unwrap();
            // $LOS_KOKORO_DIR set to a model: it wins over any cache.
            let dir = good.path().to_str().unwrap().to_string();
            let pairs = [("LOS_KOKORO_DIR", dir.as_str())];
            let get = env_from(&pairs);
            assert_eq!(model_dir_in(&get), Some(good.path().to_path_buf()));

            // Set to a directory with no model: fall through to the cache, and
            // with no cache reachable, to nothing.
            let empty = TempDir::new("explicit-empty");
            let dir = empty.path().to_str().unwrap().to_string();
            let pairs = [("LOS_KOKORO_DIR", dir.as_str())];
            let get = env_from(&pairs);
            assert_eq!(model_dir_in(&get), None);
        }

        #[test]
        fn the_cache_layout_is_the_hugging_face_one() {
            let root = TempDir::new("cache");
            // XDG_CACHE_HOME is the cache root: the layout hangs straight under
            // it, so $XDG_CACHE_HOME/huggingface/hub/models--.../snapshots/<rev>.
            let snap = root
                .path()
                .join("huggingface")
                .join("hub")
                .join("models--hexgrad--Kokoro-82M")
                .join("snapshots")
                .join("abc");
            fs::create_dir_all(&snap).unwrap();
            fs::write(snap.join("config.json"), "{}").unwrap();
            fs::write(snap.join("kokoro-v1_0.pth"), "").unwrap();
            let cache = root.path().to_str().unwrap().to_string();
            let pairs = [("XDG_CACHE_HOME", cache.as_str())];
            let get = env_from(&pairs);
            assert_eq!(model_dir_in(&get), Some(snap));

            // HOME is the fallback, and it adds the .cache level.
            let home = TempDir::new("home");
            let snap2 = home
                .path()
                .join(".cache")
                .join("huggingface")
                .join("hub")
                .join("models--hexgrad--Kokoro-82M")
                .join("snapshots")
                .join("def");
            fs::create_dir_all(&snap2).unwrap();
            fs::write(snap2.join("config.json"), "{}").unwrap();
            fs::write(snap2.join("kokoro-v1_0.pth"), "").unwrap();
            let home = home.path().to_str().unwrap().to_string();
            let pairs = [("HOME", home.as_str())];
            let get = env_from(&pairs);
            assert_eq!(model_dir_in(&get), Some(snap2));
        }
    }
}

/// A build without `tts-native`: the socket path and the system TTS only.
#[cfg(not(feature = "tts-native"))]
mod native {
    /// Whether this build has the in-process path at all: no.
    pub fn available() -> bool {
        false
    }

    /// Nothing is ever loaded in process here.
    pub fn loaded() -> bool {
        false
    }

    /// Never runs: api_speak only calls it when available().
    pub fn speak(_text: &str, _voice: Option<&str>) -> Result<(), String> {
        Err("this build has no in-process Kokoro".to_string())
    }
}

// ---- the system-TTS fallback -------------------------------------------------------

/// The fallback candidates, in order (the same order bin/ai-say keeps):
/// `say` first (macOS), then espeak-ng, then espeak. Pure -- the PATH check
/// is injected so the tests can drive the selection.
fn pick_fallback(exists: &dyn Fn(&str) -> bool) -> Option<&'static str> {
    ["say", "espeak-ng", "espeak"]
        .into_iter()
        .find(|n| exists(n))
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
    let cache = get("XDG_CACHE_HOME").or_else(|| get("HOME").map(|h| format!("{h}/.cache")))?;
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
            if std::env::var("XDG_RUNTIME_DIR")
                .unwrap_or_default()
                .is_empty()
            {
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
        move |k: &str| table.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone())
    }

    #[test]
    fn wav_header_carries_the_canonical_float_pcm_fields() {
        let pcm_len = 96000;
        let h = wav_header(pcm_len);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(h[4..8].try_into().unwrap()),
            36 + pcm_len as u32
        );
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
        assert_eq!(
            u32::from_le_bytes(h[40..44].try_into().unwrap()),
            pcm_len as u32
        );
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
        assert_eq!(
            p,
            Some(PathBuf::from("/home/u/.cache/voice/audio-mode.spoke"))
        );
        // Unset, no XDG_CACHE_HOME: ~/.cache.
        let p = resolve_spoke_path(&env_from(&[("HOME", "/home/u")]));
        assert_eq!(
            p,
            Some(PathBuf::from("/home/u/.cache/voice/audio-mode.spoke"))
        );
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
