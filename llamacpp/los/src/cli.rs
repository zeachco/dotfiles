// The client side: every `los <verb>` that replaces a los-* shell function.
// Each one asks the daemon first (one process driving the box, one load gate);
// the read-only verbs and the load/unload pair fall back to talking to the
// router directly when the daemon is not there, so a shell helper never dies
// because a daemon did.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use serde_json::{Value, json};

use crate::{api, config, daemon, fmt, gpu, overrides, remotes, router, tts};

const DIM: &str = "\x1b[2m";
const GRN: &str = "\x1b[32m";
const YEL: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";
const BOLD: &str = "\x1b[1m";
const OFF: &str = "\x1b[0m";

/// Call the daemon. Err means "the daemon is not there" (the caller falls back);
/// an Ok reply still carries {"ok": false, "error": ...} for an op the daemon
/// refused (read with api::is_ok / api::err_of).
fn call(req: Value, timeout: Duration) -> Result<Value, String> {
    api::call(&config::socket_path(), req, timeout)
}

/// LOS_URL (or AI_LLAMA_URL) set means "that router, not this box's daemon": the
/// verb drives that URL directly, so an override can never act on the wrong router.
fn override_url() -> Option<String> {
    std::env::var("LOS_URL")
        .or_else(|_| std::env::var("AI_LLAMA_URL"))
        .ok()
        .filter(|u| !u.is_empty())
}

// ---- status --------------------------------------------------------------------

fn snapshot_from_daemon() -> Option<daemon::Snapshot> {
    let v = call(json!({"op": "status"}), Duration::from_secs(5)).ok()?;
    if !api::is_ok(&v) {
        return None;
    }
    serde_json::from_value(v.get("snapshot")?.clone()).ok()
}

fn colour(busy: usize, total: usize) -> &'static str {
    if busy == 0 {
        GRN
    } else if busy >= total {
        RED
    } else {
        YEL
    }
}

/// The plain one-liner for herdr's tab bar: no colour (herdr strips ANSI).
pub fn line(snap: &daemon::Snapshot) -> String {
    let mut bits: Vec<String> = fmt::gpu_bits(&snap.gpu);
    for m in &snap.models {
        if m.state != "loaded" {
            continue;
        }
        if let Some(s) = m.slots {
            bits.push(format!(
                "{} {}",
                fmt::short(&m.id, 18),
                fmt::slot_count(s.busy, s.total)
            ));
        }
    }
    if let Some(t) = &snap.tts
        && t.loaded
    {
        bits.push(format!("kokoro {}/{}", t.slot_busy(), t.slot_total()));
    }
    bits.join(" \u{b7} ")
}

/// The coloured box: the old los-status render, same shape.
fn render(snap: &daemon::Snapshot) {
    let bits = fmt::gpu_bits(&snap.gpu);
    let mut out = format!(
        "{}resources{}\n{}{}{}\n",
        BOLD,
        OFF,
        DIM,
        bits.join("  "),
        OFF
    );
    let loaded: Vec<&router::Model> = snap.models.iter().filter(|m| m.state == "loaded").collect();
    let slotw = loaded
        .iter()
        .map(|m| {
            m.slots
                .map(|s| fmt::slot_count(s.busy, s.total).len())
                .unwrap_or(3)
        })
        .max()
        .unwrap_or(3);
    for m in &loaded {
        let (busy, total) = m.slots.map(|s| (s.busy, s.total)).unwrap_or((0, 0));
        out.push_str(&format!(
            "{}{:<width$} {}{}\n",
            colour(busy, total),
            fmt::short(&m.id, 40),
            fmt::slot_count(busy, total),
            OFF,
            width = 40usize.saturating_sub(slotw)
        ));
    }
    if let Some(t) = &snap.tts
        && t.loaded
    {
        out.push_str(&format!(
            "{}{:width$} {}/{}{}\n",
            if t.busy > 0 { RED } else { GRN },
            "kokoro",
            t.slot_busy(),
            t.slot_total(),
            OFF,
            width = 40usize.saturating_sub(slotw)
        ));
    }
    if loaded.is_empty() && snap.tts.as_ref().map(|t| !t.loaded).unwrap_or(true) {
        out.push_str(&format!("{DIM}nothing loaded{OFF}\n"));
    }
    // The same warnings the TUI shows: a view that hides them is not honest.
    for w in &snap.warnings {
        out.push_str(&format!("{RED} ! {w}{OFF}\n"));
    }
    print!("{out}");
}

pub fn status(args: &[String]) -> i32 {
    let wait = args.iter().any(|a| a == "--wait");
    let snap = match snapshot_from_daemon() {
        Some(s) => s,
        None => {
            // No daemon: read the box directly, read-only.
            let mut s = daemon::gather(&config::router_url());
            s.from_daemon = false;
            s
        }
    };
    if args.iter().any(|a| a == "--line") {
        println!("{}", line(&snap));
        return 0;
    }
    if !args.iter().any(|a| a == "--once") && !wait {
        // The looping view (the old default): redraw every interval.
        let interval = config::interval();
        loop {
            let s = snapshot_from_daemon().unwrap_or_else(|| {
                let mut s = daemon::gather(&config::router_url());
                s.from_daemon = false;
                s
            });
            print!("\x1b[H\x1b[2J");
            render(&s);
            std::io::stdout().flush().ok();
            std::thread::sleep(interval);
        }
    }
    render(&snap);
    if wait {
        eprintln!("\n{DIM}[any key]{OFF}");
        let _ = crossterm_poll_keypress();
    }
    0
}

/// Block until a key is pressed (the popup's --wait). crossterm comes in with
/// ratatui; raw mode + one byte read is all it takes.
fn crossterm_poll_keypress() -> std::io::Result<()> {
    use ratatui::crossterm::event::{self, Event, KeyEventKind};
    use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    enable_raw_mode()?;
    // The wait is a closure so its errors still pass through the disable
    // below: a terminal left in raw mode keeps the user's input broken after
    // this returns.
    let result = (|| -> std::io::Result<()> {
        loop {
            if event::poll(Duration::from_millis(200))?
                && let Event::Key(k) = event::read()?
                && k.kind == KeyEventKind::Press
            {
                return Ok(());
            }
        }
    })();
    let _ = disable_raw_mode();
    result
}

// ---- models --------------------------------------------------------------------

/// The id/status layer every script used to get from _los_model_ids:
///   (default)     one id per line
///   --resident    loaded, loading or sleeping
///   --loaded      loaded right now (safe to probe /slots with)
///   --status      "<id><TAB><state>" per line
///
/// LOS_URL (or AI_LLAMA_URL) set means "that router, not this box's daemon":
/// the list is read directly from it, so an override can never return the wrong
/// router's ids.
pub fn models(args: &[String]) -> i32 {
    let mode = if args.contains(&"--resident".to_string()) {
        "resident"
    } else if args.contains(&"--loaded".to_string()) {
        "loaded"
    } else if args.contains(&"--status".to_string()) {
        "status"
    } else {
        "all"
    };
    let models: Vec<router::Model> = if let Some(url) = override_url() {
        match router::models(&url, Duration::from_secs(5)) {
            Some(ms) => ms,
            None => {
                eprintln!("los models: {url} did not answer /v1/models");
                return 2;
            }
        }
    } else if let Ok(v) = call(json!({"op": "status"}), Duration::from_secs(5)) {
        if api::is_ok(&v) {
            let snap: daemon::Snapshot =
                serde_json::from_value(v.get("snapshot").cloned().unwrap_or_default())
                    .unwrap_or_default();
            if !snap.router_up {
                eprintln!("los models: {} did not answer /v1/models", snap.router_url);
                return 2;
            }
            snap.models
        } else {
            router::models(&config::router_url(), Duration::from_secs(5)).unwrap_or_else(|| {
                eprintln!(
                    "los models: {} did not answer /v1/models",
                    config::router_url()
                );
                std::process::exit(2);
            })
        }
    } else {
        match router::models(&config::router_url(), Duration::from_secs(5)) {
            Some(ms) => ms,
            None => {
                eprintln!(
                    "los models: {} did not answer /v1/models",
                    config::router_url()
                );
                return 2;
            }
        }
    };
    for m in &models {
        let keep = match mode {
            "resident" => router::is_resident(&m.state),
            "loaded" => m.state == "loaded",
            _ => true,
        };
        if !keep {
            continue;
        }
        if mode == "status" {
            println!("{}\t{}", m.id, m.state);
        } else {
            println!("{}", m.id);
        }
    }
    0
}

// ---- load / unload ---------------------------------------------------------------

/// The unload-and-load proposal for `id` on the local router: the daemon's
/// snapshot when it answers, a direct gather when it does not. None when the
/// load fits, the router is down, or nothing loaded could free the room.
fn drain_plan(id: &str) -> Option<router::LoadPlan> {
    let snap = snapshot_from_daemon().unwrap_or_else(|| {
        let mut s = daemon::gather(&config::router_url());
        s.from_daemon = false;
        s
    });
    if !snap.router_up {
        return None;
    }
    router::load_plan(&snap.models, snap.free_gtt, &snap.measured, id)
}

/// The fit check's proposal: show the plan, confirm it, then run the unloads.
/// `--yes` skips the prompt (scripts); on a terminal the question is asked,
/// and a non-terminal without `--yes` is a refusal -- never a silent unload.
/// True when the load may go on; a declined prompt or a failed unload stops
/// it, the box would not have the room the plan promised.
fn propose_drain(id: &str, plan: &router::LoadPlan, yes: bool) -> bool {
    println!(
        "loading {id} needs {} but only {} is free",
        fmt::gib(plan.need),
        fmt::gib(plan.free)
    );
    println!("unload to make room:");
    for u in &plan.unload {
        let warn = if u.generating {
            "  (generating -- the unload kills the request)"
        } else {
            ""
        };
        println!("  {:<40} frees {}{}", u.id, fmt::gib(u.freed), warn);
    }
    if plan.stays.is_empty() {
        println!("nothing else stays loaded");
    } else {
        println!("stays loaded: {}", plan.stays.join(", "));
    }
    let proceed = if yes {
        true
    } else if std::io::stdin().is_terminal() {
        eprint!("unload {} and load {id}? [y/N] ", plan.unload.len());
        std::io::stderr().flush().ok();
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer).unwrap_or_default();
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    } else {
        eprintln!("los: not a terminal -- re-run with --yes to unload and load");
        return false;
    };
    if !proceed {
        eprintln!("los: cancelled -- {id} not loaded");
        return false;
    }
    for u in &plan.unload {
        eprint!("los: unloading {} ... ", u.id);
        std::io::stderr().flush().ok();
        let r = match call(
            json!({"op": "unload", "model": u.id}),
            Duration::from_secs(60),
        ) {
            Ok(v) if api::is_ok(&v) => Ok(()),
            Ok(v) => Err(api::err_of(&v)),
            Err(_) => router::unload(&config::router_url(), &u.id, Duration::from_secs(30)),
        };
        match r {
            Ok(()) => println!("ok"),
            Err(e) => {
                println!("FAILED");
                eprintln!("los: unload {} failed ({e}) -- {id} not loaded", u.id);
                return false;
            }
        }
    }
    true
}

/// One model in or out, with the listing-when-no-args behaviour los-load had.
/// `--yes` skips the confirmation the fit check asks when the load does not
/// fit and loaded models could be unloaded to make room.
pub fn load(args: &[String]) -> i32 {
    let yes = args.iter().any(|a| a == "--yes");
    let Some(id) = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(|s| s.as_str())
    else {
        // No args: list what the router has and what is loaded.
        let url = override_url().unwrap_or_else(config::router_url);
        let models = router::models(&url, Duration::from_secs(5));
        match models {
            Some(ms) => {
                for m in &ms {
                    println!("  {:<40} {}", m.id, m.state);
                }
                return 0;
            }
            None => {
                eprintln!("los load: {url} did not answer /v1/models");
                return 1;
            }
        }
    };
    // The fit check: the local router only -- an override names a remote one
    // whose GTT this box cannot read.
    if override_url().is_none()
        && let Some(plan) = drain_plan(id)
        && !propose_drain(id, &plan, yes)
    {
        return 1;
    }
    eprint!("los: loading {id} ... ");
    std::io::stderr().flush().ok();
    let result = if let Some(url) = override_url() {
        // Direct: the override names a router the daemon does not watch.
        if let Err(e) = router::load(&url, id, Duration::from_secs(30)) {
            Err(e)
        } else {
            router::wait_loaded(&url, id, Duration::from_secs(5))
        }
    } else {
        match call(json!({"op": "load", "model": id}), Duration::from_secs(660)) {
            Ok(v) if api::is_ok(&v) => Ok(v
                .get("state")
                .and_then(|s| s.as_str())
                .unwrap_or("loaded")
                .to_string()),
            Ok(v) => Err(api::err_of(&v)),
            Err(_) => {
                // Daemon not there: do it directly, the way los-load always did.
                if let Err(e) = router::load(&config::router_url(), id, Duration::from_secs(30)) {
                    Err(e)
                } else {
                    router::wait_loaded(&config::router_url(), id, Duration::from_secs(5))
                }
            }
        }
    };
    match result {
        Ok(state) => {
            if state == "sleeping" {
                println!("is resident but asleep -- the first request wakes it");
            } else {
                println!("loaded");
            }
            0
        }
        Err(e) => {
            println!();
            eprintln!("los: {id}: {e}");
            1
        }
    }
}

pub fn unload(args: &[String]) -> i32 {
    let Some(id) = args.first() else {
        eprintln!("usage: los unload <model>");
        return 1;
    };
    let result = if let Some(url) = override_url() {
        router::unload(&url, id, Duration::from_secs(30))
    } else {
        match call(
            json!({"op": "unload", "model": id}),
            Duration::from_secs(60),
        ) {
            Ok(v) if api::is_ok(&v) => Ok(()),
            Ok(v) => Err(api::err_of(&v)),
            Err(_) => router::unload(&config::router_url(), id, Duration::from_secs(30)),
        }
    };
    match result {
        Ok(()) => {
            println!("unload {id} ... ok");
            0
        }
        Err(e) => {
            eprintln!("unload {id} ... FAILED ({e})");
            1
        }
    }
}

// ---- delete ------------------------------------------------------------------------

/// Delete a model's files from disk -- the TUI's enter menu offers the same
/// action behind a confirmation. A resident model unloads first; the router
/// drops the id from its list on the rescan. The preset ini's section and the
/// fetch script's line stay behind: `los check` flags the dead section, and a
/// re-run of the fetch script is the way the model comes back.
pub fn delete(args: &[String]) -> i32 {
    let Some(id) = args.first() else {
        eprintln!("usage: los delete <model>");
        return 1;
    };
    let result = if let Some(url) = override_url() {
        // Direct: the override names a router the daemon does not watch. Its
        // preset ini is not this box's, so no section cleanup here.
        router::delete_model(&url, id, false)
    } else {
        match call(
            json!({"op": "delete", "model": id}),
            Duration::from_secs(180),
        ) {
            Ok(v) if api::is_ok(&v) => Ok(v.get("freed").and_then(|n| n.as_u64()).unwrap_or(0)),
            Ok(v) => Err(api::err_of(&v)),
            Err(_) => router::delete_model(&config::router_url(), id, true),
        }
    };
    match result {
        Ok(freed) => {
            if freed > 0 {
                println!("delete {id} ... ok, freed {}", fmt::gib(freed));
            } else {
                println!("delete {id} ... ok (nothing left on disk)");
            }
            0
        }
        Err(e) => {
            eprintln!("delete {id} ... FAILED ({e})");
            1
        }
    }
}

// ---- drain -------------------------------------------------------------------------

pub fn drain(args: &[String]) -> i32 {
    let idle = args.contains(&"--idle".to_string());
    let result = if let Some(url) = override_url() {
        // Direct: the override names a router the daemon does not watch.
        direct_drain(idle, &url, false)
    } else {
        let op = if idle { "drain-idle" } else { "drain" };
        match call(json!({"op": op}), Duration::from_secs(120)) {
            Ok(v) if api::is_ok(&v) => Ok(v),
            Ok(v) => Err(api::err_of(&v)),
            Err(_) => direct_drain(idle, &config::router_url(), true),
        }
    };
    match result {
        Ok(v) => {
            // One message shape for both modes and both paths (daemon or
            // direct): the full drain used to say nothing at all on success.
            if let Some(n) = v.get("drained").and_then(|n| n.as_u64()) {
                if n == 0 {
                    println!("nothing{} to drain", if idle { " idle" } else { "" });
                } else {
                    println!("drained {n}");
                }
            }
            0
        }
        Err(e) => {
            eprintln!("los drain: {e}");
            1
        }
    }
}

/// The old los-drain / drain-idle behaviour, driven directly. `with_tts` is only
/// set for the local router: an override names a remote one, and the Kokoro
/// daemon here is not part of it.
fn direct_drain(idle: bool, url: &str, with_tts: bool) -> Result<Value, String> {
    let mode = if idle { "loaded" } else { "resident" };
    let ms =
        router::models(url, Duration::from_secs(5)).ok_or_else(|| format!("{url} unreachable"))?;
    let mut errors = Vec::new();
    let mut drained = 0usize;
    for m in ms.iter().filter(|m| {
        (mode == "resident" && router::is_resident(&m.state))
            || (mode == "loaded" && m.state == "loaded")
    }) {
        if idle {
            match m
                .slots
                .or_else(|| router::probe_slots(url, &m.id, Duration::from_secs(5)))
            {
                Some(s) if s.busy > 0 => {
                    eprintln!("skip {} ({} slot(s) generating)", m.id, s.busy);
                    continue;
                }
                None => {
                    eprintln!("skip {} (slot state unknown)", m.id);
                    continue;
                }
                _ => {}
            }
        }
        print!("unload {} ... ", m.id);
        std::io::stdout().flush().ok();
        match router::unload(url, &m.id, Duration::from_secs(30)) {
            Ok(()) => {
                println!("ok");
                drained += 1;
            }
            Err(e) => {
                println!("FAILED");
                errors.push(format!("{}: {e}", m.id));
            }
        }
    }
    if with_tts
        && let Some(t) = tts::status()
        && t.loaded
        && (!idle || t.busy == 0)
    {
        print!("unload kokoro (tts) ... ");
        std::io::stdout().flush().ok();
        match tts::control("unload") {
            Ok(()) => {
                println!("ok");
                drained += 1;
            }
            Err(e) => {
                println!("FAILED ({e})");
                errors.push(format!("kokoro: {e}"));
            }
        }
    }
    if errors.is_empty() {
        Ok(json!({"ok": true, "drained": drained}))
    } else {
        Err(errors.join("; "))
    }
}

// ---- stop / start / restart / snapshot / check ----------------------------------------

/// Stop the router unit. The los daemon keeps running: it replays the resident
/// set when the router comes back (see specs/los.md).
pub fn stop(_args: &[String]) -> i32 {
    match call(json!({"op": "router-stop"}), Duration::from_secs(60)) {
        Ok(v) if api::is_ok(&v) => {
            println!("stopped {}", config::router_unit());
            0
        }
        Ok(v) => {
            eprintln!("los stop: {}", api::err_of(&v));
            1
        }
        Err(_) => {
            // No daemon: stop the unit directly.
            match config::stop_service(config::router_unit()) {
                Ok(()) => {
                    println!("stopped {}", config::router_unit());
                    0
                }
                Err(e) => {
                    eprintln!("los stop: {e}");
                    1
                }
            }
        }
    }
}

/// Start the router unit and wait until it answers. The daemon's replay then
/// brings the resident models back on its own.
pub fn start(_args: &[String]) -> i32 {
    match call(json!({"op": "router-start"}), Duration::from_secs(90)) {
        Ok(v) if api::is_ok(&v) => {
            println!("started {}", config::router_unit());
            0
        }
        Ok(v) => {
            eprintln!("los start: {}", api::err_of(&v));
            1
        }
        Err(_) => {
            // No daemon: start the unit directly.
            match config::start_service(config::router_unit()) {
                Ok(()) => {
                    println!("started {}", config::router_unit());
                    0
                }
                Err(e) => {
                    eprintln!("los start: {e}");
                    1
                }
            }
        }
    }
}

pub fn restart(_args: &[String]) -> i32 {
    match call(json!({"op": "restart"}), Duration::from_secs(90)) {
        Ok(v) if api::is_ok(&v) => {
            println!("restarted {}", config::router_unit());
            0
        }
        Ok(v) => {
            eprintln!("los restart: {}", api::err_of(&v));
            1
        }
        Err(_) => {
            // No daemon: restart the unit directly.
            match config::restart_service(config::router_unit()) {
                Ok(()) => {
                    println!("restarted {}", config::router_unit());
                    0
                }
                Err(e) => {
                    eprintln!("los restart: {e}");
                    1
                }
            }
        }
    }
}

pub fn snapshot(_args: &[String]) -> i32 {
    match call(json!({"op": "snapshot"}), Duration::from_secs(15)) {
        Ok(v) if api::is_ok(&v) => {
            let ids = v
                .get("resident")
                .and_then(|r| r.as_array())
                .cloned()
                .unwrap_or_default();
            let ids: Vec<String> = ids
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            println!(
                "snapshot: {} -> {}",
                config::state_file().display(),
                if ids.is_empty() {
                    "nothing".to_string()
                } else {
                    ids.join(", ")
                }
            );
            0
        }
        Ok(v) => {
            eprintln!("los snapshot: {}", api::err_of(&v));
            1
        }
        Err(_) => {
            // Direct: read the router, write the file.
            match router::models(&config::router_url(), Duration::from_secs(5)) {
                Some(ms) => {
                    let ids: Vec<String> = ms
                        .iter()
                        .filter(|m| router::is_resident(&m.state))
                        .map(|m| m.id.clone())
                        .collect();
                    crate::state::write_snapshot(&ids);
                    println!(
                        "snapshot: {} -> {}",
                        config::state_file().display(),
                        if ids.is_empty() {
                            "nothing".to_string()
                        } else {
                            ids.join(", ")
                        }
                    );
                    0
                }
                None => {
                    eprintln!(
                        "los snapshot: {} did not answer /v1/models",
                        config::router_url()
                    );
                    1
                }
            }
        }
    }
}

pub fn check(_args: &[String]) -> i32 {
    let ini = config::preset_ini();
    let v = match call(json!({"op": "check"}), Duration::from_secs(15)) {
        Ok(v) => v,
        Err(_) => {
            // Direct: the sections vs the ids, the way los-check did.
            let sections = gpu::ini_sections(&ini);
            let ids: Vec<String> = router::models(&config::router_url(), Duration::from_secs(5))
                .map(|ms| ms.into_iter().map(|m| m.id).collect())
                .unwrap_or_default();
            let dead: Vec<String> = sections
                .iter()
                .filter(|s| !ids.contains(s))
                .cloned()
                .collect();
            let sectionless: Vec<String> = ids
                .iter()
                .filter(|i| !sections.contains(i))
                .cloned()
                .collect();
            return report_check(&dead, &sectionless, &ini);
        }
    };
    if let Some(obj) = v.get("dead").and_then(|d| d.as_array()) {
        let dead: Vec<String> = obj
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        let sectionless: Vec<String> = v
            .get("sectionless")
            .and_then(|s| s.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        report_check(&dead, &sectionless, &ini)
    } else {
        eprintln!("los check: {}", api::err_of(&v));
        1
    }
}

fn report_check(dead: &[String], sectionless: &[String], ini: &std::path::Path) -> i32 {
    if dead.is_empty() && sectionless.is_empty() {
        println!(
            "los check: the sections in {} match the router's model ids",
            ini.display()
        );
        return 0;
    }
    let mut rc = 0;
    if !dead.is_empty() {
        eprintln!("los check: ini sections the router does not serve (ignored -- fix the name,");
        eprintln!("           add the model, or drop the section):");
        for d in dead {
            eprintln!("  {d}");
        }
        rc = 1;
    }
    if !sectionless.is_empty() {
        println!(
            "los check: served models with no section in {} (running on [*] defaults):",
            ini.display()
        );
        for s in sectionless {
            println!("  {s}");
        }
    }
    rc
}

// ---- tts ---------------------------------------------------------------------------

pub fn tts_cmd(args: &[String]) -> i32 {
    let op = args.first().map(|s| s.as_str()).unwrap_or("status");
    match op {
        "status" | "load" | "unload" => {
            let v = match call(json!({"op": "tts", "action": op}), Duration::from_secs(130)) {
                Ok(v) => v,
                Err(_) => match op {
                    "status" => match tts::status() {
                        Some(t) => json!({"ok": true, "tts": t}),
                        None => {
                            json!({"ok": false, "error": format!("no daemon at {}", tts::socket_path().display())})
                        }
                    },
                    a => match tts::control(a) {
                        Ok(()) => json!({"ok": true}),
                        Err(e) => json!({"ok": false, "error": e}),
                    },
                },
            };
            if !api::is_ok(&v) {
                eprintln!("los tts: {}", api::err_of(&v));
                return 1;
            }
            if op != "status" {
                println!("kokoro {op} ... ok");
                return 0;
            }
            if let Some(t) = v.get("tts") {
                let loaded = t.get("loaded").and_then(|v| v.as_bool()).unwrap_or(false);
                let busy = t.get("busy").and_then(|v| v.as_u64()).unwrap_or(0);
                let rss = t.get("rss_mb").and_then(|v| v.as_u64()).unwrap_or(0);
                let idle = t.get("idle_s").and_then(|v| v.as_u64()).unwrap_or(0);
                let loads = t.get("loads").and_then(|v| v.as_u64()).unwrap_or(0);
                let spoken = t.get("spoken_s").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let idle_unload = t.get("idle_unload_s").and_then(|v| v.as_u64());
                let state = if busy > 0 {
                    format!("busy ({busy} speaking)")
                } else if loaded {
                    "loaded".into()
                } else {
                    "unloaded".into()
                };
                println!(
                    "kokoro  {:<9} rss {rss} MiB  idle {idle}s  loads {loads}  spoken {spoken:.0}s{}",
                    state,
                    match idle_unload {
                        // 0 is the daemon's "off": it never unloads on its own.
                        Some(0) => "  (idle-unload off)".to_string(),
                        Some(s) => format!("  (idle-unload {s}s)"),
                        None => String::new(),
                    }
                );
            }
            0
        }
        "speak" => {
            // An explicit "speak now" from a human: allow the load `ai-say`
            // refuses to trigger.
            let text = &args[1..];
            if text.is_empty() {
                eprintln!("los tts speak TEXT");
                return 1;
            }
            let ai_say = config::dot_dir().join("bin").join("ai-say");
            let status = std::process::Command::new(ai_say)
                .args(text)
                .env("KOKORO_SOCKET", tts::socket_path())
                .env("KOKORO_ALLOW_LOAD", "1")
                .status();
            match status {
                Ok(s) if s.success() => 0,
                _ => 1,
            }
        }
        "-h" | "--help" => {
            println!(
                "los tts [status|load|unload|speak TEXT]   the resident Kokoro TTS (kokoro-tts.service)"
            );
            println!(
                "                                      (unloaded = silent: plain 'say' will not load it)"
            );
            0
        }
        _ => {
            eprintln!("los tts: unknown action {op}");
            1
        }
    }
}

// ---- voice ---------------------------------------------------------------------------

/// `los voice [status|speak TEXT]`: the voice addon's speak path (specs/voice.md).
/// Both verbs go through the daemon; the addon owns the Kokoro gate, the
/// system-TTS fallback and the spoke stamp.
pub fn voice_cmd(args: &[String]) -> i32 {
    match args.first().map(|s| s.as_str()) {
        Some("status") => {
            match call(
                json!({"op": "voice", "action": "status"}),
                Duration::from_secs(5),
            ) {
                Ok(v) if api::is_ok(&v) => {
                    let state = match v.get("tts") {
                        None | Some(Value::Null) => "no daemon".to_string(),
                        Some(t) => {
                            let loaded = t.get("loaded").and_then(|b| b.as_bool()).unwrap_or(false);
                            let busy = t.get("busy").and_then(|b| b.as_u64()).unwrap_or(0);
                            if busy > 0 {
                                "loaded (busy)".to_string()
                            } else if loaded {
                                "loaded".to_string()
                            } else {
                                "unloaded".to_string()
                            }
                        }
                    };
                    let fb = v.get("fallback").and_then(|f| f.as_str()).unwrap_or("none");
                    // A build with the in-process Kokoro (feature tts-native)
                    // speaks there first, so that is the headline; the daemon's
                    // own state stays in the api reply for anything that wants it.
                    let native = v.get("native").and_then(|b| b.as_bool()).unwrap_or(false);
                    let kokoro = if native { "in-process" } else { state.as_str() };
                    println!("kokoro {kokoro}  fallback {fb}");
                    0
                }
                Ok(v) => {
                    eprintln!("los voice: {}", api::err_of(&v));
                    1
                }
                Err(e) => {
                    eprintln!("los voice: the daemon is not running ({e})");
                    1
                }
            }
        }
        Some("speak") => {
            let text = &args[1..];
            if text.is_empty() {
                eprintln!("los voice speak TEXT");
                return 1;
            }
            // An explicit "speak now" from a human: the model may load, the
            // same rule `los tts speak` follows.
            let req = json!({"op": "voice", "action": "speak", "text": text.join(" "), "allow_load": true});
            // 130 s: a cold model load takes seconds, and the addon's own
            // read timeout is 120 s.
            match call(req, Duration::from_secs(130)) {
                Ok(v) if api::is_ok(&v) => {
                    let via = v.get("via").and_then(|s| s.as_str()).unwrap_or("?");
                    match v.get("fallback_reason").and_then(|s| s.as_str()) {
                        Some(r) => println!("spoke via {via} ({r})"),
                        None => println!("spoke via {via}"),
                    }
                    0
                }
                Ok(v) => {
                    eprintln!("los voice: {}", api::err_of(&v));
                    1
                }
                Err(e) => {
                    eprintln!("los voice: the daemon is not running ({e})");
                    1
                }
            }
        }
        Some("-h") | Some("--help") => {
            println!(
                "los voice [status|speak TEXT]   the voice addon's speak path (Kokoro, system-TTS fallback)"
            );
            0
        }
        _ => {
            eprintln!(
                "los voice: unknown action {}",
                args.first().map(|s| s.as_str()).unwrap_or("")
            );
            eprintln!("usage: los voice [status|speak TEXT]");
            1
        }
    }
}

// ---- herdr --------------------------------------------------------------------------

pub fn herdr_cmd(args: &[String]) -> i32 {
    match args.first().map(|s| s.as_str()) {
        Some("startup") => {
            crate::herdr::startup();
            0
        }
        _ => {
            eprintln!("usage: los herdr startup");
            1
        }
    }
}

// ---- addons ------------------------------------------------------------------------

/// `los addons`: the compiled-in addons and their runtime state. The list is
/// daemon-side (the addons live in the daemon process), so there is no
/// direct-read fallback: no daemon, nothing to list.
pub fn addons(_args: &[String]) -> i32 {
    match call(json!({"op": "addons"}), Duration::from_secs(5)) {
        Ok(v) if api::is_ok(&v) => {
            let list = v
                .get("addons")
                .and_then(|a| a.as_array())
                .cloned()
                .unwrap_or_default();
            if list.is_empty() {
                println!("no addons compiled into this build");
                return 0;
            }
            let width = list
                .iter()
                .filter_map(|a| a.get("name")?.as_str())
                .map(|n| n.chars().count())
                .max()
                .unwrap_or(0);
            for a in &list {
                let Some(name) = a.get("name").and_then(|n| n.as_str()) else {
                    continue;
                };
                let enabled = a.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false);
                let (state, style) = if enabled { ("on", GRN) } else { ("off", DIM) };
                println!("{name:<width$}  {style}{state}{OFF}", width = width);
            }
            0
        }
        Ok(v) => {
            eprintln!("los addons: {}", api::err_of(&v));
            1
        }
        Err(e) => {
            eprintln!("los addons: the daemon is not running ({e})");
            1
        }
    }
}

/// `los monitoring [status|snapshot|usage]`: a quick look at what the
/// monitoring addon has captured, for the shell. The full interactive view is
/// the TUI's monitoring view (^M chats, ^S stats). `snapshot` lists the
/// chats, `usage` the per-day token table,
/// `status` the addon's state.
pub fn monitoring(args: &[String]) -> i32 {
    let what = args.first().map(|s| s.as_str()).unwrap_or("snapshot");
    let req = match what {
        "usage" => json!({"op": "monitoring", "what": "usage", "grain": "day"}),
        "status" => json!({"op": "monitoring", "what": "status"}),
        _ => json!({"op": "monitoring", "what": "snapshot"}),
    };
    match call(req, Duration::from_secs(5)) {
        Ok(v) if api::is_ok(&v) => {
            match what {
                "status" => {
                    let running = v.get("running").and_then(|r| r.as_bool()).unwrap_or(false);
                    let chats = v.get("chats").and_then(|c| c.as_u64()).unwrap_or(0);
                    let dropped = v.get("dropped").and_then(|c| c.as_u64()).unwrap_or(0);
                    println!(
                        "monitoring: {} ({chats} chats, {dropped} dropped)",
                        if running { "running" } else { "off" }
                    );
                }
                "usage" => {
                    let rows = v
                        .get("rows")
                        .and_then(|r| r.as_array())
                        .cloned()
                        .unwrap_or_default();
                    if rows.is_empty() {
                        println!("no usage recorded yet");
                    }
                    for row in &rows {
                        let period = row.get("period").and_then(|p| p.as_str()).unwrap_or("?");
                        let reqs = row
                            .pointer("/total/requests")
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0);
                        let prompt = row
                            .pointer("/total/prompt")
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0);
                        let generated = row
                            .pointer("/total/generated")
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0);
                        println!("{period}  {reqs} req  {prompt} prompt  {generated} generated");
                    }
                }
                _ => {
                    let chats = v
                        .get("chats")
                        .and_then(|c| c.as_array())
                        .cloned()
                        .unwrap_or_default();
                    if chats.is_empty() {
                        println!("no chats captured yet");
                    }
                    for c in &chats {
                        let id = c.get("id").and_then(|i| i.as_str()).unwrap_or("?");
                        let model = c.get("model").and_then(|m| m.as_str()).unwrap_or("?");
                        let turns = c.get("turns").and_then(|t| t.as_u64()).unwrap_or(0);
                        let name = c.get("name").and_then(|n| n.as_str()).unwrap_or("");
                        let label = if name.is_empty() { id } else { name };
                        println!("{label}  {model}  {turns} turns");
                    }
                    let dropped = v.get("dropped").and_then(|c| c.as_u64()).unwrap_or(0);
                    if dropped > 0 {
                        println!("{DIM}dropped {dropped} on a full queue{OFF}");
                    }
                }
            }
            0
        }
        Ok(v) => {
            eprintln!("los monitoring: {}", api::err_of(&v));
            1
        }
        Err(e) => {
            eprintln!("los monitoring: the daemon is not running ({e})");
            1
        }
    }
}

/// `los addon <name> on|off`: toggle one addon -- the same op the TUI's ^P
/// popup sends. The daemon starts/stops it and rewrites the prefs file, so
/// the state survives a restart.
pub fn addon_cmd(args: &[String]) -> i32 {
    if args.len() != 2 || !matches!(args[1].as_str(), "on" | "off") {
        eprintln!("usage: los addon <name> on|off");
        return 1;
    }
    let enable = args[1] == "on";
    // The toggle can start a thread and write a frame through the helper
    // (sudo); generous, but bounded.
    match call(
        json!({"op": "addon", "name": args[0], "enable": enable}),
        Duration::from_secs(15),
    ) {
        Ok(v) if api::is_ok(&v) => {
            println!(
                "addon {} {}",
                args[0],
                if enable { "enabled" } else { "disabled" }
            );
            0
        }
        Ok(v) => {
            eprintln!("los addon: {}", api::err_of(&v));
            1
        }
        Err(e) => {
            eprintln!("los addon: the daemon is not running ({e})");
            1
        }
    }
}

/// `los overlay <event>`: push one overlay event to the addons -- a request
/// for a temporary animation (the voice sequence is the first sender). The
/// daemon forwards it to every enabled addon and each answers or refuses.
pub fn overlay(args: &[String]) -> i32 {
    if args.len() != 1 || args[0].is_empty() {
        eprintln!("usage: los overlay <event>");
        return 1;
    }
    match call(
        json!({"op": "overlay", "event": args[0]}),
        Duration::from_secs(5),
    ) {
        Ok(v) if api::is_ok(&v) => {
            println!("overlay {} sent", args[0]);
            0
        }
        Ok(v) => {
            eprintln!("los overlay: {}", api::err_of(&v));
            1
        }
        Err(e) => {
            eprintln!("los overlay: the daemon is not running ({e})");
            1
        }
    }
}

/// `los huggingface [search <query> | details <repo> | download <repo> |
/// job | cancel]`: the huggingface addon's control surface
/// (specs/huggingface.md). The TUI's model filter is the interactive path;
/// these verbs drive the same API by hand.
pub fn huggingface(args: &[String]) -> i32 {
    let what = args.first().map(|s| s.as_str()).unwrap_or("job");
    let repo_arg = |args: &[String]| -> Result<String, i32> {
        match args.get(1) {
            Some(r) if !r.is_empty() => Ok(r.clone()),
            _ => {
                eprintln!("usage: los huggingface {what} <owner/name>");
                Err(2)
            }
        }
    };
    let req = match what {
        "search" => {
            let q = args[1..].join(" ");
            if q.trim().chars().count() < 4 {
                eprintln!("los huggingface search needs more than 3 characters");
                return 2;
            }
            json!({"op": "huggingface", "action": "search", "q": q})
        }
        "details" => match repo_arg(args) {
            Ok(repo) => json!({"op": "huggingface", "action": "details", "repo": repo}),
            Err(c) => return c,
        },
        "download" => match repo_arg(args) {
            Ok(repo) => {
                let mut req = json!({"op": "huggingface", "action": "download", "repo": repo});
                if let Some(preset) = args.get(2).filter(|s| !s.is_empty()) {
                    req["preset"] = json!(preset);
                }
                req
            }
            Err(c) => return c,
        },
        "cancel" => json!({"op": "huggingface", "action": "cancel"}),
        "job" => json!({"op": "huggingface", "action": "job"}),
        other => {
            eprintln!(
                "los huggingface: unknown action '{other}' (search|details|download|job|cancel)"
            );
            return 2;
        }
    };
    let reply = match call(req, Duration::from_secs(30)) {
        Ok(v) if api::is_ok(&v) => v,
        Ok(v) => {
            eprintln!("huggingface: {}", api::err_of(&v));
            return 1;
        }
        Err(e) => {
            eprintln!("huggingface: {e}");
            return 1;
        }
    };
    match what {
        "search" => {
            let hits = reply
                .get("results")
                .and_then(|r| r.as_array())
                .cloned()
                .unwrap_or_default();
            if hits.is_empty() {
                println!("no huggingface results");
            }
            for h in &hits {
                let repo = h.get("repo").and_then(|x| x.as_str()).unwrap_or("?");
                let dl = h.get("downloads").and_then(|x| x.as_u64()).unwrap_or(0);
                let likes = h.get("likes").and_then(|x| x.as_u64()).unwrap_or(0);
                println!("{repo}  {dl} downloads  {likes} likes");
            }
        }
        "details" => {
            let p = reply.get("plan").cloned().unwrap_or(json!({}));
            let get = |k: &str| p.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            println!("id: {}", get("id"));
            println!("repo: {}", get("repo"));
            let quant = get("quant");
            println!("quant: {}", if quant.is_empty() { "-" } else { &quant });
            match p.get("context_length").and_then(|x| x.as_u64()) {
                Some(c) => println!("recommended context: {c} tokens"),
                None => println!("recommended context: unknown"),
            }
            let arch = get("architecture");
            if !arch.is_empty() {
                println!("architecture: {arch}");
            }
            println!("dest: {}", get("dest_display"));
            let total = p.get("total_bytes").and_then(|x| x.as_u64()).unwrap_or(0);
            let files = p
                .get("files")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            println!("files ({}):", fmt::gib(total));
            for f in &files {
                let path = f.get("path").and_then(|x| x.as_str()).unwrap_or("?");
                let size = f.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
                println!("  {path}  {}", fmt::gib(size));
            }
            let on_disk = p
                .get("already_on_disk")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            if on_disk {
                println!("already on disk");
            }
            let presets = p
                .get("presets")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            if !presets.is_empty() {
                println!("presets (schedule: los huggingface download <repo> <kind>):");
                for o in &presets {
                    let kind = o.get("kind").and_then(|x| x.as_str()).unwrap_or("?");
                    let title = o.get("title").and_then(|x| x.as_str()).unwrap_or(kind);
                    let rec = if o
                        .get("recommended")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false)
                    {
                        " *"
                    } else {
                        ""
                    };
                    let c = o.get("context").and_then(|x| x.as_u64()).unwrap_or(0);
                    let np = o.get("slots").and_then(|x| x.as_u64()).unwrap_or(0);
                    let per = o.get("per_slot").and_then(|x| x.as_u64()).unwrap_or(0);
                    let est = o.get("est_bytes").and_then(|x| x.as_u64()).unwrap_or(0);
                    println!("  {kind:<8} {title}{rec}");
                    println!(
                        "           c {c}  np {np}  per slot {per}  est. {}",
                        fmt::gib(est)
                    );
                    if let Some(note) = o.get("note").and_then(|x| x.as_str()) {
                        println!("           {note}");
                    }
                }
            }
        }
        "download" => {
            if let Some(j) = reply.get("job") {
                print_hf_job(j);
            }
        }
        "job" => match reply.get("job") {
            Some(j) if !j.is_null() => print_hf_job(j),
            _ => println!("no download job"),
        },
        "cancel" => println!("cancel requested"),
        _ => {}
    }
    0
}

/// One download job's progress line, for `los huggingface download|job`.
fn print_hf_job(j: &Value) {
    let repo = j.get("repo").and_then(|x| x.as_str()).unwrap_or("?");
    let id = j.get("id").and_then(|x| x.as_str()).unwrap_or("");
    let phase = j.get("phase").and_then(|x| x.as_str()).unwrap_or("?");
    let done = j.get("done_bytes").and_then(|x| x.as_u64()).unwrap_or(0);
    let total = j.get("total_bytes").and_then(|x| x.as_u64()).unwrap_or(0);
    let files_done = j.get("files_done").and_then(|x| x.as_u64()).unwrap_or(0);
    let files_total = j.get("files_total").and_then(|x| x.as_u64()).unwrap_or(0);
    let label = if id.is_empty() { repo } else { id };
    let pct = (done.min(total) * 100).checked_div(total).unwrap_or(0);
    println!(
        "{label}  {phase}  {} / {}  ({pct}%, {files_done}/{files_total} files)",
        fmt::gib(done),
        fmt::gib(total)
    );
    if let Some(e) = j.get("error").and_then(|x| x.as_str())
        && !e.is_empty()
    {
        println!("  {e}");
    }
}
// ---- remotes: the federated peer list (remote-los-federation) ------------------------

/// "5s ago" / "3m ago" / "2h ago" / "never" -- the poll freshness of a peer.
fn ago(ts: Option<u64>) -> String {
    let Some(t) = ts else {
        return "never".to_string();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let d = now.saturating_sub(t);
    if d < 60 {
        format!("{d}s ago")
    } else if d < 3600 {
        format!("{}m ago", d / 60)
    } else {
        format!("{}h ago", d / 3600)
    }
}

/// `los remotes`: the configured peers and what the daemon last saw from each
/// (state, models, free memory, poll freshness). With the daemon down the
/// configured list alone still prints -- a missing daemon never hides the
/// intent, and `los remote test <name>` checks one peer live.
pub fn remotes(_args: &[String]) -> i32 {
    let cfg = remotes::read();
    let local = config::local_name();
    if cfg.remotes.is_empty() {
        println!("no remotes configured (this box: {local})");
        println!("add one with: los remote add http://<host>:7080 [name]");
        return 0;
    }
    let snap = snapshot_from_daemon();
    let states: Vec<remotes::RemoteState> =
        snap.as_ref().map(|s| s.remotes.clone()).unwrap_or_default();
    if snap.is_none() {
        println!(
            "(the daemon did not answer: showing the configured list; `los remote test <name>` checks a peer live)"
        );
    }
    println!("this box: {local}");
    for r in &cfg.remotes {
        let name = r.name();
        println!("{name}  {}", r.url);
        match states.iter().find(|s| s.name == name) {
            Some(s) => {
                let free = s
                    .free_gtt
                    .map(|g| format!(", {} free", fmt::gib(g)))
                    .unwrap_or_default();
                println!(
                    "  {} - {} model(s){free} - polled {}",
                    s.status,
                    s.models.len(),
                    ago(s.last_poll)
                );
                if !s.models.is_empty() {
                    let ids: Vec<String> = s
                        .models
                        .iter()
                        .map(|m| format!("{} ({})", m.id, m.state))
                        .collect();
                    println!("    {}", ids.join(", "));
                }
            }
            None => {
                let note = if r.enabled {
                    "not polled yet"
                } else {
                    "disabled"
                };
                println!("  {note}");
            }
        }
    }
    0
}

/// `los remote`: the write side of the peer list.
///   los remote                  the list (same as `los remotes`)
///   los remote add <url> [name] add a peer
///   los remote remove <name>    remove a peer, and the pins that named it
///   los remote test <name|url>  poll one peer's /v1/peers now
pub fn remote(args: &[String]) -> i32 {
    match args.first().map(|s| s.as_str()).unwrap_or("") {
        "" | "list" => remotes(args),
        "add" => remote_add(&args[1..]),
        "remove" | "rm" => remote_remove(&args[1..]),
        "test" => remote_test(&args[1..]),
        other => {
            eprintln!("los remote: unknown subcommand '{other}'");
            eprintln!("usage: los remote [add <url> [name] | remove <name> | test <name|url>]");
            1
        }
    }
}

fn remote_add(args: &[String]) -> i32 {
    let Some(url) = args.first() else {
        eprintln!("usage: los remote add <url> [name]");
        return 1;
    };
    let mut cfg = remotes::read();
    cfg.remotes.push(remotes::Remote {
        url: url.clone(),
        name: args.get(1).cloned(),
        enabled: true,
    });
    let local = config::local_name();
    if let Err(e) = remotes::validate(&cfg, &local) {
        eprintln!("los remote add: {e}");
        return 1;
    }
    if let Err(e) = remotes::write(&cfg) {
        eprintln!("los remote add: {e}");
        return 1;
    }
    let added = cfg.remotes.last().map(|r| r.name()).unwrap_or_default();
    println!("added {added} -> {url}");
    println!(
        "the daemon picks it up within one heartbeat; `los remote test {added}` checks it now"
    );
    0
}

fn remote_remove(args: &[String]) -> i32 {
    let Some(name) = args.first() else {
        eprintln!("usage: los remote remove <name>");
        return 1;
    };
    let mut cfg = remotes::read();
    let before = cfg.remotes.len();
    cfg.remotes.retain(|r| r.name() != *name);
    if cfg.remotes.len() == before {
        eprintln!("los remote remove: no remote named '{name}'");
        return 1;
    }
    if let Err(e) = remotes::write(&cfg) {
        eprintln!("los remote remove: {e}");
        return 1;
    }
    // Drop the pins that named it: they would fall back to local-wins anyway,
    // but a pin to a box that is gone should not linger in the file.
    let mut ov = overrides::read();
    ov.serve_from.retain(|_, server| server != name);
    if let Err(e) = overrides::write(&ov) {
        eprintln!(
            "los remote remove: the peer is gone, but a serve-from pin could not be cleaned: {e}"
        );
    }
    println!("removed {name}");
    0
}

fn remote_test(args: &[String]) -> i32 {
    let Some(target) = args.first() else {
        eprintln!("usage: los remote test <name|url>");
        return 1;
    };
    // A configured name resolves through the file; anything else is a URL.
    let url = match remotes::read().remotes.iter().find(|r| r.name() == *target) {
        Some(r) => r.url.clone(),
        None => target.clone(),
    };
    match remotes::poll(&url, Duration::from_secs(5)) {
        remotes::PollResult::Up { models, free_gtt } => {
            let free = free_gtt
                .map(|g| format!(", {} free", fmt::gib(g)))
                .unwrap_or_default();
            println!("{} is up - {} model(s){free}", target, models.len());
            for m in &models {
                println!("  {}  {}", m.id, m.state);
            }
            0
        }
        remotes::PollResult::Unsupported => {
            println!("{target} answered, but has no /v1/peers: its los is too old to federate");
            1
        }
        remotes::PollResult::Down(e) => {
            println!("{target} is down: {e}");
            1
        }
    }
}

/// `los serve-from`: the collision pins (which box serves an id more than one
/// lists). The daemon reads these on every request, so a change takes effect
/// at once -- no restart, no waiting for a heartbeat.
///   los serve-from                    every pin
///   los serve-from <model>            who serves <model> now
///   los serve-from <model> <server>   pin <model> to <server>
///   los serve-from <model> --clear    drop the pin (local-wins again)
pub fn serve_from(args: &[String]) -> i32 {
    let mut ov = overrides::read();
    match args {
        [] => {
            if ov.serve_from.is_empty() {
                println!(
                    "no serve-from pins (this box serves each model it lists, else the first peer that does)"
                );
            } else {
                for (model, server) in &ov.serve_from {
                    println!("{model} -> {server}");
                }
            }
            0
        }
        [model] => {
            match ov.serve_from.get(model) {
                Some(server) => println!("{model} is pinned to {server}"),
                None => println!(
                    "{model} has no pin (this box serves it if it lists it, else the first peer that does)"
                ),
            }
            0
        }
        [model, clear] if clear.as_str() == "--clear" => {
            if ov.serve_from.remove(model).is_none() {
                eprintln!("los serve-from: '{model}' has no pin to clear");
                return 1;
            }
            if let Err(e) = overrides::write(&ov) {
                eprintln!("los serve-from: {e}");
                return 1;
            }
            println!("cleared the pin for {model}");
            0
        }
        [model, server] => {
            let local = config::local_name();
            let peers: Vec<String> = remotes::read().remotes.iter().map(|r| r.name()).collect();
            let ok = server == "local" || server == &local || peers.iter().any(|p| p == server);
            if !ok {
                eprintln!("los serve-from: '{server}' is not this box or a configured peer");
                let mut known = peers;
                known.push(local.clone());
                eprintln!("known names: {}, or the literal 'local'", known.join(", "));
                return 1;
            }
            ov.serve_from.insert(model.clone(), server.clone());
            if let Err(e) = overrides::write(&ov) {
                eprintln!("los serve-from: {e}");
                return 1;
            }
            println!("serving {model} from {server}");
            0
        }
        _ => {
            eprintln!("usage: los serve-from [<model> [<server> | --clear]]");
            1
        }
    }
}
