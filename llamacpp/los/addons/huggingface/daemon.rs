// The daemon side of the huggingface addon: the control-API surface and the
// download job (specs/huggingface.md). No TUI types and no ratatui: the TUI
// talks to this through the control API's JSON, like every `los` client.
//
// Network goes through `curl` (the same tool the fetch scripts and proxy.rs
// use): the crate has no TLS client and needs none. One download job at a
// time, on a thread the addon owns; `stop` cancels it and joins it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::addons::HardwareAddon;
use crate::model_presets::{self, ModelProfile, Overhead, PresetKind, Resources};
use crate::{api, config, router};

use super::domain::{self, Job, Selection};

/// How long one HuggingFace API call may take.
const API_MAX_SECS: &str = "15";
/// The GGUF header prefix read for the KV estimate: the metadata keys sit
/// before the tokenizer arrays, well inside the first 256 KiB.
const HEAD_RANGE: &str = "0-262143";
/// How often the download poll reads the output file's size.
const PROGRESS_POLL: Duration = Duration::from_millis(200);

pub struct HuggingFaceAddon {
    state: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct State {
    /// The running job, or the last one that settled.
    job: Option<Job>,
}

impl HuggingFaceAddon {
    pub fn new() -> HuggingFaceAddon {
        HuggingFaceAddon {
            state: Arc::new(Mutex::new(State::default())),
            cancel: Arc::new(AtomicBool::new(false)),
            thread: Mutex::new(None),
        }
    }

    fn api_reply(&self, req: &Value) -> Value {
        match req.get("action").and_then(|v| v.as_str()).unwrap_or("") {
            "search" => self.api_search(req),
            "details" => self.api_details(req),
            "download" => self.api_download(req),
            "job" => self.api_job(),
            "cancel" => self.api_cancel(),
            other => api::error_reply(format!("unknown huggingface action: {other}")),
        }
    }

    /// Search HuggingFace for GGUF repos. The query must have more than 3
    /// characters (the TUI's rule, enforced here too).
    fn api_search(&self, req: &Value) -> Value {
        let q = req.get("q").and_then(|v| v.as_str()).unwrap_or("").trim();
        if q.chars().count() < domain::MIN_QUERY_CHARS {
            return api::error_reply(format!(
                "huggingface search needs more than {} characters",
                domain::MIN_QUERY_CHARS - 1
            ));
        }
        let body = match curl_get(&domain::search_url(&endpoint(), q)) {
            Ok(b) => b,
            Err(e) => return api::error_reply(e),
        };
        match domain::parse_search(&body) {
            Ok(hits) => json!({"ok": true, "results": hits}),
            Err(e) => api::error_reply(e),
        }
    }

    /// One repo's download plan: the GGUF metadata (recommended context and
    /// architecture), the chosen quant, its files, the destination, and the
    /// preset options the wizard offers from the box's live budget.
    fn api_details(&self, req: &Value) -> Value {
        let repo = match repo_arg(req) {
            Ok(r) => r,
            Err(e) => return api::error_reply(e),
        };
        match prepare(&repo, None) {
            Ok(mut prepared) => {
                prepared.plan.already_on_disk = already_on_disk(&prepared.plan);
                json!({"ok": true, "plan": prepared.plan})
            }
            Err(e) => api::error_reply(e),
        }
    }

    /// Start one download job on a thread of its own; the reply carries the
    /// fresh job at once and the TUI polls `job` for progress. `preset` names
    /// the wizard option to write as the model's section (single | parallel |
    /// share); absent, the advisor's recommended option stands.
    fn api_download(&self, req: &Value) -> Value {
        let repo = match repo_arg(req) {
            Ok(r) => r,
            Err(e) => return api::error_reply(e),
        };
        let kind = match req.get("preset").and_then(|v| v.as_str()) {
            Some(name) => match PresetKind::from_name(name) {
                Some(k) => Some(k),
                None => {
                    return api::error_reply(format!(
                        "unknown preset '{name}' (single|parallel|share)"
                    ));
                }
            },
            None => None,
        };
        {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(j) = &st.job
                && j.active()
            {
                return api::error_reply(format!("a download is already running: {}", j.repo));
            }
        }
        self.cancel.store(false, Ordering::Relaxed);
        let job = Job {
            repo: repo.clone(),
            id: String::new(),
            phase: "downloading".into(),
            started: now_secs(),
            ..Job::default()
        };
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.job = Some(job.clone());
        }
        // Join the previous job's thread (it already settled: the active
        // check above passed), so two downloads never overlap.
        if let Some(t) = self
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = t.join();
        }
        let state = self.state.clone();
        let cancel = self.cancel.clone();
        let r = repo.clone();
        let handle = std::thread::spawn(move || run_job(&state, &cancel, &r, kind));
        *self.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        json!({"ok": true, "job": job})
    }

    fn api_job(&self) -> Value {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        json!({"ok": true, "job": st.job.clone()})
    }

    fn api_cancel(&self) -> Value {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let active = st.job.as_ref().map(|j| j.active()).unwrap_or(false);
        drop(st);
        if !active {
            return api::error_reply("no download is running");
        }
        self.cancel.store(true, Ordering::Relaxed);
        api::ok_reply()
    }
}

impl HardwareAddon for HuggingFaceAddon {
    fn name(&self) -> &str {
        "huggingface"
    }

    fn stop(&self) -> Result<(), String> {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(t) = self
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = t.join();
        }
        Ok(())
    }

    fn api(&self, req: &Value) -> Option<Value> {
        Some(self.api_reply(req))
    }
}

// ---- the API helpers -------------------------------------------------------

/// `$HF`, else the public endpoint; a trailing slash is dropped.
fn endpoint() -> String {
    std::env::var("HF")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| domain::HF_ENDPOINT.to_string())
        .trim_end_matches('/')
        .to_string()
}

fn repo_arg(req: &Value) -> Result<String, String> {
    let repo = req
        .get("repo")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !valid_repo(&repo) {
        return Err(format!("not a huggingface repo id: {repo:?}"));
    }
    Ok(repo)
}

/// `owner/name`, no option-like leading dash, only the filename-safe set (the
/// id ends up in a curl URL and in a directory name).
fn valid_repo(repo: &str) -> bool {
    if repo.is_empty() || repo.starts_with('-') || repo.contains("..") {
        return false;
    }
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !owner.is_empty()
        && !name.is_empty()
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

/// One GET over curl: the body on success, the reason otherwise.
fn curl_get(url: &str) -> Result<String, String> {
    let out = Command::new("curl")
        .args(["-sS", "--fail", "--max-time", API_MAX_SECS, "--"])
        .arg(url)
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        return Err(format!(
            "huggingface request failed: {}",
            if err.is_empty() {
                out.status.to_string()
            } else {
                err.to_string()
            }
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("huggingface reply: {e}"))
}

/// The router's model directory: `$LOS_MODELS_DIR`, else ~/models/llama on
/// Linux and ~/models on macOS (the fetch scripts' rule).
fn models_dir() -> PathBuf {
    if let Ok(d) = std::env::var("LOS_MODELS_DIR")
        && !d.trim().is_empty()
    {
        return PathBuf::from(d);
    }
    if config::is_mac() {
        config::home().join("models")
    } else {
        config::home().join("models").join("llama")
    }
}

/// The same directory as a shell expression for the fetch-recipe line.
fn models_dir_expr() -> String {
    if let Ok(d) = std::env::var("LOS_MODELS_DIR")
        && !d.trim().is_empty()
    {
        return d;
    }
    if config::is_mac() {
        "$HOME/models".into()
    } else {
        "$HOME/models/llama".into()
    }
}

/// The box's fetch script: the recipe line goes here so `llamacpp-audit` keeps
/// reporting clean and a re-run of the fetch reproduces the model.
fn fetch_recipe_path() -> PathBuf {
    let (dir, name) = if config::is_mac() {
        ("osx", "fetch-models-osx.sh")
    } else {
        ("archlinux", "fetch-models.sh")
    };
    config::dot_dir()
        .join("llamacpp")
        .join(dir)
        .join(name)
}

/// A prepared download: the plan (with its preset options) and the models.ini
/// section the chosen preset resolves to. `replace` says whether the writer
/// replaces an existing section (a chosen preset does) or keeps it (the bare
/// HF fallback, added only when the id has no section yet).
struct Prepared {
    plan: Selection,
    section: String,
    replace: bool,
}

/// The first main GGUF of a plan: the file the GGUF header is read from (for
/// a sharded model, the 00001 shard, which carries the metadata).
fn first_main_file(plan: &Selection) -> Option<&domain::FileEntry> {
    plan.files.iter().find(|f| domain::is_main(&f.path))
}

/// Details, file selection, and the preset options: the GGUF header prefix
/// gives the KV cost per token and the trained context, the live memory
/// budget gives the fit. When the header cannot be read, the plan carries no
/// presets and the HF recommended context is the fallback section.
fn prepare(repo: &str, kind: Option<PresetKind>) -> Result<Prepared, String> {
    let body = curl_get(&domain::details_url(&endpoint(), repo))?;
    let details = domain::parse_details(repo, &body)?;
    let mut plan = domain::select(&details, &models_dir(), &config::home())?;
    let res = Resources::live();
    let overhead = Overhead::default();
    if let Some(head) = first_main_file(&plan)
        && let Ok(bytes) = curl_range(
            &domain::file_url(&endpoint(), repo, &head.path),
            HEAD_RANGE,
        )
    {
        let meta = model_presets::gguf::parse_gguf(&bytes);
        if !meta.arch.is_empty() {
            let class = model_presets::models::classify(&meta.arch, plan.total_bytes, res.total);
            let defaults =
                model_presets::models::defaults_for(&meta.arch, &plan.id, class, res.total);
            let profile =
                ModelProfile::build(&plan.id, plan.total_bytes, plan.context_length, &meta, class);
            plan.presets = model_presets::advise(&profile, &defaults, &res, &overhead);
            if let Some(chosen) = model_presets::pick(&plan.presets, kind).cloned() {
                let comment = model_presets::comment(&profile, &chosen, &overhead);
                return Ok(Prepared {
                    section: chosen.preset.section_text(&plan.id, &comment),
                    plan,
                    replace: true,
                });
            }
        }
    }
    // Fallback: the HF recommended context alone, added only when missing.
    Ok(Prepared {
        section: plan.section.clone(),
        plan,
        replace: false,
    })
}

/// One file's prefix over a byte range (the GGUF header on HuggingFace).
/// `-L` follows the huggingface.co 302 to the CDN; `-s` keeps curl's
/// redirect notice out of stderr.
fn curl_range(url: &str, range: &str) -> Result<Vec<u8>, String> {
    let out = Command::new("curl")
        .args([
            "-s",
            "--fail",
            "-L",
            "--max-time",
            API_MAX_SECS,
            "-r",
            range,
            "--",
        ])
        .arg(url)
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "huggingface range request failed: {}",
            err.trim()
        ));
    }
    Ok(out.stdout)
}

/// Whether the plan's model file is already in place: a main GGUF in the
/// destination directory (subdirectory model), or the single file itself.
fn already_on_disk(plan: &Selection) -> bool {
    let dest = Path::new(&plan.dest);
    if plan.files.len() > 1 {
        let Ok(rd) = std::fs::read_dir(dest) else {
            return false;
        };
        return rd.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            domain::is_main(&name)
        });
    }
    match plan.files.first() {
        Some(f) => dest.join(domain::basename(&f.path)).is_file(),
        None => false,
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn update_job(state: &Arc<Mutex<State>>, f: impl FnOnce(&mut Job)) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(j) = st.job.as_mut() {
        f(j);
    }
}

fn fail_job(state: &Arc<Mutex<State>>, msg: String) {
    update_job(state, |j| {
        j.phase = "failed".into();
        j.error = Some(msg);
    });
}

// ---- the download job ------------------------------------------------------

/// The job body: details, plan, one resumable curl per file, then the
/// registration (provenance, preset section, fetch recipe, router reload).
fn run_job(
    state: &Arc<Mutex<State>>,
    cancel: &Arc<AtomicBool>,
    repo: &str,
    kind: Option<PresetKind>,
) {
    let prepared = match prepare(repo, kind) {
        Ok(p) => p,
        Err(e) => {
            fail_job(state, e);
            return;
        }
    };
    let plan = prepared.plan;
    let section = prepared.section;
    let replace = prepared.replace;
    let dest = PathBuf::from(&plan.dest);
    if let Err(e) = std::fs::create_dir_all(&dest) {
        fail_job(state, format!("cannot create {}: {e}", dest.display()));
        return;
    }
    let total: u64 = plan.files.iter().map(|f| f.size).sum();
    update_job(state, |j| {
        j.id = plan.id.clone();
        j.total_bytes = total;
        j.files_total = plan.files.len();
        j.done_bytes = 0;
        j.files_done = 0;
    });

    let mut base: u64 = 0;
    for f in &plan.files {
        if cancel.load(Ordering::Relaxed) {
            update_job(state, |j| j.phase = "cancelled".into());
            return;
        }
        let out = dest.join(domain::basename(&f.path));
        // The `fetch()` rule: a local file at the expected size is complete,
        // skip it (a re-run must not re-download what already landed).
        if f.size > 0 && file_size(&out) == f.size {
            base += f.size;
            update_job(state, |j| j.done_bytes = base);
            update_job(state, |j| j.files_done += 1);
            continue;
        }
        let url = domain::file_url(&endpoint(), &plan.repo, &f.path);
        let done = download_one(&url, &out, cancel, &mut |written| {
            update_job(state, |j| j.done_bytes = base + written);
        });
        match done {
            Ok(actual) => {
                base += if actual > 0 { actual } else { f.size };
                update_job(state, |j| {
                    j.done_bytes = base;
                    j.files_done += 1;
                });
            }
            Err(End::Cancelled) => {
                update_job(state, |j| j.phase = "cancelled".into());
                return;
            }
            Err(End::Failed(e)) => {
                fail_job(state, format!("{}: {e}", domain::basename(&f.path)));
                return;
            }
        }
    }
    update_job(state, |j| j.done_bytes = total);
    update_job(state, |j| j.phase = "registering".into());
    let warnings = register(&plan, &section, replace);
    update_job(state, |j| {
        j.phase = "done".into();
        j.done_bytes = total;
        j.files_done = j.files_total;
        j.error = if warnings.is_empty() {
            None
        } else {
            Some(warnings.join("; "))
        };
    });
}

enum End {
    Cancelled,
    Failed(String),
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// One resumable download: `curl -C -` into `out`, polled for progress and
/// killed on cancel. Returns the final size on disk.
fn download_one(
    url: &str,
    out: &Path,
    cancel: &Arc<AtomicBool>,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, End> {
    let mut child = Command::new("curl")
        .args([
            "-L",
            "--fail",
            "--retry",
            "10",
            "--retry-delay",
            "5",
            "--retry-all-errors",
            "-C",
            "-",
            "-s",
            "-S",
            "-o",
        ])
        .arg(out)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| End::Failed(format!("curl: {e}")))?;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(End::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(file_size(out));
                }
                return Err(End::Failed(format!(
                    "curl exited {status} (see the los journal)"
                )));
            }
            Ok(None) => {
                progress(file_size(out));
                std::thread::sleep(PROGRESS_POLL);
            }
            Err(e) => return Err(End::Failed(format!("curl: {e}"))),
        }
    }
}

// ---- registration ----------------------------------------------------------

/// After the files land: provenance rows, the preset ini section, the fetch
/// recipe line, then a router reload. Every step is best effort; a failure
/// comes back as a warning on the done job, never as a failed download.
fn register(plan: &Selection, section: &str, replace: bool) -> Vec<String> {
    let mut warnings: Vec<String> = Vec::new();
    let dest = PathBuf::from(&plan.dest);

    // 1. .provenance: the sha256 + size per file, the verify-models.sh input.
    let rows: Vec<String> = plan
        .files
        .iter()
        .filter_map(|f| {
            let sha = f.sha256.as_deref().filter(|s| !s.is_empty())?;
            Some(domain::prov_row(
                domain::basename(&f.path),
                &plan.repo,
                &f.path,
                sha,
                f.size,
            ))
        })
        .collect();
    if !rows.is_empty() {
        let path = dest.join(".provenance");
        let old = std::fs::read_to_string(&path).unwrap_or_default();
        let new = domain::upsert_provenance(&old, &rows);
        if let Err(e) = write_atomic(&path, &new) {
            warnings.push(format!("provenance: {e}"));
        }
    }

    // 2. the models.ini preset: a chosen preset replaces any existing
    // section (the user picked it); the HF fallback is added only when the id
    // has no section yet.
    if !section.trim().is_empty() {
        let res = if replace {
            config::write_preset_section(&plan.id, section).map(|_| ())
        } else {
            let path = config::preset_ini();
            std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|old| match domain::ini_add_section(&old, &plan.id, section) {
                    Some(new) => write_atomic(&path, &new),
                    None => Ok(()),
                })
        };
        if let Err(e) = res {
            warnings.push(format!("preset ini: {e}"));
        }
    }

    // 3. the fetch recipe lines, so the model stays reproducible and the
    // audit keeps reporting clean.
    let subdir = plan.files.len() > 1;
    let dest_expr = if subdir {
        format!("{}/{}", models_dir_expr(), plan.id)
    } else {
        models_dir_expr()
    };
    let lines: Vec<String> = plan
        .files
        .iter()
        .map(|f| domain::fetch_line(&plan.repo, &f.path, &dest_expr))
        .collect();
    let recipe = fetch_recipe_path();
    match std::fs::read_to_string(&recipe) {
        Ok(old) => {
            if let Some(new) = domain::fetch_recipe_add(&old, &plan.repo, &lines)
                && let Err(e) = write_atomic(&recipe, &new)
            {
                warnings.push(format!("fetch recipe: {e}"));
            }
        }
        Err(e) => warnings.push(format!("fetch recipe: {e}")),
    }

    // 4. the router reload: best effort. A router that is down picks the
    // model up when it starts, so a refusal is not a download failure.
    let _ = router::reload(&config::router_url(), Duration::from_secs(15));
    warnings
}

/// Write through a temp file and rename, so the router or the audit never
/// reads a half-written file.
fn write_atomic(path: &Path, body: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_ids_with_spaces_or_option_dashes_are_refused() {
        assert!(valid_repo("ggml-org/Qwen4-35B-A3B-GGUF"));
        assert!(valid_repo("unsloth/Qwen3.8-27B-GGUF"));
        assert!(!valid_repo(""));
        assert!(!valid_repo("-evil/x"));
        assert!(!valid_repo("owner/name/extra"));
        assert!(!valid_repo("owner/na me"));
        assert!(!valid_repo("owner/../etc"));
    }

    #[test]
    fn the_endpoint_defaults_to_the_public_site() {
        assert_eq!(domain::HF_ENDPOINT, "https://huggingface.co");
    }
}
