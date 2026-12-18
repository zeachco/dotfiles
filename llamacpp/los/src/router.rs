// The llama.cpp router's control surface: GET /v1/models, POST /models/load,
// POST /models/unload, GET /slots?autoload=false. Everything external arrives as
// serde_json::Value and is extracted leniently -- `status` is a dict on the
// current router but was a bare string on earlier ones, and one malformed entry
// must not kill a listing (the lesson _models.sh was written for).

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::http;

/// One model as the daemon and the TUI carry it.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
pub struct Model {
    pub id: String,
    /// loaded | sleeping | loading | unloaded | failed | ... (the router's own word)
    pub state: String,
    /// The child's resolved argv (status.args) -- where ctx, parallel, kv layout
    /// and the --model path come from. Empty for models the router has not started.
    pub args: Vec<String>,
    pub preset: String,
    pub n_ctx: Option<i64>,
    /// meta.size when the router reports it (loaded models only).
    pub meta_size: Option<u64>,
    /// total / generating / cached-context slots. None when not probed or unknown;
    /// only ever probed for models that report "loaded" (a probe on a sleeping
    /// model would RELOAD its weights -- autoload=false is the guard, not enough).
    pub slots: Option<Slots>,
    /// Bytes pinned as amdgpu GTT, read from the child's fdinfo. Linux, loaded only.
    pub gtt: u64,
    /// Weights on disk (shards summed) when meta.size is absent.
    pub bytes: u64,
    /// The card's architecture object, verbatim (input/output modalities and
    /// whatever else the router reports); None when the card carries none. The
    /// routing policy's chat-card rule and the auto card's mirrored shape hang
    /// off it.
    #[serde(default)]
    pub architecture: Option<serde_json::Value>,
    /// card.context_length: the model's context pool, not the per-slot figure
    /// (that is `per_slot_context` over the child's args).
    #[serde(default)]
    pub context_length: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct Slots {
    pub total: usize,
    pub busy: usize,
    pub cached: usize,
}

pub fn state_value(entry: &serde_json::Value) -> Option<String> {
    let st = entry.get("status")?;
    if let Some(v) = st.get("value").and_then(|v| v.as_str()) {
        return Some(v.to_string());
    }
    st.as_str().map(|s| s.to_string())
}

/// What counts as resident anywhere on the box: loaded (running), loading (on
/// the way in) or sleeping (weights released, the first request wakes it). The
/// daemon's resident snapshot, `los models --resident`, `los drain`,
/// `los snapshot` and the replay all agree on this one list -- a view that
/// spelled it out on its own could drift from the file the replay reads.
pub fn is_resident(state: &str) -> bool {
    matches!(state, "loaded" | "loading" | "sleeping")
}

/// GET /v1/models -> the raw data entries, ids in router order.
pub fn list(url: &str, timeout: Duration) -> Option<Vec<serde_json::Value>> {
    let resp = http::request("GET", &format!("{url}/v1/models"), None, timeout).ok()?;
    if !resp.ok() {
        return None;
    }
    let body: serde_json::Value = serde_json::from_str(&resp.body).ok()?;
    body.get("data")?.as_array().cloned()
}

/// The same list, shaped. Slots/gtt are filled by the caller's parallel pass.
pub fn models(url: &str, timeout: Duration) -> Option<Vec<Model>> {
    let data = list(url, timeout)?;
    let mut out = Vec::with_capacity(data.len());
    for entry in data {
        let Some(id) = entry.get("id").and_then(|v| v.as_str()) else {
            continue; // an entry without a string id is skipped, never fatal
        };
        let st = entry.get("status").cloned().unwrap_or_default();
        let args = st
            .get("args")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let preset = st.get("preset").and_then(|p| p.as_str()).unwrap_or("").to_string();
        let meta = entry.get("meta");
        out.push(Model {
            id: id.to_string(),
            state: state_value(&entry).unwrap_or_else(|| "unknown".into()),
            args,
            preset,
            n_ctx: meta.and_then(|m| m.get("n_ctx")).and_then(|v| v.as_i64()),
            meta_size: meta.and_then(|m| m.get("size")).and_then(|v| v.as_u64()),
            slots: None,
            gtt: 0,
            bytes: 0,
            architecture: entry.get("architecture").cloned(),
            context_length: entry.get("context_length").and_then(|v| v.as_i64()),
        });
    }
    Some(out)
}

/// (total, busy, cached) for one model, or None when the router says no.
/// autoload=false is load-bearing: a model can unload between the /v1/models
/// snapshot and this call, and without it asking for slots would RELOAD it --
/// a 91 GiB load triggered by merely opening the TUI.
pub fn probe_slots(url: &str, model_id: &str, timeout: Duration) -> Option<Slots> {
    let q = urlencode(model_id);
    let resp = http::request("GET", &format!("{url}/slots?model={q}&autoload=false"), None, timeout).ok()?;
    if !resp.ok() {
        return None;
    }
    let data: serde_json::Value = serde_json::from_str(&resp.body).ok()?;
    let arr = data.as_array()?;
    Some(Slots {
        total: arr.len(),
        busy: arr.iter().filter(|s| s.get("is_processing").and_then(|v| v.as_bool()) == Some(true)).count(),
        cached: arr.iter().filter(|s| s.get("n_prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0) > 0).count(),
    })
}

pub(crate) fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// POST /models/load. The router answers a load for an already-loading/loaded
/// model with a non-2xx, so the status is not the verdict -- wait_loaded is.
/// Only a connection failure is an error here.
pub fn load(url: &str, model_id: &str, timeout: Duration) -> Result<(), String> {
    // escape() already quotes the id (serde_json::to_string), so the body takes
    // it as the value as-is: {"model":"<id>"}.
    let body = format!(r#"{{"model":{}}}"#, escape(model_id));
    match http::request("POST", &format!("{url}/models/load"), Some(&body), timeout) {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("{url} did not answer: {e}")),
    }
}

/// POST /models/unload. Unlike load, this one reports its verdict in the status.
pub fn unload(url: &str, model_id: &str, timeout: Duration) -> Result<(), String> {
    let body = format!(r#"{{"model":{}}}"#, escape(model_id));
    let resp = http::request("POST", &format!("{url}/models/unload"), Some(&body), timeout)
        .map_err(|e| format!("{url} did not answer: {e}"))?;
    if resp.ok() {
        Ok(())
    } else {
        Err(format!("router refused unload (HTTP {}): {}", resp.status, resp.body.trim()))
    }
}

fn escape(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

/// Poll until the model reports loaded (or sleeping -- resident but released,
/// which the first request wakes), the way los-load did: every 5 s for up to 10
/// minutes. Returns the final state.
pub fn wait_loaded(url: &str, model_id: &str, timeout: Duration) -> Result<String, String> {
    let start = Instant::now();
    let mut last = String::new();
    let mut tries = 0u32;
    while start.elapsed() < Duration::from_secs(600) {
        tries += 1;
        let state = models(url, timeout)
            .and_then(|ms| ms.into_iter().find(|m| m.id == model_id).map(|m| m.state));
        match state.as_deref() {
            Some("loaded") => return Ok("loaded".into()),
            Some("sleeping") => return Ok("sleeping".into()),
            Some(s) => last = s.to_string(),
            None => {
                if tries > 3 {
                    return Err("the router stopped answering /v1/models -- see: journalctl --user -u llama-router.service -n 50".to_string());
                }
            }
        }
        // failed/unloaded only end the wait after a few polls: a load that has not
        // started yet can report either, and the verdict must not be a race.
        if (last == "failed" || last == "unloaded") && tries > 3 {
            return Err(format!("status '{last}' -- see: journalctl --user -u llama-router.service -n 50"));
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    Err(format!("timed out waiting for {model_id}"))
}

/// The --model path out of a child's argv, and the weights it names on disk:
/// sharded models name siblings -00001-of-0000N.gguf; those are summed, else the
/// file itself. 0 when unknown.
pub fn weights_bytes(args: &[String]) -> u64 {
    let Some(pos) = args.iter().position(|a| a == "--model") else {
        return 0;
    };
    let Some(path) = args.get(pos + 1) else { return 0 };
    let p = std::path::Path::new(path);
    if !p.exists() {
        return 0;
    }
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !name.contains("-of-") {
        return std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    }
    // Sharded: "<stem>-00001-of-0000N.gguf". Everything before "-of-" is the stem,
    // which may itself contain dashes (Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf).
    let stem = name.split("-of-").next().unwrap_or("");
    let dir = p.parent().unwrap_or(std::path::Path::new("."));
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            if fname.starts_with(stem) && fname.contains("-of-") && fname.ends_with(".gguf") {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

/// Value of `flag` in the child's resolved argv, or None.
pub fn arg<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let pos = args.iter().position(|a| a == flag)?;
    args.get(pos + 1).map(|s| s.as_str())
}

/// The value of one flag in a router args array, `--flag value` OR
/// `--flag=value`: the rule the autorouter's consumers (llamacpp-sync, pi's
/// llamacpp-discover) all agree on.
pub fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let prefix = format!("{flag}=");
    let pos = args.iter().position(|a| a == flag || a.starts_with(&prefix))?;
    let a = &args[pos];
    // `--flag=value`: the part after the first "="; `--flag value`: the next arg.
    match a.strip_prefix(&prefix) {
        Some(v) => Some(v),
        None => args.get(pos + 1).map(|s| s.as_str()),
    }
}

/// The context one conversation actually gets, not the pool size: --ctx-size,
/// capped by --kv-unified-per-slot, then (without --kv-unified) split across
/// the --parallel children. The same rule bin/llamacpp-sync, pi's
/// llamacpp-discover and the old node autorouter agreed on, so all three
/// consumers read a card the same way.
pub fn per_slot_context(args: &[String]) -> Option<i64> {
    let find = |flag: &str| arg_value(args, flag);
    let as_int = |v: Option<&str>| v.and_then(|s| s.parse::<i64>().ok()).filter(|n| *n > 0);
    let mut ctx = as_int(find("--ctx-size"))?;
    if let Some(cap) = as_int(find("--kv-unified-per-slot")) {
        ctx = ctx.min(cap);
    }
    if args.iter().any(|a| a == "--kv-unified" || a == "-kvu") {
        return Some(ctx);
    }
    match as_int(find("--parallel")).or_else(|| as_int(find("-np"))) {
        Some(n) => Some((ctx / n).max(1)),
        None => Some(ctx),
    }
}

/// The routing policy's chat-card rule: the card carries an architecture with
/// output modalities, and none of them is "decisions" (a decisions model is
/// not a chat target). A card without the field -- or without the modalities
/// list inside it -- is NOT a chat card.
pub fn is_chat_card(m: &Model) -> bool {
    let Some(arch) = &m.architecture else { return false };
    match arch.get("output_modalities").and_then(|v| v.as_array()) {
        Some(modalities) => !modalities.iter().any(|x| x.as_str() == Some("decisions")),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_resident_vocabulary() {
        assert!(is_resident("loaded"));
        assert!(is_resident("loading"));
        assert!(is_resident("sleeping"));
        assert!(!is_resident("unloaded"));
        assert!(!is_resident("failed"));
        assert!(!is_resident(""));
    }
}
