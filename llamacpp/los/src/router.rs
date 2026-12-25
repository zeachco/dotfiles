// The llama.cpp router's control surface: GET /v1/models, POST /models/load,
// POST /models/unload, GET /slots?autoload=false. Everything external arrives as
// serde_json::Value and is extracted leniently -- `status` is a dict on the
// current router but was a bare string on earlier ones, and one malformed entry
// must not kill a listing (the lesson _models.sh was written for).

use std::collections::BTreeMap;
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

impl Model {
    /// Loaded AND at least one slot busy: a request is in flight. Unknown slots
    /// count as NOT generating (the views and the delete guard use this: a
    /// model the router never reported slots for must not block the view).
    pub fn is_generating(&self) -> bool {
        self.state == "loaded" && self.slots.map(|s| s.busy > 0).unwrap_or(false)
    }

    /// The conservative twin of `is_generating`: unknown slots count as BUSY.
    /// The drain plan uses this, because unloading a model that might still be
    /// serving costs a request, while keeping one loaded costs only memory.
    pub fn maybe_generating(&self) -> bool {
        self.slots.map(|s| s.busy > 0).unwrap_or(true)
    }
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

/// What can be routed to right now: loaded (running) or sleeping (the first
/// request wakes it). A `loading` model is resident but not routable yet --
/// requests sent to it would queue behind the load -- which is why the proxy
/// spells its own check out instead of reusing `is_resident`.
pub fn is_routable(state: &str) -> bool {
    matches!(state, "loaded" | "sleeping")
}

/// The live decoded-token count of one model's busy slots, summed: the
/// per-slot `n_decoded`, which advances DURING generation. The prometheus
/// counters do not -- llama.cpp flushes them when a slot is released, so a
/// request's tokens only appear after it ends. This is the rate source while
/// a model generates. None when the router says no; autoload=false is
/// load-bearing, as in probe_slots.
pub fn live_decoded(url: &str, model_id: &str, timeout: Duration) -> Option<u64> {
    let q = urlencode(model_id);
    let resp = http::request(
        "GET",
        &format!("{url}/slots?model={q}&autoload=false"),
        None,
        timeout,
    )
    .ok()?;
    if !resp.ok() {
        return None;
    }
    let data: serde_json::Value = serde_json::from_str(&resp.body).ok()?;
    let arr = data.as_array()?;
    let mut sum = 0u64;
    for s in arr {
        if s.get("is_processing").and_then(|v| v.as_bool()) != Some(true) {
            continue;
        }
        if let Some(tokens) = s.get("next_token").and_then(|v| v.as_array()) {
            for t in tokens {
                sum += t.get("n_decoded").and_then(|v| v.as_u64()).unwrap_or(0);
            }
        }
    }
    Some(sum)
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
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let preset = st
            .get("preset")
            .and_then(|p| p.as_str())
            .unwrap_or("")
            .to_string();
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
    let resp = http::request(
        "GET",
        &format!("{url}/slots?model={q}&autoload=false"),
        None,
        timeout,
    )
    .ok()?;
    if !resp.ok() {
        return None;
    }
    let data: serde_json::Value = serde_json::from_str(&resp.body).ok()?;
    let arr = data.as_array()?;
    Some(Slots {
        total: arr.len(),
        busy: arr
            .iter()
            .filter(|s| s.get("is_processing").and_then(|v| v.as_bool()) == Some(true))
            .count(),
        cached: arr
            .iter()
            .filter(|s| {
                s.get("n_prompt_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
                    > 0
            })
            .count(),
    })
}

pub(crate) fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The need of a model for a load: the measured footprint when it has one,
/// else the weights on disk -- the same rule the replay gate uses (restore.rs).
pub fn need_of(m: &Model, measured: &BTreeMap<String, u64>) -> u64 {
    measured.get(&m.id).copied().unwrap_or(0).max(m.bytes)
}

/// One model in a load plan's unload set.
#[derive(Clone, Debug, PartialEq)]
pub struct Unload {
    pub id: String,
    /// Bytes the unload frees: the GTT pin, else the measured footprint.
    pub freed: u64,
    /// True when a slot is generating (or the slot state is unknown): the
    /// unload kills the request in flight, so the caller must confirm it.
    pub generating: bool,
}

/// The unload set that makes a load fit -- the proposal behind "does NOT fit".
#[derive(Clone, Debug)]
pub struct LoadPlan {
    /// Bytes the load needs (measured when known, else the weights on disk).
    pub need: u64,
    /// Free GTT at planning time.
    pub free: u64,
    /// The unload set, in unload order (see `load_plan`).
    pub unload: Vec<Unload>,
    /// Bytes the set frees: the sum of `unload[].freed`.
    pub freed: u64,
    /// Loaded models that stay.
    pub stays: Vec<String>,
}

/// The unload set that makes a load fit, computed from the same snapshot the
/// fit verdict reads. None means "no proposal": the load fits as-is, its need
/// or the free memory is unknown (no verdict to act on), it is already
/// resident, nothing is loaded to free, or unloading EVERY loaded model still
/// would not make it fit -- the caller keeps the plain load and its error.
///
/// The set is greedy, biggest pin first: fewest models unloaded is least
/// disruption. Idle models (no busy slot) lead; a generating model joins only
/// when the idle ones do not cover the need, and carries `generating: true` so
/// the caller confirms it explicitly. A model whose slots are unknown counts as
/// generating: an unload that might kill a request needs the same confirmation.
pub fn load_plan(
    models: &[Model],
    free_gtt: Option<u64>,
    measured: &BTreeMap<String, u64>,
    id: &str,
) -> Option<LoadPlan> {
    let Some(free) = free_gtt else {
        return None; // no GTT to reason about (macOS, or the sysfs is gone)
    };
    let target = models.iter().find(|m| m.id == id)?;
    if is_resident(&target.state) {
        return None; // resident: there is nothing to free for it
    }
    let need = need_of(target, measured);
    if need == 0 || need <= free {
        return None; // unknown need, or it fits as-is
    }
    let loaded: Vec<&Model> = models
        .iter()
        .filter(|m| m.state == "loaded" && m.id != id)
        .collect();
    if loaded.is_empty() {
        return None; // nothing to unload
    }
    // What an unload frees: the GTT pin, else the measured footprint. A model
    // with neither has no figure to promise, and stays out of the set.
    let pin = |m: &Model| m.gtt.max(measured.get(&m.id).copied().unwrap_or(0));
    let generating = Model::maybe_generating;
    // Idle first, biggest pin first; generating models last, same order.
    let mut candidates: Vec<&&Model> = loaded.iter().collect();
    candidates.sort_by(|a, b| {
        generating(a)
            .cmp(&generating(b))
            .then_with(|| pin(b).cmp(&pin(a)))
    });
    let shortfall = need - free;
    let mut unload = Vec::new();
    let mut freed = 0u64;
    for m in candidates {
        let f = pin(m);
        if f == 0 {
            continue;
        }
        unload.push(Unload {
            id: m.id.clone(),
            freed: f,
            generating: generating(m),
        });
        freed += f;
        if freed >= shortfall {
            break;
        }
    }
    if freed < shortfall {
        return None; // even every loaded model would not make it fit
    }
    let unload_ids: Vec<&str> = unload.iter().map(|u| u.id.as_str()).collect();
    let stays = loaded
        .iter()
        .filter(|m| !unload_ids.contains(&m.id.as_str()))
        .map(|m| m.id.clone())
        .collect();
    Some(LoadPlan {
        need,
        free,
        unload,
        freed,
        stays,
    })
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
    let resp = http::request(
        "POST",
        &format!("{url}/models/unload"),
        Some(&body),
        timeout,
    )
    .map_err(|e| format!("{url} did not answer: {e}"))?;
    if resp.ok() {
        Ok(())
    } else {
        Err(format!(
            "router refused unload (HTTP {}): {}",
            resp.status,
            resp.body.trim()
        ))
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
            return Err(format!(
                "status '{last}' -- see: journalctl --user -u llama-router.service -n 50"
            ));
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    Err(format!("timed out waiting for {model_id}"))
}

/// The stem of a sharded GGUF name: everything before the "-0000I-of-0000N"
/// shard index. "Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf" ->
/// "Qwen4-35B-A3B-Q4_K_M". The index is five digits; a name whose part before
/// "-of-" carries no such index falls back to that whole part.
///
/// Dropping only at "-of-" (what this used to do) leaves the index ON the stem
/// ("...-Q4_K_M-00001"), and the sibling filter then matches nothing but the
/// file itself: a 33 GiB shard family read as 10 MiB.
fn shard_stem(name: &str) -> &str {
    let before = name.split("-of-").next().unwrap_or("");
    match before.rsplit_once('-') {
        Some((stem, idx))
            if idx.len() == 5 && idx.chars().all(|c| c.is_ascii_digit()) && !stem.is_empty() =>
        {
            stem
        }
        _ => before,
    }
}

/// The --model path out of a child's argv, and the weights it names on disk:
/// sharded models name siblings -00001-of-0000N.gguf; those are summed, else the
/// file itself. 0 when unknown.
pub fn weights_bytes(args: &[String]) -> u64 {
    let Some(pos) = args.iter().position(|a| a == "--model") else {
        return 0;
    };
    let Some(path) = args.get(pos + 1) else {
        return 0;
    };
    let p = std::path::Path::new(path);
    if !p.exists() {
        return 0;
    }
    let name = p
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if !name.contains("-of-") {
        return std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    }
    // Sharded: "<stem>-00001-of-0000N.gguf". The stem is everything before the
    // shard index (see shard_stem), which may itself contain dashes.
    let stem = shard_stem(&name);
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

/// The files a model owns on disk, resolved from the card's `--model` path.
/// Three shapes, the rules in the order they fire:
///
///   * the file's stem equals the id: a single top-level file -- the router
///     gives such a file its stem as the id, so the file IS the model. This
///     rule runs first on purpose: it is what keeps a model whose id happens
///     to match the models directory's own name from deleting that directory.
///   * the parent directory is named after the id: a directory model -- every
///     file inside belongs to it (shards, mmproj, .provenance), and the
///     directory itself is the last entry.
///   * a sharded file (-00001-of-0000N): every sibling with the same stem.
///
/// Empty when the args carry no --model or the path is gone. Entries sorted.
pub fn model_files(args: &[String], id: &str) -> Vec<std::path::PathBuf> {
    let Some(path) = arg(args, "--model") else {
        return Vec::new();
    };
    let p = std::path::Path::new(path);
    if !p.exists() {
        return Vec::new();
    }
    let name = p
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let stem = name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(name.as_str());
    if stem == id {
        return vec![p.to_path_buf()];
    }
    let parent_is_id = p
        .parent()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .is_some_and(|n| n == id);
    if parent_is_id {
        // The model directory is the PARENT of --model (the path names the main
        // weights file inside it), so the listing and the removal target that.
        let dir = p.parent().unwrap_or(p);
        let mut out: Vec<_> = std::fs::read_dir(dir)
            .map(|rd| rd.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        out.sort();
        out.push(dir.to_path_buf());
        return out;
    }
    if name.contains("-of-") {
        let stem = shard_stem(&name);
        let dir = p.parent().unwrap_or(std::path::Path::new("."));
        let mut out: Vec<_> = std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|f| {
                        let n = f
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        n.starts_with(stem) && n.contains("-of-") && n.ends_with(".gguf")
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        return out;
    }
    vec![p.to_path_buf()]
}

/// The bytes the files of `model_files` occupy right now (0 when none exist):
/// what deleting the model frees, on disk.
pub fn model_files_bytes(args: &[String], id: &str) -> u64 {
    model_files(args, id)
        .iter()
        .filter(|f| !f.is_dir())
        .map(|f| std::fs::metadata(f).map(|m| m.len()).unwrap_or(0))
        .sum()
}

/// Delete a model's files (see `model_files`) and return the bytes freed.
/// Nothing to delete is Ok(0), not an error: the files may be gone already
/// (a retried delete), and the caller's preset-section cleanup still has work.
/// A real I/O failure is an Err saying what is already gone.
pub fn delete_model_files(args: &[String], id: &str) -> Result<u64, String> {
    let files = model_files(args, id);
    if files.is_empty() {
        return Ok(0);
    }
    let mut freed = 0u64;
    for f in &files {
        if f.is_dir() {
            // The model directory, last: its files are gone by now.
            std::fs::remove_dir(f)
                .map_err(|e| format!("could not remove the directory {} ({e}); its files are gone, {freed} bytes freed", f.display()))?;
            continue;
        }
        let len = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
        std::fs::remove_file(f)
            .map_err(|e| format!("{}: {e} ({freed} bytes already freed)", f.display()))?;
        freed += len;
    }
    Ok(freed)
}

/// The delete steps for a client without the daemon (the TUI's direct read,
/// `los delete` with LOS_URL): unload a resident model first -- a busy model
/// refuses the unload, and that refusal is the delete's refusal -- then delete
/// its files, then ask the router to rescan so the id leaves its list.
///
/// `with_preset` removes the model's section from the LOCAL preset ini: the
/// router lists every section even without a file, so the section must go or
/// the id stays served. Only the local router's delete sets it -- an override
/// URL names a remote box whose ini is not this box's.
pub fn delete_model(url: &str, id: &str, with_preset: bool) -> Result<u64, String> {
    let ms = models(url, Duration::from_secs(5))
        .ok_or_else(|| format!("{url} did not answer /v1/models"))?;
    let m = ms
        .iter()
        .find(|m| m.id == id)
        .ok_or_else(|| format!("the router does not serve {id}"))?;
    if is_resident(&m.state) {
        // Deleting a file under a running child would leave the router holding
        // a deleted inode, so the child goes first.
        unload(url, id, Duration::from_secs(30))
            .map_err(|e| format!("unload failed ({e}) -- nothing deleted"))?;
    }
    let freed = delete_model_files(&m.args, id)?;
    if with_preset && let Err(e) = crate::config::remove_preset_section(id) {
        // The files are gone but the section would keep the id served: say so.
        return Err(format!(
            "{freed} bytes freed, but the preset ini edit failed: {e}"
        ));
    }
    // Best effort: the router drops the id on the rescan; a failure here
    // leaves a stale card until the next rescan or restart.
    let _ = reload(url, Duration::from_secs(15));
    Ok(freed)
}

/// GET /v1/models?reload=1: the router rescans its sources -- it adds what is
/// new and drops what is gone (server-models.cpp). Best effort by contract.
pub fn reload(url: &str, timeout: Duration) -> Result<(), String> {
    let resp = http::request("GET", &format!("{url}/v1/models?reload=1"), None, timeout)
        .map_err(|e| format!("{url} did not answer: {e}"))?;
    if resp.ok() {
        Ok(())
    } else {
        Err(format!(
            "the reload was refused (HTTP {}): {}",
            resp.status,
            resp.body.trim()
        ))
    }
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
    let pos = args
        .iter()
        .position(|a| a == flag || a.starts_with(&prefix))?;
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
    let Some(arch) = &m.architecture else {
        return false;
    };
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

    #[test]
    fn the_routable_vocabulary() {
        assert!(is_routable("loaded"));
        assert!(is_routable("sleeping"));
        // Resident but not routable yet.
        assert!(!is_routable("loading"));
        assert!(!is_routable("unloaded"));
        assert!(!is_routable("failed"));
        assert!(!is_routable(""));
    }

    #[test]
    fn the_generating_vocabulary() {
        let slots = |busy: usize| {
            Some(Slots {
                total: 4,
                busy,
                cached: 0,
            })
        };
        let model = |state: &str, s: Option<Slots>| Model {
            id: "m".into(),
            state: state.into(),
            args: vec![],
            preset: String::new(),
            n_ctx: None,
            meta_size: None,
            slots: s,
            gtt: 0,
            bytes: 0,
            architecture: None,
            context_length: None,
        };
        // is_generating: loaded + busy slots only; unknown slots do not block.
        assert!(model("loaded", slots(1)).is_generating());
        assert!(!model("loaded", slots(0)).is_generating());
        assert!(!model("loaded", None).is_generating());
        assert!(!model("sleeping", slots(1)).is_generating());
        // maybe_generating: unknown slots count as busy (conservative).
        assert!(model("loaded", slots(1)).maybe_generating());
        assert!(!model("loaded", slots(0)).maybe_generating());
        assert!(model("loaded", None).maybe_generating());
        assert!(model("sleeping", None).maybe_generating());
    }

    /// A throwaway tree the model_files tests build and take down.
    fn tree(name: &str) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("los-model-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn args_for(path: &std::path::Path) -> Vec<String> {
        vec!["--model".into(), path.to_string_lossy().into_owned()]
    }

    #[test]
    fn single_sharded_and_directory_models_resolve_to_their_files() {
        let root = tree("resolve");
        // A single top-level file: the id is the stem, the file is the model.
        std::fs::write(root.join("single.gguf"), b"x").unwrap();
        assert_eq!(
            model_files(&args_for(&root.join("single.gguf")), "single"),
            vec![root.join("single.gguf")]
        );
        // A sharded file flat in the dir: every sibling with the stem.
        std::fs::write(root.join("flat-00001-of-00002.gguf"), b"x").unwrap();
        std::fs::write(root.join("flat-00002-of-00002.gguf"), b"x").unwrap();
        std::fs::write(root.join("other-00003-of-00009.gguf"), b"x").unwrap(); // other family, stays
        let mut shards = model_files(&args_for(&root.join("flat-00001-of-00002.gguf")), "flat");
        shards.sort();
        assert_eq!(
            shards,
            vec![
                root.join("flat-00001-of-00002.gguf"),
                root.join("flat-00002-of-00002.gguf")
            ]
        );
        // A directory model: everything inside, the directory itself last.
        std::fs::create_dir_all(root.join("dirmodel")).unwrap();
        std::fs::write(root.join("dirmodel/main.gguf"), b"xx").unwrap();
        std::fs::write(root.join("dirmodel/mmproj.gguf"), b"yyy").unwrap();
        let files = model_files(&args_for(&root.join("dirmodel/main.gguf")), "dirmodel");
        assert_eq!(
            files,
            vec![
                root.join("dirmodel/main.gguf"),
                root.join("dirmodel/mmproj.gguf"),
                root.join("dirmodel")
            ]
        );
        // The stem rule runs first: an id equal to the file's stem deletes the
        // file, never a parent directory that happens to carry the same name.
        std::fs::write(root.join("llama.gguf"), b"x").unwrap();
        assert_eq!(
            model_files(&args_for(&root.join("llama.gguf")), "llama"),
            vec![root.join("llama.gguf")]
        );
        // No --model, or a gone path: nothing to delete.
        assert!(model_files(&[], "single").is_empty());
        assert!(model_files(&args_for(&root.join("gone.gguf")), "gone").is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn shard_stem_drops_the_five_digit_index() {
        assert_eq!(
            shard_stem("Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf"),
            "Qwen4-35B-A3B-Q4_K_M"
        );
        assert_eq!(shard_stem("flat-00002-of-00002.gguf"), "flat");
        // A stem that itself ends in digits keeps them: only the shard index goes.
        assert_eq!(shard_stem("foo-12345-00001-of-00002.gguf"), "foo-12345");
        // No shard index: the whole part before "-of-" stays.
        assert_eq!(shard_stem("odd-of-1.gguf"), "odd");
    }

    #[test]
    fn weights_bytes_sums_the_whole_shard_family() {
        // The old stem kept the "-00001" index, so the sibling filter matched
        // nothing: a shard family read as its first shard alone.
        let root = tree("weights");
        std::fs::write(root.join("fam-00001-of-00002.gguf"), vec![0u8; 100]).unwrap();
        std::fs::write(root.join("fam-00002-of-00002.gguf"), vec![0u8; 250]).unwrap();
        std::fs::write(root.join("other-00001-of-00002.gguf"), vec![0u8; 999]).unwrap();
        let args = vec![
            "--model".into(),
            root.join("fam-00001-of-00002.gguf")
                .to_string_lossy()
                .into_owned(),
        ];
        assert_eq!(weights_bytes(&args), 350);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_removes_the_files_and_counts_the_bytes() {
        let root = tree("delete");
        std::fs::write(root.join("single.gguf"), vec![0u8; 10]).unwrap();
        let freed = delete_model_files(&args_for(&root.join("single.gguf")), "single").unwrap();
        assert_eq!(freed, 10);
        assert!(!root.join("single.gguf").exists());

        std::fs::create_dir_all(root.join("dirmodel")).unwrap();
        std::fs::write(root.join("dirmodel/main.gguf"), vec![0u8; 4]).unwrap();
        std::fs::write(root.join("dirmodel/mmproj.gguf"), vec![0u8; 6]).unwrap();
        let freed =
            delete_model_files(&args_for(&root.join("dirmodel/main.gguf")), "dirmodel").unwrap();
        assert_eq!(freed, 10);
        assert!(!root.join("dirmodel").exists());

        // Nothing to delete is Ok(0), not an error: the files may be gone
        // already (a retried delete), and the caller's preset cleanup still
        // has work.
        assert_eq!(
            delete_model_files(&args_for(&root.join("gone.gguf")), "gone").unwrap(),
            0
        );
        std::fs::remove_dir_all(&root).ok();
    }

    // ---- the load plan (the "does NOT fit" proposal) -------------------------

    const GIB: u64 = 1 << 30;

    fn plan_model(id: &str, state: &str, gtt: u64, busy: Option<usize>, total: usize) -> Model {
        Model {
            id: id.into(),
            state: state.into(),
            gtt,
            slots: busy.map(|busy| Slots {
                total,
                busy,
                cached: 0,
            }),
            ..Default::default()
        }
    }

    fn measured(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn need_is_the_measured_footprint_or_the_weights() {
        let m = measured(&[("a", 10 * GIB)]);
        let mut with_bytes = plan_model("a", "unloaded", 0, None, 0);
        with_bytes.bytes = 4 * GIB;
        // The measured figure wins over the weights on disk.
        assert_eq!(need_of(&with_bytes, &m), 10 * GIB);
        // No measurement: the weights on disk.
        let mut unmeasured = plan_model("b", "unloaded", 0, None, 0);
        unmeasured.bytes = 6 * GIB;
        assert_eq!(need_of(&unmeasured, &m), 6 * GIB);
        // Neither: unknown.
        assert_eq!(need_of(&plan_model("c", "unloaded", 0, None, 0), &m), 0);
    }

    #[test]
    fn a_load_that_fits_has_no_plan() {
        let models = vec![plan_model("idle", "loaded", 8 * GIB, Some(0), 4)];
        // The target fits as-is: no proposal.
        assert!(
            load_plan(
                &models,
                Some(30 * GIB),
                &measured(&[("big", 10 * GIB)]),
                "big"
            )
            .is_none()
        );
        // No free figure at all (macOS): no verdict to act on.
        assert!(load_plan(&models, None, &measured(&[("big", 100 * GIB)]), "big").is_none());
        // Unknown need: no proposal.
        assert!(load_plan(&models, Some(0), &measured(&[]), "big").is_none());
        // Nothing loaded to free (the target itself is not a candidate).
        let solo = vec![plan_model("big", "unloaded", 0, None, 0)];
        assert!(load_plan(&solo, Some(0), &measured(&[("big", 100 * GIB)]), "big").is_none());
        // The target is already resident: nothing to free for it.
        let resident = vec![plan_model("big", "loaded", 0, Some(0), 4)];
        assert!(load_plan(&resident, Some(0), &measured(&[]), "big").is_none());
    }

    #[test]
    fn the_biggest_idle_model_first_covers_with_one_unload() {
        let models = vec![
            plan_model("target", "unloaded", 0, None, 0),
            plan_model("small", "loaded", 4 * GIB, Some(0), 4),
            plan_model("big", "loaded", 20 * GIB, Some(0), 8),
            plan_model("mid", "loaded", 10 * GIB, Some(0), 4),
        ];
        // Need 30, free 10: the shortfall is 20, and "big" alone covers it --
        // fewest models unloaded is least disruption.
        let plan = load_plan(
            &models,
            Some(10 * GIB),
            &measured(&[("target", 30 * GIB)]),
            "target",
        )
        .unwrap();
        assert_eq!(
            plan.unload
                .iter()
                .map(|u| u.id.as_str())
                .collect::<Vec<_>>(),
            vec!["big"]
        );
        assert_eq!(plan.freed, 20 * GIB);
        // Stays in the router's list order.
        assert_eq!(plan.stays, vec!["small", "mid"]);
        assert!(plan.unload.iter().all(|u| !u.generating));
    }

    #[test]
    fn idle_models_first_then_generating_when_the_idle_ones_do_not_cover() {
        let models = vec![
            plan_model("target", "unloaded", 0, None, 0),
            plan_model("gen", "loaded", 30 * GIB, Some(2), 8),
            plan_model("idle", "loaded", 10 * GIB, Some(0), 4),
        ];
        // Need 40, free 5: the shortfall is 35. The idle model alone (10) does
        // not cover; the generating one joins, flagged.
        let plan = load_plan(
            &models,
            Some(5 * GIB),
            &measured(&[("target", 40 * GIB)]),
            "target",
        )
        .unwrap();
        let ids: Vec<&str> = plan.unload.iter().map(|u| u.id.as_str()).collect();
        assert_eq!(ids, vec!["idle", "gen"]);
        assert!(plan.unload[1].generating);
        assert!(!plan.unload[0].generating);
        assert!(plan.stays.is_empty());
    }

    #[test]
    fn a_model_with_unknown_slots_counts_as_generating() {
        let models = vec![
            plan_model("target", "unloaded", 0, None, 0),
            plan_model("probe-failed", "loaded", 30 * GIB, None, 0),
        ];
        // The slot probe failed: the unload might kill a request, so it needs
        // the same explicit confirmation as a generating one.
        let plan = load_plan(
            &models,
            Some(0),
            &measured(&[("target", 30 * GIB)]),
            "target",
        )
        .unwrap();
        assert_eq!(plan.unload.len(), 1);
        assert!(plan.unload[0].generating);
    }

    #[test]
    fn unloading_every_loaded_model_still_not_enough_has_no_plan() {
        let models = vec![
            plan_model("target", "unloaded", 0, None, 0),
            plan_model("a", "loaded", 5 * GIB, Some(0), 4),
            plan_model("b", "loaded", 5 * GIB, Some(1), 4),
            // Sleeping holds no GTT: it is not a candidate.
            plan_model("asleep", "sleeping", 0, None, 0),
        ];
        // Need 50, free 5: even both loaded models (10) fall short -- the
        // caller keeps the plain load and its error.
        assert!(
            load_plan(
                &models,
                Some(5 * GIB),
                &measured(&[("target", 50 * GIB)]),
                "target"
            )
            .is_none()
        );
    }

    #[test]
    fn a_model_with_no_figure_stays_out_of_the_set() {
        let models = vec![
            plan_model("target", "unloaded", 0, None, 0),
            plan_model("no-figure", "loaded", 0, Some(0), 4),
            plan_model("pinned", "loaded", 30 * GIB, Some(0), 8),
        ];
        // The unloadable one has no pin and no measurement: it frees nothing
        // we can promise, so it stays and the pinned one carries the plan.
        let plan = load_plan(
            &models,
            Some(0),
            &measured(&[("target", 30 * GIB)]),
            "target",
        )
        .unwrap();
        assert_eq!(
            plan.unload
                .iter()
                .map(|u| u.id.as_str())
                .collect::<Vec<_>>(),
            vec!["pinned"]
        );
        assert!(plan.stays.contains(&"no-figure".to_string()));
    }
}
