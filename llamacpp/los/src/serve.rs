// `los serve` -- run the router in the FOREGROUND, mirroring the daemon's shape
// on this host. Replaces the los-server shell function: for an ad-hoc run
// outside the unit, e.g. on a different LOS_PORT or with a different build. The
// daemon unit owns :7070, so stop it first (`systemctl --user stop
// llama-router.service`, or on the Mac `launchctl bootout
// gui/$(id -u)/com.zeachco.llama-router`) or pass a free LOS_PORT.
//
// Daemon logs are the TUI's `logs` action / `journalctl --user -u
// llama-router.service -f`, not here: this starts a server, which is a
// different kind of thing from the verbs that talk to one already running.

use std::process::Command;

use crate::config;

pub fn run(args: &[String]) -> i32 {
    let build = std::env::var("LLAMA_CPP_BUILD")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| config::home().join("dev").join("llama.cpp").join("build"));
    let server = build.join("bin").join("llama-server");
    if !server.exists() {
        eprintln!("los serve: no llama-server at {}", server.display());
        eprintln!("            build llama.cpp first (see docs/ryzen-llm-setup.md)");
        return 1;
    }
    let ini = config::preset_ini();
    if !ini.exists() {
        eprintln!("los serve: no preset file at {}", ini.display());
        return 1;
    }
    let models_dir = if config::is_mac() {
        config::home().join("models")
    } else {
        config::home().join("models").join("llama")
    };
    if !models_dir.is_dir() {
        eprintln!("los serve: no models directory at {}", models_dir.display());
        return 1;
    }

    // The SAME cache as the daemon, on purpose: pinning LLAMA_CACHE is what makes
    // GET /v1/models return exactly the directories under the models dir, so a
    // foreground run with its own cache would enumerate a different model set.
    let cache = config::home().join(".cache").join("llama.cpp-router");
    let port: u16 = std::env::var("LOS_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(7070);
    let ncpu = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let threads = std::env::var("LOS_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| (ncpu / 2).max(1));

    let mut cmd = Command::new(&server);
    cmd.env("LLAMA_CACHE", &cache)
        .arg("--models-dir")
        .arg(&models_dir)
        .arg("--models-preset")
        .arg(&ini)
        .arg("--models-max")
        .arg(if config::is_mac() { "4" } else { "8" })
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .arg("-to")
        .arg("3600")
        .arg("--threads")
        .arg(threads.to_string())
        .arg("--threads-batch")
        .arg(threads.to_string());
    if !config::is_mac() {
        // The daemon's shape on Linux: nothing loads until asked.
        cmd.arg("--no-models-autoload");
    }
    cmd.args(args);

    eprintln!(
        "los serve: {} (:{}), preset {}",
        server.display(),
        port,
        ini.display()
    );
    match cmd.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            eprintln!("los serve: {e}");
            1
        }
    }
}
