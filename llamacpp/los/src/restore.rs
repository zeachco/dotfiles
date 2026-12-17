// Replay the startup profile plus the recorded resident set whenever the router
// comes up empty -- boot, crash, oom-kill, `systemctl --user restart`. This is
// deliberately NOT autoload: only the ids the profile and the snapshot name are
// loaded, never the whole models directory, and a router that already has
// something resident is left alone (someone else got there first).
//
// What comes back, in order:
//   1. the startup profile (llamacpp/archlinux/startup-profile.ini) -- the roles
//      the box should always serve: thinking, classifier, summary;
//   2. the resident snapshot -- whatever was loaded that the profile does not
//      list, so ad-hoc loads survive a restart too.
//
// The plan is greedy in recorded order, gated on free amdgpu GTT: the size
// measured while the model was resident, else the weights on disk (shards
// summed), plus a headroom kept for the desktop -- the pressure of a model
// loaded beside a full desktop is exactly what killed the router in the first
// place. A failed load STOPS the replay instead of piling more onto a box that
// is out of memory.

use std::time::Duration;

use crate::{config, gpu, router, state};

/// The profile's model ids, in role order (file order), [*] and comments excluded.
pub fn profile_models() -> Vec<String> {
    let path = config::profile_ini();
    let Ok(content) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut want: Vec<String> = Vec::new();
    let mut in_model_key = false;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_model_key = false;
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim().eq_ignore_ascii_case("model") {
                let id = value.trim().to_string();
                if !id.is_empty() && !want.contains(&id) {
                    want.push(id);
                }
            }
        }
        let _ = in_model_key;
    }
    want
}

#[derive(Clone, Debug)]
pub enum Step {
    Load { id: String, note: String },
    Skip { id: String, note: String },
}

/// want = profile models first (the baseline, in role order), then any snapshot
/// id the profile does not already list. Each step is gated on the free GTT.
pub fn plan(
    models: &[router::Model],
    measured: &std::collections::BTreeMap<String, u64>,
    free: Option<u64>,
    headroom: f64,
) -> Vec<Step> {
    const GIB: f64 = (1u64 << 30) as f64;
    let headroom_bytes = headroom * GIB;
    let mut want = profile_models();
    for id in state::read_snapshot().unwrap_or_default() {
        if !want.contains(&id) {
            want.push(id);
        }
    }

    let mut steps = Vec::new();
    let mut free = free;
    for id in &want {
        let Some(model) = models.iter().find(|m| &m.id == id) else {
            steps.push(Step::Skip { id: id.clone(), note: "is not served by this router".into() });
            continue;
        };
        let on_disk = router::weights_bytes(&model.args);
        let need = measured.get(id).copied().unwrap_or(0).max(on_disk);
        if let Some(f) = free {
            if (need as f64) + headroom_bytes > f as f64 {
                steps.push(Step::Skip {
                    id: id.clone(),
                    note: format!(
                        "needs ~{:.1} GiB, {:.1} GiB free with a {:.0} GiB headroom",
                        need as f64 / GIB,
                        f as f64 / GIB,
                        headroom
                    ),
                });
                continue;
            }
            free = Some(f - need);
        }
        steps.push(Step::Load {
            id: id.clone(),
            note: if need > 0 { format!("~{:.1} GiB", need as f64 / GIB) } else { "size unknown".into() },
        });
    }
    steps
}

/// Full replay: read profile + snapshot, check the router, plan, load in order.
/// Returns the lines it would print (the daemon logs them; the CLI shows them).
pub fn run(url: &str) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    let mut ok = true;
    if !config::restore_enabled() {
        lines.push("los-restore: disabled (LOS_RESTORE=0)".into());
        return (lines, ok);
    }
    let profile = profile_models();
    let snapshot = state::read_snapshot().unwrap_or_default();
    if profile.is_empty() && snapshot.is_empty() {
        lines.push("los-restore: neither the snapshot nor the profile exists -- nothing to resume".into());
        return (lines, ok);
    }

    // At login the router races its own start; give it a minute. "Never answered"
    // is different from "answered with nothing resident" -- the former is an
    // error, the latter is the whole point.
    let mut models = None;
    for _ in 0..20 {
        models = router::models(url, Duration::from_secs(5));
        if models.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_secs(3));
    }
    let Some(models) = models else {
        lines.push(format!("los-restore: {url} never answered -- giving up"));
        return (lines, false);
    };
    let resident: Vec<&router::Model> = models
        .iter()
        .filter(|m| matches!(m.state.as_str(), "loaded" | "loading" | "sleeping"))
        .collect();
    if !resident.is_empty() {
        lines.push("los-restore: the router already has models resident -- leaving them alone".into());
        return (lines, ok);
    }

    let g = gpu::probe();
    let free = gpu::free_gtt(&g);
    let measured = state::read_measured();
    let steps = plan(&models, &measured, free, config::headroom_gib());
    if steps.is_empty() {
        lines.push("los-restore: nothing in the profile or the snapshot".into());
        return (lines, ok);
    }

    for step in &steps {
        match step {
            Step::Skip { id, note } => lines.push(format!("los-restore: skipping {id} -- {note}")),
            Step::Load { id, note } => {
                lines.push(format!("los-restore: reloading {id} ({note})"));
                if let Err(e) = router::load(url, id, Duration::from_secs(30)) {
                    lines.push(format!("los-restore: {id} failed -- {e}"));
                    ok = false;
                    break;
                }
                match router::wait_loaded(url, id, Duration::from_secs(5)) {
                    Ok(_) => {}
                    Err(e) => {
                        lines.push(format!("los-restore: {id} failed -- {e}, stopping, do not pile loads onto a full box"));
                        ok = false;
                        break;
                    }
                }
            }
        }
    }
    (lines, ok)
}