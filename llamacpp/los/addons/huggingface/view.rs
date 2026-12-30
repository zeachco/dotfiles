// The TUI side of the huggingface addon (specs/huggingface.md): the search
// state and the control-API client calls, plus the small formatters the list,
// the preview and the download confirmation share. No daemon types: the view
// reads the same JSON every `los` client reads (the monitoring rule).
//
// src/tui.rs mounts this behind the `huggingface` feature: it owns the filter
// query, the extra rows in the model list and the download confirmation; the
// drawing stays in tui.rs so the styles live in one place.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::json;

pub use super::domain::{Hit, Job, Selection};
use crate::{api, config, fmt};

pub use super::domain::MIN_QUERY_CHARS;

const SEARCH_TIMEOUT: Duration = Duration::from_secs(25);
const DETAILS_TIMEOUT: Duration = Duration::from_secs(25);
const START_TIMEOUT: Duration = Duration::from_secs(15);
const JOB_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a pause in typing settles the filter before a search fires.
pub const TYPING_PAUSE: Duration = Duration::from_millis(300);

/// How often the TUI probes the daemon's job while no download is known to
/// be running, to discover one started from the CLI (`los huggingface
/// download`) or another client.
pub const JOB_PROBE_EVERY: Duration = Duration::from_secs(5);

// ---- the view state --------------------------------------------------------

#[derive(Default)]
pub struct View {
    /// The query the cached hits belong to (and the one the TUI shows rows
    /// for): rows appear only while the filter still matches it.
    pub query: String,
    pub hits: Vec<Hit>,
    /// The query a search request is in flight for.
    pub pending: Option<String>,
    /// The last search failure for the current query.
    pub error: Option<String>,
    /// Repo details, cached once fetched: the preview and the confirmation
    /// read them.
    pub plans: HashMap<String, Selection>,
    /// Repos whose details request is in flight.
    pub details_pending: HashSet<String>,
    /// The user pressed enter on this repo before its details arrived: the
    /// confirmation opens as soon as they land.
    pub want_confirm: Option<String>,
    /// The running download job, or the last one that settled.
    pub job: Option<Job>,
    /// A job poll is in flight.
    pub job_pending: bool,
    /// When the job was last probed, for the discovery throttle.
    pub job_probe_at: Option<Instant>,
    /// When the filter last changed, for the typing pause.
    pub typed_at: Option<Instant>,
}

impl View {
    /// The filter just changed: restart the typing pause.
    pub fn typed(&mut self) {
        self.typed_at = Some(Instant::now());
    }

    /// Whether the filter has rested long enough to search.
    pub fn settled(&self) -> bool {
        self.typed_at
            .map(|t| t.elapsed() >= TYPING_PAUSE)
            .unwrap_or(true)
    }

    /// The cached plan for a repo.
    pub fn plan(&self, repo: &str) -> Option<&Selection> {
        self.plans.get(repo)
    }

    /// Whether a download is still running (the tick keeps polling it).
    pub fn job_active(&self) -> bool {
        self.job.as_ref().map(|j| j.active()).unwrap_or(false)
    }

    /// The title chip: hits, a search in flight, or the last error.
    pub fn title_chip(&self) -> String {
        if self.pending.is_some() {
            return " · hf: searching…".into();
        }
        if let Some(e) = &self.error {
            let _ = e;
            return " · hf: unavailable".into();
        }
        if !self.hits.is_empty() {
            return format!(" · hf: {}", self.hits.len());
        }
        String::new()
    }
}

// ---- the control-API client calls (run on threads) -------------------------

fn call(req: serde_json::Value, timeout: Duration) -> Result<serde_json::Value, String> {
    let v = api::call(&config::socket_path(), req, timeout)?;
    if !api::is_ok(&v) {
        return Err(api::err_of(&v));
    }
    Ok(v)
}

pub fn search(query: &str) -> Result<Vec<Hit>, String> {
    let v = call(
        json!({"op": "huggingface", "action": "search", "q": query}),
        SEARCH_TIMEOUT,
    )?;
    serde_json::from_value(v.get("results").cloned().unwrap_or(json!([])))
        .map_err(|e| format!("bad huggingface search reply: {e}"))
}

pub fn details(repo: &str) -> Result<Selection, String> {
    let v = call(
        json!({"op": "huggingface", "action": "details", "repo": repo}),
        DETAILS_TIMEOUT,
    )?;
    serde_json::from_value(v.get("plan").cloned().unwrap_or(json!(null)))
        .map_err(|e| format!("bad huggingface details reply: {e}"))
}

pub fn download(repo: &str, preset: Option<&str>) -> Result<Job, String> {
    let mut req = json!({"op": "huggingface", "action": "download", "repo": repo});
    if let Some(name) = preset {
        req["preset"] = json!(name);
    }
    let v = call(req, START_TIMEOUT)?;
    serde_json::from_value(v.get("job").cloned().unwrap_or(json!(null)))
        .map_err(|e| format!("bad huggingface download reply: {e}"))
}

pub fn job() -> Result<Option<Job>, String> {
    let v = call(json!({"op": "huggingface", "action": "job"}), JOB_TIMEOUT)?;
    let j = v.get("job").cloned().unwrap_or(json!(null));
    if j.is_null() {
        return Ok(None);
    }
    serde_json::from_value(j)
        .map(Some)
        .map_err(|e| format!("bad huggingface job reply: {e}"))
}

// ---- the shared formatters -------------------------------------------------

/// A download count for a tight row: `123`, `4.6K`, `46.5M`.
pub fn human_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// The job's completion percentage, 0 when the total is not known yet.
pub fn pct(job: &Job) -> u64 {
    if job.total_bytes == 0 {
        return 0;
    }
    (job.done_bytes.saturating_mul(100) / job.total_bytes).min(100)
}

/// The status line a settled job leaves in the footer.
pub fn job_done_line(job: &Job) -> String {
    match job.phase.as_str() {
        "done" => match &job.error {
            Some(w) => format!(
                "downloaded {} ({}) -- {w}",
                job.id,
                fmt::gib(job.total_bytes)
            ),
            None => format!(
                "downloaded {} -- {} on disk; section added, router reloaded",
                job.id,
                fmt::gib(job.total_bytes)
            ),
        },
        "failed" => format!(
            "download {} FAILED: {}",
            job.repo,
            job.error.as_deref().unwrap_or("unknown error")
        ),
        "cancelled" => format!("download {} cancelled", job.repo),
        other => format!("download {}: {other}", job.repo),
    }
}

/// The `[*]` section's parallel count from the preset ini, for the per-slot
/// context figure the confirmation shows. None when the key is absent.
pub fn preset_np() -> Option<u64> {
    static NP: OnceLock<Option<u64>> = OnceLock::new();
    *NP.get_or_init(|| read_preset_np().ok().flatten())
}

fn read_preset_np() -> Result<Option<u64>, String> {
    let body = std::fs::read_to_string(config::preset_ini()).map_err(|e| e.to_string())?;
    let mut in_star = false;
    for line in body.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_star = l == "[*]";
            continue;
        }
        if !in_star {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if matches!(key, "np" | "parallel") {
            return Ok(v.trim().parse::<u64>().ok().filter(|n| *n > 0));
        }
    }
    Ok(None)
}

/// The context line: HuggingFace's recommended context, plus the per-slot
/// figure under the preset's parallel count when it is known.
pub fn ctx_line(ctx: u64, np: Option<u64>) -> String {
    match np {
        Some(n) if n > 1 => format!("{ctx} tokens ({} per slot at np={n})", ctx / n),
        _ => format!("{ctx} tokens"),
    }
}

/// The files summary: "3 shards + projector" or "1 file".
pub fn files_summary(plan: &Selection) -> String {
    let projectors = plan
        .files
        .iter()
        .filter(|f| super::domain::is_projector(&f.path))
        .count();
    let main = plan.files.len().saturating_sub(projectors);
    let mut s = match main {
        0 => "no model file".to_string(),
        1 => "1 file".to_string(),
        n if plan.files.iter().any(|f| super::domain::is_shard(&f.path)) => {
            format!("{n} shards")
        }
        n => format!("{n} files"),
    };
    if projectors > 0 {
        s.push_str(" + projector");
    }
    s
}

/// One file's basename for the confirmation lines.
pub fn file_name(path: &str) -> String {
    super::domain::basename(path).to_string()
}

#[cfg(test)]
mod tests {
    use super::super::domain::FileEntry;
    use super::*;

    #[test]
    fn counts_and_percentages_stay_tight() {
        assert_eq!(human_count(9), "9");
        assert_eq!(human_count(2_357_848), "2.4M");
        assert_eq!(human_count(46_486_217), "46.5M");
        let job = Job {
            repo: "r".into(),
            phase: "downloading".into(),
            total_bytes: 100,
            done_bytes: 25,
            ..Job::default()
        };
        assert_eq!(pct(&job), 25);
        assert!(job.active());
        let unknown = Job {
            repo: "r".into(),
            phase: "downloading".into(),
            ..Job::default()
        };
        assert_eq!(pct(&unknown), 0);
    }

    #[test]
    fn the_context_line_splits_by_the_preset_parallel_count() {
        assert_eq!(
            ctx_line(1048576, Some(4)),
            "1048576 tokens (262144 per slot at np=4)"
        );
        assert_eq!(ctx_line(131072, None), "131072 tokens");
        assert_eq!(ctx_line(131072, Some(1)), "131072 tokens");
    }

    #[test]
    fn the_files_summary_names_shards_and_the_projector() {
        let f = |p: &str| FileEntry {
            path: p.into(),
            size: 1,
            sha256: None,
        };
        let plan = |files: Vec<FileEntry>| Selection {
            files,
            ..Selection::default()
        };
        assert_eq!(
            files_summary(&plan(vec![
                f("m-Q4_K_M-00001-of-00002.gguf"),
                f("m-Q4_K_M-00002-of-00002.gguf"),
                f("mmproj-F16.gguf")
            ])),
            "2 shards + projector"
        );
        assert_eq!(files_summary(&plan(vec![f("m-q4.gguf")])), "1 file");
        assert_eq!(
            files_summary(&plan(vec![f("a.gguf"), f("b.gguf")])),
            "2 files"
        );
    }

    #[test]
    fn a_settled_job_leaves_a_readable_line() {
        let done = Job {
            repo: "ggml-org/Qwen4-GGUF".into(),
            id: "Qwen4-Q4_K_M".into(),
            phase: "done".into(),
            total_bytes: 1 << 30,
            ..Job::default()
        };
        let line = job_done_line(&done);
        assert!(
            line.contains("downloaded Qwen4-Q4_K_M") && line.contains("1.0 GiB"),
            "{line}"
        );
        let failed = Job {
            repo: "r/x".into(),
            phase: "failed".into(),
            error: Some("404".into()),
            ..Job::default()
        };
        assert!(
            job_done_line(&failed).contains("FAILED") && job_done_line(&failed).contains("404")
        );
    }
}
