// The herdr integration, moved out of the los-status python reporter and into
// the daemon: one process, no pane of its own, so every herdr call goes through
// the CLI and targets whatever the running Herdr session says.
//
// Three jobs per tick:
//   * rename every tab labelled "los" to "los - <busy>/<total> slots";
//   * feed the sidebar tokens ($res, $m1..$m10) to the pane registered as the
//     "resources" agent (the TUI registers it when it opens -- there is no
//     reporter shell to do it anymore);
//   * nothing else: opening the monitoring tab stays the plugin's [[startup]]
//     hook (`los herdr startup`).
//
// Herdr is best-effort everywhere here: the daemon runs on boxes and in windows
// where herdr is not up, and a failing CLI call must never take a tick down.

use std::process::Command;
use std::time::Duration;

use serde_json::Value;

const SOURCE: &str = "los";
const MAX_ROWS: usize = 10;
/// Sidebar glyph per slot state: ○ idle, ◐ generating, ● every slot busy. The
/// colour cannot cross tokens, so herdr-config's sidebar rules key on these.
const GLYPH_IDLE: &str = "\u{25cb}";
const GLYPH_PART: &str = "\u{25d0}";
const GLYPH_FULL: &str = "\u{25cf}";

fn bin() -> Option<String> {
    if let Ok(p) = std::env::var("HERDR_BIN_PATH") {
        if !p.is_empty() {
            return Some(p);
        }
    }
    // The daemon runs under systemd/launchd with a minimal PATH; herdr lives in
    // /usr/local/bin or wherever the user's shell finds it.
    for dir in ["/usr/local/bin", "/usr/bin", "/bin"] {
        let p = format!("{dir}/herdr");
        if std::path::Path::new(&p).exists() {
            return Some(p);
        }
    }
    None
}

fn api(args: &[&str]) -> Option<Value> {
    let bin = bin()?;
    let out = Command::new(bin)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("result").cloned()
}

fn run(args: &[&str]) -> bool {
    let Some(bin) = bin() else { return false };
    Command::new(bin)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Busy/total slot counts for the tab label: every loaded model's slots plus the
/// Kokoro daemon (one sentence at a time, so it owns a single slot).
pub fn slot_totals(snap: &crate::daemon::Snapshot) -> (u64, u64) {
    let mut busy = 0u64;
    let mut total = 0u64;
    for m in &snap.models {
        if m.state == "loaded" {
            if let Some(s) = m.slots {
                busy += s.busy as u64;
                total += s.total as u64;
            }
        }
    }
    if let Some(t) = &snap.tts {
        if t.loaded {
            total += 1;
            busy += t.busy.min(1);
        }
    }
    (busy, total)
}

fn short(model_id: &str, width: usize) -> String {
    let name = model_id.replace("-GGUF", "").replace("-it", "");
    if name.chars().count() <= width {
        name
    } else {
        let cut: String = name.chars().take(width.saturating_sub(1)).collect();
        format!("{cut}\u{2026}")
    }
}

fn glyph(busy: usize, total: usize) -> &'static str {
    if busy == 0 {
        GLYPH_IDLE
    } else if busy >= total {
        GLYPH_FULL
    } else {
        GLYPH_PART
    }
}

/// One tick of reporting. `herdr_ok` lets the caller back off when the herdr
/// server is not there (it retries every N ticks instead of every tick).
pub fn report(snap: &crate::daemon::Snapshot, interval: Duration) {
    if bin().is_none() {
        return;
    }
    let (busy, total) = slot_totals(snap);
    let ttl_ms = (interval.as_millis() as u64) * 5;

    // Tab labels: rename the los tabs, but only when the label changed -- a rename
    // every 2 s churns the session for nothing.
    if let Some(tabs) = api(&["tab", "list"]).and_then(|v| v.get("tabs").cloned()) {
        let label = format!("los - {busy}/{total} slots");
        if let Some(arr) = tabs.as_array() {
            for t in arr {
                let Some(tab_id) = t.get("tab_id").and_then(|v| v.as_str()) else { continue };
                let cur = t.get("label").and_then(|v| v.as_str()).unwrap_or("");
                if cur.split(" - ").next() == Some("los") && cur != label {
                    run(&["tab", "rename", tab_id, &label]);
                }
            }
        }
    }

    // Sidebar tokens: the pane registered as the "resources" agent.
    let Some(agents) = api(&["agent", "list"]).and_then(|v| v.get("agents").cloned()) else {
        return;
    };
    let Some(pane) = agents
        .as_array()
        .and_then(|arr| arr.iter().find(|a| a.get("agent").and_then(|v| v.as_str()) == Some("resources")))
        .and_then(|a| a.get("pane_id").and_then(|v| v.as_str()).map(|s| s.to_string()))
    else {
        return;
    };

    let mut tokens: Vec<(String, String)> = Vec::new();
    // The resources line: gpu temp / busy / GTT percent, where the sysfs has them.
    let mut res: Vec<String> = Vec::new();
    if let Some(t) = snap.gpu.temp_c {
        res.push(format!("temp {t}C"));
    }
    if let Some(b) = snap.gpu.busy_pct {
        res.push(format!("gpu {b}%"));
    }
    if let (Some(used), Some(total)) = (snap.gpu.gtt_used, snap.gpu.gtt_total) {
        if total > 0 {
            res.push(format!("mem {}%", 100 * used / total));
        }
    }
    if !res.is_empty() {
        tokens.push(("res".into(), res.join(" \u{b7} ")));
    }

    let mut rows: Vec<String> = Vec::new();
    for m in &snap.models {
        if m.state != "loaded" {
            continue;
        }
        let (tot, b) = m.slots.map(|s| (s.total, s.busy)).unwrap_or((0, 0));
        let count = if tot > 0 { format!("{b}/{tot}") } else { "\u{2013}".into() };
        rows.push(format!("{} {} {}", glyph(b, tot), short(&m.id, 24), count));
    }
    if let Some(t) = &snap.tts {
        if t.loaded {
            let g = if t.busy > 0 { GLYPH_FULL } else { GLYPH_IDLE };
            rows.push(format!("{g} kokoro {}/1", t.busy.min(1)));
        }
    }
    rows.truncate(MAX_ROWS);
    if rows.is_empty() {
        rows.push(format!("{GLYPH_IDLE} nothing loaded"));
    }
    for (i, r) in rows.iter().enumerate() {
        tokens.push((format!("m{}", i + 1), r.clone()));
    }

    let mut cmd: Vec<String> = vec![
        "pane".into(),
        "report-metadata".into(),
        pane,
        "--source".into(),
        SOURCE.into(),
        "--ttl-ms".into(),
        ttl_ms.to_string(),
    ];
    for (k, v) in &tokens {
        cmd.push("--token".into());
        cmd.push(format!("{k}={v}"));
    }
    // Clear the rows this tick did not fill, so a drained model leaves no stale row.
    for i in rows.len() + 1..=MAX_ROWS {
        cmd.push("--clear-token".into());
        cmd.push(format!("m{i}"));
    }
    let refs: Vec<&str> = cmd.iter().map(|s| s.as_str()).collect();
    run(&refs);
}

/// The TUI (or anything else running in a pane) claims the "resources" agent for
/// its pane, so the daemon knows where to feed the sidebar tokens.
pub fn register_agent(pane_id: &str) {
    run(&[
        "pane",
        "report-agent",
        pane_id,
        "--source",
        SOURCE,
        "--agent",
        "resources",
        "--state",
        "idle",
    ]);
}

/// The plugin's [[startup]] hook, once per Herdr session: open the los tab (in
/// the "monitoring" workspace, first one otherwise) unless a "resources" agent
/// already exists.
pub fn startup() {
    if bin().is_none() {
        return;
    }
    let Some(agents) = api(&["agent", "list"]).and_then(|v| v.get("agents").cloned()) else {
        return;
    };
    let exists = agents
        .as_array()
        .map(|arr| {
            arr.iter()
                .any(|a| a.get("agent").and_then(|v| v.as_str()) == Some("resources"))
        })
        .unwrap_or(false);
    if exists {
        return;
    }
    let Some(workspaces) = api(&["workspace", "list"]).and_then(|v| v.get("workspaces").cloned()) else {
        return;
    };
    let Some(arr) = workspaces.as_array() else { return };
    if arr.is_empty() {
        return;
    }
    let ws = arr
        .iter()
        .find(|w| w.get("label").and_then(|v| v.as_str()) == Some("monitoring"))
        .or_else(|| arr.first())
        .and_then(|w| w.get("workspace_id").and_then(|v| v.as_str()));
    let Some(ws) = ws else { return };
    run(&[
        "plugin",
        "pane",
        "open",
        "--plugin",
        "zeachco.los-status",
        "--entrypoint",
        "los",
        "--placement",
        "tab",
        "--workspace",
        ws,
        "--no-focus",
    ]);
}

/// The los tabs that are open, as herdr sees them: (tab_id, pane_count, first
/// pane). A tab in THIS workspace first. Used by the TUI's handover: `los` typed
/// in an arbitrary pane focuses the open los tab instead of opening a second one.
pub fn los_tabs() -> Vec<(String, u32, String)> {
    let Some(tabs) = api(&["tab", "list"]).and_then(|v| v.get("tabs").cloned()) else {
        return Vec::new();
    };
    let panes = api(&["pane", "list"]);
    let mut first: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Some(arr) = panes.and_then(|v| v.get("panes").cloned()).and_then(|v| v.as_array().cloned()) {
        for p in arr {
            if let (Some(tab), Some(pane)) = (
                p.get("tab_id").and_then(|v| v.as_str()),
                p.get("pane_id").and_then(|v| v.as_str()),
            ) {
                first.entry(tab.to_string()).or_insert_with(|| pane.to_string());
            }
        }
    }
    let here = std::env::var("HERDR_WORKSPACE_ID").unwrap_or_default();
    let mut out: Vec<(String, u32, String, bool)> = tabs
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|t| {
                    t.get("label")
                        .and_then(|v| v.as_str())
                        .map(|l| l.split(" - ").next() == Some("los"))
                        .unwrap_or(false)
                })
                .map(|t| {
                    let tab_id = t.get("tab_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let count = t.get("pane_count").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    let pane = first.get(&tab_id).cloned().unwrap_or_default();
                    // This workspace's tabs first; the monitoring workspace's come last.
                    let far = t.get("workspace_id").and_then(|v| v.as_str()) != Some(here.as_str());
                    (tab_id, count, pane, far)
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|(_, _, _, far)| *far);
    out.into_iter().map(|(a, b, c, _)| (a, b, c)).collect()
}

pub fn focus_tab(tab_id: &str) -> bool {
    run(&["tab", "focus", tab_id])
}

/// Create a tab labelled "los" and run the command in its first pane. Returns
/// the pane id. LOS_TAB=1 marks it as "the tab the menu lives in", which is what
/// keeps a re-typed `los` from stacking a second TUI in the same tab.
pub fn create_tab(command: &[&str]) -> Option<String> {
    let bin = bin()?;
    let out = Command::new(bin)
        .args(["tab", "create", "--label", "los", "--env", "LOS_TAB=1", "--focus"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    // herdr answers `tab create` with the new pane under result.root_pane; an
    // older shape put it at result.pane_id. Read both: looking only at
    // result.pane_id made every handover "fail" after the tab was already
    // created and focused, leaving the user on an empty tab.
    let result = v.get("result")?;
    let pane = result
        .get("root_pane")
        .and_then(|p| p.get("pane_id"))
        .or_else(|| result.get("pane_id"))
        .and_then(|v| v.as_str())?
        .to_string();
    let mut all = vec!["pane", "run", pane.as_str()];
    all.extend(command.iter().copied());
    run(&all);
    Some(pane)
}